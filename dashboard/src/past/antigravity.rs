//! Antigravity's local session transcripts (`~/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl`
//! and `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`), line by line.
//!
//! Strictly read-only on local files: never touches credentials or calls Google's servers.
//! Each `PLANNER_RESPONSE` records uncached `input_tokens`, `cache_read_tokens`, `output_tokens`,
//! `model`, and `created_at`. Conversation titles, workspace folders, subagent parent links, and
//! idle completion status are read from `conversation_summaries.db` using the safe WAL-aware
//! read-only helper in `sources::antigravity`.

use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Asker, Call, Event, MOST_TOKENS, Spend, Tokens, iso_ms};
use crate::sources::antigravity as live;

/// Provider name recorded in Heron's Usage index for all Antigravity sessions, keeping
/// Antigravity subscription usage separate from per-use `google` API and `anthropic` Claude Max.
pub(super) const PROVIDER: &str = "antigravity";

#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(default)]
    step_index: Option<u64>,
    #[serde(rename = "type", default, borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    status: Cow<'a, str>,
    #[serde(default, borrow)]
    created_at: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    thinking: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    error: Option<Cow<'a, str>>,
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
    #[serde(default)]
    cache_read_tokens: i64,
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

/// Metadata synced from Antigravity's `conversation_summaries.db` for one conversation.
#[derive(Clone, Debug, Default)]
pub(super) struct Meta {
    pub title: Option<String>,
    pub folder: Option<String>,
    pub parent_id: Option<String>,
    pub agent_name: Option<String>,
    pub ended_normally: bool,
}

/// Extracts the conversation UUID from `…/brain/<id>/.system_generated/logs/transcript.jsonl`.
pub(super) fn id_of(path: &Path) -> Option<String> {
    let logs = path.parent()?;
    let sys = logs.parent()?;
    let conv = sys.parent()?;
    conv.file_name().and_then(|n| n.to_str()).map(str::to_owned)
}

/// Whether `path` belongs to Antigravity CLI (`~/.gemini/antigravity-cli/…`), which can be
/// resumed via the unmodified `agy --resume <id>` command.
pub(super) fn is_cli_session(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "antigravity-cli")
}

/// Resolves a parent conversation's transcript path inside the same Antigravity data directory.
pub(super) fn transcript_in(base: &Path, id: &str) -> PathBuf {
    base.join("brain")
        .join(id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Reads conversation metadata (titles, workspace folders, subagent parent links, idle status)
/// from `<base>/conversation_summaries.db` strictly read-only.
pub(super) fn read_metadata(base: &Path) -> Result<HashMap<String, Meta>> {
    let db_path = base.join("conversation_summaries.db");
    if !db_path.is_file() {
        return Ok(HashMap::new());
    }
    let store = live::open_summaries_db(&db_path)?;
    let mut stmt = store.prepare(
        "SELECT conversation_id, title, workspace_uris, parent_conversation_id, agent_name,
                status, not_fully_idle, killed
         FROM conversation_summaries",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, i64>(7)?,
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (id, title, uris, parent_id, agent_name, status, not_fully_idle, killed) = row?;
        let title = title.trim();
        let parent_id = parent_id.trim();
        let agent_name = agent_name.trim();
        map.insert(
            id,
            Meta {
                title: (!title.is_empty()).then(|| title.to_owned()),
                folder: live::first_workspace_folder(&uris),
                parent_id: (!parent_id.is_empty()).then(|| parent_id.to_owned()),
                agent_name: (!agent_name.is_empty()).then(|| agent_name.to_owned()),
                ended_normally: status == "CASCADE_RUN_STATUS_IDLE" && not_fully_idle == 0 && killed == 0,
            },
        );
    }
    Ok(map)
}

/// What one line of an Antigravity `transcript.jsonl` says, added to `out`.
/// Returns the line's timestamp in Unix milliseconds.
pub(super) fn events<'a>(line: &'a [u8], out: &mut Vec<Event<'a>>) -> Option<i64> {
    let entry: Entry<'a> = serde_json::from_slice(line).ok()?;
    let at = entry.created_at.as_deref().and_then(timestamp_ms);
    let stamp = at.unwrap_or(0);

    match entry.kind.as_ref() {
        "USER_INPUT" => {
            if let Some(content) = entry.content {
                let cleaned = extract_user_request(&content);
                if !cleaned.is_empty() {
                    out.push(Event::Asked {
                        by: Asker::You,
                        text: Cow::Owned(cleaned.to_owned()),
                    });
                }
            }
        }
        "PLANNER_RESPONSE" => {
            if let Some(thought) = entry.thinking
                && !thought.trim().is_empty()
            {
                out.push(Event::Thought(thought));
            }
            if let Some(text) = entry.content
                && !text.trim().is_empty()
            {
                out.push(Event::Said(text));
            }
            if let Some(err) = entry.error
                && !err.trim().is_empty()
            {
                out.push(Event::Failed(err.into_owned()));
            }
            for (pos, call) in entry.tool_calls.into_iter().enumerate() {
                if call.name.is_empty() {
                    continue;
                }
                let id = match entry.step_index {
                    Some(idx) => format!("s{}", idx.saturating_add(1 + pos as u64)),
                    None => format!("c{pos}"),
                };
                out.push(Event::Call {
                    id: Cow::Owned(id),
                    name: Cow::Owned(call.name),
                    arguments: unwrap_args(call.args),
                });
            }

            let model_name = entry.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
            let tokens = Tokens {
                input: entry.input_tokens.clamp(0, MOST_TOKENS),
                output: entry.output_tokens.clamp(0, MOST_TOKENS),
                reasoning: 0,
                cache_read: entry.cache_read_tokens.clamp(0, MOST_TOKENS),
                cache_write: 0,
                write_1h: 0,
            };
            if tokens.total() > 0 {
                let model = model_name.unwrap_or("unknown");
                let context = (tokens.input + tokens.cache_read).max(0) as u64;
                if context > 0 {
                    out.push(Event::Context(context));
                }
                out.push(Event::Spend(Spend::by_table(
                    stamp,
                    PROVIDER,
                    model,
                    Call::Message,
                    tokens,
                )));
            }
        }
        "CHECKPOINT" => {
            out.push(Event::Compacted);
            let tokens = Tokens {
                input: entry.input_tokens.clamp(0, MOST_TOKENS),
                output: entry.output_tokens.clamp(0, MOST_TOKENS),
                reasoning: 0,
                cache_read: entry.cache_read_tokens.clamp(0, MOST_TOKENS),
                cache_write: 0,
                write_1h: 0,
            };
            if tokens.total() > 0 {
                let model = entry
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .unwrap_or("compaction");
                out.push(Event::Spend(Spend::by_table(
                    stamp,
                    PROVIDER,
                    model,
                    Call::Side,
                    tokens,
                )));
            }
        }
        "ERROR_MESSAGE" => {
            let msg = entry
                .error
                .or(entry.content)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if let Some(msg) = msg {
                out.push(Event::Failed(msg));
            }
        }
        "SYSTEM_MESSAGE" | "CONVERSATION_HISTORY" => {}
        _ => {
            // Tool result steps (`GENERIC`, legacy `ASK_QUESTION`, `RUN_COMMAND`, `VIEW_FILE`, etc.).
            if let Some(idx) = entry.step_index {
                let ok = entry.status != "ERROR"
                    && entry.status != "INVALID"
                    && entry.error.as_deref().is_none_or(|e| e.trim().is_empty());
                let mut output = Vec::new();
                if let Some(text) = entry.content
                    && !text.trim().is_empty()
                {
                    output.push(text);
                }
                if let Some(err) = entry.error
                    && !err.trim().is_empty()
                {
                    output.push(err);
                }
                out.push(Event::Result {
                    id: Cow::Owned(format!("s{idx}")),
                    ok,
                    output,
                    agents: Vec::new(),
                });
            }
        }
    }

    at
}

fn timestamp_ms(raw: &str) -> Option<i64> {
    iso_ms(raw).or_else(|| live::parse_timestamp(raw).map(|secs| (secs as i64) * 1000))
}

/// Strips Antigravity's `<USER_REQUEST>...</USER_REQUEST>` wrapper and `<ADDITIONAL_METADATA>`
/// trailer so the History list shows the user's actual prompt.
fn extract_user_request(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after) = trimmed.strip_prefix("<USER_REQUEST>")
        && let Some(end) = after.find("</USER_REQUEST>")
    {
        return after[..end].trim();
    }
    if let Some(start) = trimmed.find("<USER_REQUEST>") {
        let after = &trimmed[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim();
        }
    }
    if let Some(meta) = trimmed.find("<ADDITIONAL_METADATA>") {
        return trimmed[..meta].trim();
    }
    trimmed
}

/// Unwraps JSON-encoded string values inside Antigravity's `tool_calls[].args` object so
/// timeline summaries and unfolded JSON display clean paths and commands instead of escaped quotes.
fn unwrap_args(args: Value) -> Value {
    let Value::Object(map) = args else {
        return args;
    };
    let mut clean = Map::with_capacity(map.len());
    for (key, value) in map {
        let decoded = match value {
            Value::String(ref text) => serde_json::from_str::<Value>(text).unwrap_or(value),
            other => other,
        };
        clean.insert(key, decoded);
    }
    Value::Object(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::past::Priced;

    #[test]
    fn parses_user_request_planner_tokens_calls_checkpoint_and_results() {
        let mut out = Vec::new();
        let user = br#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T11:19:40Z","content":"<USER_REQUEST>\nTrack usage in Heron\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}"#;
        assert!(events(user, &mut out).is_some());
        assert!(matches!(
            &out[..],
            [Event::Asked { by: Asker::You, text }] if text == "Track usage in Heron"
        ));

        out.clear();
        let planner = br#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T11:19:45Z","model":"gemini-4-neon-xhigh","input_tokens":10000,"cache_read_tokens":50000,"output_tokens":500,"thinking":"Inspecting files.","content":"Checking now.","tool_calls":[{"name":"read_file","args":{"Path":"\"/home/u/Projects/heron/Cargo.toml\""}}]}"#;
        let at = events(planner, &mut out).unwrap();
        assert!(at > 0);
        // Content steps must come before Spend so `Timeline` attaches usage to the first step.
        assert!(matches!(out.first(), Some(Event::Thought(_))));
        assert!(matches!(out.last(), Some(Event::Spend(_))));
        assert!(out.iter().any(|e| matches!(
            e,
            Event::Spend(s)
                if s.provider == "antigravity"
                    && s.model == "gemini-4-neon-xhigh"
                    && s.tokens.input == 10_000
                    && s.tokens.cache_read == 50_000
                    && s.tokens.output == 500
                    && s.priced == Priced::Table
                    && s.cost.is_some()
        )));
        assert!(out.iter().any(|e| matches!(e, Event::Context(60_000))));
        assert!(out.iter().any(|e| matches!(
            e,
            Event::Call { id, name, arguments }
                if id == "s2"
                    && name == "read_file"
                    && arguments.get("Path").and_then(Value::as_str) == Some("/home/u/Projects/heron/Cargo.toml")
        )));

        out.clear();
        let res =
            br#"{"step_index":2,"type":"GENERIC","status":"DONE","created_at":"2026-12-01T11:19:46Z","content":"ok"}"#;
        events(res, &mut out);
        assert!(matches!(&out[..], [Event::Result { id, ok: true, .. }] if id == "s2"));

        out.clear();
        let cp = br#"{"step_index":3,"type":"CHECKPOINT","status":"DONE","created_at":"2026-12-01T11:25:00Z","input_tokens":4000,"cache_read_tokens":100000,"output_tokens":1200}"#;
        events(cp, &mut out);
        assert!(out.iter().any(|e| matches!(e, Event::Compacted)));
        assert!(
            out.iter()
                .any(|e| matches!(e, Event::Spend(s) if s.call == Call::Side && s.tokens.input == 4000))
        );
    }

    #[test]
    fn extracts_id_and_cli_detection_from_transcript_path() {
        let desktop = Path::new("/home/u/.gemini/antigravity/brain/abc-123/.system_generated/logs/transcript.jsonl");
        let cli = Path::new("/home/u/.gemini/antigravity-cli/brain/def-456/.system_generated/logs/transcript.jsonl");
        assert_eq!(id_of(desktop).as_deref(), Some("abc-123"));
        assert_eq!(id_of(cli).as_deref(), Some("def-456"));
        assert!(!is_cli_session(desktop));
        assert!(is_cli_session(cli));
    }
}
