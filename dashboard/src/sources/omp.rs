//! What an OMP session did last: the commands it ran, the files it changed and the commits
//! it made. OMP keeps these in a small file of their own next to the session
//! (`<session>/changes.jsonl`), so the session file itself, which grows to tens of
//! megabytes, is never read.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde::Deserialize;

/// How much of the end of the file is read: room for a few dozen entries.
const TAIL_BYTES: u64 = 96 * 1024;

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
    let Ok(mut file) = File::open(deeds_file(session_file)) else {
        return Vec::new();
    };
    let size = file.metadata().map_or(0, |about| about.len());
    let from = size.saturating_sub(TAIL_BYTES);
    let mut tail = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err() || file.read_to_end(&mut tail).is_err() {
        return Vec::new();
    }
    let tail = String::from_utf8_lossy(&tail);
    // A read that starts mid-file starts mid-line: that first piece is dropped.
    let lines = tail.lines().skip(usize::from(from > 0));
    let mut deeds: Vec<Deed> = lines.filter_map(parse).collect();
    deeds.drain(..deeds.len().saturating_sub(count));
    deeds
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
}
