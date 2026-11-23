//! The MCP tools an AI agent can call.
//!
//! Request types reject unknown fields, and every value is checked before Incus is touched.
//! Every call is written to the action log before it runs and again when it ends.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock},
    schemars::JsonSchema,
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;

use heron_core::{
    audit,
    config::{Budget, Config, Template},
    incus,
};

const DEFAULT_EXEC_TIMEOUT_SECS: u32 = 120;
const MAX_EXEC_TIMEOUT_SECS: u32 = 3600;
/// How long past the command's own limit the server keeps waiting for the sandbox to kill it.
const EXEC_GRACE: Duration = Duration::from_secs(15);
const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_TASK_CHARS: usize = 200;
/// Starts the reply of a successful spawn_env; the action log reads the new id back from it.
const ENV_ID_LABEL: &str = "env_id: ";

#[derive(Deserialize, JsonSchema, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
#[schemars(crate = "rmcp::schemars")]
enum Network {
    #[default]
    None,
    Internet,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct SpawnEnv {
    /// A template name from list_templates.
    template: String,
    /// "none" (the default) gives the sandbox no network at all. "internet" lets it reach the
    /// public internet, but not the local network or other sandboxes.
    #[serde(default)]
    network: Network,
    /// Minutes until the sandbox is deleted automatically. Defaults to the template's value.
    ttl_minutes: Option<u32>,
    /// One line on what the sandbox is for; shown in list_envs.
    task: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct Exec {
    env_id: String,
    /// Shell command line, run by the template's shell.
    command: String,
    /// Absolute directory to run in. Defaults to /root on Linux and C:\Windows\System32 on Windows.
    cwd: Option<String>,
    /// Seconds before the command is killed. Default 120, maximum 3600.
    timeout_secs: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct ReadFile {
    env_id: String,
    /// Absolute path inside the sandbox, like /root/notes.txt or C:\notes.txt.
    path: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct WriteFile {
    env_id: String,
    /// Absolute path inside the sandbox, like /root/notes.txt or C:\notes.txt.
    path: String,
    /// The complete new text of the file, at most 1 MiB.
    content: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct SnapshotRef {
    env_id: String,
    /// Snapshot name: lowercase letters, digits and hyphens, e.g. "before-build".
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct EnvRef {
    env_id: String,
}

fn check_path(path: &str) -> Result<()> {
    ensure!(
        incus::is_absolute(path),
        "path must be absolute, like /root/notes.txt or C:\\notes.txt"
    );
    ensure!(path.len() <= 4096 && !path.contains('\0'), "path is not valid");
    Ok(())
}

fn check_snapshot_name(name: &str) -> Result<()> {
    let valid = (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ensure!(
        valid,
        "snapshot name must be 1 to 40 lowercase letters, digits or hyphens, and not start with a hyphen"
    );
    Ok(())
}

pub struct Sandbox {
    config: Config,
    tool_router: ToolRouter<Self>,
    /// Names this server process in the action log.
    session: String,
    /// Which agent this server works for; written on every sandbox it makes.
    origin: incus::Origin,
    /// Spawns run one at a time, so two of them cannot both pass the budget check.
    spawning: tokio::sync::Mutex<()>,
}

/// The tool surface. Each tool reports failure as text the agent can read and act on.
#[tool_router]
impl Sandbox {
    #[tool(
        description = "List the sandbox templates that spawn_env accepts, and the budget they share.",
        annotations(read_only_hint = true)
    )]
    async fn list_templates(&self) -> String {
        let Budget {
            max_sandboxes,
            max_cpus,
            max_memory_mib,
            max_disk_gib,
        } = self.config.budget;
        let budget = format!(
            "All sandboxes together may use at most {max_sandboxes} sandboxes, {max_cpus} CPUs, {max_memory_mib} MiB memory and {max_disk_gib} GiB disk."
        );
        let describe = |(name, t): (&String, &Template)| {
            format!(
                "{name} ({}): {}\n  {} CPUs, {} MiB memory, {} GiB disk; internet {}; lives {} minutes by default, {} at most",
                t.kind.label(),
                t.description,
                t.cpus,
                t.memory_mib,
                t.disk_gib,
                if t.internet { "available on request" } else { "never" },
                t.default_ttl_minutes,
                t.max_ttl_minutes
            )
        };
        std::iter::once(budget)
            .chain(self.config.templates().map(describe))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tool(
        description = "Create a fresh sandbox from a template and wait until it is ready. Returns the env_id that every other tool takes. Refused when the shared budget is used up."
    )]
    async fn spawn_env(&self, Parameters(request): Parameters<SpawnEnv>) -> Result<String, String> {
        report(self.spawn(request).await)
    }

    #[tool(
        description = "Run a shell command inside a sandbox and return its exit code, stdout and stderr. Every call starts a new shell, so `cd` and exported variables do not carry over to the next call; files do. Very long output has its middle cut out."
    )]
    async fn exec(&self, Parameters(request): Parameters<Exec>) -> Result<String, String> {
        report(self.run_command(request).await)
    }

    #[tool(
        description = "Read a text file from a sandbox. Only the first 256 KiB are returned.",
        annotations(read_only_hint = true)
    )]
    async fn read_file(&self, Parameters(ReadFile { env_id, path }): Parameters<ReadFile>) -> Result<String, String> {
        report(read(&env_id, &path).await)
    }

    #[tool(
        description = "Create or overwrite a file in a sandbox with the given text. Missing parent directories are created."
    )]
    async fn write_file(
        &self,
        Parameters(WriteFile { env_id, path, content }): Parameters<WriteFile>,
    ) -> Result<String, String> {
        report(write(&env_id, &path, &content).await)
    }

    #[tool(
        description = "Save the current disk state of a sandbox under a name, so that restore can return to it later."
    )]
    async fn snapshot(
        &self,
        Parameters(SnapshotRef { env_id, name }): Parameters<SnapshotRef>,
    ) -> Result<String, String> {
        report(self.save(&env_id, &name).await)
    }

    #[tool(
        description = "Roll a sandbox back to a snapshot. Every change made since the snapshot is lost, except its time limit, which stays as it is now. All running processes are stopped."
    )]
    async fn restore(
        &self,
        Parameters(SnapshotRef { env_id, name }): Parameters<SnapshotRef>,
    ) -> Result<String, String> {
        report(self.rollback(&env_id, &name).await)
    }

    #[tool(description = "Delete a sandbox and all its snapshots. Call this as soon as the task is finished.")]
    async fn destroy(&self, Parameters(EnvRef { env_id }): Parameters<EnvRef>) -> Result<String, String> {
        report(incus::delete(&env_id).await.map(|()| format!("deleted {env_id}")))
    }

    #[tool(
        description = "List existing sandboxes with their status, time left and snapshots, and how much of the shared budget is in use.",
        annotations(read_only_hint = true)
    )]
    async fn list_envs(&self) -> Result<String, String> {
        report(self.describe_envs().await)
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "heron",
    instructions = "Disposable sandboxes for running commands that should not touch the user's real machine. Typical flow: list_templates, spawn_env, then exec / read_file / write_file, and destroy when done. A sandbox has no network unless spawn_env is called with network=\"internet\", and it is deleted automatically when its time limit passes. All sandboxes share one budget, so destroy those you no longer need."
)]
impl ServerHandler for Sandbox {
    /// Puts every tool call in the action log: once before it runs, once when it ends.
    /// A call that cannot be logged is refused.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool = request.name.to_string();
        let client = context
            .peer
            .peer_info()
            .map(|info| format!("{} {}", info.client_info.name, info.client_info.version));
        let env_id_argument = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("env_id"))
            .and_then(|id| id.as_str())
            .map(str::to_owned);
        let call_id = match audit::call(&self.session, client.as_deref(), &tool, request.arguments.as_ref()) {
            Ok(call_id) => call_id,
            Err(error) => {
                let refusal = format!("refused: the action log could not be written, so nothing was done ({error:#})");
                return Ok(CallToolResult::error(vec![ContentBlock::text(refusal)]).into());
            }
        };

        let started = Instant::now();
        let outcome = self
            .tool_router
            .call(ToolCallContext::new(self, request, context))
            .await;
        let (ok, text) = match &outcome {
            Ok(CallToolResponse::Complete(result)) => {
                let text = result.content.iter().find_map(|block| block.as_text());
                (
                    result.is_error != Some(true),
                    text.map_or("", |text| text.text.as_str()),
                )
            }
            Ok(_) => (true, ""),
            Err(error) => (false, error.message.as_ref()),
        };
        let first_line = text.lines().next().unwrap_or("");
        // A new sandbox is named only in the reply.
        let spawned = if ok && tool == "spawn_env" {
            first_line.strip_prefix(ENV_ID_LABEL)
        } else {
            None
        };
        let env_id = env_id_argument.as_deref().or(spawned);
        let millis = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        // Errors are kept whole. Of a success only the first line, and of a file nothing but its size.
        let size;
        let summary = match (ok, tool.as_str()) {
            (false, _) => text,
            (true, "read_file") => {
                size = format!("{} characters", text.chars().count());
                &size
            }
            (true, _) => first_line,
        };
        if let Err(error) = audit::result(&call_id, &tool, env_id, ok, millis, summary) {
            eprintln!("{error:#}");
        }
        outcome
    }
}

fn report<T>(result: Result<T>) -> Result<T, String> {
    result.map_err(|error| format!("{error:#}"))
}

/// Refuse with a clear message before Incus has to. Incus enforces the same numbers, which
/// covers two servers spawning at the same moment.
async fn check_budget(budget: &Budget, template: &Template) -> Result<()> {
    let used = incus::usage().await?;
    let rows = [
        ("sandboxes", used.sandboxes, 1, budget.max_sandboxes, ""),
        ("CPUs", used.cpus, template.cpus, budget.max_cpus, ""),
        (
            "memory",
            used.memory_mib,
            template.memory_mib,
            budget.max_memory_mib,
            " MiB",
        ),
        ("disk", used.disk_gib, template.disk_gib, budget.max_disk_gib, " GiB"),
    ];
    for (what, used, needed, max, unit) in rows {
        ensure!(
            used + u64::from(needed) <= u64::from(max),
            "budget reached: {used} of {max}{unit} {what} in use, and this template needs {needed}{unit}. \
             Destroy a sandbox you no longer need (see list_envs), then try again."
        );
    }
    Ok(())
}

impl Sandbox {
    async fn spawn(&self, request: SpawnEnv) -> Result<String> {
        let name = &request.template;
        let template = self
            .config
            .template(name)
            .with_context(|| format!("unknown template {name:?}; available: {}", self.config.template_names()))?;
        let ttl = request.ttl_minutes.unwrap_or(template.default_ttl_minutes);
        ensure!(
            (1..=template.max_ttl_minutes).contains(&ttl),
            "ttl_minutes must be between 1 and {} for template {name}",
            template.max_ttl_minutes
        );
        let internet = request.network == Network::Internet;
        ensure!(
            !internet || template.internet,
            "template {name} does not allow internet access"
        );
        if let Some(task) = &request.task {
            ensure!(
                task.chars().count() <= MAX_TASK_CHARS && !task.chars().any(char::is_control),
                "task must be a single line of at most {MAX_TASK_CHARS} characters"
            );
        }

        let id = incus::new_env_id(name)?;
        let expires_at = incus::now() + u64::from(ttl) * 60;
        let launched = {
            let _one_at_a_time = self.spawning.lock().await;
            incus::ensure_project(&self.config.budget).await?;
            check_budget(&self.config.budget, template).await?;
            let task = request.task.as_deref();
            incus::launch(&id, name, template, internet, expires_at, task, &self.origin).await
        };
        let ready = match launched {
            Ok(()) => incus::wait_ready(&id, template, internet).await,
            failed => failed,
        };
        if let Err(error) = ready {
            // Fails harmlessly when the launch never created the instance.
            let _ = incus::delete(&id).await;
            return Err(error);
        }
        Ok(format!(
            "{ENV_ID_LABEL}{id}\nnetwork: {}\ndeleted automatically in {ttl} minutes",
            if internet { "internet" } else { "none" }
        ))
    }

    async fn run_command(&self, request: Exec) -> Result<String> {
        let Exec {
            env_id,
            command,
            cwd,
            timeout_secs,
        } = request;
        ensure!(!command.trim().is_empty(), "command is empty");
        ensure!(
            command.len() <= MAX_COMMAND_BYTES && !command.contains('\0'),
            "command is too long or contains a NUL byte"
        );
        if let Some(cwd) = &cwd {
            check_path(cwd)?;
        }
        let secs = timeout_secs.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS);
        ensure!(
            (1..=MAX_EXEC_TIMEOUT_SECS).contains(&secs),
            "timeout_secs must be between 1 and {MAX_EXEC_TIMEOUT_SECS}"
        );

        let instance = incus::instance(&env_id).await?;
        ensure!(
            instance.is_running(),
            "sandbox {env_id} is not running (status: {})",
            instance.status
        );
        let template = self.template_of(&instance)?;
        let limit = Duration::from_secs(secs.into());

        let started = Instant::now();
        let out = incus::exec(
            &env_id,
            &template.command_line(command, secs),
            cwd.as_deref(),
            limit + EXEC_GRACE,
        )
        .await?;
        // `timeout` exits with 124, or 137 when it had to use SIGKILL.
        let killed_in_sandbox = matches!(out.code, Some(124 | 137)) && started.elapsed() >= limit;
        let mut text = match out.code {
            _ if out.deadline_hit => format!(
                "timed out after {secs}s; the command could not be stopped and may still be running in the sandbox"
            ),
            _ if killed_in_sandbox => format!("timed out after {secs}s; the command was killed"),
            Some(code) => format!("exit code: {code}"),
            None => "the Incus client was killed before the command finished".to_owned(),
        };
        for (label, stream) in [("stdout", out.stdout), ("stderr", out.stderr)] {
            if !stream.is_empty() {
                text.push_str(&format!("\n--- {label} ---\n{}", stream.into_text()));
            }
        }
        Ok(text)
    }

    async fn save(&self, env_id: &str, name: &str) -> Result<String> {
        check_snapshot_name(name)?;
        let instance = incus::instance(env_id).await?;
        let template = self.template_of(&instance)?;
        if let Some(flush) = template.before_snapshot.as_ref().filter(|_| instance.is_running()) {
            let out = incus::exec(
                env_id,
                &template.command_line(flush.clone(), 60),
                None,
                Duration::from_secs(60) + EXEC_GRACE,
            )
            .await?;
            ensure!(
                out.code == Some(0),
                "could not get the sandbox ready for a snapshot: `{flush}` failed in it"
            );
        }
        incus::snapshot_create(env_id, name).await?;
        Ok(format!("created snapshot {name} of {env_id}"))
    }

    async fn rollback(&self, env_id: &str, name: &str) -> Result<String> {
        check_snapshot_name(name)?;
        let instance = incus::instance(env_id).await?;
        let template = self.template_of(&instance)?;
        incus::snapshot_restore(env_id, name).await?;
        if instance.is_running() {
            // Incus restarts the sandbox as part of the restore.
            incus::wait_ready(env_id, template, instance.internet()).await?;
        }
        Ok(format!("restored {env_id} to snapshot {name}"))
    }

    fn template_of(&self, instance: &incus::Instance) -> Result<&Template> {
        let name = instance
            .template()
            .with_context(|| format!("{} was not created by spawn_env", instance.name))?;
        self.config.template(name).with_context(|| {
            format!(
                "template {name} no longer exists; destroy {} and spawn a new sandbox",
                instance.name
            )
        })
    }

    async fn describe_envs(&self) -> Result<String> {
        if !incus::project_exists().await? {
            return Ok("no sandboxes".to_owned());
        }
        let Budget {
            max_sandboxes,
            max_cpus,
            max_memory_mib,
            max_disk_gib,
        } = self.config.budget;
        let used = incus::usage().await?;
        let budget = format!(
            "budget in use: {} of {max_sandboxes} sandboxes, {} of {max_cpus} CPUs, {} of {max_memory_mib} MiB memory, {} of {max_disk_gib} GiB disk",
            used.sandboxes, used.cpus, used.memory_mib, used.disk_gib
        );
        let now = incus::now();
        let describe = |instance: &incus::Instance| {
            let time_left = match instance.expires_at() {
                Some(at) if at > now => format!("deleted in {} min", (at - now).div_ceil(60)),
                Some(_) => "expired, about to be deleted".to_owned(),
                None => "no time limit (not created by spawn_env)".to_owned(),
            };
            let mut line = format!(
                "{}: {}, template {}, network {}, {time_left}",
                instance.name,
                instance.status.to_lowercase(),
                instance.template().unwrap_or("unknown"),
                if instance.internet() { "internet" } else { "none" }
            );
            let snapshots: Vec<&str> = instance.snapshots().collect();
            if !snapshots.is_empty() {
                line.push_str(&format!(", snapshots: {}", snapshots.join(" ")));
            }
            if let Some(task) = instance.task() {
                line.push_str(&format!("\n  task: {task}"));
            }
            line
        };
        let instances = incus::list().await?;
        let lines: Vec<String> = if instances.is_empty() {
            vec!["no sandboxes".to_owned()]
        } else {
            instances.iter().map(describe).collect()
        };
        Ok(format!("{budget}\n{}", lines.join("\n")))
    }
}

async fn read(env_id: &str, path: &str) -> Result<String> {
    check_path(path)?;
    let (mut text, truncated) = incus::file_pull(env_id, path, MAX_READ_BYTES).await?;
    if truncated {
        text.push_str("\n[the file is longer than 256 KiB; only its start is shown. Use exec with head, tail or sed to read other parts]");
    }
    Ok(text)
}

async fn write(env_id: &str, path: &str, content: &str) -> Result<String> {
    check_path(path)?;
    ensure!(!path.ends_with(['/', '\\']), "path must name a file, not a directory");
    ensure!(
        content.len() <= MAX_WRITE_BYTES,
        "content is larger than 1 MiB; write it in parts with exec"
    );
    incus::file_push(env_id, path, content.as_bytes()).await?;
    Ok(format!("wrote {} bytes to {path}", content.len()))
}

pub async fn serve() -> Result<()> {
    let sandbox = Sandbox {
        config: Config::load()?,
        tool_router: Sandbox::tool_router(),
        session: heron_core::random_hex(8)?,
        origin: incus::Origin::of_this_process(),
        spawning: tokio::sync::Mutex::new(()),
    };
    let service = sandbox.serve(stdio()).await.context("MCP handshake failed")?;
    service.waiting().await.context("MCP server task failed")?;
    Ok(())
}
