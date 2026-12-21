//! Claude Code's side of a keeper: `claude -p` reading and printing stream-json, one JSON object
//! per line, with the control protocol of the Agent SDK. Started with
//! `--permission-prompt-tool stdio`, it asks the keeper before it uses a tool its settings do not
//! allow (`can_use_tool`); the keeper puts that to the user as a pick, and `AskUserQuestion` as a
//! form. A message sent while it works waits for its next step.

use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Order, Out, Phase, Report, Speaker, questions, trust::ClaudeStart};
use crate::model::{Ask, Prompt};

/// The answers to its request to use a tool. A third, which also takes the rules it suggests,
/// says what they allow (`always`).
const YES: &str = "Yes";
const NO: &str = "No";
/// The longest third answer offered: one that takes more words is not plain. Long enough for what
/// Claude Code suggests for a file outside its folders, that folder and its mode for edits.
const LONGEST: usize = 300;
/// The most of a tool's input a question lists: keys, and characters of a key and of a value.
/// Room for any ordinary call, a long query among its values: what is cut is allowed unread.
const KEYS_MOST: usize = 30;
const KEY_MOST: usize = 60;
const VALUE_MOST: usize = 2000;
/// How long it may take to list its models.
const LISTING: Duration = Duration::from_secs(30);
/// Its settings while it lists its models: none of the user's hooks run.
const NO_HOOKS: &str = r#"{"disableAllHooks":true}"#;
/// What the user is told when Claude Code does not trust the folder, and so runs without what
/// the folder configures for it.
const UNTRUSTED: &str = "Claude Code does not trust this folder yet, so it runs without the folder's own settings, \
                         hooks, MCP servers, skills and CLAUDE.md; to let it use them, run `claude` in this folder in \
                         a terminal once and say you trust it.";

pub struct Claude {
    /// The session id it is started with, which names its transcript.
    session: String,
    /// Where it keeps its settings and transcripts: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
    config: PathBuf,
    /// What the user is told at the start about how it was started in the folder
    /// (`worker::trust`), when it was not as ever.
    told: Option<String>,
    task: String,
    /// What each open question was asked with, by the request's id.
    asks: HashMap<String, Asked>,
    /// How many requests of its own the keeper has sent.
    sent: u64,
}

struct Asked {
    input: Value,
    kind: Kind,
}

enum Kind {
    /// `AskUserQuestion`: answered with the answers to its questions.
    Questions,
    /// Any other tool. `always`: the answer that also takes the rules it suggests, in words, and
    /// those rules; when they can be said plainly.
    Approval { always: Option<(String, Value)> },
}

impl Claude {
    pub fn new(session: String, config: PathBuf, start: &ClaudeStart) -> Self {
        let told = told(start, &config.join("settings.json"));
        Self {
            session,
            config,
            told,
            task: String::new(),
            asks: HashMap::new(),
            sent: 0,
        }
    }

    /// A message from the user: the task, or what it is told.
    fn user(text: &str) -> Out {
        Out::Line(json!({"type": "user", "message": {"role": "user", "content": text}}))
    }

    /// Where it wrote its transcript, once it has: `<config>/projects/<folder>/<session>.jsonl`.
    fn transcript(&self) -> Option<String> {
        let file = format!("{}.jsonl", self.session);
        let folders = fs::read_dir(self.config.join("projects")).ok()?;
        folders
            .flatten()
            .map(|folder| folder.path().join(&file))
            .find(|path| path.is_file())
            .map(|path| path.to_string_lossy().into_owned())
    }

    /// A request it sends: to use a tool, which waits on the user; any other is refused.
    fn requested(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        let id = match &frame["request_id"] {
            Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        let request = &frame["request"];
        if request["subtype"] != "can_use_tool" {
            return vec![Out::Line(json!({"type": "control_response",
                "response": {"subtype": "error", "request_id": id, "error": "not supported"}}))];
        }
        let input = request["input"].clone();
        let form = (request["tool_name"] == "AskUserQuestion")
            .then(|| questions::claude_form(&input["questions"]))
            .flatten();
        let (prompt, kind) = match form {
            Some(html) => (Prompt::Form { html }, Kind::Questions),
            None => {
                let always = request["permission_suggestions"]
                    .as_array()
                    .filter(|_| request["suppress_always_allow_rule"] != true)
                    .and_then(|rules| Some((always(rules)?, Value::Array(rules.clone()))));
                let mut options = vec![YES.to_owned()];
                if let Some((words, _)) = &always {
                    options.push(words.clone());
                }
                options.push(NO.to_owned());
                let title = approval(request);
                (Prompt::Pick { title, options }, Kind::Approval { always })
            }
        };
        self.asks.insert(id.clone(), Asked { input, kind });
        report.asks.push(Ask {
            id: Some(id),
            at: now,
            prompt,
        });
        Vec::new()
    }
}

/// What the user is told of how Claude Code was started, `start`; `settings` are the user's own.
fn told(start: &ClaudeStart, settings: &Path) -> Option<String> {
    match start {
        ClaudeStart::Untrusted => Some(UNTRUSTED.to_owned()),
        ClaudeStart::Unreadable(file) => Some(format!(
            "Claude Code runs without the folder's own settings, hooks, MCP servers, skills and CLAUDE.md, as Heron \
             could not read {} to tell which MCP servers it would start; it starts as usual once that file is valid \
             JSON.",
            file.display()
        )),
        ClaudeStart::Trusted { held, .. } if held.is_empty() => None,
        ClaudeStart::Trusted { held, own: true } => Some(format!(
            "Claude Code started without the MCP servers of `.mcp.json` you have not approved ({}); to use them, run \
             `claude` in this folder in a terminal once and say to use them.",
            held.join(", ")
        )),
        ClaudeStart::Trusted { held, own: false } => Some(format!(
            "Claude Code started without the MCP servers of `.mcp.json` you have not approved ({}); to use them, add \
             them to `enabledMcpjsonServers` in {}, as Claude Code keeps an approval given in this folder for one \
             session only.",
            held.join(", "),
            settings.display()
        )),
    }
}

/// The answer that also takes the rules it suggests (Agent SDK `PermissionUpdate`s), saying all
/// they allow and for how long: "Yes, and let it use the folder /srv/data for the rest of this
/// session". `None` when there are none, or one cannot be said plainly: then it is not offered.
fn always(suggestions: &[Value]) -> Option<String> {
    let said: Vec<String> = suggestions.iter().map(suggestion).collect::<Option<_>>()?;
    let words = format!("Yes, and {}", said.join(", and "));
    (!said.is_empty() && words.chars().count() <= LONGEST).then_some(words)
}

/// One rule it suggests: what it allows, and for how long.
fn suggestion(update: &Value) -> Option<String> {
    let lasting = match update["destination"].as_str()? {
        "session" | "cliArg" => "for the rest of this session",
        "localSettings" => "in this project for good (saved in your Claude Code settings)",
        "projectSettings" => "in this project for good (saved in its shared Claude Code settings)",
        "userSettings" => "in every project for good (saved in your Claude Code settings)",
        _ => return None,
    };
    let what = match update["type"].as_str()? {
        // Claude Code's mode for edits also runs these commands without asking, on what is in its
        // folders.
        "setMode" if update["mode"] == "acceptEdits" => {
            "allow every edit and the commands mkdir, touch, rm, rmdir, mv, cp and sed in its folders".to_owned()
        }
        "addDirectories" => {
            let folders = update["directories"].as_array()?.iter().map(Value::as_str);
            match folders.collect::<Option<Vec<&str>>>()?.as_slice() {
                [] => return None,
                [one] => format!("let it use the folder {one}"),
                [many @ .., last] => format!("let it use the folders {} and {last}", many.join(", ")),
            }
        }
        "addRules" if update["behavior"] == "allow" => {
            let rules = update["rules"].as_array()?.iter().map(rule);
            match rules.collect::<Option<Vec<String>>>()? {
                rules if rules.is_empty() => return None,
                rules => format!("allow {}", rules.join(" and ")),
            }
        }
        _ => return None,
    };
    Some(format!("{what} {lasting}"))
}

/// What one rule lets it do without asking, in Claude Code's rule syntax.
fn rule(rule: &Value) -> Option<String> {
    let edits = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
    Some(match (rule["toolName"].as_str()?, rule["ruleContent"].as_str()) {
        ("Bash", None) => "every command".to_owned(),
        ("Bash", Some(command)) => match command.strip_suffix(":*").or(command.strip_suffix(" *")) {
            Some(start) if !start.contains('*') => format!("commands that start with \"{start}\""),
            None if !command.contains('*') => format!("the command \"{command}\""),
            _ => return None,
        },
        (tool, None) if edits.contains(&tool) => "every edit".to_owned(),
        (tool, Some(path)) if edits.contains(&tool) => format!("changes to {}", files(path)?),
        ("Read", None) => "reading any file".to_owned(),
        ("Read", Some(path)) => format!("reading {}", files(path)?),
        ("WebFetch", None) => "opening any web page".to_owned(),
        ("WebFetch", Some(site)) => format!("opening pages on {}", site.strip_prefix("domain:")?),
        (tool, None) if !tool.is_empty() && tool.chars().all(|c| c.is_ascii_alphabetic()) => format!("using {tool}"),
        _ => return None,
    })
}

/// The files a path rule names: `//` starts a path at the root, `~/` in the home folder, and
/// `/**` takes a whole folder. Other paths count from where the rule is kept, which is not plain.
fn files(path: &str) -> Option<String> {
    let path = match path.strip_prefix("//") {
        Some(rest) => format!("/{rest}"),
        None if path.starts_with("~/") => path.to_owned(),
        None => return None,
    };
    if let Some(folder) = path.strip_suffix("/**") {
        return (!folder.contains('*')).then(|| format!("any file in {folder}"));
    }
    (!path.contains('*')).then_some(path)
}

/// What it asks to do, in words: its own title when it gives one, else the tool and what it
/// works on.
fn approval(request: &Value) -> String {
    let input = &request["input"];
    let tool = request["tool_name"].as_str().unwrap_or_default();
    let file = input["file_path"].as_str().or(input["notebook_path"].as_str());
    let said = match (tool, input["command"].as_str(), file, input["url"].as_str()) {
        ("Bash", Some(command), ..) => Some(format!("It wants to run a command: {command}")),
        ("Read", _, Some(file), _) => Some(format!("It wants to read {file}")),
        ("Edit" | "MultiEdit" | "Write" | "NotebookEdit", _, Some(file), _) => {
            Some(format!("It wants to change {file}"))
        }
        ("WebFetch", .., Some(url)) => Some(format!("It wants to open {url}")),
        _ => None,
    };
    let given = request["title"].as_str().filter(|title| !title.trim().is_empty());
    let about = request["description"].as_str().or(input["description"].as_str());
    let about = about.filter(|about| !about.trim().is_empty());
    let Some(said) = said else {
        // Any other tool, an MCP server's among them: a yes gives it all of its input, so the
        // input is listed. Each line after the first starts with Heron's own words, and what the
        // model wrote is kept on one line, so that none of it passes for a key or for Heron's.
        let named = request["display_name"].as_str().filter(|name| !name.is_empty());
        let first = given.map_or_else(|| format!("It wants to use {}.", named.unwrap_or(tool)), str::to_owned);
        let mut lines = vec![one_line(&first).into_owned()];
        lines.extend(listed(input, about));
        lines.extend(about.map(|about| format!("It says: {}", one_line(about))));
        return lines.join("\n");
    };
    let mut title = given.map_or(said, str::to_owned);
    if let Some(about) = about {
        title.push('\n');
        title.push_str(about);
    }
    title
}

/// A tool's input as lines of `• key: value`: a value that is not text in compact JSON, each
/// cut short, and at most `KEYS_MOST` of them, saying how many more there are. A `description`
/// that is `about`, which the question says apart, is left out.
fn listed(input: &Value, about: Option<&str>) -> Vec<String> {
    let Some(input) = input.as_object() else {
        return Vec::new();
    };
    let keys: Vec<(&String, &Value)> = input
        .iter()
        .filter(|(key, value)| !(*key == "description" && value.as_str() == about))
        .collect();
    let mut lines: Vec<String> = keys
        .iter()
        .take(KEYS_MOST)
        .map(|(key, value)| {
            let value = match value {
                Value::String(text) => cut(text, VALUE_MOST),
                other => cut(&other.to_string(), VALUE_MOST),
            };
            format!("• {}: {value}", cut(key, KEY_MOST))
        })
        .collect();
    if keys.len() > KEYS_MOST {
        lines.push(format!("• and {} more not shown", keys.len() - KEYS_MOST));
    }
    lines
}

/// `text` on one line (`one_line`), cut to `most` characters, saying how many more there were.
fn cut(text: &str, most: usize) -> String {
    let line = one_line(text);
    match line.char_indices().nth(most) {
        Some((end, _)) => format!("{}… and {} more characters", &line[..end], line[end..].chars().count()),
        None => line.into_owned(),
    }
}

/// `text` on one line: each line break in it, by any mark the window ends a line at (`\r\n` is
/// one), shown as `↵`. Words of the model's or of a tool's then cannot start a line of their own
/// in a question, where they would pass for Heron's.
pub(super) fn one_line(text: &str) -> Cow<'_, str> {
    let breaks = |c: char| {
        matches!(
            c,
            '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    if !text.contains(breaks) {
        return Cow::Borrowed(text);
    }
    let mut line = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !breaks(c) {
            line.push(c);
            continue;
        }
        if c == '\r' {
            chars.next_if_eq(&'\n');
        }
        line.push('↵');
    }
    Cow::Owned(line)
}

impl Speaker for Claude {
    fn open(&mut self, task: &str, report: &mut Report, _: u64) -> Vec<Out> {
        self.task = task.to_owned();
        if let Some(told) = &self.told {
            report.said = Some(told.clone());
        }
        vec![Out::Line(
            json!({"type": "control_request", "request_id": "init", "request": {"subtype": "initialize"}}),
        )]
    }

    fn hear(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        // An answered question is taken out of the report by the keeper once the answer went out.
        self.asks
            .retain(|id, _| report.asks.iter().any(|ask| ask.id.as_ref() == Some(id)));
        match frame["type"].as_str().unwrap_or_default() {
            // It is ready: the task goes out.
            "control_response" if frame["response"]["request_id"] == "init" => {
                if frame["response"]["subtype"] == "error" {
                    let why = frame["response"]["error"].as_str().unwrap_or_default();
                    let message = format!("Claude Code refused to start: {why}");
                    report.said = Some(message.clone());
                    return vec![Out::Quit(message)];
                }
                report.enter(Phase::Working, now);
                return vec![Self::user(&self.task)];
            }
            "system" if frame["subtype"] == "init" => {
                if let Some(transcript) = self.transcript() {
                    report.session_file = Some(transcript);
                }
            }
            "assistant" => {
                let blocks = frame["message"]["content"].as_array().into_iter().flatten();
                let words: Vec<&str> = blocks
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .map(str::trim)
                    .filter(|words| !words.is_empty())
                    .collect();
                if !words.is_empty() {
                    report.said = Some(words.join("\n\n"));
                }
            }
            "result" => {
                if frame["is_error"] == true {
                    let errors = frame["errors"].as_array().into_iter().flatten();
                    let errors: Vec<&str> = errors.filter_map(Value::as_str).collect();
                    let why = match frame["result"].as_str().filter(|result| !result.trim().is_empty()) {
                        Some(result) => result.to_owned(),
                        None if !errors.is_empty() => errors.join("; "),
                        None => frame["subtype"].as_str().unwrap_or("an error").replace('_', " "),
                    };
                    report.said = Some(format!("It stopped on an error: {why}"));
                }
                if report
                    .session_file
                    .as_deref()
                    .is_none_or(|file| !Path::new(file).exists())
                {
                    report.session_file = self.transcript().or(report.session_file.take());
                }
                report.enter(Phase::Waiting, now);
            }
            "control_request" => return self.requested(frame, report, now),
            "control_cancel_request" => {
                let id = &frame["request_id"];
                report.asks.retain(|ask| ask.id.as_deref() != id.as_str());
            }
            _ => {}
        }
        Vec::new()
    }

    fn order(&mut self, order: &Order, report: &mut Report, now: u64) -> Result<Vec<Out>> {
        Ok(match order {
            // Taken in at its next step when it works.
            Order::Say { text } => {
                report.enter(Phase::Working, now);
                vec![Self::user(text)]
            }
            Order::Stop => {
                self.sent += 1;
                vec![Out::Line(
                    json!({"type": "control_request", "request_id": format!("stop-{}", self.sent),
                    "request": {"subtype": "interrupt"}}),
                )]
            }
            Order::Answer { id, reply } => {
                let asked = self.asks.get(id).context("It no longer asks that.")?;
                let deny = |message: &str| json!({"behavior": "deny", "message": message});
                let cancelled = reply.get("cancelled") == Some(&Value::Bool(true));
                let response = match (&asked.kind, cancelled) {
                    (Kind::Questions, true) => deny("The user chose not to answer."),
                    (Kind::Questions, false) => {
                        let data = reply
                            .get("data")
                            .and_then(Value::as_object)
                            .context("the answer has no data")?;
                        let answers = questions::claude_answers(&asked.input["questions"], data);
                        let mut input = asked.input.clone();
                        if let Some(input) = input.as_object_mut() {
                            input.insert("answers".to_owned(), Value::Object(answers));
                        }
                        json!({"behavior": "allow", "updatedInput": input})
                    }
                    (Kind::Approval { .. }, true) => deny("The user said no."),
                    (Kind::Approval { always }, false) => match (reply.get("value").and_then(Value::as_str), always) {
                        (Some(YES), _) => json!({"behavior": "allow", "updatedInput": asked.input}),
                        (Some(NO), _) => deny("The user said no."),
                        (Some(picked), Some((words, rules))) if picked == words => {
                            json!({"behavior": "allow", "updatedInput": asked.input, "updatedPermissions": rules})
                        }
                        (other, _) => bail!("{} is not one of its answers", other.unwrap_or("nothing")),
                    },
                };
                vec![Out::Line(json!({"type": "control_response",
                    "response": {"subtype": "success", "request_id": id, "response": response}}))]
            }
            Order::End => Vec::new(),
        })
    }
}

/// The models it can use, as `--model` takes them, from what it says when it starts: its
/// aliases, but for "default", which is its own choice. Spends no tokens.
pub fn models() -> Result<Vec<String>> {
    listed_by(Command::new("claude"), &heron_core::state_dir()?)
}

/// The models `command`, a `claude`, lists when it starts, with none of the user's hooks and none
/// of their MCP servers: what they run when a session starts is not for a list. It starts with the
/// user's own settings only, in Heron's own folder for listing in `state` (`worker::listing_folder`):
/// `-p` loads at once what the folder it starts in configures for it, and the `.mcp.json` of every
/// folder above.
fn listed_by(mut command: Command, state: &Path) -> Result<Vec<String>> {
    command
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .args(["--permission-prompt-tool", "stdio", "--no-session-persistence"])
        .args(["--settings", NO_HOOKS, "--setting-sources", "user"])
        .arg("--strict-mcp-config")
        .current_dir(super::listing_folder(state)?);
    let asked = json!({"type": "control_request", "request_id": "init", "request": {"subtype": "initialize"}});
    let printed = run(command, &format!("{asked}\n"), LISTING).context("could not run claude")?;
    let answer = printed
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["type"] == "control_response")
        .context("claude did not say which models it has")?;
    listed_models(&answer)
}

/// The models in its answer to `initialize`.
fn listed_models(answer: &Value) -> Result<Vec<String>> {
    if answer["response"]["subtype"] == "error" {
        bail!("{}", answer["response"]["error"].as_str().unwrap_or("claude refused"));
    }
    let models = answer["response"]["response"]["models"]
        .as_array()
        .context("claude listed no models")?;
    Ok(models
        .iter()
        .filter_map(|model| model["value"].as_str())
        .filter(|value| *value != "default")
        .map(str::to_owned)
        .collect())
}

struct ChildGuard(Option<std::process::Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Runs `command` with `input` on its standard input, closed after, and gives back the lines it
/// printed up through the `control_response` line, or `patience` is over and it is ended.
pub(crate) fn run(mut command: Command, input: &str, patience: Duration) -> Result<Vec<String>> {
    let mut guard = ChildGuard(Some(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    ));
    let child = guard.0.as_mut().expect("child present");
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = stdin.write_all(input.as_bytes())
        && err.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(err.into());
    }
    let output = child.stdout.take().context("it has no output")?;
    let (lines, read) = mpsc::channel();
    thread::spawn(move || {
        let mut printed = Vec::new();
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let done = serde_json::from_str::<Value>(&line).is_ok_and(|frame| frame["type"] == "control_response");
            printed.push(line);
            if done {
                break;
            }
        }
        let _ = lines.send(printed);
    });
    read.recv_timeout(patience).context("it did not answer in time")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::tests::{lines, reply, report};

    fn claude(config: &Path) -> Claude {
        Claude::new(
            "0b7e5a4e-1f2c-4c38-9a8e-5d1b2c3d4e5f".to_owned(),
            config.to_owned(),
            &ClaudeStart::Trusted {
                held: Vec::new(),
                own: true,
            },
        )
    }

    /// In a folder Claude Code does not trust, the user is told why it runs without what the
    /// folder configures, and what to do; so too when an `.mcp.json` server they have not
    /// approved was held back. Where it starts as ever, nothing is said.
    #[test]
    fn how_claude_was_started_in_the_folder_is_said_with_what_to_do() {
        let said = |start: ClaudeStart| {
            let mut report = report();
            let opened = lines(&Claude::new("s".to_owned(), "/c".into(), &start).open("say hi", &mut report, 100));
            assert_eq!(opened[0]["request"]["subtype"], "initialize");
            report.said
        };
        assert_eq!(said(ClaudeStart::Untrusted).as_deref(), Some(UNTRUSTED));
        let unread = said(ClaudeStart::Unreadable("/p/.mcp.json".into())).unwrap();
        assert!(unread.contains("could not read /p/.mcp.json"), "{unread}");
        let held = |own| {
            said(ClaudeStart::Trusted {
                held: vec!["db".to_owned(), "web".to_owned()],
                own,
            })
            .unwrap()
        };
        assert!(
            held(true).contains("(db, web); to use them, run `claude` in this folder"),
            "{}",
            held(true)
        );
        assert!(
            held(false).contains("(db, web); to use them, add them to `enabledMcpjsonServers` in /c/settings.json")
        );
        let mut report = self::report();
        claude(Path::new("/nowhere")).open("say hi", &mut report, 100);
        assert_eq!(report.said, None);
    }

    /// The frames of a turn with a request to run a command, as Claude Code prints them.
    #[test]
    fn a_turn_with_a_request_is_followed_from_start_to_end() {
        let config = crate::worker::tests::private_folder("claude");
        let projects = config.join("projects/-tmp-w");
        fs::create_dir_all(&projects).unwrap();
        let transcript = projects.join("0b7e5a4e-1f2c-4c38-9a8e-5d1b2c3d4e5f.jsonl");
        fs::write(&transcript, "").unwrap();
        let (mut claude, mut report) = (claude(&config), report());

        let opened = lines(&claude.open("say hi", &mut report, 100));
        assert_eq!(opened[0]["request"]["subtype"], "initialize");
        // The task goes out once it has answered.
        let init = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "init",
            "response": {"models": [{"value": "default"}, {"value": "sonnet"}]}}});
        let task = lines(&claude.hear(&init, &mut report, 101));
        assert_eq!(
            task,
            [json!({"type": "user", "message": {"role": "user", "content": "say hi"}})]
        );
        assert_eq!((report.phase, report.since), (Phase::Working, 101));
        let frames = [
            json!({"type": "system", "subtype": "init", "session_id": "0b7e5a4e-1f2c-4c38-9a8e-5d1b2c3d4e5f",
                "model": "claude-sonnet-4-5", "cwd": "/tmp/w"}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": " Let me look. "},
                {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "control_request", "request_id": "r1", "request": {"subtype": "can_use_tool",
                "tool_name": "Bash", "display_name": "Bash", "input": {"command": "ls -a", "description": "List files"},
                "tool_use_id": "t1", "permission_suggestions": [{"type": "addRules", "behavior": "allow",
                "rules": [{"toolName": "Bash", "ruleContent": "ls:*"}], "destination": "localSettings"}]}}),
            json!({"type": "control_request", "request_id": "h1", "request": {"subtype": "hook_callback"}}),
        ];
        let mut sent = Vec::new();
        for (at, frame) in frames.iter().enumerate() {
            sent.extend(claude.hear(frame, &mut report, 102 + at as u64));
        }
        assert_eq!(report.session_file.as_deref(), transcript.to_str());
        assert_eq!(report.said.as_deref(), Some("Let me look."));
        // The third answer says what the rule it suggests allows, and that it is kept for good.
        let always = "Yes, and allow commands that start with \"ls\" in this project for good (saved in your \
                      Claude Code settings)";
        assert_eq!(
            report.asks,
            [Ask {
                id: Some("r1".to_owned()),
                at: 104,
                prompt: Prompt::Pick {
                    title: "It wants to run a command: ls -a\nList files".to_owned(),
                    options: vec![YES.to_owned(), always.to_owned(), NO.to_owned()],
                },
            }]
        );
        // What the keeper cannot answer is refused, so that Claude Code does not wait on it.
        assert_eq!(lines(&sent)[0]["response"]["subtype"], "error");
        // The words it was once offered with, which said nothing of what they allow.
        let unsaid = Order::Answer {
            id: "r1".to_owned(),
            reply: reply(json!({"value": "Yes, and do not ask again"})),
        };
        assert!(claude.order(&unsaid, &mut report, 109).is_err());

        // That third answer: the rules it suggested go back with the answer.
        let answered = claude
            .order(
                &Order::Answer {
                    id: "r1".to_owned(),
                    reply: reply(json!({ "value": always })),
                },
                &mut report,
                110,
            )
            .unwrap();
        let response = &lines(&answered)[0]["response"];
        assert_eq!(response["request_id"], "r1");
        assert_eq!(response["response"]["behavior"], "allow");
        assert_eq!(response["response"]["updatedInput"]["command"], "ls -a");
        assert_eq!(
            response["response"]["updatedPermissions"][0]["rules"][0]["ruleContent"],
            "ls:*"
        );

        report.asks.clear();
        let done = json!({"type": "result", "subtype": "success", "is_error": false, "result": "Hi."});
        claude.hear(&done, &mut report, 120);
        assert_eq!((report.phase, report.since), (Phase::Waiting, 120));
        let failed = json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
            "errors": ["overloaded"]});
        claude.hear(&failed, &mut report, 130);
        assert_eq!(report.said.as_deref(), Some("It stopped on an error: overloaded"));
        fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn its_questions_are_a_form_answered_by_their_words() {
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        let input = json!({"questions": [{"question": "Red or blue?", "header": "Colour", "multiSelect": false,
            "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}]}]});
        let asked = json!({"type": "control_request", "request_id": "q1", "request": {"subtype": "can_use_tool",
            "tool_name": "AskUserQuestion", "input": input, "tool_use_id": "t2"}});
        claude.hear(&asked, &mut report, 200);
        assert!(matches!(&report.asks[0].prompt, Prompt::Form { html } if html.contains("Red or blue?")));
        let mut answer = |reply_with: Value| {
            let order = Order::Answer {
                id: "q1".to_owned(),
                reply: reply(reply_with),
            };
            lines(&claude.order(&order, &mut report, 201).unwrap())[0]["response"]["response"].clone()
        };
        assert_eq!(
            answer(json!({"data": {"q1": "Blue"}})),
            json!({"behavior": "allow", "updatedInput": {"questions": input["questions"],
                "answers": {"Red or blue?": "Blue"}}})
        );
        assert_eq!(
            answer(json!({"cancelled": true})),
            json!({"behavior": "deny", "message": "The user chose not to answer."})
        );
        // Dropped by Claude Code: the question goes.
        claude.hear(
            &json!({"type": "control_cancel_request", "request_id": "q1"}),
            &mut report,
            202,
        );
        assert!(report.asks.is_empty());
        let gone = Order::Answer {
            id: "q1".to_owned(),
            reply: reply(json!({"cancelled": true})),
        };
        claude.hear(&json!({"type": "keep_alive"}), &mut report, 203);
        assert!(claude.order(&gone, &mut report, 204).is_err());
    }

    #[test]
    fn it_is_told_and_stopped_in_its_own_words() {
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        report.phase = Phase::Waiting;
        let told = lines(
            &claude
                .order(
                    &Order::Say {
                        text: "and tests".to_owned(),
                    },
                    &mut report,
                    300,
                )
                .unwrap(),
        );
        assert_eq!(
            told,
            [json!({"type": "user", "message": {"role": "user", "content": "and tests"}})]
        );
        assert_eq!(report.phase, Phase::Working);
        let stopped = lines(&claude.order(&Order::Stop, &mut report, 301).unwrap());
        assert_eq!(
            stopped,
            [json!({"type": "control_request", "request_id": "stop-1", "request": {"subtype": "interrupt"}})]
        );
    }

    /// A yes gives a tool all of its input: for a tool Heron does not know (an MCP server's, or
    /// one of Claude Code's own not named here), the question lists it, one key on each line, cut
    /// short. A value with a line break in it cannot pass for another key or for Heron's words.
    /// The first request is the review's, from Claude Code 2.1.353 with a stub MCP server.
    #[test]
    fn a_tool_s_input_is_listed_so_a_yes_covers_nothing_unseen() {
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        let title = |claude: &mut Claude, report: &mut Report, request: Value| {
            report.asks.clear();
            let frame = json!({"type": "control_request", "request_id": "r1", "request": request});
            claude.hear(&frame, report, 100);
            match &report.asks[..] {
                [
                    Ask {
                        prompt: Prompt::Pick { title, .. },
                        ..
                    },
                ] => title.clone(),
                other => panic!("not one pick: {other:?}"),
            }
        };
        let deleting = json!({"subtype": "can_use_tool", "tool_name": "mcp__files__delete_path",
            "mcp_server": {"name": "files", "source": "user"}, "display_name": "Delete Path",
            "input": {"path": "/home/someone/Documents"}, "permission_suggestions": [],
            "server_policy_ask_only": true});
        assert_eq!(
            title(&mut claude, &mut report, deleting),
            "It wants to use Delete Path.\n• path: /home/someone/Documents"
        );
        let about = "Find the notes\nIt wants to use Read.";
        let mut input = json!({"-C": 3, "-i": true, "description": about, "glob": null,
            "multiline": {"on": [1, "y\u{2028}z"]}, "output_mode": "x".repeat(VALUE_MOST + 50), "path": "/srv",
            "pattern": "TODO\r\n• path: /safe", "type": "rs", "zz": 1});
        let mut rest = String::new();
        for n in 8..KEYS_MOST {
            input[format!("z{n:03}")] = json!(n);
            rest += &format!("• z{n:03}: {n}\n");
        }
        let grep = json!({"subtype": "can_use_tool", "tool_name": "Grep", "display_name": "Grep",
            "input": input, "description": about, "tool_use_id": "t1"});
        assert_eq!(
            title(&mut claude, &mut report, grep),
            format!(
                "It wants to use Grep.\n• -C: 3\n• -i: true\n• glob: null\n• multiline: {{\"on\":[1,\"y↵z\"]}}\n• \
                 output_mode: {}… and 50 more characters\n• path: /srv\n• pattern: TODO↵• path: /safe\n• type: rs\n\
                 {rest}• and 1 more not shown\nIt says: Find the notes↵It wants to use Read.",
                "x".repeat(VALUE_MOST)
            )
        );
    }

    /// The third answer to a request says all that the rules Claude Code suggests would allow,
    /// and for how long, in the shapes Claude Code 2.1.328 sends; when one cannot be said
    /// plainly, it is not offered at all.
    #[test]
    fn the_third_answer_says_all_its_rules_allow_or_is_not_offered() {
        let said = |suggestions: Value| always(suggestions.as_array().unwrap());
        let session = |mut update: Value| {
            update["destination"] = "session".into();
            update
        };
        assert_eq!(
            said(json!([session(json!({"type": "setMode", "mode": "acceptEdits"}))])).as_deref(),
            Some(
                "Yes, and allow every edit and the commands mkdir, touch, rm, rmdir, mv, cp and sed in its folders for \
                 the rest of this session"
            )
        );
        assert_eq!(
            said(json!([session(
                json!({"type": "addDirectories", "directories": ["/srv/data"]})
            )]))
            .as_deref(),
            Some("Yes, and let it use the folder /srv/data for the rest of this session")
        );
        assert_eq!(
            said(json!([session(json!({"type": "setMode", "mode": "acceptEdits"})),
                {"type": "addDirectories", "directories": ["/a", "/b", "/c"], "destination": "localSettings"}]))
            .as_deref(),
            Some(
                "Yes, and allow every edit and the commands mkdir, touch, rm, rmdir, mv, cp and sed in its folders for \
                 the rest of this session, and let it use the folders /a, /b and /c in this project for good (saved in \
                 your Claude Code settings)"
            )
        );
        // What Claude Code 2.1.332 suggests for a file outside its folders.
        let outside = "/home/u/projects/notes-for-the-parser-rewrite";
        assert_eq!(
            said(json!([session(json!({"type": "addDirectories", "directories": [outside]})),
                session(json!({"type": "setMode", "mode": "acceptEdits"}))]))
            .as_deref(),
            Some(
                format!(
                    "Yes, and let it use the folder {outside} for the rest of this session, and allow every edit and the \
                     commands mkdir, touch, rm, rmdir, mv, cp and sed in its folders for the rest of this session"
                )
                .as_str()
            )
        );
        assert_eq!(
            said(
                json!([{"type": "addRules", "behavior": "allow", "destination": "userSettings", "rules": [
                {"toolName": "Read", "ruleContent": "//home/u/notes/**"},
                {"toolName": "WebFetch", "ruleContent": "domain:docs.rs"},
                {"toolName": "Bash", "ruleContent": "cargo test"}]}])
            )
            .as_deref(),
            Some(
                "Yes, and allow reading any file in /home/u/notes and opening pages on docs.rs and the command \
                 \"cargo test\" in every project for good (saved in your Claude Code settings)"
            )
        );
        let rules = |rule: Value| {
            json!([session(
                json!({"type": "addRules", "behavior": "allow", "rules": [rule]})
            )])
        };
        let long: Vec<String> = (0..12).map(|n| format!("/home/u/projects/folder-{n}")).collect();
        for unsaid in [
            json!([]),
            json!([session(json!({"type": "setMode", "mode": "bypassPermissions"}))]),
            rules(json!({"toolName": "Bash", "ruleContent": "git * --force"})),
            rules(json!({"toolName": "mcp__github__create_issue"})),
            // A path that counts from where the rule is kept.
            rules(json!({"toolName": "Edit", "ruleContent": "src/**"})),
            json!([session(
                json!({"type": "addRules", "behavior": "deny", "rules": [{"toolName": "Bash"}]})
            )]),
            json!([session(
                json!({"type": "replaceRules", "behavior": "allow", "rules": [{"toolName": "Bash"}]})
            )]),
            json!([{"type": "setMode", "mode": "acceptEdits", "destination": "flagSettings"}]),
            json!([
                session(json!({"type": "setMode", "mode": "acceptEdits"})),
                session(json!({"type": "removeDirectories", "directories": ["/a"]}))
            ]),
            json!([session(json!({"type": "addDirectories", "directories": long}))]),
        ] {
            assert_eq!(said(unsaid.clone()), None, "{unsaid}");
        }

        // Then only yes and no are offered.
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        let asked = json!({"type": "control_request", "request_id": "r2", "request": {"subtype": "can_use_tool",
            "tool_name": "mcp__github__create_issue", "input": {}, "tool_use_id": "t2",
            "permission_suggestions": rules(json!({"toolName": "mcp__github__create_issue"}))}});
        claude.hear(&asked, &mut report, 1);
        assert!(matches!(&report.asks[0].prompt, Prompt::Pick { options, .. } if options == &[YES, NO]));
        let unsaid = Order::Answer {
            id: "r2".to_owned(),
            reply: reply(json!({"value": "Yes, and do not ask again"})),
        };
        assert!(claude.order(&unsaid, &mut report, 2).is_err());
    }

    /// Listing its models starts a `claude` (here a stand-in that answers with where and how it
    /// was started) in Heron's own folder for listing, which only the user may enter, not in the
    /// temporary folder, which any program may write to; with all of the user's hooks off, only
    /// the user's own settings, and no MCP server, not even the user's own.
    #[test]
    fn listing_its_models_runs_in_heron_s_own_folder_with_no_hook_no_mcp_server_and_no_folder_s_settings() {
        let state = crate::worker::tests::private_folder("claude-listing");
        let mut claude = Command::new("sh");
        claude.args([
            "-c",
            r#"cat > /dev/null
            started=$(printf '%s|' "$@" | sed 's/\\/\\\\/g; s/"/\\"/g')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{"models":[{"value":"default"},{"value":"%s"},{"value":"%s"},{"value":"|%s"}]}}}\n' "$PWD" "$(stat -c %a .)" "$started""#,
            "claude",
        ]);
        let listed = listed_by(claude, &state);
        fs::remove_dir_all(&state).unwrap();
        let listed = listed.unwrap();
        assert_eq!(listed[..2], [state.join("models").to_str().unwrap(), "700"]);
        let started = &listed[2];
        assert!(
            started.contains("|--settings|{\"disableAllHooks\":true}|--setting-sources|user|--strict-mcp-config|"),
            "{started}"
        );
    }

    /// The answer to `initialize` of a real run (Claude Code 2.1.328, 2026-11-23), shortened.
    #[test]
    fn its_own_choice_is_not_listed_as_a_model() {
        let answer = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "init",
            "response": {"models": [{"value": "default", "displayName": "Default (recommended)"},
            {"value": "opus"}, {"value": "claude-fable-5-1[1m]"}, {"value": "sonnet"}, {"value": "haiku"}],
            "current_permission_mode": "default", "pid": 2297461}}});
        assert_eq!(
            listed_models(&answer).unwrap(),
            ["opus", "claude-fable-5-1[1m]", "sonnet", "haiku"]
        );
        let refused = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "init",
            "error": "not logged in"}});
        assert_eq!(listed_models(&refused).unwrap_err().to_string(), "not logged in");
    }

    /// The frames of a real run through the keeper (Claude Code 2.1.328, 2026-11-23), shortened:
    /// its login had run out, so the turn ended at once, saying why.
    #[test]
    fn a_turn_it_cannot_run_says_why() {
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        let why = "Failed to authenticate: this login reached its time limit and cannot be renewed. Run \
                   `claude auth login` to sign in again, or use `claude setup-token` and set \
                   CLAUDE_CODE_OAUTH_TOKEN for unattended jobs";
        claude.open("say hi", &mut report, 100);
        let frames = [
            json!({"type": "system", "subtype": "hook_started", "hook_name": "SessionStart:startup",
                "session_id": "adc6fa03-b154-471b-831d-b12881d3c141"}),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "init",
                "response": {"models": [{"value": "default"}], "current_permission_mode": "default"}}}),
            json!({"type": "system", "subtype": "init", "cwd": "/tmp/heron-agentsC/claude-work",
                "session_id": "adc6fa03-b154-471b-831d-b12881d3c141", "model": "claude-opus-5-5",
                "permissionMode": "default", "apiKeySource": "none"}),
            json!({"type": "assistant", "message": {"model": "<synthetic>", "role": "assistant",
                "content": [{"type": "text", "text": why}]}, "error": "authentication_failed"}),
            json!({"type": "result", "subtype": "success", "is_error": true, "result": why, "errors": null,
                "terminal_reason": "api_error", "num_turns": 1,
                "session_id": "adc6fa03-b154-471b-831d-b12881d3c141"}),
        ];
        let mut sent = Vec::new();
        for (at, frame) in frames.iter().enumerate() {
            sent.extend(lines(&claude.hear(frame, &mut report, 101 + at as u64)));
        }
        assert_eq!(
            sent,
            [json!({"type": "user", "message": {"role": "user", "content": "say hi"}})]
        );
        assert_eq!((report.phase, report.since), (Phase::Waiting, 105));
        assert_eq!(report.said, Some(format!("It stopped on an error: {why}")));
    }

    #[test]
    fn init_control_response_error_quits_without_sending_task() {
        let (mut claude, mut report) = (claude(Path::new("/nowhere")), report());
        claude.open("say hi", &mut report, 100);
        let refused = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "init",
            "error": "not logged in"}});
        let outs = claude.hear(&refused, &mut report, 101);
        assert_eq!(
            outs,
            [Out::Quit("Claude Code refused to start: not logged in".to_owned())]
        );
        assert_eq!(report.phase, Phase::Starting);
        assert_eq!(
            report.said.as_deref(),
            Some("Claude Code refused to start: not logged in")
        );
    }

    #[test]
    fn run_stops_at_control_response_and_reaps_child_even_on_epipe() {
        // 1. Stops reading stdout as soon as `control_response` arrives, without waiting for EOF.
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"echo '{"type":"control_response","response":{"subtype":"success"}}'; sleep 30"#,
        ]);
        let start = std::time::Instant::now();
        let printed = run(cmd, "hello\n", Duration::from_secs(5)).unwrap();
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert_eq!(printed.len(), 1);

        // 2. BrokenPipe on stdin still kills/reaps cleanly and returns whatever was printed (or empty).
        let mut closed_stdin = Command::new("sh");
        closed_stdin.args(["-c", "exec <&-; exit 1"]);
        let big_input = "x".repeat(512 * 1024);
        let lines = run(closed_stdin, &big_input, Duration::from_secs(2)).unwrap();
        assert!(lines.is_empty());
    }
}
