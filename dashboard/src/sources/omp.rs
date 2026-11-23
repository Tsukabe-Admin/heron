//! What an OMP session did last: the commands it ran, the files it changed and the commits
//! it made. OMP keeps these in a small file of their own next to the session
//! (`<session>/changes.jsonl`), so for those the session file itself, which grows to tens of
//! megabytes, is never read. Only its end is read: to see whether the agent waits on an
//! answer to a question, which model it runs on, and what it said last.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::Value;

use crate::model::{Ask, Prompt};

/// How much of the end of the file of deeds is read: room for a few dozen entries.
const TAIL_BYTES: u64 = 96 * 1024;
/// How much of the end of a session file is read to find a question: room for the longest
/// message an agent writes, its thinking included.
const QUESTION_TAIL_BYTES: u64 = 1024 * 1024;
/// How far back the last words are looked for when the end holds none: an agent at work can
/// fill megabytes with tool calls and what they printed before it writes again.
const WORDS_TAIL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Debug, serde::Serialize)]
pub struct Deed {
    /// When it ended, in seconds since 1970.
    pub at: u64,
    /// `bash`, `eval`, `edit`, `write`, `commit`.
    pub tool: String,
    /// The command, the file or the commit, in one line.
    pub what: String,
    pub took_ms: Option<u64>,
}

/// `…/sessions/-chat/<session>.jsonl` keeps its deeds in `…/sessions/-chat/<session>/changes.jsonl`.
pub fn deeds_file(session_file: &str) -> PathBuf {
    Path::new(session_file).with_extension("").join("changes.jsonl")
}

/// The newest deeds of a session, oldest first, at most `count`.
pub fn latest(session_file: &str, count: usize) -> Vec<Deed> {
    let mut deeds: Vec<Deed> = tail(&deeds_file(session_file), TAIL_BYTES)
        .lines()
        .filter_map(parse)
        .collect();
    deeds.drain(..deeds.len().saturating_sub(count));
    deeds
}

/// The question the agent of a session waits on an answer to, if any. That is so when the
/// last message in the session is the agent's own and calls the `ask` tool: while the
/// question is open nothing else is written, and an answer, or the question being dropped,
/// writes the tool's result after it.
pub fn open_question(session_file: &str) -> Option<Ask> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        message: Option<Message>,
    }
    #[derive(Deserialize)]
    struct Message {
        role: String,
        #[serde(default)]
        content: Value,
        /// Milliseconds since 1970.
        timestamp: Option<u64>,
    }
    let tail = tail(Path::new(session_file), QUESTION_TAIL_BYTES);
    let last = tail
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .find(|entry| entry.kind == "message")?
        .message?;
    if last.role != "assistant" {
        return None;
    }
    let html = last.content.as_array()?.iter().find_map(|block| {
        let is_ask = block["type"] == "toolCall" && block["name"] == "ask";
        is_ask.then(|| block["arguments"]["html"].as_str()).flatten()
    })?;
    Some(Ask {
        id: None,
        at: last.timestamp.unwrap_or(0) / 1000,
        prompt: Prompt::Form { html: html.to_owned() },
    })
}

/// Which model the agent of a session runs on, and what it said last.
#[derive(Clone, PartialEq, Default, Debug, serde::Serialize)]
pub struct Words {
    /// The model of its last message: "anthropic/claude-opus-5-5".
    pub model: Option<String>,
    /// Its last message that has words in it, in Markdown, as it wrote it.
    pub said: Option<String>,
}

/// What `Words` says of the session in `session_file`, from the end of it: the last
/// megabyte, and only when that holds no words, the last eight.
pub fn last_words(session_file: &str) -> Words {
    let path = Path::new(session_file);
    let words = words_in(&tail(path, QUESTION_TAIL_BYTES));
    let size = path.metadata().map_or(0, |about| about.len());
    match words.said {
        None if size > QUESTION_TAIL_BYTES => Words {
            model: words.model,
            said: words_in(&tail(path, WORDS_TAIL_BYTES)).said,
        },
        _ => words,
    }
}

/// `Words` from the last lines of a session file.
fn words_in(tail: &str) -> Words {
    #[derive(Deserialize)]
    struct Entry {
        message: Option<Message>,
    }
    #[derive(Deserialize)]
    struct Message {
        role: String,
        #[serde(default)]
        content: Value,
        provider: Option<String>,
        model: Option<String>,
    }
    let mut words = Words::default();
    // Only the agent's own messages are read whole; the rest are passed over unread.
    let theirs = tail.lines().rev().filter(|line| line.contains(r#""role":"assistant""#));
    for message in theirs.filter_map(|line| serde_json::from_str::<Entry>(line).ok()?.message) {
        if message.role != "assistant" {
            continue;
        }
        if words.model.is_none() {
            words.model = match (message.provider, message.model) {
                (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
                (None, model) => model,
                (Some(_), None) => None,
            };
        }
        let text: Vec<&str> = message
            .content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .filter(|text| !text.trim().is_empty())
            .collect();
        if !text.is_empty() {
            words.said = Some(text.join("\n\n"));
            break;
        }
    }
    words
}

/// The last `bytes` of a file as text, from the first whole line on.
fn tail(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let size = file.metadata().map_or(0, |about| about.len());
    let from = size.saturating_sub(bytes);
    let mut tail = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err() || file.read_to_end(&mut tail).is_err() {
        return String::new();
    }
    // A read that starts mid-file starts mid-line: that first piece is dropped.
    let start = match from {
        0 => 0,
        _ => tail
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(tail.len(), |at| at + 1),
    };
    String::from_utf8_lossy(&tail[start..]).into_owned()
}

fn parse(line: &str) -> Option<Deed> {
    #[derive(Deserialize)]
    struct Line {
        #[serde(rename = "type")]
        kind: String,
        tool: Option<String>,
        label: Option<String>,
        path: Option<String>,
        sha: Option<String>,
        #[serde(default)]
        paths: Vec<String>,
        start: Option<u64>,
        end: Option<u64>,
        at: Option<u64>,
    }
    let line: Line = serde_json::from_str(line).ok()?;
    let millis = line.end.or(line.at)?;
    let what = match line.kind.as_str() {
        "call" => line.label?.lines().next().unwrap_or("").to_owned(),
        "change" => line.path?,
        "commit" => format!("{} ({} files)", line.sha?.get(..7)?, line.paths.len()),
        _ => return None,
    };
    Some(Deed {
        at: millis / 1000,
        tool: line.tool.unwrap_or(line.kind),
        what,
        took_ms: line.start.zip(line.end).map(|(start, end)| end.saturating_sub(start)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_a_changed_file_and_a_commit_are_each_one_deed() {
        let call = r#"{"type":"call","agent":"Main","tool":"bash","start":1795173095039,"label":"cargo test\n--workspace","script":"cargo test","end":1795173098284}"#;
        let deed = parse(call).unwrap();
        assert_eq!(
            (deed.tool.as_str(), deed.what.as_str(), deed.at, deed.took_ms),
            ("bash", "cargo test", 1_795_173_098, Some(3245))
        );

        let change = r#"{"type":"change","at":1795201326768,"agent":"Main","tool":"edit","path":"/home/u/setup.sh","before":"a","after":"b"}"#;
        let deed = parse(change).unwrap();
        assert_eq!(
            (deed.tool.as_str(), deed.what.as_str(), deed.took_ms),
            ("edit", "/home/u/setup.sh", None)
        );

        let commit = r#"{"type":"commit","at":1795207375300,"agent":"Main","sha":"592eb26d9e595c040603ed44b2604401e6a57824","paths":["a","b"]}"#;
        assert_eq!(parse(commit).unwrap().what, "592eb26 (2 files)");
        assert!(parse("half a li").is_none());
    }

    #[test]
    fn the_deeds_are_kept_beside_the_session() {
        let file = deeds_file("/home/u/.omp/agent/sessions/-chat/2026-11-20T10-23-12-032Z_01a1.jsonl");
        assert_eq!(
            file,
            Path::new("/home/u/.omp/agent/sessions/-chat/2026-11-20T10-23-12-032Z_01a1/changes.jsonl")
        );
    }

    #[test]
    fn a_question_is_open_until_its_answer_is_written() {
        let dir = std::env::temp_dir().join(format!("heron-question-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join("session.jsonl");
        let user =
            r#"{"type":"message","message":{"role":"user","content":"pick a colour","timestamp":1795306133482}}"#;
        let ask = r#"{"type":"message","message":{"role":"assistant","timestamp":1795306134632,"content":[{"type":"thinking","thinking":"…"},{"type":"toolCall","id":"toolu_1","name":"ask","arguments":{"html":"<form><legend>Red or blue?</legend></form>"}}]}}"#;
        let notice = r#"{"type":"custom","customType":"todo","data":{}}"#;
        let answer = r#"{"type":"message","message":{"role":"toolResult","toolName":"ask","toolCallId":"toolu_1","content":[{"type":"text","text":"User answers: blue"}]}}"#;
        let session_file = session.to_str().unwrap();

        std::fs::write(&session, format!("{user}\n{ask}\n{notice}\n")).unwrap();
        let question = open_question(session_file).unwrap();
        assert_eq!(question.at, 1_795_306_134);
        assert_eq!(
            question.prompt,
            Prompt::Form {
                html: "<form><legend>Red or blue?</legend></form>".to_owned()
            }
        );
        std::fs::write(&session, format!("{user}\n{ask}\n{notice}\n{answer}\n")).unwrap();
        assert!(open_question(session_file).is_none());
        std::fs::write(&session, format!("{user}\n")).unwrap();
        assert!(open_question(session_file).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_model_is_the_last_messages_and_the_words_the_last_ones_with_words() {
        let said = r#"{"type":"message","message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-5-5","content":[{"type":"text","text":"Done: **the picker**.\n\n```sh\ncargo test\n```"}]}}"#;
        let user = r#"{"type":"message","message":{"role":"user","content":"and \"role\":\"assistant\" in words"}}"#;
        let working = r#"{"type":"message","message":{"role":"assistant","provider":"anthropic","model":"claude-opus-5-5","content":[{"type":"thinking","thinking":"…"},{"type":"text","text":"  "},{"type":"toolCall","id":"t1","name":"bash","arguments":{}}]}}"#;
        let words = words_in(&format!("{said}\n{user}\n{working}\n"));
        // The model was changed after its last words: the newer one is what it runs on.
        assert_eq!(words.model.as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(
            words.said.as_deref(),
            Some("Done: **the picker**.\n\n```sh\ncargo test\n```")
        );
        assert_eq!(words_in(&format!("{user}\n")), Words::default());
    }
}
