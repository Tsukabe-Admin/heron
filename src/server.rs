//! The MCP tools an AI agent can call.
//!
//! Request types reject unknown fields, and every value is checked before Incus is touched.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    schemars::JsonSchema,
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;

use crate::{catalog::Catalog, incus};

const DEFAULT_EXEC_TIMEOUT_SECS: u32 = 120;
const MAX_EXEC_TIMEOUT_SECS: u32 = 3600;
/// How long past the command's own limit the server keeps waiting for the sandbox to kill it.
const EXEC_GRACE: Duration = Duration::from_secs(15);
const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_TASK_CHARS: usize = 200;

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
    /// Absolute directory to run in. Defaults to /root.
    cwd: Option<String>,
    /// Seconds before the command is killed. Default 120, maximum 3600.
    timeout_secs: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct ReadFile {
    env_id: String,
    /// Absolute path inside the sandbox.
    path: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct WriteFile {
    env_id: String,
    /// Absolute path inside the sandbox.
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
    ensure!(path.starts_with('/'), "path must be absolute, e.g. /root/notes.txt");
    ensure!(path.len() <= 4096 && !path.contains('\0'), "path is not valid");
    Ok(())
}

fn check_snapshot_name(name: &str) -> Result<()> {
    let valid = (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ensure!(valid, "snapshot name must be 1 to 40 lowercase letters, digits or hyphens, and not start with a hyphen");
    Ok(())
}

pub struct Sandbox {
    catalog: Catalog,
    /// Two spawns at once must not both try to create the Incus project.
    setup: tokio::sync::Mutex<()>,
}

/// The tool surface. Each tool reports failure as text the agent can read and act on.
#[tool_router]
impl Sandbox {
    #[tool(description = "List the sandbox templates that spawn_env accepts.", annotations(read_only_hint = true))]
    async fn list_templates(&self) -> String {
        let describe = |(name, t): (&String, &crate::catalog::Template)| {
            format!(
                "{name}: {}\n  {} CPUs, {} MiB memory, {} GiB disk; internet {}; lives {} minutes by default, {} at most",
                t.description,
                t.cpus,
                t.memory_mib,
                t.disk_gib,
                if t.internet { "available on request" } else { "never" },
                t.default_ttl_minutes,
                t.max_ttl_minutes
            )
        };
        self.catalog.iter().map(describe).collect::<Vec<_>>().join("\n")
    }

    #[tool(
        description = "Create a fresh sandbox from a template and wait until it is ready. Returns the env_id that every other tool takes."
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

    #[tool(description = "Read a text file from a sandbox. Only the first 256 KiB are returned.", annotations(read_only_hint = true))]
    async fn read_file(&self, Parameters(ReadFile { env_id, path }): Parameters<ReadFile>) -> Result<String, String> {
        report(read(&env_id, &path).await)
    }

    #[tool(description = "Create or overwrite a file in a sandbox with the given text. Missing parent directories are created.")]
    async fn write_file(&self, Parameters(WriteFile { env_id, path, content }): Parameters<WriteFile>) -> Result<String, String> {
        report(write(&env_id, &path, &content).await)
    }

    #[tool(description = "Save the current disk state of a sandbox under a name, so that restore can return to it later.")]
    async fn snapshot(&self, Parameters(SnapshotRef { env_id, name }): Parameters<SnapshotRef>) -> Result<String, String> {
        report(snapshot(&env_id, &name).await)
    }

    #[tool(
        description = "Roll a sandbox back to a snapshot. Every change made since the snapshot is lost and all running processes are stopped."
    )]
    async fn restore(&self, Parameters(SnapshotRef { env_id, name }): Parameters<SnapshotRef>) -> Result<String, String> {
        report(self.rollback(&env_id, &name).await)
    }

    #[tool(description = "Delete a sandbox and all its snapshots. Call this as soon as the task is finished.")]
    async fn destroy(&self, Parameters(EnvRef { env_id }): Parameters<EnvRef>) -> Result<String, String> {
        report(incus::delete(&env_id).await.map(|()| format!("deleted {env_id}")))
    }

    #[tool(description = "List existing sandboxes with their status, time left and snapshots.", annotations(read_only_hint = true))]
    async fn list_envs(&self) -> Result<String, String> {
        report(list_envs().await)
    }
}

#[tool_handler(
    name = "ai-container-shell",
    instructions = "Disposable sandboxes for running commands that should not touch the user's real machine. Typical flow: list_templates, spawn_env, then exec / read_file / write_file, and destroy when done. A sandbox has no network unless spawn_env is called with network=\"internet\", and it is deleted automatically when its time limit passes."
)]
impl ServerHandler for Sandbox {}

fn report<T>(result: Result<T>) -> Result<T, String> {
    result.map_err(|error| format!("{error:#}"))
}

impl Sandbox {
    async fn spawn(&self, request: SpawnEnv) -> Result<String> {
        let name = &request.template;
        let template = self
            .catalog
            .get(name)
            .with_context(|| format!("unknown template {name:?}; available: {}", self.catalog.names()))?;
        let ttl = request.ttl_minutes.unwrap_or(template.default_ttl_minutes);
        ensure!(
            (1..=template.max_ttl_minutes).contains(&ttl),
            "ttl_minutes must be between 1 and {} for template {name}",
            template.max_ttl_minutes
        );
        let internet = request.network == Network::Internet;
        ensure!(!internet || template.internet, "template {name} does not allow internet access");
        if let Some(task) = &request.task {
            ensure!(
                task.chars().count() <= MAX_TASK_CHARS && !task.chars().any(char::is_control),
                "task must be a single line of at most {MAX_TASK_CHARS} characters"
            );
        }

        {
            let _one_at_a_time = self.setup.lock().await;
            incus::ensure_project().await?;
        }
        let id = incus::new_env_id(name)?;
        let expires_at = incus::now() + u64::from(ttl) * 60;
        let started = async {
            incus::launch(&id, name, template, internet, expires_at, request.task.as_deref()).await?;
            incus::wait_ready(&id, template, internet).await
        };
        if let Err(error) = started.await {
            // Fails harmlessly when the launch never created the instance.
            let _ = incus::delete(&id).await;
            return Err(error);
        }
        Ok(format!(
            "env_id: {id}\nnetwork: {}\ndeleted automatically in {ttl} minutes",
            if internet { "internet" } else { "none" }
        ))
    }

    async fn run_command(&self, request: Exec) -> Result<String> {
        let Exec { env_id, command, cwd, timeout_secs } = request;
        ensure!(!command.trim().is_empty(), "command is empty");
        ensure!(command.len() <= MAX_COMMAND_BYTES && !command.contains('\0'), "command is too long or contains a NUL byte");
        if let Some(cwd) = &cwd {
            check_path(cwd)?;
        }
        let secs = timeout_secs.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS);
        ensure!((1..=MAX_EXEC_TIMEOUT_SECS).contains(&secs), "timeout_secs must be between 1 and {MAX_EXEC_TIMEOUT_SECS}");

        let instance = incus::instance(&env_id).await?;
        ensure!(instance.is_running(), "sandbox {env_id} is not running (status: {})", instance.status);
        let template = self.template_of(&instance)?;
        let limit = Duration::from_secs(secs.into());

        let started = Instant::now();
        let out = incus::exec(&env_id, &template.command_line(command, secs), cwd.as_deref(), limit + EXEC_GRACE).await?;
        // `timeout` exits with 124, or 137 when it had to use SIGKILL.
        let killed_in_sandbox = matches!(out.code, Some(124 | 137)) && started.elapsed() >= limit;
        let mut text = match out.code {
            _ if out.deadline_hit => format!("timed out after {secs}s; the command could not be stopped and may still be running in the sandbox"),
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

    fn template_of(&self, instance: &incus::Instance) -> Result<&crate::catalog::Template> {
        let name = instance.template().with_context(|| format!("{} was not created by spawn_env", instance.name))?;
        self.catalog.get(name).with_context(|| format!("template {name} no longer exists; destroy {} and spawn a new sandbox", instance.name))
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
    ensure!(!path.ends_with('/'), "path must name a file, not a directory");
    ensure!(content.len() <= MAX_WRITE_BYTES, "content is larger than 1 MiB; write it in parts with exec");
    incus::file_push(env_id, path, content.as_bytes()).await?;
    Ok(format!("wrote {} bytes to {path}", content.len()))
}

async fn snapshot(env_id: &str, name: &str) -> Result<String> {
    check_snapshot_name(name)?;
    incus::snapshot_create(env_id, name).await?;
    Ok(format!("created snapshot {name} of {env_id}"))
}

async fn list_envs() -> Result<String> {
    if !incus::project_exists().await? {
        return Ok("no sandboxes".to_owned());
    }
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
    let lines: Vec<String> = incus::list().await?.iter().map(describe).collect();
    Ok(if lines.is_empty() { "no sandboxes".to_owned() } else { lines.join("\n") })
}

pub async fn serve() -> Result<()> {
    let sandbox = Sandbox { catalog: Catalog::load()?, setup: tokio::sync::Mutex::new(()) };
    let service = sandbox.serve(stdio()).await.context("MCP handshake failed")?;
    service.waiting().await.context("MCP server task failed")?;
    Ok(())
}
