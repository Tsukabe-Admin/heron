//! The action log: an append-only file with one JSON object per line.
//!
//! Every tool call writes a `call` event before anything happens and a `result` event when it
//! is over, linked by `call_id`. A `call` with no `result` means the server died in between.
//! The reaper writes a `reaped` event for each sandbox it deletes.
//!
//! Each event is written with a single append, so several servers can share the file.

use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    time::SystemTime,
};

use anyhow::{Context, Result};
use serde::Serialize;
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

fn open() -> Result<File> {
    let path = path()?;
    // Commands can contain secrets, so the log is readable by its owner only.
    let open = || OpenOptions::new().append(true).create(true).mode(0o600).open(&path);
    let file = match open() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let dir = path.parent().context("the action log path has no directory")?;
            DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("could not create {}", dir.display()))?;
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

fn append(event: &str, fields: impl Serialize) -> Result<()> {
    let time = humantime::format_rfc3339_millis(SystemTime::now()).to_string();
    let mut line = serde_json::to_vec(&Record { time, event, fields })?;
    line.push(b'\n');
    open()?.write_all(&line).context("could not write to the action log")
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
    map.iter().map(|(key, value)| (key.clone(), shorten_strings(value))).collect::<Map<_, _>>().into()
}

/// Record that a tool call is about to run. Returns the id that links it to its result.
pub fn call(session: &str, client: Option<&str>, tool: &str, arguments: Option<&Map<String, Value>>) -> Result<String> {
    let call_id = crate::random_hex(12)?;
    let arguments = arguments.map_or(Value::Null, shorten_strings_in);
    append("call", Call { call_id: &call_id, session, client, tool, arguments })?;
    Ok(call_id)
}

pub fn result(call_id: &str, tool: &str, env_id: Option<&str>, ok: bool, millis: u64, summary: &str) -> Result<()> {
    append("result", Outcome { call_id, tool, env_id, ok, ms: millis, summary: shorten(summary, MAX_SUMMARY_CHARS) })
}

pub fn reaped(env_id: &str, overdue_secs: u64) -> Result<()> {
    append("reaped", Reaped { env_id, overdue_secs })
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
}
