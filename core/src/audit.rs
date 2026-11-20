//! The action log: an append-only file with one JSON object per line.
//!
//! Every tool call writes a `call` event before anything happens and a `result` event when it
//! is over, linked by `call_id`. A `call` with no `result` means the server died in between.
//! The reaper writes a `reaped` event for each sandbox it deletes.
//!
//! Each event is written with a single append, so several servers can share the file.
//! The dashboard reads the same file back through [`Tail`].

use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Longest string kept per argument; a `write_file` body can be a megabyte.
const MAX_ARGUMENT_CHARS: usize = 4096;
const MAX_SUMMARY_CHARS: usize = 500;

pub fn path() -> Result<PathBuf> {
    let state_dir = match std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state"),
    };
    Ok(state_dir.join("ai-container-shell/actions.jsonl"))
}

fn open(path: &Path) -> Result<File> {
    // Commands can contain secrets, so the log is readable by its owner only.
    let open = || OpenOptions::new().append(true).create(true).mode(0o600).open(path);
    let file = match open() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let dir = path.parent().context("the action log path has no directory")?;
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
            open()
        }
        other => other,
    };
    file.with_context(|| format!("could not open {}", path.display()))
}

/// Every line starts with these two fields; the rest depends on the event.
#[derive(Serialize)]
struct Record<'a, Fields> {
    time: String,
    event: &'a str,
    #[serde(flatten)]
    fields: Fields,
}

#[derive(Serialize)]
struct Call<'a> {
    call_id: &'a str,
    /// One per server process.
    session: &'a str,
    /// Name and version the MCP client gave at start-up.
    client: Option<&'a str>,
    tool: &'a str,
    arguments: Value,
}

#[derive(Serialize)]
struct Outcome<'a> {
    call_id: &'a str,
    tool: &'a str,
    env_id: Option<&'a str>,
    ok: bool,
    ms: u64,
    summary: String,
}

#[derive(Serialize)]
struct Reaped<'a> {
    env_id: &'a str,
    overdue_secs: u64,
}

fn append_to(path: &Path, event: &str, fields: impl Serialize) -> Result<()> {
    let time = humantime::format_rfc3339_millis(SystemTime::now()).to_string();
    let mut line = serde_json::to_vec(&Record { time, event, fields })?;
    line.push(b'\n');
    open(path)?
        .write_all(&line)
        .context("could not write to the action log")
}

fn append(event: &str, fields: impl Serialize) -> Result<()> {
    append_to(&path()?, event, fields)
}

/// `text` cut to `max` characters, with a note saying how much is missing.
fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some((cut, _)) => format!("{}…[+{} more characters]", &text[..cut], text[cut..].chars().count()),
    }
}

/// A copy of the tool arguments with long strings cut short, at any depth.
fn shorten_strings(value: &Value) -> Value {
    match value {
        Value::String(text) => shorten(text, MAX_ARGUMENT_CHARS).into(),
        Value::Array(items) => items.iter().map(shorten_strings).collect(),
        Value::Object(map) => shorten_strings_in(map),
        other => other.clone(),
    }
}

fn shorten_strings_in(map: &Map<String, Value>) -> Value {
    map.iter()
        .map(|(key, value)| (key.clone(), shorten_strings(value)))
        .collect::<Map<_, _>>()
        .into()
}

/// Record that a tool call is about to run. Returns the id that links it to its result.
pub fn call(session: &str, client: Option<&str>, tool: &str, arguments: Option<&Map<String, Value>>) -> Result<String> {
    let call_id = crate::random_hex(12)?;
    let arguments = arguments.map_or(Value::Null, shorten_strings_in);
    append(
        "call",
        Call {
            call_id: &call_id,
            session,
            client,
            tool,
            arguments,
        },
    )?;
    Ok(call_id)
}

pub fn result(call_id: &str, tool: &str, env_id: Option<&str>, ok: bool, millis: u64, summary: &str) -> Result<()> {
    append(
        "result",
        Outcome {
            call_id,
            tool,
            env_id,
            ok,
            ms: millis,
            summary: shorten(summary, MAX_SUMMARY_CHARS),
        },
    )
}

pub fn reaped(env_id: &str, overdue_secs: u64) -> Result<()> {
    append("reaped", Reaped { env_id, overdue_secs })
}

/// One line of the log, read back.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    #[serde(deserialize_with = "rfc3339")]
    pub time: SystemTime,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum Event {
    Call {
        call_id: String,
        session: String,
        client: Option<String>,
        tool: String,
        arguments: Value,
    },
    Result {
        call_id: String,
        tool: String,
        env_id: Option<String>,
        ok: bool,
        ms: u64,
        summary: String,
    },
    Reaped {
        env_id: String,
        overdue_secs: u64,
    },
}

fn rfc3339<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
    let text = String::deserialize(deserializer)?;
    humantime::parse_rfc3339(&text).map_err(serde::de::Error::custom)
}

/// Reads the log as it grows: every call returns the lines added since the last one.
pub struct Tail {
    path: PathBuf,
    /// `None` until the first read.
    offset: Option<u64>,
    backlog: u64,
}

impl Tail {
    /// A reader of the action log whose first read begins `backlog` bytes before the end, so
    /// that a log months long is not read whole just to show recent history.
    pub fn of_log(backlog: u64) -> Result<Self> {
        Ok(Self::at(path()?, backlog))
    }

    fn at(path: PathBuf, backlog: u64) -> Self {
        Self {
            path,
            offset: None,
            backlog,
        }
    }

    pub fn read_new(&mut self) -> Result<Vec<Entry>> {
        let mut file = match File::open(&self.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            other => other.with_context(|| format!("could not open {}", self.path.display()))?,
        };
        let len = file.metadata()?.len();
        let from = match self.offset {
            Some(offset) if offset == len => return Ok(Vec::new()),
            Some(offset) if offset < len => offset,
            // A file shorter than last time is a new file.
            Some(_) => 0,
            None => len.saturating_sub(self.backlog),
        };
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(from))?;
        file.take(len - from).read_to_end(&mut bytes)?;
        // A line still being written has no newline yet; it is read next time.
        let complete = bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1);
        self.offset = Some(from + complete as u64);
        // A line that does not parse is the cut-off first line of the backlog, or an event
        // written by a newer version.
        Ok(bytes[..complete]
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn short_text_is_kept_and_long_text_is_cut_between_characters() {
        assert_eq!(shorten("héllo", 5), "héllo");
        assert_eq!(shorten("héllo wörld", 2), "hé…[+9 more characters]");
    }

    #[test]
    fn long_strings_are_cut_at_any_depth_and_other_values_survive() {
        let long = "x".repeat(MAX_ARGUMENT_CHARS + 10);
        let arguments = json!({ "env_id": "debian-13-abc123", "timeout_secs": 5, "nested": [{ "content": long }] });
        let logged = shorten_strings(&arguments);
        assert_eq!(logged["env_id"], "debian-13-abc123");
        assert_eq!(logged["timeout_secs"], 5);
        let content = logged["nested"][0]["content"].as_str().unwrap();
        assert!(content.ends_with("…[+10 more characters]"));
        assert_eq!(content.chars().filter(|&c| c == 'x').count(), MAX_ARGUMENT_CHARS);
    }

    #[test]
    fn the_reader_understands_what_the_writer_writes() {
        let path = std::env::temp_dir().join(format!("acs-audit-test-{}", crate::random_hex(12).unwrap()));
        let mut tail = Tail::at(path.clone(), u64::MAX);
        assert!(
            tail.read_new().unwrap().is_empty(),
            "a log that does not exist yet has no lines"
        );

        let arguments = json!({ "env_id": "debian-13-abc123", "command": "ls" });
        append_to(
            &path,
            "call",
            Call {
                call_id: "c1",
                session: "s1",
                client: Some("omp 1.0"),
                tool: "exec",
                arguments,
            },
        )
        .unwrap();
        let outcome = Outcome {
            call_id: "c1",
            tool: "exec",
            env_id: Some("debian-13-abc123"),
            ok: true,
            ms: 42,
            summary: "exit code: 0".into(),
        };
        append_to(&path, "result", outcome).unwrap();
        let first = tail.read_new().unwrap();
        append_to(
            &path,
            "reaped",
            Reaped {
                env_id: "debian-13-abc123",
                overdue_secs: 5,
            },
        )
        .unwrap();
        let second = tail.read_new().unwrap();
        std::fs::remove_file(&path).unwrap();

        let [
            Entry {
                event:
                    Event::Call {
                        call_id,
                        client,
                        arguments,
                        ..
                    },
                ..
            },
            Entry {
                event:
                    Event::Result {
                        env_id,
                        ok,
                        ms,
                        summary,
                        ..
                    },
                ..
            },
        ] = &first[..]
        else {
            panic!("expected a call and its result, got {first:?}");
        };
        assert_eq!(
            (call_id.as_str(), client.as_deref(), &arguments["command"]),
            ("c1", Some("omp 1.0"), &json!("ls"))
        );
        assert_eq!(
            (env_id.as_deref(), *ok, *ms, summary.as_str()),
            (Some("debian-13-abc123"), true, 42, "exit code: 0")
        );
        assert!(
            matches!(
                &second[..],
                [Entry {
                    event: Event::Reaped { overdue_secs: 5, .. },
                    ..
                }]
            ),
            "only the new line, got {second:?}"
        );
    }
}
