//! The action log: an append-only file with one JSON object per line.
//!
//! Every tool call writes a `call` event before anything happens and a `result` event when it
//! is over, linked by `call_id`. A `call` with no `result` means the server died in between.
//! The reaper writes a `reaped` event for each sandbox it deletes. A question to the user writes
//! `asked`, and `answered` when it ends; Heron's site filter writes `site` the first time a
//! sandbox reaches, or is blocked from, a site.
//!
//! Each event is written with a single append, so several servers can share the file.
//! When a month is over, the first event of the next one moves the file aside to
//! `actions-YYYY-MM.jsonl` and starts a new one: see `rotate`. Nothing is ever deleted.
//! The dashboard reads the same files back through [`Tail`].

use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Longest string kept per argument; a `write_file` body can be a megabyte.
const MAX_ARGUMENT_CHARS: usize = 4096;
/// Most a call's arguments take in the log, written out, besides a note of what was left out.
/// What a tool takes fits in it once its strings are cut: at most two long ones (a command and
/// its folder, a path and a file's content), even when every character is written as `\u0001`.
/// Only a call refused for what it holds comes near it: keys, items and numbers no tool takes,
/// as many as the agent's client sends, which was 3 MB in one call.
const MAX_ARGUMENTS_BYTES: usize = 64 * 1024;
/// Longest tool, client or sandbox name kept: in a call that is refused, each is what the agent
/// made it.
const MAX_NAME_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 500;

pub fn path() -> Result<PathBuf> {
    Ok(crate::state_dir()?.join("actions.jsonl"))
}

fn open(path: &Path) -> Result<File> {
    // Commands can contain secrets, so the log is readable by its owner only.
    // It is read too: its first line tells which month it began in.
    let open = || {
        OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)
    };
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
    time: &'a str,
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

fn append_to(path: &Path, now: SystemTime, event: &str, fields: impl Serialize) -> Result<()> {
    let time = humantime::format_rfc3339_millis(now).to_string();
    let mut line = serde_json::to_vec(&Record {
        time: &time,
        event,
        fields,
    })?;
    line.push(b'\n');
    let mut file = open(path)?;
    // Months are told in UTC, like the times in the log: a month file then holds the events
    // its name says, and every writer agrees on when a month ends, whatever its time zone.
    let month = &time[..7];
    if first_month(&file).is_some_and(|first| first != month) {
        // Moving the log aside is housekeeping. When it cannot be done, the event still goes
        // in, and the next one tries again.
        let _ = rotate(path, month);
        file = open(path)?;
    }
    file.write_all(&line).context("could not write to the action log")
}

fn append(event: &str, fields: impl Serialize) -> Result<()> {
    append_to(&path()?, SystemTime::now(), event, fields)
}

/// The month of the file's first event, `2026-11`. Every line begins with its time, as
/// [`Record`] writes it, so a few bytes tell. `None` for an empty file.
fn first_month(file: &File) -> Option<String> {
    const START: &[u8] = br#"{"time":""#;
    let mut head = [0; START.len() + 7];
    file.read_exact_at(&mut head, 0).ok()?;
    let month = std::str::from_utf8(head.strip_prefix(START)?).ok()?;
    is_month(month).then(|| month.to_owned())
}

/// Whether `text` is a month as the log's file names write it: `2026-11`.
fn is_month(text: &str) -> bool {
    text.len() == 7
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Where the events of `month` go once it is over: `actions-2026-10.jsonl`, beside the log.
fn month_file(log: &Path, month: &str) -> PathBuf {
    log.with_file_name(format!("actions-{month}.jsonl"))
}

/// The month files beside the log, oldest first.
fn months(log: &Path) -> Result<Vec<PathBuf>> {
    let dir = log.parent().context("the action log path has no directory")?;
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        other => other.with_context(|| format!("could not list {}", dir.display()))?,
    };
    let mut months = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let month = name
            .to_str()
            .and_then(|name| name.strip_prefix("actions-")?.strip_suffix(".jsonl"));
        if month.is_some_and(is_month) {
            months.push(dir.join(name));
        }
    }
    months.sort();
    Ok(months)
}

/// Moves the log aside to the month file of its first event, unless that event is from `now`,
/// the current month. The next append starts a new log.
///
/// Several processes append to the log, and two may find the month over at once. They take
/// turns through a lock on the folder, and look at the log again once they hold it: the one
/// that comes second finds the new log and leaves it alone. One that finds the folder locked
/// leaves the job to the writer holding it, so no writer ever waits. A month file is never
/// replaced: when its name is taken, the log stays as it is. A writer that opened the log just
/// before it moved adds its event to the month file, where it is kept as well.
fn rotate(log: &Path, now: &str) -> io::Result<()> {
    let Some(dir) = log.parent() else { return Ok(()) };
    // The lock is let go when `folder` is closed, on return.
    let folder = File::open(dir)?;
    match folder.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let first = match File::open(log) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        file => first_month(&file?),
    };
    let Some(month) = first.filter(|first| first != now) else {
        return Ok(());
    };
    let aside = month_file(log, &month);
    match fs::symlink_metadata(&aside) {
        Err(error) if error.kind() == ErrorKind::NotFound => fs::rename(log, &aside),
        Err(error) => Err(error),
        // The name is taken by a file kept from before.
        Ok(_) => Ok(()),
    }
}

/// `text` cut to `max` characters, with a note saying how much is missing.
pub fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some((cut, _)) => format!("{}…[+{} more characters]", &text[..cut], text[cut..].chars().count()),
    }
}

/// How many bytes `value` takes written out as JSON. Nothing of it is kept.
fn written(value: &impl Serialize) -> usize {
    struct Count(usize);
    impl Write for Count {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Into a count, writing cannot fail.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// A copy of `value` with long strings cut short, keys among them, if it takes no more than
/// `room` bytes written out; what it takes is taken off `room`. `None` when it takes more: then
/// no more of it was copied than fits.
fn shortened_within(value: &Value, room: &mut usize) -> Option<Value> {
    fn take(room: &mut usize, bytes: usize) -> Option<()> {
        *room = room.checked_sub(bytes)?;
        Some(())
    }
    let shortened = match value {
        Value::String(text) => Value::String(shorten(text, MAX_ARGUMENT_CHARS)),
        Value::Array(items) => {
            take(room, 2)?;
            let mut kept = Vec::new();
            for item in items {
                take(room, 1)?;
                kept.push(shortened_within(item, room)?);
            }
            return Some(Value::Array(kept));
        }
        Value::Object(map) => {
            take(room, 2)?;
            let mut kept = Map::new();
            for (key, value) in map {
                let key = shorten(key, MAX_ARGUMENT_CHARS);
                take(room, written(&key) + 2)?;
                kept.insert(key, shortened_within(value, room)?);
            }
            return Some(Value::Object(kept));
        }
        other => other.clone(),
    };
    take(room, written(&shortened))?;
    Some(shortened)
}

/// What the log keeps of a call's arguments: each string cut short, keys too, and of them all
/// no more than `MAX_ARGUMENTS_BYTES`. They are kept in their order while they fit; one that
/// does not fit in what is left is left out, and a last entry `…` says how many were and how
/// long they were whole.
fn logged_arguments(arguments: &Map<String, Value>) -> Value {
    let mut room = MAX_ARGUMENTS_BYTES;
    let mut kept = Map::new();
    let (mut left_out, mut left_out_bytes) = (0_usize, 0_usize);
    for (key, value) in arguments {
        let short_key = shorten(key, MAX_ARGUMENT_CHARS);
        let mut left = room;
        let fits = left.checked_sub(written(&short_key) + 2).and_then(|after_key| {
            left = after_key;
            shortened_within(value, &mut left)
        });
        match fits {
            Some(value) => {
                room = left;
                kept.insert(short_key, value);
            }
            None => {
                left_out += 1;
                left_out_bytes += written(key) + written(value) + 2;
            }
        }
    }
    if left_out > 0 {
        let note = format!("[+{left_out} more arguments, {left_out_bytes} bytes, left out]");
        kept.insert("…".to_owned(), Value::String(note));
    }
    Value::Object(kept)
}

/// Record that a tool call is about to run. Returns the id that links it to its result.
pub fn call(session: &str, client: Option<&str>, tool: &str, arguments: Option<&Map<String, Value>>) -> Result<String> {
    call_at(&path()?, session, client, tool, arguments)
}

/// [`call`], in the action log at `log`.
pub fn call_at(
    log: &Path,
    session: &str,
    client: Option<&str>,
    tool: &str,
    arguments: Option<&Map<String, Value>>,
) -> Result<String> {
    let call_id = crate::random_hex(12)?;
    let client = client.map(|client| shorten(client, MAX_NAME_CHARS));
    let fields = Call {
        call_id: &call_id,
        session,
        client: client.as_deref(),
        tool: &shorten(tool, MAX_NAME_CHARS),
        arguments: arguments.map_or(Value::Null, logged_arguments),
    };
    append_to(log, SystemTime::now(), "call", fields)?;
    Ok(call_id)
}

pub fn result(call_id: &str, tool: &str, env_id: Option<&str>, ok: bool, millis: u64, summary: &str) -> Result<()> {
    result_at(&path()?, call_id, tool, env_id, ok, millis, summary)
}

/// [`result`], in the action log at `log`.
pub fn result_at(
    log: &Path,
    call_id: &str,
    tool: &str,
    env_id: Option<&str>,
    ok: bool,
    millis: u64,
    summary: &str,
) -> Result<()> {
    let env_id = env_id.map(|env_id| shorten(env_id, MAX_NAME_CHARS));
    let fields = Outcome {
        call_id,
        tool: &shorten(tool, MAX_NAME_CHARS),
        env_id: env_id.as_deref(),
        ok,
        ms: millis,
        summary: shorten(summary, MAX_SUMMARY_CHARS),
    };
    append_to(log, SystemTime::now(), "result", fields)
}

pub fn reaped(env_id: &str, overdue_secs: u64) -> Result<()> {
    append("reaped", Reaped { env_id, overdue_secs })
}

/// What a question to the user was about, as the log keeps it: the `asked` event, and the
/// `answered` one that follows it.
#[derive(Serialize, Clone, Default, PartialEq, Debug)]
pub struct Asking {
    pub question_id: String,
    /// The tool call that waits on it; `None` for a site.
    pub call_id: Option<String>,
    /// The rule that asks, as the rules file names it: `network.internet`, `network.blocked`.
    pub rule: String,
    pub env_id: Option<String>,
    pub host: Option<String>,
}

#[derive(Serialize)]
struct Answer<'a> {
    #[serde(flatten)]
    asking: &'a Asking,
    /// `allow`, `allow-session`, `allow-sandbox`, `allow-always`, `deny`, `timed-out` or
    /// `withdrawn`.
    answer: &'a str,
    ms: u64,
    note: Option<&'a str>,
}

#[derive(Serialize)]
struct Site<'a> {
    env_id: &'a str,
    host: &'a str,
    port: u16,
    verdict: &'a str,
    why: Option<&'a str>,
}

/// Records in the log at `log` that the user was asked.
pub fn asked(log: &Path, asking: &Asking) -> Result<()> {
    append_to(log, SystemTime::now(), "asked", asking)
}

/// Records in the log at `log` how a question ended, `millis` after it was asked.
pub fn answered(log: &Path, asking: &Asking, answer: &str, millis: u64, note: Option<&str>) -> Result<()> {
    let note = note.map(|note| shorten(note, MAX_SUMMARY_CHARS));
    let fields = Answer {
        asking,
        answer,
        ms: millis,
        note: note.as_deref(),
    };
    append_to(log, SystemTime::now(), "answered", fields)
}

/// Records in the log at `log` that Heron's site filter let the sandbox `env_id` reach `host` on
/// `port`, or blocked it (`verdict`), and why when it blocked it.
pub fn site(log: &Path, env_id: &str, host: &str, port: u16, verdict: &str, why: Option<&str>) -> Result<()> {
    let fields = Site {
        env_id,
        host,
        port,
        verdict,
        why,
    };
    append_to(log, SystemTime::now(), "site", fields)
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
    /// The user was asked before a tool call, or about a site a sandbox tried.
    Asked {
        question_id: String,
        call_id: Option<String>,
        rule: String,
        env_id: Option<String>,
        host: Option<String>,
    },
    /// How a question ended: the user's answer, or that none came.
    Answered {
        question_id: String,
        call_id: Option<String>,
        answer: String,
        ms: u64,
        note: Option<String>,
        env_id: Option<String>,
        host: Option<String>,
    },
    /// Heron's site filter let a sandbox reach a site, or blocked it: once per sandbox, site,
    /// port and verdict.
    Site {
        env_id: String,
        host: String,
        port: u16,
        /// `allowed` or `blocked`.
        verdict: String,
        /// Why it was blocked: `not-listed`, `rule`, `refused-by-user`, `no-name`,
        /// `private-address`, `quiet`, `http-only`, `other-site` (a request inside HTTPS for
        /// another site than the connection was opened for), `bad-certificate` (the site's own).
        why: Option<String>,
    },
}

fn rfc3339<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
    let text = String::deserialize(deserializer)?;
    humantime::parse_rfc3339(&text).map_err(serde::de::Error::custom)
}

/// Reads the log as it grows: every call returns the lines added since the last one.
///
/// It follows the log by its name. When the log is moved aside at the end of a month, the
/// lines added to the old file until then are read first, then the new file from its start.
/// A writer that adds its line to the old file after that is so late that the line is only
/// read by the next `Tail`, from the month file.
pub struct Tail {
    path: PathBuf,
    /// How far back the first read reaches; `None` once it is done.
    backlog: Option<u64>,
    /// The file being followed, and where its last line read ends.
    following: Option<(File, u64)>,
}

impl Tail {
    /// A reader of the action log whose first read begins `backlog` bytes before the end, so
    /// that a log months long is not read whole just to show recent history.
    pub fn of_log(backlog: u64) -> Result<Self> {
        Ok(Self::at(path()?, backlog))
    }

    /// A reader of the log at `path`. Its first read takes the last `backlog` bytes, from the
    /// month files beside it too when the log is shorter than that.
    pub fn at(path: PathBuf, backlog: u64) -> Self {
        Self {
            path,
            backlog: Some(backlog),
            following: None,
        }
    }

    pub fn read_new(&mut self) -> Result<Vec<Entry>> {
        let latest = match File::open(&self.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            other => Some(other.with_context(|| format!("could not open {}", self.path.display()))?),
        };
        if let Some(backlog) = self.backlog {
            let entries = self.read_backlog(latest, backlog)?;
            self.backlog = None;
            return Ok(entries);
        }
        let mut entries = Vec::new();
        if let Some((file, end)) = &mut self.following {
            *end = read_lines(file, *end, &mut entries)?;
        }
        let Some(latest) = latest else { return Ok(entries) };
        if let Some((file, _)) = &self.following
            && same_file(file, &latest)?
        {
            return Ok(entries);
        }
        // The log was moved aside, or deleted and begun again: the new one is read whole.
        let end = read_lines(&latest, 0, &mut entries)?;
        self.following = Some((latest, end));
        Ok(entries)
    }

    /// The first read: the last `backlog` bytes of the log and of the month files before it,
    /// taken newest first and given oldest first.
    fn read_backlog(&mut self, latest: Option<File>, backlog: u64) -> Result<Vec<Entry>> {
        let mut left = backlog;
        let mut newest_first = Vec::new();
        if let Some(latest) = latest {
            let mut entries = Vec::new();
            let end = read_last(&latest, &mut left, &mut entries)?;
            newest_first.push(entries);
            self.following = Some((latest, end));
        }
        for month in months(&self.path)?.iter().rev() {
            if left == 0 {
                break;
            }
            let file = File::open(month).with_context(|| format!("could not open {}", month.display()))?;
            let mut entries = Vec::new();
            read_last(&file, &mut left, &mut entries)?;
            newest_first.push(entries);
        }
        Ok(newest_first.into_iter().rev().flatten().collect())
    }
}

/// Reads the last `left` bytes of `file` at most, and takes what it read from `left`. Returns
/// where its last whole line ends.
fn read_last(file: &File, left: &mut u64, entries: &mut Vec<Entry>) -> Result<u64> {
    let len = file.metadata()?.len();
    let from = len.saturating_sub(*left);
    *left -= len - from;
    read_lines(file, from, entries)
}

/// Reads `file` from `from` to its end into `entries`. Returns where its last whole line ends.
fn read_lines(mut file: &File, from: u64, entries: &mut Vec<Entry>) -> Result<u64> {
    let len = file.metadata()?.len();
    // A file shorter than last time was emptied and written anew.
    let from = if from > len { 0 } else { from };
    if from == len {
        return Ok(from);
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(from))?;
    file.take(len - from).read_to_end(&mut bytes)?;
    // A line still being written has no newline yet; it is read next time.
    let complete = bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1);
    // A line that does not parse is the cut-off first line of the backlog, or an event
    // written by a newer version.
    entries.extend(
        bytes[..complete]
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Entry>(line).ok()),
    );
    Ok(from + complete as u64)
}

fn same_file(one: &File, other: &File) -> Result<bool> {
    let (one, other) = (one.metadata()?, other.metadata()?);
    Ok((one.dev(), one.ino()) == (other.dev(), other.ino()))
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt, sync::Barrier, thread};

    use serde_json::json;

    use super::*;

    /// A folder of its own in the temporary one.
    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("heron-audit-test-{}", crate::random_hex(12).unwrap()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn at(time: &str) -> SystemTime {
        humantime::parse_rfc3339(time).unwrap()
    }

    /// Writes a `reaped` event at `time`; its `overdue_secs` is a mark the tests tell lines apart by.
    fn mark(log: &Path, time: &str, overdue_secs: u64) {
        let fields = Reaped {
            env_id: "e",
            overdue_secs,
        };
        append_to(log, at(time), "reaped", fields).unwrap();
    }

    fn marks_of(entries: Vec<Entry>) -> Vec<u64> {
        entries
            .into_iter()
            .map(|entry| match entry.event {
                Event::Reaped { overdue_secs, .. } => overdue_secs,
                other => panic!("only marks were written, got {other:?}"),
            })
            .collect()
    }

    /// The marks in a file, in its order. Every line has to be whole.
    fn marks_in(file: &Path) -> Vec<u64> {
        let text = fs::read_to_string(file).unwrap();
        marks_of(text.lines().map(|line| serde_json::from_str(line).unwrap()).collect())
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn short_text_is_kept_and_long_text_is_cut_between_characters() {
        assert_eq!(shorten("héllo", 5), "héllo");
        assert_eq!(shorten("héllo wörld", 2), "hé…[+9 more characters]");
    }

    #[test]
    fn long_strings_are_cut_at_any_depth_and_other_values_survive() {
        let long = "x".repeat(MAX_ARGUMENT_CHARS + 10);
        let arguments = json!({ "env_id": "debian-13-abc123", "timeout_secs": 5, "nested": [{ "content": long }] });
        let logged = logged_arguments(arguments.as_object().unwrap());
        assert_eq!(logged["env_id"], "debian-13-abc123");
        assert_eq!(logged["timeout_secs"], 5);
        let content = logged["nested"][0]["content"].as_str().unwrap();
        assert!(content.ends_with("…[+10 more characters]"));
        assert_eq!(content.chars().filter(|&c| c == 'x').count(), MAX_ARGUMENT_CHARS);
    }

    /// One refused call wrote 3 MB into the log: the keys of its arguments, their items and
    /// numbers were kept whole, and so were its tool, client and env_id.
    #[test]
    fn a_call_of_megabytes_adds_kilobytes_to_the_log_and_says_what_it_left_out() {
        let dir = folder();
        let log = dir.join("actions.jsonl");
        let big = "x".repeat(1_000_000);
        let mut arguments = Map::new();
        arguments.insert("command".into(), "ls".into());
        arguments.insert("env_id".into(), big.clone().into());
        arguments.insert("junk".into(), json!(vec![1; 300_000]));
        for i in 0..20_000 {
            arguments.insert(format!("key-{i:05}"), json!(i));
        }
        arguments.insert(big.clone(), json!(1));
        let call_id = call_at(&log, "s1", Some(&big), &big, Some(&arguments)).unwrap();
        result_at(&log, &call_id, &big, Some(&big), false, 1, &big).unwrap();
        let text = fs::read_to_string(&log).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(
            text.len() < 80 * 1024,
            "the call and its result took {} bytes",
            text.len()
        );
        let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let logged = &lines[0]["arguments"];
        assert_eq!(logged["command"], "ls", "what fits is kept");
        assert!(
            logged["env_id"]
                .as_str()
                .unwrap()
                .ends_with("…[+995904 more characters]")
        );
        assert!(
            logged.get("junk").is_none(),
            "an argument too long for what is left is left out"
        );
        let note = logged["…"].as_str().unwrap();
        assert!(note.starts_with("[+"), "{note}");
        assert!(note.ends_with(" bytes, left out]"), "{note}");
    }

    /// The longest arguments a tool takes, once their strings are cut: a command and the folder
    /// it runs in, each of characters written as `\u0001`.
    #[test]
    fn the_longest_arguments_a_tool_takes_are_cut_no_further() {
        let dir = folder();
        let log = dir.join("actions.jsonl");
        let odd = "\u{1}".repeat(MAX_ARGUMENT_CHARS + 1);
        let arguments = json!({"env_id": "debian-13-abc123", "command": odd, "cwd": odd, "timeout_secs": 3600});
        call_at(&log, "s1", Some("omp 1.0"), "exec", arguments.as_object()).unwrap();
        let line: Value = serde_json::from_str(&fs::read_to_string(&log).unwrap()).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let cut = shorten(&odd, MAX_ARGUMENT_CHARS);
        assert!(cut.ends_with("…[+1 more characters]"));
        let expected = json!({"env_id": "debian-13-abc123", "command": cut, "cwd": cut, "timeout_secs": 3600});
        assert_eq!(line["arguments"], expected);
    }

    #[test]
    fn the_reader_understands_what_the_writer_writes() {
        let dir = folder();
        let path = dir.join("actions.jsonl");
        let now = at("2026-11-20T21:00:00Z");
        let mut tail = Tail::at(path.clone(), u64::MAX);
        assert!(
            tail.read_new().unwrap().is_empty(),
            "a log that does not exist yet has no lines"
        );

        let arguments = json!({ "env_id": "debian-13-abc123", "command": "ls" });
        append_to(
            &path,
            now,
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
        append_to(&path, now, "result", outcome).unwrap();
        let first = tail.read_new().unwrap();
        append_to(
            &path,
            now,
            "reaped",
            Reaped {
                env_id: "debian-13-abc123",
                overdue_secs: 5,
            },
        )
        .unwrap();
        let second = tail.read_new().unwrap();
        fs::remove_dir_all(&dir).unwrap();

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

    #[test]
    fn a_new_month_moves_the_log_aside_and_the_same_month_does_not() {
        let dir = folder();
        let log = dir.join("actions.jsonl");
        mark(&log, "2026-10-01T00:00:00Z", 1);
        mark(&log, "2026-10-31T23:59:59.999Z", 2);
        assert_eq!(names(&dir), ["actions.jsonl"], "October is not over yet");

        // Midnight in UTC begins November, whatever the time zone of the writer.
        mark(&log, "2026-11-01T00:00:00Z", 3);
        mark(&log, "2026-11-30T23:59:00Z", 4);
        assert_eq!(names(&dir), ["actions-2026-10.jsonl", "actions.jsonl"]);
        let october = dir.join("actions-2026-10.jsonl");
        assert_eq!(marks_in(&october), [1, 2]);
        assert_eq!(marks_in(&log), [3, 4]);
        let mode = fs::metadata(&october).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "commands can hold secrets");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_month_file_is_never_replaced() {
        let dir = folder();
        let log = dir.join("actions.jsonl");
        let kept = dir.join("actions-2026-10.jsonl");
        fs::write(&kept, "kept from before\n").unwrap();
        mark(&log, "2026-10-31T12:00:00Z", 1);
        mark(&log, "2026-11-01T12:00:00Z", 2);
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept from before\n");
        assert_eq!(marks_in(&log), [1, 2], "the log goes on as it was");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writers_finding_the_month_over_at_once_lose_nothing() {
        const WRITERS: u64 = 8;
        const EACH: u64 = 25;
        let mut expected: Vec<u64> = (1..=WRITERS)
            .flat_map(|writer| (0..EACH).map(move |line| writer * 1000 + line))
            .chain([0])
            .collect();
        expected.sort_unstable();
        for _ in 0..20 {
            let dir = folder();
            let log = dir.join("actions.jsonl");
            mark(&log, "2026-10-31T23:59:59Z", 0);
            let start = Barrier::new(WRITERS as usize);
            thread::scope(|scope| {
                for writer in 1..=WRITERS {
                    let (log, start) = (&log, &start);
                    scope.spawn(move || {
                        start.wait();
                        for line in 0..EACH {
                            mark(log, "2026-11-01T00:00:00Z", writer * 1000 + line);
                        }
                    });
                }
            });
            assert_eq!(names(&dir), ["actions-2026-10.jsonl", "actions.jsonl"]);
            let october = marks_in(&dir.join("actions-2026-10.jsonl"));
            // A writer that opened the log just before it moved may add its line to October's,
            // but October's file is the log October began, never a newer one.
            assert_eq!(october[0], 0);
            assert_eq!(first_month(&File::open(&log).unwrap()).as_deref(), Some("2026-11"));
            let mut written = [october, marks_in(&log)].concat();
            written.sort_unstable();
            assert_eq!(written, expected, "every line is in one of the two files, once");
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn the_reader_reaches_back_into_earlier_months_and_follows_the_log_into_a_new_one() {
        let dir = folder();
        let log = dir.join("actions.jsonl");
        mark(&log, "2026-09-30T10:00:00Z", 1);
        mark(&log, "2026-10-01T10:00:00Z", 2);
        mark(&log, "2026-10-02T10:00:00Z", 3);
        mark(&log, "2026-11-01T10:00:00Z", 4);
        let read = |tail: &mut Tail| marks_of(tail.read_new().unwrap());

        assert_eq!(read(&mut Tail::at(log.clone(), u64::MAX)), [1, 2, 3, 4], "oldest first");
        // A backlog that ends five bytes into October's next-to-last line takes the last only.
        let october = fs::read_to_string(dir.join("actions-2026-10.jsonl")).unwrap();
        let last_line = october.lines().last().unwrap().len() as u64 + 1;
        let backlog = fs::metadata(&log).unwrap().len() + last_line + 5;
        assert_eq!(read(&mut Tail::at(log.clone(), backlog)), [3, 4]);

        let mut tail = Tail::at(log.clone(), 0);
        assert!(read(&mut tail).is_empty());
        mark(&log, "2026-11-30T10:00:00Z", 5);
        assert_eq!(read(&mut tail), [5]);
        let was_read = fs::metadata(&log).unwrap().len();
        // December moves November aside. A writer that opened the log just before adds its line
        // to November's file, and the new log grows longer than the old one was.
        mark(&log, "2026-12-01T10:00:00Z", 6);
        mark(&dir.join("actions-2026-11.jsonl"), "2026-11-30T23:59:59.999Z", 7);
        for later in 8..12 {
            mark(&log, "2026-12-01T10:00:01Z", later);
        }
        assert!(fs::metadata(&log).unwrap().len() > was_read);
        assert_eq!(read(&mut tail), [7, 6, 8, 9, 10, 11]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
