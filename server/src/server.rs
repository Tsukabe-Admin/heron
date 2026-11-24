//! The MCP tools an AI agent can call.
//!
//! Request types reject unknown fields, and every value is checked before Incus is touched.
//! Every call is written to the action log before it runs and again when it ends. In between,
//! the user's rules decide whether it runs: at once, after the user said yes in Heron's window,
//! or not at all.

use std::{
    collections::HashSet,
    future::Future,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ProgressNotificationParam},
    schemars::JsonSchema,
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use heron_core::{
    asks::{self, About, Agent, Asker, Choice, Given, Kind, Outcome, Question},
    audit,
    config::{Budget, Config, Template},
    incus::{self, Rest},
    rules::{self, Rule, Rules, Site, Verdict},
};

use crate::proxy;

const DEFAULT_EXEC_TIMEOUT_SECS: u32 = 120;
const MAX_EXEC_TIMEOUT_SECS: u32 = 3600;
const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_TASK_CHARS: usize = 200;
/// The most lists and sites one "sites" sandbox may name.
const MAX_SITES: usize = 50;
/// The longest a string of a call's arguments is in a question to the user.
const MAX_SHOWN_CHARS: usize = 300;
/// Starts the reply of a successful spawn_env; the action log reads the new id back from it.
const ENV_ID_LABEL: &str = "env_id: ";
/// The tools that work in a sandbox: before one runs, the sandbox is made ready for it.
const WORKING: [&str; 5] = ["exec", "read_file", "write_file", "snapshot", "restore"];
/// How old the note that a sandbox is in use may get before a call writes it again: the reap
/// timer counts unused time in minutes.
const USE_NOTED_WITHIN: Duration = Duration::from_secs(60);
/// The programs that are an agent's own harness, as the window names its agents.
const HARNESSES: [&str; 4] = ["omp", "claude", "codex", "opencode"];

#[derive(Deserialize, JsonSchema, Default, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
#[schemars(crate = "rmcp::schemars")]
enum Network {
    #[default]
    None,
    Sites,
    Internet,
}

impl Network {
    fn of_incus(self) -> incus::Network {
        match self {
            Self::None => incus::Network::None,
            Self::Sites => incus::Network::Sites,
            Self::Internet => incus::Network::Internet,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
struct SpawnEnv {
    /// A template name from list_templates.
    template: String,
    /// "none" (the default) gives the sandbox no network at all. "sites" lets it reach only the
    /// web sites named in `sites`, by name over http and https, through Heron's site filter:
    /// prefer it. "internet" lets it reach the whole public internet, but not the local network
    /// or other sandboxes; the user is asked first.
    #[serde(default)]
    network: Network,
    /// With network "sites" only: list names from list_templates, such as "python" or
    /// "github", and site names, such as "example.org" or "*.example.org"; at most 50. A site
    /// not on the user's lists is asked about first.
    sites: Option<Vec<String>>,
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

pub struct Sandbox {
    config: Config,
    tool_router: ToolRouter<Self>,
    /// Names this server process in the action log.
    session: String,
    /// Which agent this server works for; written on every sandbox it makes.
    origin: incus::Origin,
    /// Spawns run one at a time, so two of them cannot both pass the budget check.
    spawning: tokio::sync::Mutex<()>,
    /// Wakes run one at a time, so two parallel calls on a paused or idle sandbox do not both
    /// try to start it at once.
    waking: tokio::sync::Mutex<()>,
    /// The user's rules, read again whenever the file changes.
    rules: Mutex<rules::Watched>,
    /// What the user allowed for the rest of this session, by `grant_key`.
    grants: Mutex<HashSet<String>>,
    /// Where this server asks the user; its socket is opened at the first question.
    place: asks::Place,
    desk: tokio::sync::OnceCell<asks::Desk>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tool surface. Each tool reports failure as text the agent can read and act on.
#[tool_router]
impl Sandbox {
    #[tool(
        description = "List the sandbox templates that spawn_env accepts, the networks a sandbox can have, and the budget they share.",
        annotations(read_only_hint = true)
    )]
    async fn list_templates(&self) -> Result<String, String> {
        report(self.describe_templates())
    }

    #[tool(
        description = "Create a fresh sandbox from a template and wait until it is ready. Returns the env_id that every other tool takes. Refused when the shared budget is used up. network=\"internet\" asks the user first; prefer network=\"sites\" with the sites you need."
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
        description = "Roll a sandbox back to a snapshot. Every change made since the snapshot is lost, except its time limit and the sites it may reach, which stay as they are now. All running processes are stopped."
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
        description = "List existing sandboxes with their status, network, time left and snapshots, and how much of the shared budget is in use.",
        annotations(read_only_hint = true)
    )]
    async fn list_envs(&self) -> Result<String, String> {
        report(self.describe_envs().await)
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "heron",
    instructions = "Disposable sandboxes for running commands that should not touch the user's real machine. Typical flow: list_templates, spawn_env, then exec / read_file / write_file, and destroy when done. A sandbox has no network unless spawn_env is called with network=\"sites\" (named web sites only, through Heron's site filter) or network=\"internet\", and it is deleted automatically when its time limit passes. All sandboxes share one budget, so destroy those you no longer need. A sandbox nobody uses for a while is stopped to free memory: the next call starts it again and says so. Some calls need the user's yes: such a call waits up to 10 minutes while the user answers in Heron's window, and is refused if they say no or do not answer. network=\"internet\" asks the user; prefer network=\"sites\" with the sites you need."
)]
impl ServerHandler for Sandbox {
    /// Puts every tool call in the action log: once before it runs, once when it ends.
    /// A call that cannot be logged is refused; so is one the user's rules refuse.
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
        // The request's own token: cancelled when the client gives up on it or goes away.
        let cancel = context.ct.clone();
        let gate = self
            .gate(
                &tool,
                request.arguments.as_ref(),
                &call_id,
                client.as_deref(),
                cancel.cancelled(),
                progress_sender(&context),
            )
            .await;
        let working = env_id_argument.as_deref().filter(|_| WORKING.contains(&tool.as_str()));
        let outcome = match gate {
            Err(refused) => Ok(CallToolResult::error(vec![ContentBlock::text(refused)]).into()),
            Ok(()) => self.carry_out(request, context, working).await,
        };
        // A long call ends long after the note it made at its start: the time unused counts from now.
        if let Some(env_id) = working
            && started.elapsed() >= USE_NOTED_WITHIN
            && let Err(error) = incus::mark_used(env_id).await
        {
            eprintln!("{error:#}");
        }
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

/// What tells the client, every 30 seconds while a call waits for the user, that it still
/// waits: a client that resets its time limit on progress keeps waiting.
fn progress_sender(context: &RequestContext<RoleServer>) -> impl FnMut(Duration) + use<> {
    let token = context.meta.get_progress_token();
    let peer = context.peer.clone();
    move |waited: Duration| {
        let Some(token) = token.clone() else { return };
        let peer = peer.clone();
        let message = format!(
            "Waiting for the user's answer in Heron ({} min so far)",
            waited.as_secs() / 60
        );
        let progress = ProgressNotificationParam::new(token, waited.as_secs_f64()).with_message(message);
        tokio::spawn(async move {
            let _ = peer.notify_progress(progress).await;
        });
    }
}

fn report<T>(result: Result<T>) -> Result<T, String> {
    result.map_err(|error| format!("{error:#}"))
}

/// Adds `note`, what was done to the sandbox before the call, at the end of what the agent
/// reads: the first line stays what the call says, which the action log keeps.
fn tell(result: &mut CallToolResult, note: &str) {
    let note = format!("\n--- note ---\n{note}");
    match result.content.iter_mut().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text),
        _ => None,
    }) {
        Some(text) => text.text.push_str(&note),
        None => result.content.push(ContentBlock::text(note.trim_start())),
    }
}

/// What `instance` is doing, for list_envs: why it rests, and what the next call does then.
fn state(instance: &incus::Instance) -> String {
    match instance.rest() {
        _ if instance.is_paused() => "paused (the next call resumes it)".to_owned(),
        Some(Rest::ByYou) => "stopped by the user (it stays stopped until they start it)".to_owned(),
        Some(Rest::Idle(minutes)) => format!("stopped after {minutes} minutes without use (the next call starts it)"),
        None => instance.status.to_lowercase(),
    }
}

/// What network `instance` has, for list_envs: `sites (python, github)`.
fn network_of(instance: &incus::Instance) -> String {
    match instance.network() {
        incus::Network::Sites => format!("sites ({})", instance.sites().join(", ")),
        other => other.word().to_owned(),
    }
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

/// Which grant an answer "Allow for this session" gives: the tool, and for spawn_env the
/// network and the new sites it names.
fn grant_key(tool: &str, arguments: Option<&Map<String, Value>>, verdict: &Verdict) -> String {
    let network = arguments
        .and_then(|arguments| arguments.get("network"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut new_sites = verdict.new_sites.clone();
    new_sites.sort();
    format!("{tool} {network} {}", new_sites.join(","))
}

/// What the agent wanted, in words for "the user's rules do not let agents …".
fn deed(tool: &str, verdict: &Verdict) -> String {
    match verdict.by.as_str() {
        "network.internet" => "make a sandbox with the whole internet".to_owned(),
        "network.sites" => "make a sandbox that reaches sites".to_owned(),
        "network.new_sites" => format!(
            "give a sandbox sites that are not on their lists ({})",
            verdict.new_sites.join(", ")
        ),
        _ => format!("use {tool}"),
    }
}

/// What the agent wanted, in words for "the user said no to …".
fn wish(tool: &str, verdict: &Verdict) -> String {
    match verdict.by.as_str() {
        "network.internet" => "a sandbox with the whole internet".to_owned(),
        "network.sites" => "a sandbox that reaches sites".to_owned(),
        "network.new_sites" => format!("a sandbox that reaches {}", verdict.new_sites.join(", ")),
        _ => format!("this call of {tool}"),
    }
}

/// `text` cut to `max` characters.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some((at, _)) => format!("{}…", &text[..at]),
    }
}

/// A copy of a call's arguments for a question, with long strings cut short: a file's content
/// can be a megabyte.
fn shown_arguments(arguments: &Map<String, Value>) -> Value {
    arguments
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::String(text) => Value::String(cut(text, MAX_SHOWN_CHARS)),
                other => other.clone(),
            };
            (key.clone(), value)
        })
        .collect::<Map<_, _>>()
        .into()
}

/// What the agent reads when the user said no, with their words when they gave any.
fn said_no(wish: &str, note: Option<&str>) -> String {
    match note.map(str::trim).filter(|note| !note.is_empty()) {
        Some(note) => format!("refused: the user said no to {wish}. Their words: \"{note}\". Nothing was done."),
        None => format!("refused: the user said no to {wish}. Nothing was done."),
    }
}

impl Sandbox {
    pub fn new(config: Config, rules: rules::Watched, place: asks::Place) -> Result<Self> {
        Ok(Self {
            config,
            tool_router: Self::tool_router(),
            session: heron_core::random_hex(8)?,
            origin: incus::Origin::of_this_process(),
            spawning: tokio::sync::Mutex::new(()),
            waking: tokio::sync::Mutex::new(()),
            rules: Mutex::new(rules),
            grants: Mutex::new(HashSet::new()),
            place,
            desk: tokio::sync::OnceCell::new(),
        })
    }

    /// The user's rules as they are now; a file with a mistake is said as an error.
    fn rules(&self) -> Result<Rules> {
        lock(&self.rules)
            .current()
            .map_err(|mistake| anyhow::anyhow!("{mistake}"))
    }

    /// What the user's rules let the call of `tool` with `arguments` do. `Err` holds the refusal
    /// the agent reads. A call the rules ask about waits for the user's answer in Heron's
    /// window, until the wait is over or `withdrawn` is ready: the client cancelled the call or
    /// went away. `progress` is told every 30 seconds while it waits.
    async fn gate(
        &self,
        tool: &str,
        arguments: Option<&Map<String, Value>>,
        call_id: &str,
        client: Option<&str>,
        withdrawn: impl Future<Output = ()>,
        progress: impl FnMut(Duration),
    ) -> Result<(), String> {
        let rules = lock(&self.rules)
            .current()
            .map_err(|mistake| format!("refused: {mistake}; nothing was done. Ask the user to fix it."))?;
        let verdict = rules.tool(tool, arguments);
        match verdict.rule {
            Rule::Allow => return Ok(()),
            Rule::Ask => {}
            Rule::Deny => {
                let file = rules::shown(lock(&self.rules).path());
                return Err(format!(
                    "refused: the user's rules in Heron do not let agents {}. Nothing was done. If you need \
                     it, ask the user to allow it in Heron's rules ({file}).",
                    deed(tool, &verdict)
                ));
            }
        }
        let grant = grant_key(tool, arguments, &verdict);
        if lock(&self.grants).contains(&grant) {
            return Ok(());
        }
        let wait = rules.ask.wait();
        let could_not =
            |error: anyhow::Error| format!("refused: the user could not be asked ({error:#}), so nothing was done.");
        let socket = self.socket();
        let question = self.question(tool, arguments, call_id, client, &verdict, wait);
        let desk = self
            .desk
            .get_or_try_init(|| asks::Desk::open(self.place.clone(), &socket))
            .await
            .map_err(could_not)?;
        let outcome = desk
            .ask(question.map_err(could_not)?, wait, withdrawn, progress)
            .await
            .map_err(could_not)?;
        match outcome {
            Outcome::Answered(Given { choice, .. }) if choice == "allow" => Ok(()),
            Outcome::Answered(Given { choice, .. }) if choice == "allow-session" => {
                lock(&self.grants).insert(grant);
                Ok(())
            }
            Outcome::Answered(Given { note, .. }) => Err(said_no(&wish(tool, &verdict), note.as_deref())),
            Outcome::TimedOut => Err(format!(
                "refused: the user did not answer within {} minutes (they may be away), so nothing was done. \
                 Carry on without it, or try again later.",
                wait.as_secs() / 60
            )),
            Outcome::Withdrawn => {
                Err("refused: the call was cancelled before the user answered, so nothing was done.".to_owned())
            }
        }
    }

    /// The socket this server takes the user's answers on, in the questions' folder.
    fn socket(&self) -> String {
        format!("server-{}.sock", self.session)
    }

    /// The question to the user about the call of `tool` with `arguments`, which `verdict`
    /// says to ask about, given up on after `wait`.
    fn question(
        &self,
        tool: &str,
        arguments: Option<&Map<String, Value>>,
        call_id: &str,
        client: Option<&str>,
        verdict: &Verdict,
        wait: Duration,
    ) -> Result<Question> {
        let text = |name: &str| {
            arguments
                .and_then(|arguments| arguments.get(name))
                .and_then(Value::as_str)
        };
        let env = text("env_id").unwrap_or("a sandbox");
        let (title, detail) = match (verdict.by.as_str(), tool) {
            ("network.internet", _) => (
                "Give a new sandbox the whole internet?".to_owned(),
                self.making(arguments, verdict),
            ),
            ("network.new_sites", _) => (
                "Let a new sandbox reach new sites?".to_owned(),
                self.making(arguments, verdict),
            ),
            ("network.sites", _) => (
                "Let a new sandbox reach some sites?".to_owned(),
                self.making(arguments, verdict),
            ),
            (_, "spawn_env") => ("Make a new sandbox?".to_owned(), self.making(arguments, verdict)),
            (_, "exec") => (
                format!("Run a command in {env}?"),
                cut(text("command").unwrap_or(""), MAX_SHOWN_CHARS),
            ),
            (_, "read_file") => (format!("Read a file in {env}?"), text("path").unwrap_or("").to_owned()),
            (_, "write_file") => (
                format!("Write a file in {env}?"),
                format!(
                    "{}, {} characters.",
                    text("path").unwrap_or(""),
                    text("content").map_or(0, |content| content.chars().count())
                ),
            ),
            (_, "snapshot") => (
                format!("Take a snapshot of {env}?"),
                format!("Named {}.", text("name").unwrap_or("")),
            ),
            (_, "restore") => (
                format!("Roll {env} back to a snapshot?"),
                format!("To {}. What changed in it since is lost.", text("name").unwrap_or("")),
            ),
            (_, "destroy") => (format!("Delete {env}?"), "With all its snapshots.".to_owned()),
            _ => (format!("Let an agent use {tool}?"), String::new()),
        };
        let asked_by = client.map(|client| format!(" Asked by {client}.")).unwrap_or_default();
        let now = incus::now();
        let ancestors = self.origin.ancestors();
        // `heron process:<pid>` opens the window on the agent whose harness that is.
        let open = ancestors.split(',').find_map(|entry| {
            let (pid, name) = entry.split_once(':')?;
            HARNESSES.contains(&name).then(|| format!("process:{pid}"))
        });
        Ok(Question {
            v: asks::VERSION,
            id: asks::new_id()?,
            asked_at: now,
            gives_up_at: Some(now + wait.as_secs()),
            asker: Asker::this_process(&self.socket()),
            about: About {
                kind: Kind::Tool,
                tool: Some(tool.to_owned()),
                call_id: Some(call_id.to_owned()),
                env_id: text("env_id").map(str::to_owned),
                host: None,
                port: None,
                rule: verdict.by.clone(),
                arguments: arguments.map(shown_arguments),
                tries: None,
                last_tried_at: None,
            },
            agent: Some(Agent {
                ancestors: ancestors.to_owned(),
                tern_pane: self.origin.tern_pane().map(str::to_owned),
                client: client.map(str::to_owned),
            }),
            open,
            title,
            detail: format!("{detail}{asked_by}").trim().to_owned(),
            choices: vec![
                Choice::new("allow", "Allow"),
                Choice::new("allow-session", "Allow for this session"),
                Choice::new("deny", "Deny"),
            ],
            note: true,
        })
    }

    /// The sandbox a spawn_env asks for, in a sentence or two: "A debian-13 container for 30
    /// min, to "build the docs". It could reach any site."
    fn making(&self, arguments: Option<&Map<String, Value>>, verdict: &Verdict) -> String {
        let argument = |name: &str| arguments.and_then(|arguments| arguments.get(name));
        let name = argument("template").and_then(Value::as_str).unwrap_or("new");
        let template = self.config.template(name);
        let kind = template.map_or("sandbox", |template| template.kind.label());
        let minutes = argument("ttl_minutes")
            .and_then(Value::as_u64)
            .or(template.map(|template| u64::from(template.default_ttl_minutes)));
        let mut words = format!("A {name} {kind}");
        if let Some(minutes) = minutes {
            words.push_str(&format!(" for {minutes} min"));
        }
        if let Some(task) = argument("task").and_then(Value::as_str) {
            words.push_str(&format!(", to \"{}\"", cut(task, MAX_TASK_CHARS)));
        }
        words.push('.');
        let sites: Vec<&str> = argument("sites")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let network = argument("network").and_then(Value::as_str).unwrap_or("none");
        match (network, verdict.new_sites.is_empty()) {
            ("internet", _) => words.push_str(" It could reach any site."),
            ("sites", false) => words.push_str(&format!(
                " It names sites not on your lists: {}. All it names: {}.",
                verdict.new_sites.join(", "),
                sites.join(", ")
            )),
            ("sites", true) => words.push_str(&format!(" It could reach: {}.", sites.join(", "))),
            _ => words.push_str(" It has no network."),
        }
        words
    }

    /// Runs the call: the sandbox it works in is made ready first, and what was done to it then
    /// is told after what the call says.
    async fn carry_out(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
        working: Option<&str>,
    ) -> Result<CallToolResponse, ErrorData> {
        let woke = match working {
            Some(env_id) => self.wake(env_id).await,
            None => Ok(None),
        };
        match woke {
            Err(refused) => Ok(CallToolResult::error(vec![ContentBlock::text(format!("{refused:#}"))]).into()),
            Ok(note) => {
                let mut outcome = self
                    .tool_router
                    .call(ToolCallContext::new(self, request, context))
                    .await;
                if let (Some(note), Ok(CallToolResponse::Complete(result))) = (note, &mut outcome) {
                    tell(result, &note);
                }
                outcome
            }
        }
    }

    fn describe_templates(&self) -> Result<String> {
        let rules = self.rules()?;
        let Budget {
            max_sandboxes,
            max_cpus,
            max_memory_mib,
            max_disk_gib,
        } = self.config.budget;
        let budget = format!(
            "All sandboxes together may use at most {max_sandboxes} sandboxes, {max_cpus} CPUs, {max_memory_mib} MiB memory and {max_disk_gib} GiB disk."
        );
        let internet = match rules.network.internet {
            Rule::Allow => "the whole internet",
            Rule::Ask => "the whole internet; the user is asked",
            Rule::Deny => "the whole internet; the user's rules refuse it",
        };
        let networks = format!(
            "network: \"none\"; \"sites\" (web only, to named sites; lists: {}); \"internet\" ({internet})",
            rules.lists_offered()
        );
        let describe = |(name, t): (&String, &Template)| {
            format!(
                "{name} ({}): {}\n  {} CPUs, {} MiB memory, {} GiB disk; {}; lives {} minutes by default, {} at most",
                t.kind.label(),
                t.description,
                t.cpus,
                t.memory_mib,
                t.disk_gib,
                if t.internet {
                    networks.as_str()
                } else {
                    "network: \"none\" only"
                },
                t.default_ttl_minutes,
                t.max_ttl_minutes
            )
        };
        let waits = format!(
            "Some calls need the user's yes: such a call waits up to {} minutes while the user answers in Heron, \
             and is refused if they say no or do not answer. A client that cuts tool calls short (Codex: \
             tool_timeout_sec, 60 s by default) must allow longer than that.",
            rules.ask.wait().as_secs() / 60
        );
        Ok(std::iter::once(budget)
            .chain(self.config.templates().map(describe))
            .chain([waits])
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// The sites a "sites" sandbox asks for, each as the rules know it: a list's name, or a
    /// site in lowercase. Refused when one is neither.
    fn check_sites(&self, sites: Vec<String>) -> Result<Vec<String>> {
        ensure!(
            !sites.is_empty(),
            "network \"sites\" needs \"sites\": list names from list_templates, or site names like example.org"
        );
        ensure!(
            sites.len() <= MAX_SITES,
            "\"sites\" may name at most {MAX_SITES} lists and sites"
        );
        let rules = self.rules()?;
        let mut checked: Vec<String> = Vec::new();
        for entry in sites {
            let named = match rules.lists.contains_key(&entry) {
                true => entry,
                false => match Site::parse(&entry) {
                    Some(site) => site.to_string(),
                    None => bail!(
                        "\"sites\" names an unknown list or a site that is not a host name: {entry:?} (names only)"
                    ),
                },
            };
            if !checked.contains(&named) {
                checked.push(named);
            }
        }
        Ok(checked)
    }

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
        let network = request.network;
        let sites = match (network, request.sites) {
            (Network::Sites, sites) => self.check_sites(sites.unwrap_or_default())?,
            (_, None) => Vec::new(),
            (_, Some(_)) => bail!("\"sites\" goes with network \"sites\" only"),
        };
        ensure!(
            network == Network::None || template.internet,
            "template {name} does not allow network access"
        );
        if let Some(task) = &request.task {
            ensure!(
                task.chars().count() <= MAX_TASK_CHARS && !task.chars().any(char::is_control),
                "task must be a single line of at most {MAX_TASK_CHARS} characters"
            );
        }
        if network == Network::Sites {
            ensure!(
                incus::sites_bridge_exists().await?,
                "sites-only network is not available: this PC is not set up for it yet. The user can set it up \
                 once with: sudo bash setup-incus.sh (in Heron's folder)"
            );
            ensure!(
                proxy::running().await,
                "sites-only network is not available: Heron's site filter (heron-proxy) is not running. The user \
                 can start it with: systemctl --user start heron-proxy"
            );
        }

        let id = incus::new_env_id(name)?;
        let expires_at = incus::now() + u64::from(ttl) * 60;
        let making = incus::Making {
            template_name: name,
            template,
            network: network.of_incus(),
            sites: &sites,
            expires_at,
            task: request.task.as_deref(),
            origin: &self.origin,
        };
        let launched = {
            let _one_at_a_time = self.spawning.lock().await;
            incus::ensure_project(&self.config.budget).await?;
            check_budget(&self.config.budget, template).await?;
            incus::launch(&id, &making).await
        };
        let ready = match launched {
            Ok(()) => incus::wait_ready(&id, template, network.of_incus()).await,
            failed => failed,
        };
        if let Err(error) = ready {
            // Fails harmlessly when the launch never created the instance.
            let _ = incus::delete(&id).await;
            return Err(error);
        }
        let network = match network {
            Network::Sites => format!("sites ({})", sites.join(", ")),
            other => other.of_incus().word().to_owned(),
        };
        Ok(format!(
            "{ENV_ID_LABEL}{id}\nnetwork: {network}\ndeleted automatically in {ttl} minutes"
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
        let started_ms = incus::now() * 1000;
        let out = incus::exec(
            &env_id,
            &template.command_line(command, secs),
            cwd.as_deref(),
            limit + incus::EXEC_GRACE,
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
        // What the site filter blocked while it ran says more than "access denied" does.
        if instance.network() == incus::Network::Sites
            && let Some(note) = proxy::blocked_note(&env_id, started_ms).await
        {
            text.push_str(&format!("\n--- network ---\n{note}"));
        }
        Ok(text)
    }

    async fn save(&self, env_id: &str, name: &str) -> Result<String> {
        incus::check_snapshot_name(name)?;
        let instance = incus::instance(env_id).await?;
        let template = self.template_of(&instance)?;
        incus::snapshot_save(&instance, template, name).await?;
        Ok(format!("created snapshot {name} of {env_id}"))
    }

    async fn rollback(&self, env_id: &str, name: &str) -> Result<String> {
        incus::check_snapshot_name(name)?;
        let instance = incus::instance(env_id).await?;
        let template = self.template_of(&instance)?;
        incus::snapshot_restore(env_id, name).await?;
        if instance.is_running() {
            // Incus restarts the sandbox as part of the restore.
            incus::wait_ready(env_id, template, instance.network()).await?;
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

    /// Makes the sandbox `env_id` ready for an agent's call, and notes that it is in use: one
    /// that is paused is resumed, and one the reap timer stopped for going unused is started
    /// again. Says what it did, in words for the agent. One stopped from the window is refused:
    /// only a person starts that one again.
    async fn wake(&self, env_id: &str) -> Result<Option<String>> {
        let _waking = self.waking.lock().await;
        let instance = incus::instance(env_id).await?;
        if instance.is_paused() {
            incus::resume(env_id).await?;
            return Ok(Some(format!(
                "{env_id} was paused; it was resumed for this call, and what runs in it carries on where it was."
            )));
        }
        match instance.rest() {
            Some(Rest::ByYou) => bail!(
                "{env_id} was stopped by the user from Heron's window. Its files are kept, but it stays stopped \
                 until the user starts it again: ask them to, or spawn a new sandbox."
            ),
            Some(Rest::Idle(minutes)) => {
                let template = self.template_of(&instance)?;
                incus::start(env_id).await?;
                incus::wait_ready(env_id, template, instance.network()).await?;
                Ok(Some(format!(
                    "{env_id} had been stopped after {minutes} minutes without use, to free memory on this PC, and \
                     was started again for this call. Its files are kept, but programs that were running in it, \
                     such as servers or jobs in the background, were stopped: start them again if you need them."
                )))
            }
            None => {
                let noted = instance
                    .used_at()
                    .is_some_and(|at| incus::now() < at + USE_NOTED_WITHIN.as_secs());
                if instance.is_running() && !noted {
                    incus::mark_used(env_id).await?;
                }
                Ok(None)
            }
        }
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
                state(instance),
                instance.template().unwrap_or("unknown"),
                network_of(instance)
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
    let sandbox = Sandbox::new(Config::load()?, rules::Watched::of_user()?, asks::Place::of_user()?)?;
    let service = sandbox.serve(stdio()).await.context("MCP handshake failed")?;
    service.waiting().await.context("MCP server task failed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rmcp::serde_json::json;

    use super::*;

    /// What was done to a sandbox before a call follows what the call says: its first line, the
    /// one the action log keeps and the exit code is read from, stays the call's own.
    #[test]
    fn a_note_follows_what_the_call_says() {
        let mut result = CallToolResult::success(vec![ContentBlock::text("exit code: 0\n--- stdout ---\nhi")]);
        tell(
            &mut result,
            "debian-13-ab12cd was paused; it was resumed for this call.",
        );
        let text = result.content[0].as_text().unwrap().text.as_str();
        assert_eq!(
            text,
            "exit code: 0\n--- stdout ---\nhi\n--- note ---\ndebian-13-ab12cd was paused; it was resumed for this call."
        );
        let mut empty = CallToolResult::success(Vec::new());
        tell(&mut empty, "resumed");
        assert_eq!(empty.content[0].as_text().unwrap().text, "--- note ---\nresumed");
    }

    /// The rules file may name exactly the tools this server has: one it does not know is a
    /// mistake there, so a new tool must be added to `rules::TOOLS` too.
    #[test]
    fn the_rules_know_every_tool() {
        let mut tools: Vec<String> = Sandbox::tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect();
        tools.sort();
        let mut known = rules::TOOLS.to_vec();
        known.sort_unstable();
        assert_eq!(tools, known);
    }

    /// list_envs says why a sandbox rests and what the next call does about it.
    #[test]
    fn list_envs_says_why_a_sandbox_rests() {
        let with = |status: &str, rest: Option<&str>| {
            let config = match rest {
                Some(rest) => json!({"user.heron.rest": rest}),
                None => json!({}),
            };
            let instance = json!({"name": "debian-13-ab12cd", "status": status, "config": config});
            state(&rmcp::serde_json::from_value(instance).unwrap())
        };
        assert_eq!(with("Frozen", None), "paused (the next call resumes it)");
        assert_eq!(
            with("Stopped", Some("you")),
            "stopped by the user (it stays stopped until they start it)"
        );
        assert_eq!(
            with("Stopped", Some("idle:30")),
            "stopped after 30 minutes without use (the next call starts it)"
        );
        assert_eq!(with("Stopped", None), "stopped");
        assert_eq!(with("Running", Some("you")), "running");
    }

    /// A folder of its own in the temporary one.
    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("heron-server-test-{}", heron_core::random_hex(12).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    /// A server whose rules are `rules` and whose questions go into `dir`, answered by anyone.
    fn sandbox(dir: &Path, rules: &str) -> Sandbox {
        let rules_path = dir.join("rules.toml");
        std::fs::write(&rules_path, rules).unwrap();
        let place = asks::Place {
            dir: dir.join("asks"),
            log: dir.join("actions.jsonl"),
            may_answer: |_| true,
            tell: |_| None,
        };
        Sandbox::new(Config::load().unwrap(), rules::Watched::at(rules_path), place).unwrap()
    }

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// A window that waits for the one question in `dir` and answers it with `choice` and
    /// `note`; gives back the question it saw.
    fn window(dir: PathBuf, choice: &'static str, note: Option<&'static str>) -> tokio::task::JoinHandle<Question> {
        tokio::spawn(async move {
            let question = loop {
                if let [one] = &asks::open_questions(&dir)[..] {
                    break one.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let seen = question.clone();
            tokio::task::spawn_blocking(move || asks::answer(&dir, &seen.asker.socket, &seen.id, choice, note))
                .await
                .unwrap()
                .unwrap();
            question
        })
    }

    async fn gated(server: &Sandbox, tool: &str, arguments: &Map<String, Value>) -> Result<(), String> {
        server
            .gate(
                tool,
                Some(arguments),
                "c1",
                Some("omp 19.1.1"),
                std::future::pending(),
                |_| {},
            )
            .await
    }

    #[tokio::test]
    async fn an_asked_call_runs_once_the_user_says_yes_and_a_session_grant_asks_no_more() {
        let dir = folder();
        let server = sandbox(&dir, rules::DEFAULTS);
        let internet = arguments(json!({"template": "debian-13", "network": "internet", "task": "build the docs"}));
        assert_eq!(
            gated(&server, "exec", &arguments(json!({"env_id": "x"}))).await,
            Ok(()),
            "allowed at once"
        );
        let answering = window(dir.join("asks"), "allow-session", None);
        assert_eq!(gated(&server, "spawn_env", &internet).await, Ok(()));
        let asked = answering.await.unwrap();
        assert_eq!(asked.title, "Give a new sandbox the whole internet?");
        assert_eq!(
            asked.detail,
            "A debian-13 container for 30 min, to \"build the docs\". It could reach any site. Asked by omp 19.1.1."
        );
        assert_eq!(asked.about.rule, "network.internet");
        assert!(asked.note);
        // The same again in this session is not asked: nobody answers, and it passes.
        assert_eq!(gated(&server, "spawn_env", &internet).await, Ok(()));
        assert!(asks::open_questions(&dir.join("asks")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_no_is_refused_with_the_users_words_and_a_deny_rule_at_once() {
        let dir = folder();
        let server = sandbox(&dir, rules::DEFAULTS);
        let new_sites =
            arguments(json!({"template": "debian-13", "network": "sites", "sites": ["python", "example.org"]}));
        let answering = window(dir.join("asks"), "deny", Some("use the python list only"));
        assert_eq!(
            gated(&server, "spawn_env", &new_sites).await,
            Err(
                "refused: the user said no to a sandbox that reaches example.org. Their words: \"use the python \
                 list only\". Nothing was done."
                    .to_owned()
            )
        );
        assert_eq!(answering.await.unwrap().title, "Let a new sandbox reach new sites?");
        let listed = arguments(json!({"template": "debian-13", "network": "sites", "sites": ["python", "github"]}));
        assert_eq!(
            gated(&server, "spawn_env", &listed).await,
            Ok(()),
            "listed sites start without asking"
        );
        let strict = sandbox(
            &dir,
            &rules::DEFAULTS.replace("exec           = \"allow\"", "exec           = \"deny\""),
        );
        let refused = gated(&strict, "exec", &arguments(json!({"env_id": "x", "command": "ls"}))).await;
        assert!(
            refused
                .unwrap_err()
                .starts_with("refused: the user's rules in Heron do not let agents use exec. Nothing was done.")
        );
        let broken = sandbox(&dir, "[tools\n");
        let refused = gated(&broken, "list_envs", &Map::new()).await.unwrap_err();
        assert!(refused.starts_with("refused: Heron's rules file"), "{refused}");
        assert!(refused.contains("has a mistake on line 1: "), "{refused}");
        assert!(
            refused.ends_with("; nothing was done. Ask the user to fix it."),
            "{refused}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A call whose client cancels it while it waits for the user is refused, and its question
    /// goes from the window.
    #[tokio::test]
    async fn a_call_cancelled_while_it_waits_is_refused_and_its_question_withdrawn() {
        let dir = folder();
        let server = sandbox(&dir, rules::DEFAULTS);
        let internet = arguments(json!({"template": "debian-13", "network": "internet"}));
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let asks_dir = dir.join("asks");
        let canceller = tokio::spawn(async move {
            while asks::open_questions(&asks_dir).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let _ = cancel.send(());
        });
        let withdrawn = async move {
            let _ = cancelled.await;
        };
        let refused = server
            .gate("spawn_env", Some(&internet), "c1", None, withdrawn, |_| {})
            .await;
        canceller.await.unwrap();
        assert_eq!(
            refused,
            Err("refused: the call was cancelled before the user answered, so nothing was done.".to_owned())
        );
        assert!(asks::open_questions(&dir.join("asks")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_nobody_answers_is_refused_when_its_wait_is_over() {
        let dir = folder();
        let server = sandbox(&dir, rules::DEFAULTS);
        let internet = arguments(json!({"template": "debian-13", "network": "internet"}));
        let started = tokio::time::Instant::now();
        assert_eq!(
            gated(&server, "spawn_env", &internet).await,
            Err(
                "refused: the user did not answer within 10 minutes (they may be away), so nothing was done. \
                 Carry on without it, or try again later."
                    .to_owned()
            )
        );
        assert_eq!(started.elapsed(), Duration::from_secs(600));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sites_are_lists_or_host_names_and_list_templates_offers_them() {
        let dir = folder();
        let server = sandbox(&dir, rules::DEFAULTS);
        let checked = server.check_sites(
            ["python", "Example.ORG.", "python", "*.Example.org"]
                .map(String::from)
                .to_vec(),
        );
        assert_eq!(checked.unwrap(), ["python", "example.org", "*.example.org"]);
        for bad in ["1.2.3.4", "pythn", "a,b.org"] {
            let refused = server.check_sites(vec![bad.to_owned()]).unwrap_err().to_string();
            assert_eq!(
                refused,
                format!("\"sites\" names an unknown list or a site that is not a host name: {bad:?} (names only)")
            );
        }
        assert!(server.check_sites(Vec::new()).is_err());
        let templates = server.describe_templates().unwrap();
        assert!(templates.contains(
            "network: \"none\"; \"sites\" (web only, to named sites; lists: debian (every sandbox), python, rust, \
             node, github); \"internet\" (the whole internet; the user is asked)"
        ));
        assert!(templates.ends_with("must allow longer than that."));
        let instance = |config: Value| -> incus::Instance {
            rmcp::serde_json::from_value(json!({"name": "d", "status": "Running", "config": config})).unwrap()
        };
        assert_eq!(
            network_of(&instance(
                json!({"user.heron.network": "sites", "user.heron.sites": "python,example.org"})
            )),
            "sites (python, example.org)"
        );
        assert_eq!(
            network_of(&instance(json!({"user.heron.network": "internet"}))),
            "internet"
        );
        assert_eq!(network_of(&instance(json!({}))), "none");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
