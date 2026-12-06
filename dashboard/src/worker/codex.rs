//! Codex's side of a keeper: `codex app-server`, JSON-RPC 2.0 one message per line (its own
//! rich client protocol; `codex app-server generate-json-schema` writes the exact schema of the
//! installed version). The keeper starts a thread and a turn on it; Codex asks before it runs a
//! command or changes files outside its sandbox, and those requests wait on the user as picks.
//! For now it runs on the user's own Ollama models.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Order, Out, Phase, Report, Speaker, questions, trust::Trust};
use crate::model::{Ask, Prompt};

/// The answers to a request to run a command or change files, and what Codex is told for each.
const DECISIONS: [(&str, &str); 3] = [
    ("Yes", "accept"),
    ("Yes, for the rest of this session", "acceptForSession"),
    ("No", "decline"),
];
/// What the user is told when Codex does not trust the folder, and so works read-only.
const UNTRUSTED: &str = "Codex does not trust this folder yet, so it works read-only and asks before each change; to \
                         let it work freely, run `codex` in this folder in a terminal once and say you trust it.";
/// The same for a folder Codex does not ask about, as it is not a git repository.
const NO_PROJECT: &str = "Codex does not trust this folder, and asks about one only in a git repository, so it works \
                          read-only and asks before each change; to let it work freely, run `git init` in this folder, \
                          then `codex` in it in a terminal once and say you trust it.";

pub struct Codex {
    folder: String,
    model: Option<String>,
    /// Added to its instructions: that it works in a copy of a git project, for one.
    note: Option<String>,
    /// Reads whether Codex trusts the folder (`worker::trust`): just before its thread starts,
    /// so that what has come into the folder since the keeper started counts.
    trust: Box<dyn Fn() -> Trust + Send>,
    task: String,
    /// The id of the next request of the keeper's own, and what those not answered yet were for.
    next: u64,
    pending: HashMap<u64, Pending>,
    thread: Option<String>,
    /// The turn it works on, while it works.
    turn: Option<String>,
    /// What each open question was asked with, by its ask id.
    asks: HashMap<String, Asked>,
    /// The files a change in the making touches, by its item's id: a request to change files
    /// names only the item.
    files: HashMap<String, Vec<String>>,
}

enum Pending {
    Initialize,
    Account,
    Thread,
    Turn,
    /// Words sent into the turn that was running; sent as a new turn if it has just ended.
    Steer(String),
    Other,
}

struct Asked {
    /// The JSON-RPC id of its request, which the answer goes back under.
    rpc: Value,
    kind: Kind,
}

enum Kind {
    Approval,
    Permissions(Value),
    Input(Value),
}

/// The ask id of a request: its JSON-RPC id, a number or a string.
fn ask_id(rpc: &Value) -> String {
    match rpc {
        Value::String(id) => format!("s:{id}"),
        other => format!("n:{other}"),
    }
}

impl Codex {
    pub fn new(folder: &str, model: Option<&str>, note: Option<&str>, trust: Box<dyn Fn() -> Trust + Send>) -> Self {
        Self {
            folder: folder.to_owned(),
            model: model.map(str::to_owned),
            note: note.map(str::to_owned),
            trust,
            task: String::new(),
            next: 0,
            pending: HashMap::new(),
            thread: None,
            turn: None,
            asks: HashMap::new(),
            files: HashMap::new(),
        }
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) -> Out {
        self.next += 1;
        self.pending.insert(self.next, pending);
        Out::Line(json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}))
    }

    fn turn_start(&mut self, text: &str) -> Out {
        let thread = self.thread.clone().unwrap_or_default();
        let input = json!([{"type": "text", "text": text}]);
        self.request("turn/start", json!({"threadId": thread, "input": input}), Pending::Turn)
    }

    /// The answer to one of the keeper's own requests.
    fn answered(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        let Some(pending) = frame["id"].as_u64().and_then(|id| self.pending.remove(&id)) else {
            return Vec::new();
        };
        let result = &frame["result"];
        let refused = frame["error"]["message"].as_str();
        match (pending, refused) {
            (Pending::Initialize | Pending::Account | Pending::Thread, Some(why)) => {
                vec![Out::Quit(format!("Codex refused to start: {why}"))]
            }
            (Pending::Initialize, None) => {
                let initialized = Out::Line(json!({"jsonrpc": "2.0", "method": "initialized"}));
                let account = self.request("account/read", json!({"refreshToken": false}), Pending::Account);
                vec![initialized, account]
            }
            (Pending::Account, None) => {
                if result["requiresOpenaiAuth"] == true && result["account"].is_null() {
                    return vec![Out::Quit(
                        "Codex is not logged in: run `codex login` in a terminal.".to_owned(),
                    )];
                }
                // Asked for workspace-write in a folder it does not trust, Codex trusts it for good and at
                // once runs what the folder configures for it (`.codex/config.toml`: MCP servers, hooks),
                // which in a terminal it asks first. Read-only grants nothing and runs none of it: each
                // change it wants then comes as a question.
                let (sandbox, why) = match (self.trust)() {
                    Trust::Trusted => ("workspace-write", None),
                    Trust::Untrusted => ("read-only", Some(UNTRUSTED)),
                    Trust::NoProject => ("read-only", Some(NO_PROJECT)),
                };
                if let Some(why) = why {
                    report.said = Some(why.to_owned());
                }
                let mut params = json!({"cwd": self.folder, "approvalPolicy": "on-request", "sandbox": sandbox});
                if let Some(model) = &self.model {
                    params["model"] = model.clone().into();
                }
                if let Some(note) = &self.note {
                    params["developerInstructions"] = note.clone().into();
                }
                vec![self.request("thread/start", params, Pending::Thread)]
            }
            (Pending::Thread, None) => {
                self.thread = result["thread"]["id"].as_str().map(str::to_owned);
                report.session_file = result["thread"]["path"].as_str().map(str::to_owned);
                let task = self.task.clone();
                vec![self.turn_start(&task)]
            }
            (Pending::Turn, None) => {
                self.turn = result["turn"]["id"].as_str().map(str::to_owned).or(self.turn.take());
                report.enter(Phase::Working, now);
                Vec::new()
            }
            // The turn ended before the words reached it: they begin the next.
            (Pending::Steer(text), Some(_)) => vec![self.turn_start(&text)],
            (Pending::Turn, Some(why)) => {
                report.said = Some(format!("Codex refused it: {why}"));
                if report.phase == Phase::Starting {
                    report.enter(Phase::Waiting, now);
                }
                Vec::new()
            }
            (Pending::Other, Some(why)) => {
                report.said = Some(format!("Codex refused it: {why}"));
                Vec::new()
            }
            (Pending::Steer(_) | Pending::Other, None) => Vec::new(),
        }
    }

    /// A request of Codex's: to run a command, change files, have more permissions, or the
    /// user's answers. Any other is refused, so that it does not wait on it.
    fn requested(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        let rpc = frame["id"].clone();
        let params = &frame["params"];
        let reason = params["reason"].as_str().filter(|reason| !reason.trim().is_empty());
        let (prompt, kind) = match frame["method"].as_str().unwrap_or_default() {
            "item/commandExecution/requestApproval" => {
                let command = params["command"].as_str().unwrap_or("a command");
                let mut title = format!("It wants to run a command: {command}");
                if let Some(folder) = params["cwd"].as_str().filter(|folder| *folder != self.folder) {
                    title.push_str(&format!("\nIn {folder}"));
                }
                (pick(title, reason), Kind::Approval)
            }
            "item/fileChange/requestApproval" => {
                let files = params["itemId"].as_str().and_then(|item| self.files.get(item));
                let title = match files.map(Vec::as_slice) {
                    Some([one]) => format!("It wants to change {one}"),
                    Some(many) if !many.is_empty() => format!("It wants to change {}", many.join(", ")),
                    _ => "It wants to change files.".to_owned(),
                };
                (pick(title, reason), Kind::Approval)
            }
            "item/permissions/requestApproval" => {
                let grants = granted(&params["permissions"]);
                let mut message = match grants.is_empty() {
                    true => "It names nothing more that it would be let do.".to_owned(),
                    false => {
                        let grants: Vec<String> = grants.iter().map(|grant| format!("• It {grant}")).collect();
                        format!(
                            "If you say yes, until it next stops and waits for you:\n{}",
                            grants.join("\n")
                        )
                    }
                };
                if let Some(reason) = reason {
                    message.push_str(&format!("\nIt says why: {reason}"));
                }
                let prompt = Prompt::Confirm {
                    title: "Let it do more than its sandbox allows?".to_owned(),
                    message,
                };
                (prompt, Kind::Permissions(params["permissions"].clone()))
            }
            "item/tool/requestUserInput" => match questions::codex_form(&params["questions"]) {
                Some(html) => (Prompt::Form { html }, Kind::Input(params["questions"].clone())),
                None => return vec![refuse(&rpc)],
            },
            "mcpServer/elicitation/request" => {
                return vec![Out::Line(
                    json!({"jsonrpc": "2.0", "id": rpc, "result": {"action": "decline"}}),
                )];
            }
            _ => return vec![refuse(&rpc)],
        };
        let id = ask_id(&rpc);
        self.asks.insert(id.clone(), Asked { rpc, kind });
        report.asks.push(Ask {
            id: Some(id),
            at: now,
            prompt,
        });
        Vec::new()
    }
}

fn pick(title: String, reason: Option<&str>) -> Prompt {
    let title = match reason {
        Some(reason) => format!("{title}\n{reason}"),
        None => title,
    };
    Prompt::Pick {
        title,
        options: DECISIONS.iter().map(|(words, _)| (*words).to_owned()).collect(),
    }
}

fn refuse(rpc: &Value) -> Out {
    Out::Line(json!({"jsonrpc": "2.0", "id": rpc, "error": {"code": -32601, "message": "not supported"}}))
}

/// What a request for more permissions (Codex 0.171.0's `RequestPermissionProfile`) would let it
/// do, one thing each, in plain words: all of it, so that a yes grants nothing the user did not
/// see. What Heron does not know is shown as it came.
fn granted(profile: &Value) -> Vec<String> {
    let unknown = |key: &str, value: &Value| format!("may do what Heron cannot put in words: {key} {value}");
    let mut grants = Vec::new();
    for (key, value) in profile.as_object().into_iter().flatten() {
        match key.as_str() {
            _ if value.is_null() => {}
            "network" | "fileSystem" if !value.is_object() => grants.push(unknown(key, value)),
            "network" => {
                for (key, value) in value.as_object().into_iter().flatten() {
                    match key.as_str() {
                        "enabled" if *value == true => grants.push("may reach the internet".to_owned()),
                        "enabled" => {}
                        _ if value.is_null() => {}
                        other => grants.push(unknown(other, value)),
                    }
                }
            }
            "fileSystem" => {
                for (key, value) in value.as_object().into_iter().flatten() {
                    let listed = value.as_array().into_iter().flatten();
                    match key.as_str() {
                        _ if value.is_null() => {}
                        // How deep it looks for the files a pattern matches: not a permission.
                        "globScanMaxDepth" => {}
                        "entries" => grants.extend(listed.map(entry)),
                        // Its older way to say the same, a list of folders for each.
                        "read" | "write" => grants.extend(listed.map(|path| files(key, &format!("in {}", text(path))))),
                        other => grants.push(unknown(other, value)),
                    }
                }
            }
            other => grants.push(unknown(other, value)),
        }
    }
    grants
}

/// One entry of a file system profile: what it may do, and where.
fn entry(entry: &Value) -> String {
    let path = &entry["path"];
    let place = match path["type"].as_str() {
        Some("path") => format!("in {}", text(&path["path"])),
        Some("glob_pattern") => format!("that match \"{}\"", text(&path["pattern"])),
        Some("special") => special(&path["value"]),
        _ => format!("in a place Heron cannot put in words: {path}"),
    };
    files(entry["access"].as_str().unwrap_or_default(), &place)
}

/// A place Codex names by its kind.
fn special(place: &Value) -> String {
    let inside = place["subpath"].as_str().filter(|inside| !inside.is_empty());
    match (place["kind"].as_str().unwrap_or_default(), inside) {
        ("root", _) => "anywhere on this computer".to_owned(),
        ("minimal", _) => "that every program needs to run".to_owned(),
        ("project_roots", None) => "in its project folder".to_owned(),
        ("project_roots", Some(inside)) => format!("in {inside} inside its project folder"),
        ("tmpdir", _) => "in its folder for temporary files".to_owned(),
        ("slash_tmp", _) => "in /tmp".to_owned(),
        ("unknown", None) => format!("in {}", text(&place["path"])),
        ("unknown", Some(inside)) => format!("in {inside} inside {}", text(&place["path"])),
        (kind, _) => format!("in the place it calls \"{kind}\""),
    }
}

/// What `access` to the files `place` lets it do.
fn files(access: &str, place: &str) -> String {
    match access {
        "read" => format!("may read files {place}"),
        "write" => format!("may read and change files {place}"),
        "deny" => format!("may not touch files {place}"),
        other => format!("may have \"{other}\" access to files {place}"),
    }
}

/// Words as they came, or the JSON of what is not words.
fn text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

impl Speaker for Codex {
    fn open(&mut self, task: &str, _: &mut Report, _: u64) -> Vec<Out> {
        self.task = task.to_owned();
        let me = json!({"name": "heron", "title": "Heron", "version": env!("CARGO_PKG_VERSION")});
        vec![self.request("initialize", json!({"clientInfo": me}), Pending::Initialize)]
    }

    fn hear(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        // An answered question is taken out of the report by the keeper once the answer went out.
        self.asks
            .retain(|id, _| report.asks.iter().any(|ask| ask.id.as_ref() == Some(id)));
        let params = &frame["params"];
        match (frame["method"].as_str(), frame.get("id").is_some()) {
            (None, true) => self.answered(frame, report, now),
            (Some(_), true) => self.requested(frame, report, now),
            (Some(method), false) => {
                match method {
                    "turn/started" => {
                        self.turn = params["turn"]["id"].as_str().map(str::to_owned);
                        report.enter(Phase::Working, now);
                    }
                    "turn/completed" => {
                        self.turn = None;
                        if params["turn"]["status"] == "failed" {
                            let why = params["turn"]["error"]["message"].as_str().unwrap_or("it failed");
                            report.said = Some(format!("It stopped on an error: {why}"));
                        }
                        report.enter(Phase::Waiting, now);
                    }
                    "item/started" if params["item"]["type"] == "fileChange" => {
                        let changes = params["item"]["changes"].as_array().into_iter().flatten();
                        let files = changes.filter_map(|change| change["path"].as_str().map(str::to_owned));
                        if let Some(item) = params["item"]["id"].as_str() {
                            self.files.insert(item.to_owned(), files.collect());
                        }
                    }
                    "item/completed" if params["item"]["type"] == "agentMessage" => {
                        if let Some(text) = params["item"]["text"]
                            .as_str()
                            .map(str::trim)
                            .filter(|text| !text.is_empty())
                        {
                            report.said = Some(text.to_owned());
                        }
                    }
                    "item/completed" => {
                        if let Some(item) = params["item"]["id"].as_str() {
                            self.files.remove(item);
                        }
                    }
                    "error" if params["willRetry"] != true => {
                        let why = params["error"]["message"].as_str().unwrap_or("it failed");
                        report.said = Some(format!("It stopped on an error: {why}"));
                    }
                    "serverRequest/resolved" => {
                        let id = ask_id(&params["requestId"]);
                        report.asks.retain(|ask| ask.id.as_ref() != Some(&id));
                    }
                    _ => {}
                }
                Vec::new()
            }
            (None, false) => Vec::new(),
        }
    }

    fn order(&mut self, order: &Order, _: &mut Report, _: u64) -> Result<Vec<Out>> {
        Ok(match order {
            Order::Say { text } => {
                let thread = self.thread.clone().context("It has not started yet.")?;
                match self.turn.clone() {
                    // Taken in at its next step.
                    Some(turn) => {
                        let input = json!([{"type": "text", "text": text}]);
                        let params = json!({"threadId": thread, "expectedTurnId": turn, "input": input});
                        vec![self.request("turn/steer", params, Pending::Steer(text.clone()))]
                    }
                    None => vec![self.turn_start(text)],
                }
            }
            Order::Stop => {
                let (Some(thread), Some(turn)) = (self.thread.clone(), self.turn.clone()) else {
                    bail!("It is not doing anything now.");
                };
                vec![self.request(
                    "turn/interrupt",
                    json!({"threadId": thread, "turnId": turn}),
                    Pending::Other,
                )]
            }
            Order::Answer { id, reply } => {
                let asked = self.asks.get(id).context("It no longer asks that.")?;
                let cancelled = reply.get("cancelled") == Some(&Value::Bool(true));
                let result = match &asked.kind {
                    // Not answering ends the turn, as for OMP.
                    Kind::Approval if cancelled => json!({"decision": "cancel"}),
                    Kind::Approval => {
                        let picked = reply.get("value").and_then(Value::as_str).unwrap_or_default();
                        let decision = DECISIONS
                            .iter()
                            .find(|(words, _)| *words == picked)
                            .map(|(_, decision)| *decision)
                            .with_context(|| format!("{picked:?} is not one of its answers"))?;
                        json!({ "decision": decision })
                    }
                    Kind::Permissions(asked) => match reply.get("confirmed") == Some(&Value::Bool(true)) {
                        true => json!({"permissions": asked, "scope": "turn"}),
                        false => json!({"permissions": {}}),
                    },
                    Kind::Input(_) if cancelled => json!({"answers": {}}),
                    Kind::Input(questions) => {
                        let data = reply
                            .get("data")
                            .and_then(Value::as_object)
                            .context("the answer has no data")?;
                        questions::codex_answers(questions, data)
                    }
                };
                vec![Out::Line(json!({"jsonrpc": "2.0", "id": asked.rpc, "result": result}))]
            }
            Order::End => Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    use crate::worker::tests::{lines, reply, report};

    fn codex() -> Codex {
        Codex::new("/tmp/w", Some("qwen3:8b"), None, Box::new(|| Trust::Trusted))
    }

    /// In a folder Codex does not trust, its thread starts read-only, which makes it trust
    /// nothing and run nothing of the folder's, and the user is told why and what to do. Trust
    /// is read just before the thread starts: what the folder is then counts.
    #[test]
    fn in_a_folder_codex_does_not_trust_its_thread_starts_read_only_and_it_says_why() {
        for (trust, sandbox, why) in [
            (Trust::Trusted, "workspace-write", None),
            (Trust::Untrusted, "read-only", Some(UNTRUSTED)),
            (Trust::NoProject, "read-only", Some(NO_PROJECT)),
        ] {
            let now = Arc::new(Mutex::new(Trust::Trusted));
            let read = Arc::clone(&now);
            let trusts = Box::new(move || *read.lock().unwrap());
            let (mut codex, mut report) = (Codex::new("/tmp/w", Some("qwen3:8b"), None, trusts), report());
            codex.open("say hi", &mut report, 100);
            codex.hear(&json!({"id": 1, "result": {}}), &mut report, 101);
            *now.lock().unwrap() = trust;
            let sent = lines(&codex.hear(
                &json!({"id": 2, "result": {"account": null, "requiresOpenaiAuth": false}}),
                &mut report,
                102,
            ));
            assert_eq!(sent[0]["method"], "thread/start");
            assert_eq!(
                sent[0]["params"],
                json!({"cwd": "/tmp/w", "model": "qwen3:8b", "approvalPolicy": "on-request", "sandbox": sandbox})
            );
            assert_eq!(report.said.as_deref(), why);
        }
    }

    /// The handshake as `codex app-server` 0.171.0 answered it on 2026-11-23, then a turn with a
    /// request to run a command, from its schema.
    #[test]
    fn a_turn_with_a_request_is_followed_from_start_to_end() {
        let (mut codex, mut report) = (codex(), report());
        let opened = lines(&codex.open("say hi", &mut report, 100));
        assert_eq!(
            (opened[0]["id"].as_u64(), opened[0]["method"].as_str()),
            (Some(1), Some("initialize"))
        );

        let mut heard = |frame: Value, at: u64| lines(&codex.hear(&frame, &mut report, at));
        let sent = heard(
            json!({"id": 1, "result": {"userAgent": "heron/0.171.0", "codexHome": "/tmp/cx", "platformFamily": "unix",
                "platformOs": "linux"}}),
            101,
        );
        assert_eq!(sent[0], json!({"jsonrpc": "2.0", "method": "initialized"}));
        assert_eq!(sent[1]["method"], "account/read");
        heard(
            json!({"method": "remoteControl/status/changed", "params": {"status": "disabled"}}),
            102,
        );
        let sent = heard(
            json!({"id": 2, "result": {"account": null, "userId": null, "requiresOpenaiAuth": false}}),
            103,
        );
        assert_eq!(sent[0]["method"], "thread/start");
        assert_eq!(
            sent[0]["params"],
            json!({"cwd": "/tmp/w", "model": "qwen3:8b", "approvalPolicy": "on-request", "sandbox": "workspace-write"})
        );
        let sent = heard(
            json!({"id": 3, "result": {"thread": {"id": "01a20b69-973d", "modelProvider": "ollama", "model": "qwen3:8b",
                "status": {"type": "idle"}, "path": "/tmp/cx/sessions/rollout-01a20b69-973d.jsonl"},
                "model": "qwen3:8b", "modelProvider": "ollama"}}),
            104,
        );
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(
            sent[0]["params"],
            json!({"threadId": "01a20b69-973d", "input": [{"type": "text", "text": "say hi"}]})
        );
        heard(
            json!({"id": 4, "result": {"turn": {"id": "turn1", "status": "inProgress", "items": []}}}),
            105,
        );
        heard(
            json!({"method": "turn/started", "params": {"threadId": "01a20b69-973d", "turn": {"id": "turn1"}}}),
            106,
        );
        let asked = heard(
            json!({"id": 0, "method": "item/commandExecution/requestApproval", "params": {"threadId": "01a20b69-973d",
                "turnId": "turn1", "itemId": "c1", "startedAtMs": 1, "command": "rm -rf build", "cwd": "/tmp/w",
                "reason": "It cleans the build."}}),
            107,
        );
        assert!(asked.is_empty());
        let said = json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "id": "m1",
            "text": " Hi! ", "phase": "final_answer"}}});
        heard(said, 108);
        assert_eq!(
            report.session_file.as_deref(),
            Some("/tmp/cx/sessions/rollout-01a20b69-973d.jsonl")
        );
        assert_eq!((report.phase, report.since), (Phase::Working, 105));
        assert_eq!(report.said.as_deref(), Some("Hi!"));
        assert_eq!(
            report.asks,
            [Ask {
                id: Some("n:0".to_owned()),
                at: 107,
                prompt: Prompt::Pick {
                    title: "It wants to run a command: rm -rf build\nIt cleans the build.".to_owned(),
                    options: vec![
                        "Yes".to_owned(),
                        "Yes, for the rest of this session".to_owned(),
                        "No".to_owned()
                    ],
                },
            }]
        );

        let answer = |reply_with: Value| Order::Answer {
            id: "n:0".to_owned(),
            reply: reply(reply_with),
        };
        let mut answered = |order: Order| lines(&codex.order(&order, &mut report, 110).unwrap());
        assert_eq!(
            answered(answer(json!({"value": "Yes, for the rest of this session"}))),
            [json!({"jsonrpc": "2.0", "id": 0, "result": {"decision": "acceptForSession"}})]
        );
        assert_eq!(
            answered(answer(json!({"cancelled": true})))[0]["result"],
            json!({"decision": "cancel"})
        );

        // Codex says when a request is settled some other way.
        let mut heard = |frame: Value, at: u64| lines(&codex.hear(&frame, &mut report, at));
        heard(
            json!({"method": "serverRequest/resolved", "params": {"threadId": "01a20b69-973d", "requestId": 0}}),
            111,
        );
        heard(
            json!({"method": "turn/completed", "params": {"threadId": "01a20b69-973d", "turn": {"id": "turn1",
                "status": "failed", "error": {"message": "model not found"}}}}),
            112,
        );
        assert!(report.asks.is_empty());
        assert_eq!((report.phase, report.since), (Phase::Waiting, 112));
        assert_eq!(report.said.as_deref(), Some("It stopped on an error: model not found"));
    }

    /// What it is told goes into the turn it works on, or begins one; words that miss a turn
    /// that has just ended begin the next.
    #[test]
    fn it_is_told_into_its_turn_or_a_new_one() {
        let (mut codex, mut report) = (codex(), report());
        assert!(
            codex
                .order(&Order::Say { text: "hi".to_owned() }, &mut report, 0)
                .is_err()
        );
        codex.thread = Some("th".to_owned());
        codex.turn = Some("t1".to_owned());
        let say = Order::Say {
            text: "and tests".to_owned(),
        };
        let steered = lines(&codex.order(&say, &mut report, 1).unwrap());
        assert_eq!(steered[0]["method"], "turn/steer");
        assert_eq!(
            steered[0]["params"],
            json!({"threadId": "th", "expectedTurnId": "t1", "input": [{"type": "text", "text": "and tests"}]})
        );
        let missed = json!({"id": steered[0]["id"], "error": {"code": -32600, "message": "no active turn"}});
        let again = lines(&codex.hear(&missed, &mut report, 2));
        assert_eq!(again[0]["method"], "turn/start");
        assert_eq!(again[0]["params"]["input"][0]["text"], "and tests");

        let stopped = lines(&codex.order(&Order::Stop, &mut report, 3).unwrap());
        assert_eq!(stopped[0]["method"], "turn/interrupt");
        assert_eq!(stopped[0]["params"], json!({"threadId": "th", "turnId": "t1"}));
        codex.turn = None;
        let started = lines(&codex.order(&say, &mut report, 4).unwrap());
        assert_eq!(started[0]["method"], "turn/start");
        assert!(codex.order(&Order::Stop, &mut report, 5).is_err());
    }

    #[test]
    fn it_ends_when_it_is_not_logged_in() {
        let (mut codex, mut report) = (codex(), report());
        codex.open("say hi", &mut report, 0);
        codex.hear(&json!({"id": 1, "result": {}}), &mut report, 1);
        let outs = codex.hear(
            &json!({"id": 2, "result": {"account": null, "requiresOpenaiAuth": true}}),
            &mut report,
            2,
        );
        assert_eq!(
            outs,
            [Out::Quit(
                "Codex is not logged in: run `codex login` in a terminal.".to_owned()
            )]
        );
    }

    #[test]
    fn its_other_requests_are_answered_or_refused() {
        let (mut codex, mut report) = (codex(), report());
        codex.files.insert("f1".to_owned(), vec!["src/a.rs".to_owned()]);
        let asked = [
            json!({"id": "x1", "method": "item/fileChange/requestApproval", "params": {"itemId": "f1"}}),
            json!({"id": 7, "method": "item/permissions/requestApproval", "params": {"cwd": "/tmp/w",
                "permissions": {"network": {"enabled": true}}, "reason": "It needs the network."}}),
            json!({"id": 8, "method": "item/tool/requestUserInput", "params": {"questions": [{"id": "env",
                "header": "Env", "question": "Which?", "options": [{"label": "a", "description": ""},
                {"label": "b", "description": ""}]}]}}),
        ];
        for frame in &asked {
            assert!(codex.hear(frame, &mut report, 10).is_empty());
        }
        assert!(matches!(&report.asks[0].prompt, Prompt::Pick { title, .. } if title == "It wants to change src/a.rs"));
        assert_eq!(
            report.asks[1].prompt,
            Prompt::Confirm {
                title: "Let it do more than its sandbox allows?".to_owned(),
                message: "If you say yes, until it next stops and waits for you:\n• It may reach the internet\n\
                          It says why: It needs the network."
                    .to_owned(),
            }
        );
        assert!(matches!(&report.asks[2].prompt, Prompt::Form { .. }));
        let mut answered = |id: &str, with: Value| {
            let order = Order::Answer {
                id: id.to_owned(),
                reply: reply(with),
            };
            lines(&codex.order(&order, &mut report, 11).unwrap())[0].clone()
        };
        assert_eq!(
            answered("s:x1", json!({"value": "No"})),
            json!({"jsonrpc": "2.0", "id": "x1", "result": {"decision": "decline"}})
        );
        assert_eq!(
            answered("n:7", json!({"confirmed": true}))["result"],
            json!({"permissions": {"network": {"enabled": true}}, "scope": "turn"})
        );
        assert_eq!(
            answered("n:8", json!({"data": {"env": "b"}}))["result"],
            json!({"answers": {"env": {"answers": ["b"]}}})
        );
        let refused = codex.hear(
            &json!({"id": 9, "method": "item/tool/call", "params": {}}),
            &mut report,
            12,
        );
        assert_eq!(lines(&refused)[0]["error"]["code"], -32601);
        let declined = codex.hear(
            &json!({"id": 10, "method": "mcpServer/elicitation/request", "params": {}}),
            &mut report,
            13,
        );
        assert_eq!(lines(&declined)[0]["result"], json!({"action": "decline"}));
    }

    /// Each thing a request for more permissions would grant is listed before the reason it
    /// gives, in the shapes of `codex app-server generate-json-schema` (0.171.0): a yes sends
    /// all of it back.
    #[test]
    fn what_more_permissions_would_grant_is_listed() {
        let (mut codex, mut report) = (codex(), report());
        let permissions = json!({"network": {"enabled": true}, "fileSystem": {"globScanMaxDepth": 3, "entries": [
            {"access": "write", "path": {"type": "path", "path": "/srv/data"}},
            {"access": "read", "path": {"type": "special", "value": {"kind": "root"}}},
            {"access": "write", "path": {"type": "special", "value": {"kind": "project_roots", "subpath": "build"}}},
            {"access": "write", "path": {"type": "special", "value": {"kind": "slash_tmp"}}},
            {"access": "read", "path": {"type": "glob_pattern", "pattern": "**/*.env"}},
            {"access": "deny", "path": {"type": "path", "path": "/home/u/.ssh"}}],
            "write": ["/opt/x"], "read": null}, "sound": {"enabled": true}});
        let asked = json!({"id": 7, "method": "item/permissions/requestApproval", "params": {"threadId": "th",
            "turnId": "t1", "itemId": "i1", "startedAtMs": 1, "cwd": "/tmp/w", "permissions": permissions}});
        codex.hear(&asked, &mut report, 10);
        let Prompt::Confirm { message, .. } = &report.asks[0].prompt else {
            panic!("{:?}", report.asks[0].prompt)
        };
        assert_eq!(
            message.lines().collect::<Vec<_>>(),
            [
                "If you say yes, until it next stops and waits for you:",
                "• It may read and change files in /srv/data",
                "• It may read files anywhere on this computer",
                "• It may read and change files in build inside its project folder",
                "• It may read and change files in /tmp",
                "• It may read files that match \"**/*.env\"",
                "• It may not touch files in /home/u/.ssh",
                "• It may read and change files in /opt/x",
                "• It may reach the internet",
                "• It may do what Heron cannot put in words: sound {\"enabled\":true}",
            ]
        );
        let yes = Order::Answer {
            id: "n:7".to_owned(),
            reply: reply(json!({"confirmed": true})),
        };
        let answered = lines(&codex.order(&yes, &mut report, 11).unwrap());
        assert_eq!(answered[0]["result"]["permissions"], permissions);
        // A request that names nothing says so.
        let (mut codex, mut report) = (self::codex(), self::report());
        let empty = json!({"id": 8, "method": "item/permissions/requestApproval", "params": {"permissions": {}}});
        codex.hear(&empty, &mut report, 12);
        assert!(matches!(&report.asks[0].prompt, Prompt::Confirm { message, .. }
                if message == "It names nothing more that it would be let do."));
    }

    #[test]
    fn turn_start_refusal_while_starting_enters_waiting() {
        let (mut codex, mut report) = (codex(), report());
        codex.open("say hi", &mut report, 100);
        codex.hear(&json!({"id": 1, "result": {}}), &mut report, 101);
        codex.hear(
            &json!({"id": 2, "result": {"account": null, "requiresOpenaiAuth": false}}),
            &mut report,
            102,
        );
        codex.hear(
            &json!({"id": 3, "result": {"thread": {"id": "th_1"}}}),
            &mut report,
            103,
        );
        assert_eq!(report.phase, Phase::Starting);
        let outs = codex.hear(
            &json!({"id": 4, "error": {"code": -32000, "message": "model not found"}}),
            &mut report,
            104,
        );
        assert!(outs.is_empty());
        assert_eq!((report.phase, report.since), (Phase::Waiting, 104));
        assert_eq!(report.said.as_deref(), Some("Codex refused it: model not found"));
    }
}
