//! Antigravity's desktop conversations, read strictly read-only from its local store
//! (`~/.gemini/antigravity/conversation_summaries.db`) and each conversation's
//! `brain/<id>/.system_generated/logs/transcript.jsonl`.
//!
//! Nothing here writes to Antigravity's files, reads credentials (`antigravity-oauth-token`),
//! or talks to Google. A conversation appears on Heron's live wall only while the Antigravity
//! desktop app is running and the conversation is actively working, asking a question, or
//! finished recently.

use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    model::{Ask, Prompt},
    sources::{
        omp::{Deed, Words},
        open_plain,
    },
    worker::questions::{self, Choice, Question},
};

/// How long an idle desktop conversation stays on the live wall as "waiting for you" after its
/// last update, before aging off so old sidebar history does not clutter the wall.
pub const RECENT_SECS: u64 = 2 * 60 * 60;
/// Maximum number of recent desktop conversations pulled from `conversation_summaries.db`.
const MAX_CONVERSATIONS: usize = 32;
/// How long a read-only SQLite open waits when Antigravity holds a brief write lock.
const STORE_WAIT: Duration = Duration::from_secs(2);
/// How much of the end of `transcript.jsonl` is read for recent deeds and open questions.
const TAIL_BYTES: u64 = 1024 * 1024;
/// Fallback tail size when searching back for the last reply with text in it.
const WORDS_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// A live or recently active conversation of the Antigravity desktop app.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Conversation {
    pub id: String,
    /// Auto-generated or user-edited conversation title; empty before Antigravity names it.
    pub title: String,
    /// First local workspace folder decoded from `workspace_uris`.
    pub folder: Option<String>,
    /// Path to `brain/<id>/.system_generated/logs/transcript.jsonl` when it exists on disk.
    pub session_file: Option<String>,
    /// Currently running a turn or waiting on active subagents/background work.
    pub active: bool,
    /// When the conversation was last modified, in seconds since 1970.
    pub last_modified: u64,
}

/// File stamp for `conversation_summaries.db` and its `-wal` companion, used to notice changes
/// with two `stat` calls and zero SQLite work when Antigravity is quiet.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Stamp {
    db: Option<(i64, i64, u64)>,
    wal: Option<(i64, i64, u64)>,
}

/// Default Antigravity desktop data folder: `~/.gemini/antigravity`.
pub fn data_dir() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?).join(".gemini").join("antigravity"))
}

/// Whether `session_file` is an Antigravity transcript (`…/.system_generated/logs/transcript.jsonl`).
pub fn is_transcript(session_file: &str) -> bool {
    let mut parts = Path::new(session_file).components().rev();
    matches!(
        (
            parts.next().and_then(|c| c.as_os_str().to_str()),
            parts.next().and_then(|c| c.as_os_str().to_str()),
            parts.next().and_then(|c| c.as_os_str().to_str()),
        ),
        (Some("transcript.jsonl"), Some("logs"), Some(".system_generated"))
    )
}

/// Cheap change stamp for the default Antigravity store.
pub fn changed_at() -> Stamp {
    data_dir().map_or_else(Stamp::default, |dir| stamp_in(&dir))
}

fn stamp_in(base: &Path) -> Stamp {
    let stat = |path: PathBuf| {
        fs::metadata(path)
            .ok()
            .map(|meta| (meta.mtime(), meta.mtime_nsec(), meta.len()))
    };
    Stamp {
        db: stat(base.join("conversation_summaries.db")),
        wal: stat(base.join("conversation_summaries.db-wal")),
    }
}

/// Running or recently active top-level desktop conversations from the default store.
pub fn conversations(now: u64) -> Result<Vec<Conversation>> {
    let Some(dir) = data_dir() else {
        return Ok(Vec::new());
    };
    conversations_in(&dir, now)
}

/// Opens an Antigravity `conversation_summaries.db` strictly read-only without creating orphan
/// `-wal`/`-shm` sidecars when `language_server` has cleanly closed the database.
pub(crate) fn open_summaries_db(db_path: &Path) -> Result<Connection> {
    let store = if is_closed_wal_db(db_path) {
        let escaped = db_path
            .to_string_lossy()
            .replace('%', "%25")
            .replace('?', "%3f")
            .replace('#', "%23");
        let uri = format!("file:{escaped}?mode=ro&immutable=1");
        Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    } else {
        Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }
    .with_context(|| format!("could not open {}", db_path.display()))?;
    store.busy_timeout(STORE_WAIT)?;
    Ok(store)
}

/// Running or recently active top-level desktop conversations from `base`.
pub fn conversations_in(base: &Path, now: u64) -> Result<Vec<Conversation>> {
    let db_path = base.join("conversation_summaries.db");
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let store = open_summaries_db(&db_path)?;
    let cutoff = now.saturating_sub(RECENT_SECS);
    // Top-level desktop conversations only: CLI runs are tracked as `agy` processes, and nested
    // subagents roll up into their parent's `not_fully_idle` state.
    let mut stmt = store.prepare(
        "SELECT conversation_id, title, last_modified_time, workspace_uris, status, not_fully_idle
         FROM conversation_summaries
         WHERE source = '' AND parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0
         ORDER BY (status = 'CASCADE_RUN_STATUS_RUNNING' OR not_fully_idle != 0) DESC,
                  last_modified_time DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map([MAX_CONVERSATIONS as i64], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let modified: String = row.get(2)?;
        let uris: String = row.get(3)?;
        let status: String = row.get(4)?;
        let not_fully_idle: i64 = row.get(5)?;
        Ok((id, title, modified, uris, status, not_fully_idle))
    })?;
    let mut found = Vec::new();
    for row in rows {
        let (id, title, modified, uris, status, not_fully_idle) = row?;
        let active = status == "CASCADE_RUN_STATUS_RUNNING" || not_fully_idle != 0;
        let last_modified = parse_timestamp(&modified).unwrap_or(0);
        if !active && last_modified < cutoff {
            continue;
        }
        let transcript = base
            .join("brain")
            .join(&id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let session_file = transcript.is_file().then(|| transcript.to_string_lossy().into_owned());
        found.push(Conversation {
            id,
            title: title.trim().to_owned(),
            folder: first_workspace_folder(&uris),
            session_file,
            active,
            last_modified,
        });
    }
    Ok(found)
}

/// Whether `db_path` is a WAL-mode SQLite database whose `-wal` sidecar is currently absent.
fn is_closed_wal_db(db_path: &Path) -> bool {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    if Path::new(&wal).exists() {
        return false;
    }
    let Some((mut file, _)) = super::open_plain(db_path, true) else {
        return false;
    };
    let mut header = [0u8; 20];
    file.read_exact(&mut header).is_ok() && &header[..16] == b"SQLite format 3\0" && header[18] == 2 && header[19] == 2
}

/// File paths edited or written by Antigravity tool calls in `session_file`.
pub fn changed_files(session_file: &str) -> Vec<String> {
    let tail = tail(Path::new(session_file), WORDS_TAIL_BYTES);
    changed_files_in(&tail)
}

fn changed_files_in(tail: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in tail.lines() {
        if !line.contains(r#""tool_calls""#) {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        if entry.kind != "PLANNER_RESPONSE" {
            continue;
        }
        for call in &entry.tool_calls {
            let path = match call.name.as_str() {
                "edit_file" | "write_file" => {
                    if call.args.get("ArtifactMetadata").is_some_and(|v| !v.is_null()) {
                        None
                    } else {
                        arg_str(&call.args, "Path")
                    }
                }
                "replace_file_content" | "multi_replace_file_content" | "write_to_file" => {
                    arg_str(&call.args, "TargetFile")
                }
                _ => None,
            };
            if let Some(path) = path.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()) {
                paths.push(path);
            }
        }
    }
    paths
}

/// The newest deeds (commands, file reads/edits/writes, web searches, subagents, MCP calls)
/// recorded in an Antigravity `transcript.jsonl`, oldest first, at most `count`.
pub fn latest(session_file: &str, count: usize) -> Vec<Deed> {
    if count == 0 {
        return Vec::new();
    }
    let tail = tail(Path::new(session_file), TAIL_BYTES);
    let mut deeds = deeds_in(&tail);
    deeds.drain(..deeds.len().saturating_sub(count));
    deeds
}

/// Which model an Antigravity conversation runs on, and its last reply with text in it.
pub fn last_words(session_file: &str) -> Words {
    let path = Path::new(session_file);
    let words = words_in(&tail(path, TAIL_BYTES));
    let size = path.metadata().map_or(0, |about| about.len());
    match words.said {
        None if size > TAIL_BYTES => words_in(&tail(path, WORDS_TAIL_BYTES)),
        _ => words,
    }
}

/// The question an Antigravity conversation currently waits on an answer to, if any.
///
/// That holds when the newest `PLANNER_RESPONSE` invoked `ask_question` and no completed result
/// step or newer user input has been written after that call yet.
pub fn open_question(session_file: &str) -> Option<Ask> {
    let tail = tail(Path::new(session_file), TAIL_BYTES);
    open_question_in(&tail)
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    step_index: Option<u64>,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
}

#[derive(Deserialize)]
struct ToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

fn deeds_in(tail: &str) -> Vec<Deed> {
    let mut deeds = Vec::new();
    for line in tail.lines() {
        if !line.contains(r#""tool_calls""#) {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        if entry.kind != "PLANNER_RESPONSE" {
            continue;
        }
        let at = entry.created_at.as_deref().and_then(parse_timestamp).unwrap_or(0);
        for call in &entry.tool_calls {
            if let Some(deed) = tool_deed(call, at) {
                deeds.push(deed);
            }
        }
    }
    deeds
}

/// Formats one Antigravity tool call into a short Heron `Deed`, skipping UI status helpers.
fn tool_deed(call: &ToolCall, at: u64) -> Option<Deed> {
    let (tool, what) = match call.name.as_str() {
        "update_focus"
        | "update_steps"
        | "ask_question"
        | "send_message"
        | "manage_task"
        | "manage_subagents"
        | "define_subagent"
        | "list_plugin_accounts" => return None,
        "run_command" => {
            let cmd = arg_str(&call.args, "CommandLine").or_else(|| arg_str(&call.args, "toolSummary"))?;
            ("bash", first_line(&cmd))
        }
        "edit_file" => ("edit", arg_str(&call.args, "Path")?),
        "write_file" => ("write", arg_str(&call.args, "Path")?),
        "read_file" => ("read", arg_str(&call.args, "Path")?),
        "search_web" => ("web", arg_str(&call.args, "query")?),
        "invoke_subagent" => {
            let who = arg_str(&call.args, "Role").or_else(|| arg_str(&call.args, "TypeName"))?;
            ("agent", who)
        }
        "call_mcp_tool" => {
            let what = match (arg_str(&call.args, "ServerName"), arg_str(&call.args, "ToolName")) {
                (Some(server), Some(tool)) => format!("{server}:{tool}"),
                (_, Some(tool)) => tool,
                _ => return None,
            };
            ("mcp", what)
        }
        name if name.starts_with("mcp_") => {
            let what = arg_str(&call.args, "toolSummary")
                .or_else(|| arg_str(&call.args, "query"))
                .or_else(|| arg_str(&call.args, "url"))
                .unwrap_or_else(|| name.trim_start_matches("mcp_").to_owned());
            ("mcp", what)
        }
        name => {
            let what = arg_str(&call.args, "toolSummary")
                .or_else(|| arg_str(&call.args, "Path"))
                .or_else(|| arg_str(&call.args, "query"))
                .unwrap_or_else(|| name.to_owned());
            ("tool", what)
        }
    };
    let what = what.trim();
    if what.is_empty() {
        return None;
    }
    Some(Deed {
        at,
        tool: tool.to_owned(),
        what: what.to_owned(),
        took_ms: None,
    })
}

fn words_in(tail: &str) -> Words {
    let mut words = Words::default();
    let mut crossed_user = false;
    for line in tail.lines().rev() {
        let is_planner = line.contains(r#""PLANNER_RESPONSE""#);
        let is_user = line.contains(r#""USER_INPUT""#);
        if !is_planner && !is_user {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        if entry.kind == "USER_INPUT" {
            crossed_user = true;
            continue;
        }
        if entry.kind != "PLANNER_RESPONSE" {
            continue;
        }
        if words.model.is_none() {
            words.model = entry.model.filter(|model| !model.trim().is_empty());
        }
        if !crossed_user && words.thought.is_none() {
            words.thought = entry
                .thinking
                .as_deref()
                .and_then(crate::sources::omp::clean_thought)
                .or_else(|| {
                    entry
                        .tool_calls
                        .iter()
                        .find(|call| call.name == "update_focus")
                        .and_then(|call| arg_str(&call.args, "focus"))
                        .and_then(|focus| crate::sources::omp::clean_thought(&focus))
                });
        }
        if let Some(text) = entry.content.filter(|text| !text.trim().is_empty()) {
            words.said = Some(text);
            break;
        }
    }
    words
}

fn is_active_step_status(status: &str) -> bool {
    matches!(status, "RUNNING" | "WAITING" | "PENDING" | "QUEUED" | "GENERATING")
}

fn open_question_in(tail: &str) -> Option<Ask> {
    let mut post_steps: Vec<(Option<u64>, String)> = Vec::new();
    for line in tail.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        match entry.kind.as_str() {
            "USER_INPUT" => return None,
            "PLANNER_RESPONSE" => {
                let (position, call) = entry
                    .tool_calls
                    .iter()
                    .enumerate()
                    .find(|(_, call)| call.name == "ask_question")?;
                // Match the specific result step for `ask_question` by `step_index` when present
                // (immune to parallel/backgrounded sibling calls and out-of-order logging),
                // falling back to chronological position when `step_index` is absent.
                post_steps.reverse();
                let result_status = if let Some(planner_idx) = entry.step_index {
                    let target_idx = planner_idx.saturating_add(1 + position as u64);
                    // Search newest-first (`rfind`) so an appended DONE supersedes an earlier RUNNING
                    // entry logged for the same `step_index`.
                    post_steps
                        .iter()
                        .rfind(|(idx, _)| *idx == Some(target_idx))
                        .map(|(_, status)| status.as_str())
                } else {
                    post_steps.get(position).map(|(_, status)| status.as_str())
                };
                if let Some(status) = result_status
                    && !is_active_step_status(status)
                {
                    return None;
                }
                let html = ask_question_form(&call.args)?;
                let at = entry.created_at.as_deref().and_then(parse_timestamp).unwrap_or(0);
                return Some(Ask {
                    id: None,
                    at,
                    prompt: Prompt::Form { html },
                });
            }
            // Collect all post-planner tool result steps (`GENERIC`, legacy `ASK_QUESTION`, etc.).
            _ => post_steps.push((entry.step_index, entry.status)),
        }
    }
    None
}

/// Converts Antigravity's `ask_question` arguments (`questions`: JSON array of `{question,
/// options, is_multi_select}`) into Heron's form HTML.
fn ask_question_form(args: &Value) -> Option<String> {
    let raw = args.get("questions")?;
    let parsed: Value = match raw {
        Value::String(text) => serde_json::from_str(text).ok()?,
        other => other.clone(),
    };
    let items = parsed.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut asked = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let prompt = item.get("question").and_then(Value::as_str)?;
        let choices = item
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|opt| {
                let label = opt.as_str()?;
                Some(Choice {
                    label: label.to_owned(),
                    about: None,
                })
            })
            .collect();
        asked.push(Question {
            name: format!("q{}", at + 1),
            asked: prompt.to_owned(),
            choices,
            multi: item.get("is_multi_select").and_then(Value::as_bool).unwrap_or(false),
            recommended: None,
            secret: false,
        });
    }
    Some(questions::form(&asked))
}

/// Reads an argument field from Antigravity's `tool_calls[].args`, where values are stored as
/// JSON-encoded strings (e.g. `"\"/home/user/file\""`).
fn arg_str(args: &Value, key: &str) -> Option<String> {
    let value = args.get(key)?;
    let raw = value.as_str()?;
    let decoded = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_owned());
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Extracts the first `file://` path from Antigravity's `workspace_uris` JSON array and
/// percent-decodes spaces and other escaped bytes.
pub(crate) fn first_workspace_folder(uris_json: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(uris_json).ok()?;
    let raw = uris.iter().find_map(|uri| uri.strip_prefix("file://"))?;
    let decoded = percent_decode(raw);
    (!decoded.is_empty()).then_some(decoded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parses both RFC 3339 (`2026-12-01T11:19:40Z`) and Go/SQLite UTC timestamps
/// (`2026-12-01 14:34:53.911718548+00:00`) into Unix seconds.
pub(crate) fn parse_timestamp(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if let Ok(time) = humantime::parse_rfc3339_weak(raw) {
        return time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
    }
    if raw.len() >= 16 {
        let split = raw.len() - 6;
        if !raw.is_char_boundary(split) {
            return None;
        }
        let (base, offset) = raw.split_at(split);
        let bytes = offset.as_bytes();
        let sign: i64 = match bytes[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        if bytes[3] == b':'
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && bytes[4].is_ascii_digit()
            && bytes[5].is_ascii_digit()
        {
            let hours = i64::from((bytes[1] - b'0') * 10 + (bytes[2] - b'0'));
            let minutes = i64::from((bytes[4] - b'0') * 10 + (bytes[5] - b'0'));
            if hours <= 23 && minutes <= 59 {
                let utc = humantime::parse_rfc3339_weak(&format!("{base}Z")).ok()?;
                let secs = i64::try_from(utc.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
                let adjusted = secs - sign * (hours * 3600 + minutes * 60);
                return u64::try_from(adjusted).ok();
            }
        }
    }
    None
}

/// Current Unix timestamp in seconds.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The last `bytes` of a file as text, from the first whole line on: of a plain file only, and
/// no more than `bytes` however much is written to it meanwhile (as `omp::tail`).
fn tail(path: &Path, bytes: u64) -> String {
    let Some((mut file, size)) = open_plain(path, true) else {
        return String::new();
    };
    let from = size.saturating_sub(bytes);
    let mut buf = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err() || file.take(bytes).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let start = match from {
        0 => 0,
        _ => buf
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(buf.len(), |at| at + 1),
    };
    String::from_utf8_lossy(&buf[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = heron_core::test_tmp().join(format!("heron-antigravity-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_sqlite_and_rfc3339_timestamps() {
        let z = parse_timestamp("2026-12-01T14:34:53Z").unwrap();
        let plus_zero = parse_timestamp("2026-12-01 14:34:53.911718548+00:00").unwrap();
        let pst = parse_timestamp("2026-12-01 06:34:53-08:00").unwrap();
        assert_eq!(z, plus_zero);
        assert_eq!(z, pst);
        assert_eq!(parse_timestamp("0001-01-01 00:00:00+00:00"), None);
    }

    #[test]
    fn decodes_workspace_file_uris_with_spaces() {
        assert_eq!(
            first_workspace_folder(r#"["file:///home/u/Projects/my%20project","file:///tmp"]"#).as_deref(),
            Some("/home/u/Projects/my project")
        );
        assert_eq!(first_workspace_folder("[]"), None);
    }

    #[test]
    fn recognizes_antigravity_transcript_paths_only() {
        assert!(is_transcript(
            "/home/u/.gemini/antigravity/brain/abc/.system_generated/logs/transcript.jsonl"
        ));
        assert!(!is_transcript("/home/u/.omp/agent/sessions/-chat/2026_01.jsonl"));
        assert!(!is_transcript("/home/u/.claude/projects/-w/abc.jsonl"));
    }

    #[test]
    fn reads_running_and_recent_desktop_conversations_but_skips_old_cli_and_subagents() {
        let base = temp_dir("db");
        let db = Connection::open(base.join("conversation_summaries.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL,
                workspace_uris TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                not_fully_idle INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0
            );",
        )
        .unwrap();
        let now = parse_timestamp("2026-12-01T15:00:00Z").unwrap();
        db.execute_batch(
            "INSERT INTO conversation_summaries VALUES
                ('live-1', 'Working Chat', '2026-12-01 14:59:50.123+00:00', '[\"file:///home/u/Projects/heron\"]', 'CASCADE_RUN_STATUS_RUNNING', '', '', 0, 1, 0),
                ('recent-1', 'Recent Idle', '2026-12-01 14:15:00+00:00', '[\"file:///home/u/Projects/my%20project\"]', 'CASCADE_RUN_STATUS_IDLE', '', '', 0, 0, 0),
                ('old-1', 'Ancient Chat', '2026-11-20 10:00:00+00:00', '[\"file:///home/u/Projects/heron\"]', 'CASCADE_RUN_STATUS_IDLE', '', '', 0, 0, 0),
                ('cli-1', 'CLI Chat', '2026-12-01 14:59:00+00:00', '[\"file:///tmp\"]', 'CASCADE_RUN_STATUS_RUNNING', 'CORTEX_TRAJECTORY_SOURCE_CLI', '', 0, 1, 0),
                ('sub-1', 'Subagent', '2026-12-01 14:59:55+00:00', '[\"file:///home/u/Projects/heron\"]', 'CASCADE_RUN_STATUS_RUNNING', '', 'live-1', 1, 1, 0),
                ('dead-1', 'Killed Chat', '2026-12-01 14:59:55+00:00', '[\"file:///home/u/Projects/heron\"]', 'CASCADE_RUN_STATUS_RUNNING', '', '', 0, 1, 1);",
        )
        .unwrap();
        drop(db);

        let transcript = base.join("brain/live-1/.system_generated/logs/transcript.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "").unwrap();

        let convs = conversations_in(&base, now).unwrap();
        assert_eq!(convs.len(), 2);
        assert_eq!(convs[0].id, "live-1");
        assert!(convs[0].active);
        assert_eq!(convs[0].folder.as_deref(), Some("/home/u/Projects/heron"));
        assert_eq!(convs[0].session_file.as_deref(), Some(transcript.to_str().unwrap()));

        assert_eq!(convs[1].id, "recent-1");
        assert!(!convs[1].active);
        assert_eq!(convs[1].folder.as_deref(), Some("/home/u/Projects/my project"));
        assert_eq!(convs[1].session_file, None);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reads_deeds_model_and_last_words_from_transcript() {
        let dir = temp_dir("transcript");
        let file = dir.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T14:00:00Z","content":"hi"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:01Z","model":"gemini-4-neon-xhigh","tool_calls":[{"name":"update_focus","args":{"focus":"\"Checking\""}},{"name":"read_file","args":{"Path":"\"/home/u/Projects/heron/Cargo.toml\""}},{"name":"run_command","args":{"CommandLine":"\"cargo test\\n--quiet\""}}]}"#,
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:10Z","model":"gemini-4-neon-xhigh","content":"All 459 tests pass."}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:20Z","model":"gemini-4-carbon-high","thinking":"Wiring the read-only transcript parser now.","tool_calls":[{"name":"edit_file","args":{"Path":"\"/home/u/Projects/heron/dashboard/src/sight.rs\""}}]}"#,
        ];
        fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

        let deeds = latest(file.to_str().unwrap(), 10);
        assert_eq!(deeds.len(), 3);
        assert_eq!(
            (deeds[0].tool.as_str(), deeds[0].what.as_str()),
            ("read", "/home/u/Projects/heron/Cargo.toml")
        );
        assert_eq!((deeds[1].tool.as_str(), deeds[1].what.as_str()), ("bash", "cargo test"));
        assert_eq!(
            (deeds[2].tool.as_str(), deeds[2].what.as_str()),
            ("edit", "/home/u/Projects/heron/dashboard/src/sight.rs")
        );

        let words = last_words(file.to_str().unwrap());
        assert_eq!(words.model.as_deref(), Some("gemini-4-carbon-high"));
        assert_eq!(words.said.as_deref(), Some("All 459 tests pass."));
        assert_eq!(
            words.thought.as_deref(),
            Some("Wiring the read-only transcript parser now.")
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detects_open_ask_question_until_result_arrives() {
        let dir = temp_dir("ask");
        let file = dir.join("transcript.jsonl");
        let ask = r#"{"step_index":5,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:10:00Z","model":"gemini-4-neon-high","tool_calls":[{"name":"ask_question","args":{"questions":"[{\"question\":\"Ship it?\",\"options\":[\"Yes\",\"No\"],\"is_multi_select\":false}]"}}]}"#;
        let running = r#"{"step_index":6,"type":"GENERIC","status":"RUNNING","created_at":"2026-12-01T14:10:01Z"}"#;
        let answered = r#"{"step_index":6,"type":"GENERIC","status":"DONE","created_at":"2026-12-01T14:10:30Z","content":"A1: Yes"}"#;

        fs::write(&file, format!("{ask}\n{running}\n")).unwrap();
        let open = open_question(file.to_str().unwrap()).unwrap();
        assert_eq!(open.id, None);
        assert_eq!(open.at, parse_timestamp("2026-12-01T14:10:00Z").unwrap());
        let Prompt::Form { html } = open.prompt else {
            panic!("expected form prompt");
        };
        assert!(html.contains("<legend>Ship it?</legend>"));
        assert!(html.contains("Yes"));

        fs::write(&file, format!("{ask}\n{answered}\n")).unwrap();
        assert!(open_question(file.to_str().unwrap()).is_none());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_timestamp_rejects_non_ascii_and_negative_offsets_without_panicking() {
        assert_eq!(parse_timestamp("01234567890éééx"), None);
        assert_eq!(parse_timestamp("2026-12-01 ————x"), None);
        assert_eq!(parse_timestamp("2026-12-01 12:00:00+-5:-9"), None);
        assert_eq!(parse_timestamp("2026-12-01 12:00:00+24:00"), None);
    }

    #[test]
    fn words_in_does_not_leak_thought_across_user_turn_boundary() {
        let lines = [
            r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","content":"turn 1"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-xhigh","thinking":"Turn 1 old conclusion.","content":"Finished turn 1."}"#,
            r#"{"step_index":2,"type":"USER_INPUT","status":"DONE","content":"turn 2"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-carbon-high","tool_calls":[{"name":"read_file","args":{"Path":"\"/tmp/a\""}}]}"#,
        ];
        let words = words_in(&lines.join("\n"));
        assert_eq!(words.model.as_deref(), Some("gemini-4-carbon-high"));
        assert_eq!(words.said.as_deref(), Some("Finished turn 1."));
        assert_eq!(words.thought, None);
    }

    #[test]
    fn open_question_handles_parallel_background_out_of_order_and_legacy_steps() {
        let ask_args =
            r#"{"questions":"[{\"question\":\"Continue?\",\"options\":[\"Yes\",\"No\"],\"is_multi_select\":false}]"}"#;
        // Case 1: backgrounded run_command (pos 0, still RUNNING) + answered ask_question (pos 1, DONE).
        let bg_then_answered = format!(
            concat!(
                r#"{{"step_index":10,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:00Z","tool_calls":[{{"name":"run_command","args":{{}}}},{{"name":"ask_question","args":{args}}}]}}"#,
                "\n",
                r#"{{"step_index":11,"type":"GENERIC","status":"RUNNING"}}"#,
                "\n",
                r#"{{"step_index":12,"type":"GENERIC","status":"DONE","content":"A1: Yes"}}"#,
            ),
            args = ask_args
        );
        assert!(open_question_in(&bg_then_answered).is_none());

        // Case 2: ask_question (pos 0, RUNNING) + fast sibling tool (pos 1, DONE logged first out-of-order).
        let ask_running_sibling_done = format!(
            concat!(
                r#"{{"step_index":20,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:00Z","tool_calls":[{{"name":"ask_question","args":{args}}},{{"name":"update_focus","args":{{}}}}]}}"#,
                "\n",
                r#"{{"step_index":22,"type":"GENERIC","status":"DONE"}}"#,
                "\n",
                r#"{{"step_index":21,"type":"GENERIC","status":"RUNNING"}}"#,
            ),
            args = ask_args
        );
        assert!(open_question_in(&ask_running_sibling_done).is_some());

        // Case 3: legacy ASK_QUESTION result step marks the question answered.
        let legacy_answered = format!(
            concat!(
                r#"{{"step_index":30,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:00Z","tool_calls":[{{"name":"ask_question","args":{args}}}]}}"#,
                "\n",
                r#"{{"step_index":31,"type":"ASK_QUESTION","status":"DONE"}}"#,
            ),
            args = ask_args
        );
        assert!(open_question_in(&legacy_answered).is_none());

        // Case 4: append-only transcript logs RUNNING then DONE for the same step_index.
        let appended_done = format!(
            concat!(
                r#"{{"step_index":40,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:00Z","tool_calls":[{{"name":"ask_question","args":{args}}}]}}"#,
                "\n",
                r#"{{"step_index":41,"type":"GENERIC","status":"RUNNING"}}"#,
                "\n",
                r#"{{"step_index":41,"type":"GENERIC","status":"DONE","content":"A1: Yes"}}"#,
            ),
            args = ask_args
        );
        assert!(open_question_in(&appended_done).is_none());
    }

    #[test]
    fn changed_files_extracts_edits_and_skips_artifacts() {
        let lines = [
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"edit_file","args":{"Path":"\"/home/u/Projects/heron/dashboard/src/studio.rs\""}},{"name":"write_file","args":{"Path":"\"/home/u/.gemini/antigravity/brain/abc/plan.md\"","ArtifactMetadata":{"UserFacing":true}}},{"name":"write_file","args":{"Path":"\"/home/u/Projects/heron/dashboard/src/new.rs\""}}]}"#,
        ];
        assert_eq!(
            changed_files_in(&lines.join("\n")),
            vec![
                "/home/u/Projects/heron/dashboard/src/studio.rs",
                "/home/u/Projects/heron/dashboard/src/new.rs",
            ]
        );
    }

    #[test]
    fn closed_wal_db_is_read_without_creating_sidecar_files() {
        let base = temp_dir("closed-wal");
        let db_path = base.join("conversation_summaries.db");
        let db = Connection::open(&db_path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL,
                workspace_uris TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                not_fully_idle INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO conversation_summaries VALUES
                ('wal-live-1', 'Closed WAL Live', '2026-12-01 14:59:50+00:00', '[\"file:///home/u/Projects/heron\"]', 'CASCADE_RUN_STATUS_RUNNING', '', '', 0, 1, 0);",
        )
        .unwrap();
        drop(db);
        // Ensure clean closed WAL state (no -wal/-shm sidecars on disk).
        let wal = base.join("conversation_summaries.db-wal");
        let shm = base.join("conversation_summaries.db-shm");
        let _ = fs::remove_file(&wal);
        let _ = fs::remove_file(&shm);

        let now = parse_timestamp("2026-12-01T15:00:00Z").unwrap();
        let convs = conversations_in(&base, now).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].id, "wal-live-1");
        assert!(!wal.exists(), "must not create -wal sidecar on closed WAL DB");
        assert!(!shm.exists(), "must not create -shm sidecar on closed WAL DB");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn only_the_end_of_a_plain_transcript_is_read_and_a_pipe_is_not_waited_on() {
        let base = heron_core::test_tmp().join(format!("heron-ag-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let file = base.join("transcript.jsonl");
        fs::write(&file, "first\nsecond\nthird\n").unwrap();
        assert_eq!(tail(&file, 8), "third\n");
        assert_eq!(tail(Path::new("/dev/zero"), TAIL_BYTES), "");
        let link = base.join("link.jsonl");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(tail(&link, 8), "third\n");
        let pipe = base.join("pipe.jsonl");
        crate::sources::tests::pipe_at(&pipe);
        assert_eq!(crate::sources::tests::promptly(move || tail(&pipe, TAIL_BYTES)), "");
        fs::remove_dir_all(&base).unwrap();
    }
}
