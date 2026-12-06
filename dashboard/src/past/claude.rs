//! Claude Code's session files, line by line.
//!
//! `~/.claude/projects/<folder>/<session id>.jsonl` holds a session; its helpers are in
//! `<session id>/subagents/agent-<id>.jsonl`, each with an `agent-<id>.meta.json` beside it
//! (the helper's type and task). Each line names its folder (`cwd`). An assistant message is
//! written once per content block, each line with the whole request's usage: a request is
//! counted once, by `message.id` and `requestId`. Claude Code writes no cost per request,
//! but its own total for the session (`cost-state`) as it exits. A session continued under a
//! new id (`continued-in`) starts its new file with a copy of the old one's lines, requests
//! and their times included, and the new file's total includes the old one's.

use std::{
    borrow::Cow,
    io::Read,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use super::{Asker, Call, Ending, Event, Spend, Tokens, iso_ms, open_plain, token_count};

/// The provider of every model Claude Code runs.
const PROVIDER: &str = "anthropic";
/// The most a helper's `.meta.json` is read of: it holds its type and a few words of its task.
const MOST_META: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(default, rename = "isSidechain")]
    sidechain: bool,
    #[serde(default, rename = "isMeta")]
    meta: bool,
    #[serde(default, rename = "isApiErrorMessage")]
    api_error: bool,
    #[serde(default, rename = "requestId", borrow)]
    request_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    message: Option<Message<'a>>,
    #[serde(default)]
    origin: Option<Origin>,
    #[serde(default, borrow)]
    subtype: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default, rename = "aiTitle")]
    ai_title: Option<String>,
    #[serde(default, rename = "customTitle")]
    custom_title: Option<String>,
    #[serde(default, rename = "totalCostUSD")]
    total_cost: Option<f64>,
}

#[derive(Deserialize)]
struct Origin {
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default, borrow)]
    stop_reason: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    thinking: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    input: Option<&'a RawValue>,
    #[serde(default, borrow)]
    tool_use_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default)]
    is_error: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Usage {
    input_tokens: f64,
    output_tokens: f64,
    cache_read_input_tokens: f64,
    cache_creation_input_tokens: f64,
    cache_creation: Option<CacheCreation>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CacheCreation {
    ephemeral_1h_input_tokens: f64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OutputDetails {
    thinking_tokens: f64,
}

/// What a helper's `.meta.json` says of it.
#[derive(Deserialize, Default)]
pub(super) struct Meta {
    #[serde(default, rename = "agentType")]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// The session file a helper's file belongs to: `<folder>/<id>/subagents/…/agent-x.jsonl`
/// belongs to `<folder>/<id>.jsonl`.
pub(super) fn parent_of(helper: &Path) -> Option<PathBuf> {
    let subagents = helper
        .ancestors()
        .find(|folder| folder.file_name().is_some_and(|name| name == "subagents"))?;
    let session = subagents.parent()?;
    Some(session.with_extension("jsonl"))
}

/// What a helper's `.meta.json` beside its file says, if there is one. One that is not a
/// plain file of at most `MOST_META` bytes says nothing: a pipe there never answers, and a
/// link to `/dev/zero` never ends.
pub(super) fn meta_of(helper: &Path) -> Meta {
    let read = || {
        let (file, _) = open_plain(&helper.with_extension("meta.json"), MOST_META).ok()?;
        let mut json = Vec::new();
        file.take(MOST_META).read_to_end(&mut json).ok()?;
        serde_json::from_slice(&json).ok()
    };
    read().unwrap_or_default()
}

/// What `line` says, added to `out`. Returns the line's time (Unix milliseconds).
pub(super) fn events<'a>(line: &'a [u8], out: &mut Vec<Event<'a>>) -> Option<i64> {
    let entry: Entry<'a> = serde_json::from_slice(line).ok()?;
    let at = entry.timestamp.as_deref().and_then(iso_ms);
    if let Some(folder) = entry.cwd.filter(|folder| !folder.is_empty()) {
        out.push(Event::Folder(folder));
    }
    match &*entry.kind {
        "assistant" => {
            let message = entry.message?;
            for block in blocks(message.content) {
                match &*block.kind {
                    "thinking" => {
                        if let Some(thinking) = block.thinking.filter(|text| !text.trim().is_empty()) {
                            out.push(Event::Thought(thinking));
                        }
                    }
                    "text" => match block.text.filter(|text| !text.trim().is_empty()) {
                        Some(text) if entry.api_error => out.push(Event::Failed(text.into_owned())),
                        Some(text) => out.push(Event::Said(text)),
                        None => {}
                    },
                    "tool_use" => {
                        let arguments = block.input.and_then(|raw| serde_json::from_str(raw.get()).ok());
                        out.push(Event::Call {
                            id: block.id.unwrap_or_default(),
                            name: block.name.unwrap_or_default(),
                            arguments: arguments.unwrap_or(Value::Null),
                        });
                    }
                    _ => {}
                }
            }
            let model = message.model.as_deref().unwrap_or("");
            if let Some(usage) = message.usage.filter(|_| !model.is_empty() && model != "<synthetic>") {
                let request = format!(
                    "{}:{}",
                    message.id.as_deref().unwrap_or(""),
                    entry.request_id.as_deref().unwrap_or("")
                );
                let tokens = Tokens {
                    input: token_count(usage.input_tokens),
                    output: token_count(usage.output_tokens),
                    reasoning: token_count(
                        usage
                            .output_tokens_details
                            .map_or(0.0, |details| details.thinking_tokens),
                    ),
                    cache_read: token_count(usage.cache_read_input_tokens),
                    cache_write: token_count(usage.cache_creation_input_tokens),
                    write_1h: token_count(
                        usage
                            .cache_creation
                            .map_or(0.0, |cache| cache.ephemeral_1h_input_tokens),
                    ),
                };
                out.push(Event::Context(
                    (tokens.input + tokens.cache_read + tokens.cache_write) as u64,
                ));
                let mut spend = Spend::by_table(at.unwrap_or(0), PROVIDER, model, Call::Message, tokens);
                spend.request = Some(request);
                out.push(Event::Spend(spend));
            }
            // A helper is done when it ends its turn: it reports and is not spoken to again.
            if entry.sidechain && message.stop_reason.as_deref() == Some("end_turn") {
                out.push(Event::Exit(Ending::Normally));
            }
        }
        "user" => {
            let message = entry.message?;
            let content = message.content?;
            if let Ok(text) = serde_json::from_str::<Cow<str>>(content.get()) {
                prompt(&entry.origin, entry.meta, entry.sidechain, text, out);
                return at;
            }
            let mut texts = Vec::new();
            for block in blocks(Some(content)) {
                match &*block.kind {
                    "tool_result" => out.push(Event::Result {
                        id: block.tool_use_id.unwrap_or_default(),
                        ok: !block.is_error.unwrap_or(false),
                        output: result_text(block.content),
                        agents: Vec::new(),
                    }),
                    "text" => texts.extend(block.text),
                    _ => {}
                }
            }
            if !texts.is_empty() {
                let text = match texts.len() {
                    1 => texts.remove(0),
                    _ => Cow::Owned(texts.join("\n\n")),
                };
                prompt(&entry.origin, entry.meta, entry.sidechain, text, out);
            }
        }
        "ai-title" => {
            if let Some(text) = entry.ai_title.filter(|text| !text.trim().is_empty()) {
                out.push(Event::Title {
                    text: text.trim().to_owned(),
                    strong: false,
                });
            }
        }
        "custom-title" => {
            if let Some(text) = entry.custom_title.filter(|text| !text.trim().is_empty()) {
                out.push(Event::Title {
                    text: text.trim().to_owned(),
                    strong: true,
                });
            }
        }
        "system" => match entry.subtype.as_deref() {
            Some("away_summary") => {
                if let Some(text) = entry
                    .content
                    .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
                {
                    out.push(Event::Recap(text));
                }
            }
            Some("compact_boundary") => out.push(Event::Compacted),
            _ => {}
        },
        "cost-state" => {
            if let Some(total) = entry.total_cost {
                out.push(Event::CostTotal(total));
            }
            out.push(Event::Exit(Ending::Normally));
        }
        _ => {}
    }
    at
}

/// A user line's text as a prompt, unless the program wrote it: notes it adds for the model
/// (`isMeta`), the output of slash commands, notices of finished background tasks, and
/// "[Request interrupted by user]".
fn prompt<'a>(origin: &Option<Origin>, meta: bool, sidechain: bool, text: Cow<'a, str>, out: &mut Vec<Event<'a>>) {
    let kind = origin.as_ref().and_then(|origin| origin.kind.as_deref());
    let written_by_you = matches!(kind, None | Some("human"));
    let trimmed = text.trim_start();
    if meta
        || !written_by_you
        || trimmed.is_empty()
        || trimmed.starts_with('<')
        || trimmed.starts_with("[Request interrupted")
    {
        return;
    }
    let by = if sidechain { Asker::Agent } else { Asker::You };
    out.push(Event::Asked { by, text });
}

fn blocks(content: Option<&RawValue>) -> Vec<Block<'_>> {
    content
        .and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default()
}

/// A tool result's text: a string, or its text blocks.
fn result_text(content: Option<&RawValue>) -> Vec<Cow<'_, str>> {
    let Some(raw) = content else { return Vec::new() };
    if let Ok(text) = serde_json::from_str::<Cow<str>>(raw.get()) {
        return vec![text];
    }
    blocks(Some(raw))
        .into_iter()
        .filter(|block| block.kind == "text")
        .filter_map(|block| block.text)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        events(line.as_bytes(), &mut out);
        out.iter().map(|event| format!("{event:?}")).collect()
    }

    #[test]
    fn a_helper_belongs_to_the_session_whose_folder_holds_it() {
        let helper = Path::new("/p/-w/9c76/subagents/agent-a1.jsonl");
        assert_eq!(parent_of(helper).unwrap(), Path::new("/p/-w/9c76.jsonl"));
        let in_workflow = Path::new("/p/-w/9c76/subagents/workflows/wf_1/agent-b2.jsonl");
        assert_eq!(parent_of(in_workflow).unwrap(), Path::new("/p/-w/9c76.jsonl"));
        assert_eq!(parent_of(Path::new("/p/-w/9c76.jsonl")), None);
    }

    #[test]
    fn a_request_s_line_carries_its_block_and_its_usage() {
        let line = r#"{"type":"assistant","timestamp":"2026-11-23T07:00:00Z","cwd":"/w","requestId":"req_1",
            "message":{"model":"claude-opus-5-5","id":"msg_1","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}],
            "usage":{"input_tokens":2,"output_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":50,
              "cache_creation":{"ephemeral_5m_input_tokens":20,"ephemeral_1h_input_tokens":30}}}}"#
            .replace('\n', "");
        let mut out = Vec::new();
        events(line.as_bytes(), &mut out);
        assert!(matches!(&out[0], Event::Folder(folder) if folder == "/w"));
        assert!(matches!(&out[1], Event::Call { name, .. } if name == "Bash"));
        assert!(matches!(out[2], Event::Context(152)));
        let Event::Spend(spend) = &out[3] else {
            panic!("{out:?}")
        };
        assert_eq!(spend.request.as_deref(), Some("msg_1:req_1"));
        assert_eq!((spend.tokens.cache_write, spend.tokens.write_1h), (50, 30));
        // 2 × 4 + 10 × 20 + 100 × 0.2 + 20 × 5 + 30 × 8, per million.
        assert!((spend.cost.unwrap() - 568e-6).abs() < 1e-12);
    }

    #[test]
    fn only_what_you_typed_is_a_prompt() {
        let typed = r#"{"type":"user","origin":{"kind":"human"},"message":{"role":"user","content":"fix it"}}"#;
        assert_eq!(all(typed), [r#"Asked { by: You, text: "fix it" }"#]);
        let command = r#"{"type":"user","message":{"role":"user","content":"<command-name>/model</command-name>"}}"#;
        assert!(all(command).is_empty());
        let note = r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"a note"}}"#;
        assert!(all(note).is_empty());
        let notice =
            r#"{"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":"done"}}"#;
        assert!(all(notice).is_empty());
        let task = r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"look around"}}"#;
        assert_eq!(all(task), [r#"Asked { by: Agent, text: "look around" }"#]);
        let result = r#"{"type":"user","toolUseResult":{},"message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"toolu_1","content":"no such file","is_error":true}]}}"#
            .replace('\n', "");
        assert_eq!(
            all(&result),
            [r#"Result { id: "toolu_1", ok: false, output: ["no such file"], agents: [] }"#]
        );
    }

    #[test]
    fn titles_errors_and_the_end_are_read() {
        assert_eq!(
            all(r#"{"type":"ai-title","aiTitle":"Fix it"}"#),
            [r#"Title { text: "Fix it", strong: false }"#]
        );
        assert_eq!(
            all(r#"{"type":"custom-title","customTitle":"Mine"}"#),
            [r#"Title { text: "Mine", strong: true }"#]
        );
        let limit = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your weekly limit"}],"usage":{"input_tokens":0}}}"#;
        assert_eq!(all(limit), [r#"Failed("You've hit your weekly limit")"#]);
        assert_eq!(
            all(r#"{"type":"cost-state","totalCostUSD":79.54}"#),
            ["CostTotal(79.54)", "Exit(Normally)"]
        );
        let away = r#"{"type":"system","subtype":"away_summary","content":"It fixed the build."}"#;
        assert_eq!(all(away), [r#"Recap("It fixed the build.")"#]);
    }
}
