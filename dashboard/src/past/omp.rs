//! OMP's session files, line by line (session format version 3).
//!
//! The first line holds the title and is rewritten in place, padded so the file keeps its
//! size; the second is the header (`type: session`). A helper's header names the file of the
//! session that started it (`parentSession`); a fork's names the session it was copied from,
//! by id, and the fork starts with a copy of that session's entries, older than its header.
//! A session's helpers, and its advisor (`__advisor.jsonl`), are kept in the folder named like
//! its file. After the two first lines come entries: messages of the user, the assistant and
//! tools, with the cost of each request; side calls the program made for itself
//! (`model_usage`); and small facts (`model_change`, `compaction`, `session_exit`, a tool's
//! start).

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use super::{Asker, Call, Ending, Event, Priced, Spend, Tokens, iso_ms, strip_glyphs};

#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(default, rename = "parentSession", borrow)]
    parent_session: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    message: Option<Message<'a>>,
    #[serde(default, rename = "customType", borrow)]
    custom_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    data: Option<&'a RawValue>,
    #[serde(default, borrow)]
    provider: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    role: Cow<'a, str>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default, borrow)]
    attribution: Option<Cow<'a, str>>,
    #[serde(default)]
    timestamp: Option<f64>,
    #[serde(default, borrow)]
    provider: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default, rename = "stopReason", borrow)]
    stop_reason: Option<Cow<'a, str>>,
    #[serde(default, rename = "errorMessage")]
    error_message: Option<String>,
    #[serde(default, rename = "contextSnapshot")]
    context: Option<ContextSnapshot>,
    #[serde(default, rename = "toolCallId", borrow)]
    tool_call_id: Option<Cow<'a, str>>,
    #[serde(default, rename = "toolName", borrow)]
    tool_name: Option<Cow<'a, str>>,
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default, borrow)]
    details: Option<&'a RawValue>,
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
    arguments: Option<&'a RawValue>,
}

/// Token counts are read as numbers of any kind: a count written as `12.0` still counts.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Usage {
    input: f64,
    output: f64,
    #[serde(rename = "cacheRead")]
    cache_read: f64,
    #[serde(rename = "cacheWrite")]
    cache_write: f64,
    #[serde(rename = "reasoningTokens")]
    reasoning: f64,
    cost: Option<Cost>,
    cttl: Option<CacheTimes>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Cost {
    total: f64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CacheTimes {
    #[serde(rename = "ephemeral1h")]
    one_hour: f64,
}

#[derive(Deserialize)]
struct ContextSnapshot {
    #[serde(rename = "promptTokens")]
    prompt_tokens: f64,
}

#[derive(Deserialize)]
struct Exit<'a> {
    #[serde(default, borrow)]
    reason: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    kind: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct ToolStart {
    #[serde(rename = "toolCallId")]
    tool_call_id: String,
    #[serde(rename = "startedAt")]
    started_at: Option<String>,
}

#[derive(Deserialize, Default)]
struct TaskDetails {
    #[serde(default)]
    progress: Vec<TaskProgress>,
}

#[derive(Deserialize)]
struct TaskProgress {
    #[serde(default)]
    id: Option<String>,
}

/// Whether `line` is OMP's first line, which holds the title.
pub(super) fn is_title(line: &[u8]) -> bool {
    serde_json::from_slice::<Entry>(line).is_ok_and(|entry| entry.kind == "title")
}

/// Whether the first lines of a file (`head`) are those of an OMP session.
pub(super) fn is_session(head: &[u8]) -> bool {
    let mut lines = head.split(|&byte| byte == b'\n');
    let kind = |line: Option<&[u8]>| {
        serde_json::from_slice::<Entry>(line?)
            .ok()
            .map(|entry| entry.kind.into_owned())
    };
    match kind(lines.next()).as_deref() {
        Some("session") => true,
        Some("title") => kind(lines.next()).as_deref() == Some("session"),
        _ => false,
    }
}

/// When the session whose first lines are `head` began: the time in its header.
pub(super) fn header_time(head: &[u8]) -> Option<i64> {
    head.split(|&byte| byte == b'\n').take(2).find_map(|line| {
        let entry: Entry = serde_json::from_slice(line).ok()?;
        if entry.kind != "session" {
            return None;
        }
        entry.timestamp.as_deref().and_then(iso_ms)
    })
}

/// The session file whose folder holds `file`: `<folder>/<time>_<id>/x.jsonl` belongs to
/// `<folder>/<time>_<id>.jsonl`, when there is one.
pub(super) fn folder_session(file: &Path) -> Option<PathBuf> {
    let folder = file.parent()?;
    let mut name = folder.file_name()?.to_os_string();
    name.push(".jsonl");
    let session = folder.with_file_name(name);
    session.is_file().then_some(session)
}

/// Whether a header's `parentSession` is a session's id, which a fork names its origin by,
/// rather than a file, which a helper names its parent by.
pub(super) fn is_session_id(parent: &str) -> bool {
    !Path::new(parent).is_absolute()
}

/// What `line` says, added to `out`. Returns the line's time (Unix milliseconds).
pub(super) fn events<'a>(line: &'a [u8], out: &mut Vec<Event<'a>>) -> Option<i64> {
    let entry: Entry<'a> = serde_json::from_slice(line).ok()?;
    let mut at = entry.timestamp.as_deref().and_then(iso_ms);
    match &*entry.kind {
        "title" | "title_change" => {
            let text = strip_glyphs(entry.title.as_deref().unwrap_or(""));
            if !text.is_empty() {
                out.push(Event::Title {
                    text,
                    strong: entry.kind == "title",
                });
            }
        }
        "session" => out.push(Event::Header {
            id: entry.id.unwrap_or_default(),
            folder: entry.cwd.unwrap_or_default(),
            parent: entry.parent_session,
        }),
        "message" => {
            let message = entry.message?;
            if at.is_none() {
                at = message.timestamp.map(|ms| ms as i64);
            }
            self::message(message, at.unwrap_or(0), out);
        }
        "custom" => match entry.custom_type.as_deref() {
            Some("session_exit") => {
                let exit: Exit = serde_json::from_str(entry.data?.get()).ok()?;
                out.push(Event::Exit(match exit.kind.as_deref() {
                    Some("normal") => Ending::Normally,
                    _ => Ending::Signal(exit.reason.unwrap_or_default().into_owned()),
                }));
            }
            Some("tool_execution_start") => {
                // Written as an object, and by older versions as a string holding one.
                let data = entry.data?.get();
                let start: ToolStart = match serde_json::from_str::<String>(data) {
                    Ok(inner) => serde_json::from_str(&inner).ok()?,
                    Err(_) => serde_json::from_str(data).ok()?,
                };
                let started = start.started_at.as_deref().and_then(iso_ms).or(at)?;
                out.push(Event::Started {
                    id: start.tool_call_id,
                    at: started,
                });
            }
            _ => {}
        },
        "model_change" => {
            if let Some(model) = entry.model {
                out.push(Event::Model(model.into_owned()));
            }
        }
        "compaction" => out.push(Event::Compacted),
        "model_usage" => {
            let (Some(provider), Some(model), Some(usage)) = (entry.provider, entry.model, entry.usage) else {
                return at;
            };
            out.push(Event::Spend(spend(
                at.unwrap_or(0),
                &provider,
                &model,
                Call::Side,
                &usage,
            )));
        }
        _ => {}
    }
    at
}

fn message<'a>(message: Message<'a>, at: i64, out: &mut Vec<Event<'a>>) {
    match &*message.role {
        "user" => {
            let text = joined_text(message.content);
            if !text.trim().is_empty() {
                let by = if message.attribution.as_deref() == Some("agent") {
                    Asker::Agent
                } else {
                    Asker::You
                };
                out.push(Event::Asked { by, text });
            }
        }
        "assistant" => {
            for block in blocks(message.content) {
                match &*block.kind {
                    "thinking" => {
                        if let Some(thinking) = block.thinking.filter(|text| !text.trim().is_empty()) {
                            out.push(Event::Thought(thinking));
                        }
                    }
                    "text" => {
                        if let Some(text) = block.text.filter(|text| !text.trim().is_empty()) {
                            out.push(Event::Said(text));
                        }
                    }
                    "toolCall" => {
                        let arguments = block.arguments.and_then(|raw| serde_json::from_str(raw.get()).ok());
                        out.push(Event::Call {
                            id: block.id.unwrap_or_default(),
                            name: block.name.unwrap_or_default(),
                            arguments: arguments.unwrap_or(Value::Null),
                        });
                    }
                    _ => {}
                }
            }
            if message.stop_reason.as_deref() == Some("error") {
                let error = message
                    .error_message
                    .unwrap_or_else(|| "The request failed.".to_owned());
                out.push(Event::Failed(error));
            }
            if let (Some(provider), Some(model), Some(usage)) = (&message.provider, &message.model, &message.usage) {
                out.push(Event::Spend(spend(at, provider, model, Call::Message, usage)));
            }
            if let Some(context) = message.context {
                out.push(Event::Context(context.prompt_tokens.max(0.0) as u64));
            }
        }
        "toolResult" => {
            let agents = match (message.tool_name.as_deref(), message.details) {
                (Some("task"), Some(details)) => serde_json::from_str::<TaskDetails>(details.get())
                    .unwrap_or_default()
                    .progress
                    .into_iter()
                    .filter_map(|progress| progress.id)
                    .collect(),
                _ => Vec::new(),
            };
            let output = blocks(message.content)
                .into_iter()
                .filter(|block| block.kind == "text")
                .filter_map(|block| block.text)
                .collect();
            out.push(Event::Result {
                id: message.tool_call_id.unwrap_or_default(),
                ok: !message.is_error,
                output,
                agents,
            });
        }
        _ => {}
    }
}

/// The blocks of a message's content; none when it is a plain string.
fn blocks(content: Option<&RawValue>) -> Vec<Block<'_>> {
    content
        .and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default()
}

/// The text of a message's content: a string, or its text blocks one after the other.
fn joined_text(content: Option<&RawValue>) -> Cow<'_, str> {
    let Some(raw) = content else { return Cow::Borrowed("") };
    if let Ok(text) = serde_json::from_str::<Cow<str>>(raw.get()) {
        return text;
    }
    let mut texts = blocks(Some(raw))
        .into_iter()
        .filter(|block| block.kind == "text")
        .filter_map(|block| block.text);
    match (texts.next(), texts.next()) {
        (None, _) => Cow::Borrowed(""),
        (Some(only), None) => only,
        (Some(first), Some(second)) => {
            let mut all = format!("{first}\n\n{second}");
            for text in texts {
                all.push_str("\n\n");
                all.push_str(&text);
            }
            Cow::Owned(all)
        }
    }
}

/// A request's spend: the cost OMP wrote down, or the table's when it wrote none.
fn spend(at: i64, provider: &str, model: &str, call: Call, usage: &Usage) -> Spend {
    let count = |tokens: f64| tokens.max(0.0) as i64;
    let tokens = Tokens {
        input: count(usage.input),
        output: count(usage.output),
        reasoning: count(usage.reasoning),
        cache_read: count(usage.cache_read),
        cache_write: count(usage.cache_write),
        write_1h: count(usage.cttl.as_ref().map_or(0.0, |cttl| cttl.one_hour)),
    };
    let mut spend = Spend::by_table(at, provider, model, call, tokens);
    if let (Some(cost), false) = (&usage.cost, spend.priced == Priced::Local) {
        spend.cost = Some(cost.total);
        spend.priced = Priced::Recorded;
    }
    spend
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
    fn the_head_of_a_session_is_its_title_and_header() {
        assert!(is_session(
            b"{\"type\":\"title\",\"title\":\"\"}\n{\"type\":\"session\",\"id\":\"a\"}\n"
        ));
        assert!(is_session(b"{\"type\":\"session\",\"id\":\"a\"}\n"));
        assert!(!is_session(b"{\"event\":\"call\"}\n"));
        let head = concat!(
            r#"{"type":"title","title":""}"#,
            "\n",
            r#"{"type":"session","id":"a","timestamp":"1970-01-01T00:00:02Z"}"#,
            "\n"
        );
        assert_eq!(header_time(head.as_bytes()), Some(2000));
        assert!(is_session_id("01a11d46-4ed4-75eb-bbed-466b0bf61177"));
        assert!(!is_session_id(
            "/home/me/.omp/agent/sessions/-w/2026-11-23T07-00-00-000Z_s1.jsonl"
        ));
        assert!(!is_session(b"{\"type\":\"title\",\"title\":\"\"}\n"));
    }

    #[test]
    fn an_assistant_message_is_its_thinking_words_calls_and_cost() {
        let line = r#"{"type":"message","timestamp":"2026-11-23T07:00:00.000Z","message":{"role":"assistant",
            "content":[{"type":"thinking","thinking":"hmm","thinkingSignature":"x"},{"type":"text","text":"Done."},
            {"type":"toolCall","id":"t1","name":"bash","arguments":{"command":"ls"}}],
            "provider":"anthropic","model":"claude-opus-5-5","stopReason":"toolUse",
            "usage":{"input":4,"output":239,"cacheRead":10,"cacheWrite":18147,"totalTokens":18390,
              "cost":{"total":0.074986},"cttl":{"ephemeral1h":18147}},
            "contextSnapshot":{"promptTokens":20099}}}"#
            .replace('\n', "");
        let mut out = Vec::new();
        assert_eq!(events(line.as_bytes(), &mut out), iso_ms("2026-11-23T07:00:00.000Z"));
        assert!(matches!(&out[0], Event::Thought(text) if text == "hmm"));
        assert!(matches!(&out[1], Event::Said(text) if text == "Done."));
        assert!(
            matches!(&out[2], Event::Call { name, arguments, .. } if name == "bash" && arguments["command"] == "ls")
        );
        let Event::Spend(spend) = &out[3] else {
            panic!("{out:?}")
        };
        assert_eq!(
            (spend.cost, spend.priced, spend.call),
            (Some(0.074986), Priced::Recorded, Call::Message)
        );
        assert_eq!((spend.tokens.cache_write, spend.tokens.write_1h), (18147, 18147));
        assert!(matches!(out[4], Event::Context(20099)));
    }

    #[test]
    fn an_error_stop_a_side_call_and_an_exit_are_read() {
        let failed =
            r#"{"type":"message","timestamp":"2026-11-23T07:00:00Z","message":{"role":"assistant","content":[],
            "provider":"anthropic","model":"claude-opus-5-5","stopReason":"error",
            "errorMessage":"429 Subscription quota exhausted","usage":{"input":0,"output":0}}}"#
                .replace('\n', "");
        assert!(
            all(&failed)
                .iter()
                .any(|event| event == r#"Failed("429 Subscription quota exhausted")"#)
        );
        let side = r#"{"type":"model_usage","timestamp":"2026-11-23T07:00:00Z","purpose":"title","provider":"anthropic",
            "model":"claude-haiku-5-5","usage":{"input":4,"output":27,"cacheRead":0,"cacheWrite":747,"cost":{"total":0.0001633}}}"#
            .replace('\n', "");
        let mut out = Vec::new();
        events(side.as_bytes(), &mut out);
        assert!(matches!(&out[0], Event::Spend(spend) if spend.call == Call::Side && spend.cost == Some(0.0001633)));
        let exit = r#"{"type":"custom","customType":"session_exit","data":{"reason":"sigterm","kind":"signal"},"timestamp":"2026-11-23T07:00:00Z"}"#;
        assert_eq!(all(exit), [r#"Exit(Signal("sigterm"))"#]);
        let normal = r#"{"type":"custom","customType":"session_exit","data":{"reason":"dispose","kind":"normal"}}"#;
        assert_eq!(all(normal), ["Exit(Normally)"]);
    }

    #[test]
    fn a_local_model_costs_nothing_even_where_omp_wrote_zero() {
        let line = r#"{"type":"message","message":{"role":"assistant","content":[],"provider":"ollama","model":"qwen3:8b","timestamp":5,
            "usage":{"input":100,"output":20,"cost":{"total":0}}}}"#
            .replace('\n', "");
        let mut out = Vec::new();
        assert_eq!(events(line.as_bytes(), &mut out), Some(5));
        assert!(matches!(&out[0], Event::Spend(spend) if spend.priced == Priced::Local && spend.cost.is_none()));
    }

    #[test]
    fn a_task_result_names_the_agents_it_started() {
        let line = r#"{"type":"message","message":{"role":"toolResult","toolCallId":"t1","toolName":"task",
            "content":[{"type":"text","text":"started"}],"isError":false,
            "details":{"progress":[{"id":"AuditApp","agent":"task"},{"id":"FixKeeper"}]}}}"#
            .replace('\n', "");
        let mut out = Vec::new();
        events(line.as_bytes(), &mut out);
        let Event::Result { id, ok, output, agents } = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!((id.as_ref(), *ok, output.len()), ("t1", true, 1));
        assert_eq!(agents, &["AuditApp", "FixKeeper"]);
    }

    #[test]
    fn a_prompt_is_yours_or_a_parent_agent_s_and_a_tool_start_has_its_time() {
        let typed = r#"{"type":"message","message":{"role":"user","content":"hello","attribution":"user"}}"#;
        assert_eq!(all(typed), [r#"Asked { by: You, text: "hello" }"#]);
        let task = r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"do it"}],"attribution":"agent"}}"#;
        assert_eq!(all(task), [r#"Asked { by: Agent, text: "do it" }"#]);
        let start = r#"{"type":"custom","customType":"tool_execution_start","data":{"toolCallId":"t1","toolName":"bash","startedAt":"1970-01-01T00:00:02Z","args":{}}}"#;
        assert_eq!(all(start), [r#"Started { id: "t1", at: 2000 }"#]);
        let old = r#"{"type":"custom","customType":"tool_execution_start","data":"{\"toolCallId\":\"t2\",\"startedAt\":\"1970-01-01T00:00:03Z\"}"}"#;
        assert_eq!(all(old), [r#"Started { id: "t2", at: 3000 }"#]);
        let title = "{\"type\":\"title\",\"v\":1,\"title\":\"\u{f02e9} SCRN: Look\",\"pad\":\"   \"}";
        assert_eq!(all(title), [r#"Title { text: "SCRN: Look", strong: true }"#]);
    }
}
