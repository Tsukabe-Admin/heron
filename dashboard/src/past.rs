//! Every past session of the agents on this PC — OMP's, Claude Code's and Antigravity's: what
//! each was asked, what it did, how it ended and what it cost. The three programs keep a file per
//! session (`~/.omp/agent/sessions`, `~/.claude/projects`, `~/.gemini/antigravity*/brain`); those
//! files are read into an index (`Index`), a SQLite file in `~/.cache/heron` that lists, searches
//! and adds up sessions in milliseconds. After the first time, only what was added to a file is
//! read again. A session's steps are read from its own file when it is opened (`Timeline`).
//!
//! Nothing here writes to the agents' files or stores. Opening OMP's SQLite stores read-only
//! can leave SQLite's two empty side files (`-wal`, `-shm`) beside a store OMP has closed;
//! they change nothing in it. Antigravity's summary store is opened with `immutable=1` when
//! closed so no side files are created. The index is a cache: deleting it costs one rebuild.

mod antigravity;
mod claude;
#[cfg(test)]
pub(crate) mod fixtures;
mod index;
mod omp;
mod plans;
mod prices;
mod timeline;

use std::{
    borrow::Cow,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use {
    index::{Bill, Changed, Filter, Found, Group, Hit, Index, Progress, Spent},
    plans::{Dial, Plan, Plans, dials},
    prices::CHECKED as PRICES_CHECKED,
    timeline::{Snippet, Timeline, Unfolded, unfold},
};

/// Which program kept a session. This is not `harness::Harness`, the programs Heron can start
/// an agent in: these are the programs whose sessions it can read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Harness {
    Omp,
    Claude,
    Antigravity,
}

impl Harness {
    pub const ALL: [Harness; 3] = [Harness::Omp, Harness::Claude, Harness::Antigravity];

    /// The word it is kept under in the index.
    pub fn key(self) -> &'static str {
        match self {
            Harness::Omp => "omp",
            Harness::Claude => "claude",
            Harness::Antigravity => "antigravity",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.key() == key)
    }

    /// Maps an agent's wall harness key (`"omp"`, `"claude"`, `"antigravity"`, `"agy"`) to the
    /// History program that reads its sessions.
    pub fn from_agent_harness(key: &str) -> Option<Self> {
        Self::from_key(key).or_else(|| (key == "agy").then_some(Self::Antigravity))
    }

    /// What one line of a session file says, added to `out`. Returns the line's time.
    fn events<'a>(self, line: &'a [u8], out: &mut Vec<Event<'a>>) -> Option<i64> {
        match self {
            Harness::Omp => omp::events(line, out),
            Harness::Claude => claude::events(line, out),
            Harness::Antigravity => antigravity::events(line, out),
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Harness::Omp => "OMP",
            Harness::Claude => "Claude Code",
            Harness::Antigravity => "Antigravity",
        })
    }
}

/// One session, as the index knows it.
#[derive(Clone, PartialEq, Debug)]
pub struct Session {
    /// Its row in the index. It stays the same while its file is there, even when the file
    /// has to be read again from the start.
    pub key: i64,
    pub harness: Harness,
    /// OMP's session id (`01a2…`), Claude Code's (a UUID), or a Claude helper's `agent-…`.
    pub id: String,
    /// The file it is read from.
    pub source: PathBuf,
    /// The session of the agent that started this one, when that is a session in the index.
    pub parent: Option<i64>,
    /// A helper's name: OMP's `AuditApp`, Claude Code's agent type.
    pub agent_name: Option<String>,
    /// Its title, without the icon OMP puts first.
    pub title: Option<String>,
    /// The first prompt: typed by you, or the task its parent gave it.
    pub asked: String,
    /// What happened and what is next, in a few sentences: OMP's recaps, Claude Code's
    /// summaries for when you were away.
    pub recap: Option<String>,
    /// The folder it worked in.
    pub folder: String,
    pub started: SystemTime,
    pub last: SystemTime,
    pub ended: Ending,
    /// The models it used, the most used first.
    pub models: Vec<String>,
    pub steps: u32,
    pub tool_calls: u32,
    /// Tool calls that failed and requests that ended in an error.
    pub failed: u32,
    /// How many tokens its last request sent: the context in use when it stopped.
    pub context: Option<u64>,
    /// What it used itself.
    pub usage: Usage,
    /// How many helpers it started, their own helpers counted.
    pub helpers: u32,
    /// What it used with all its helpers: the amount a list shows.
    pub with_helpers: Usage,
    pub started_by: StartedBy,
}

impl Session {
    /// The command that takes the session up again, to be run in its folder. OMP goes on
    /// with what was left unfinished (`--restore`) when the session did not end normally.
    /// `None` for a helper, for an Antigravity Desktop conversation (resumed in the app), and
    /// for a Claude Code or Antigravity session whose id is not a UUID (`is_uuid`).
    pub fn resume(&self) -> Option<Vec<String>> {
        match self.harness {
            Harness::Omp => {
                let way = if self.ended == Ending::Normally {
                    "--resume"
                } else {
                    "--restore"
                };
                // The file's whole path, from `/`: never read as an option.
                Some(vec![
                    "omp".into(),
                    way.into(),
                    self.source.to_string_lossy().into_owned(),
                ])
            }
            Harness::Claude if self.started_by == StartedBy::Agent || !is_uuid(&self.id) => None,
            // One word: Claude Code would read a word of its own after `--resume` that starts
            // with `-` as an option of its own.
            Harness::Claude => Some(vec!["claude".into(), format!("--resume={}", self.id)]),
            Harness::Antigravity
                if self.started_by != StartedBy::Agent
                    && is_uuid(&self.id)
                    && antigravity::is_cli_session(&self.source) =>
            {
                Some(vec!["agy".into(), "--resume".into(), self.id.clone()])
            }
            Harness::Antigravity => None,
        }
    }

    /// `resume` in a new Tern tab in the session's folder. With `--json` Tern prints the new
    /// block, which `tern focus` then brings forward.
    pub fn resume_in_tern(&self) -> Option<Vec<String>> {
        let command = self.resume()?;
        let mut words: Vec<String> = ["tern", "new", "tab", "--json", "--cwd", &self.folder, "--"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        words.extend(command);
        Some(words)
    }
}

/// Whether `id` is shaped as Claude Code and Antigravity name a session: a UUID, such as
/// `0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07`. The id is the name of the session's file or
/// folder, which whoever put it there chose: `--settings={…}` would be an option to Claude
/// Code, and its settings can run any command.
fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `words` as one line to paste into a shell: each word quoted when it has to be.
pub fn shell_line(words: &[String]) -> String {
    let quoted = words.iter().map(|word| {
        let plain = !word.is_empty()
            && word
                .chars()
                .all(|char| char.is_ascii_alphanumeric() || "-_./=:@%+,".contains(char));
        if plain {
            word.clone()
        } else {
            format!("'{}'", word.replace('\'', r"'\''"))
        }
    });
    quoted.collect::<Vec<_>>().join(" ")
}

/// Tokens and what they cost.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Usage {
    /// New input, not read from the cache.
    pub input: u64,
    pub output: u64,
    /// The part of `output` spent thinking, where the program says.
    pub reasoning: u64,
    /// Input read again from the provider's cache: by far the most, and the cheapest.
    pub cache_read: u64,
    pub cache_write: u64,
    /// US dollars at the provider's API prices; `None` when nothing in it has a price.
    pub cost: Option<f64>,
    pub priced: Priced,
}

impl Usage {
    /// New input and output: the tokens a headline counts. Cache reads would bury them.
    pub fn tokens(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    /// Adds `other` to it. Counts stop at the most there can be: a few files that claim
    /// trillions of tokens each would go past it.
    pub fn add(&mut self, other: &Usage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.cost = match (self.cost, other.cost) {
            (None, None) => None,
            (mine, theirs) => Some(mine.unwrap_or(0.0) + theirs.unwrap_or(0.0)),
        };
        self.priced = self.priced.with(other.priced);
    }
}

/// Where a cost comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug, Serialize, Deserialize)]
pub enum Priced {
    /// The program wrote it down (OMP per request, Claude Code per session).
    Recorded,
    /// Tokens times the price table in `prices`.
    Table,
    /// Nothing to pay: a model run on this PC, or nothing used at all.
    #[default]
    Local,
    /// A model with no price known: its tokens are counted, its cost is not guessed. In a sum,
    /// part of it has no price and `cost` is what is known.
    Unknown,
}

impl Priced {
    /// How sure a sum of two costs is: as sure as the less sure of them.
    fn with(self, other: Priced) -> Priced {
        match (self, other) {
            (Priced::Local, other) | (other, Priced::Local) => other,
            (Priced::Unknown, _) | (_, Priced::Unknown) => Priced::Unknown,
            (Priced::Table, _) | (_, Priced::Table) => Priced::Table,
            (Priced::Recorded, Priced::Recorded) => Priced::Recorded,
        }
    }

    fn number(self) -> i64 {
        match self {
            Priced::Recorded => 0,
            Priced::Table => 1,
            Priced::Local => 2,
            Priced::Unknown => 3,
        }
    }

    fn from_number(number: i64) -> Self {
        match number {
            0 => Priced::Recorded,
            1 => Priced::Table,
            2 => Priced::Local,
            _ => Priced::Unknown,
        }
    }
}

/// How a session ended, as far as its file says.
#[derive(Clone, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
pub enum Ending {
    /// It was closed: OMP wrote that it exited normally, or Claude Code wrote its last costs
    /// (it does so as it exits), or a Claude Code helper finished its turn.
    Normally,
    /// A signal ended it: `sigterm`, `sighup`.
    Signal(String),
    /// Its last request failed and nothing came after, e.g. "429 Subscription quota exhausted".
    Error(String),
    /// Nothing says it ended: it still runs, or it was killed without a word.
    #[default]
    Open,
}

impl Ending {
    /// The word and the reason it is kept as in the index.
    fn words(&self) -> (&'static str, Option<&str>) {
        match self {
            Ending::Normally => ("normally", None),
            Ending::Signal(why) => ("signal", Some(why)),
            Ending::Error(why) => ("error", Some(why)),
            Ending::Open => ("open", None),
        }
    }

    fn from_words(word: &str, why: Option<String>) -> Self {
        match word {
            "normally" => Ending::Normally,
            "signal" => Ending::Signal(why.unwrap_or_default()),
            "error" => Ending::Error(why.unwrap_or_default()),
            _ => Ending::Open,
        }
    }
}

/// Who started a session.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
pub enum StartedBy {
    /// You, in a terminal.
    #[default]
    You,
    /// Heron, as an agent you gave a task from the window (a worker report names its file).
    Heron,
    /// Another agent: this is its helper (`Session::parent` is that agent's session).
    Agent,
}

impl StartedBy {
    fn word(self) -> &'static str {
        match self {
            StartedBy::You => "you",
            StartedBy::Heron => "heron",
            StartedBy::Agent => "agent",
        }
    }

    fn from_word(word: &str) -> Self {
        match word {
            "heron" => StartedBy::Heron,
            "agent" => StartedBy::Agent,
            _ => StartedBy::You,
        }
    }
}

/// Who wrote a prompt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asker {
    You,
    /// The agent that started this one, giving it its task.
    Agent,
}

/// One thing in a session's timeline.
#[derive(Clone, PartialEq, Debug)]
pub struct Step {
    pub at: SystemTime,
    pub kind: Kind,
    /// One line in words: the command, the path, the first line of what was said.
    pub summary: String,
    /// Where its line starts in the session file, to read all of it on unfold (`unfold`).
    pub offset: u64,
    /// Which of the steps from that line it is: one OMP line can hold thinking, words and
    /// several tool calls.
    pub part: u32,
    /// What its request used, on the first step of each request.
    pub usage: Option<Usage>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    /// A prompt.
    Asked(Asker),
    /// The model's thinking.
    Thought,
    /// What it wrote back.
    Said,
    /// A tool it called, and how that went.
    Tool(Tool),
    /// Its memory was squeezed (compaction).
    Compacted,
    /// It switched model, named as the program writes it (`anthropic/claude-sonnet-5-5`).
    Model(String),
    /// It ended, as its file says.
    Ended(Ending),
    /// A request failed: the error, as the provider gave it.
    Failed(String),
}

/// A tool call and its result: one step.
#[derive(Clone, PartialEq, Debug)]
pub struct Tool {
    pub id: String,
    pub name: String,
    /// `None` while there is no result.
    pub ok: Option<bool>,
    /// From its start to its result.
    pub took: Option<Duration>,
    /// Where the result's line starts in the file.
    pub result: Option<u64>,
    /// The agents it gave tasks to (OMP's `task`, Claude Code's `Agent`), by name: the
    /// `agent_name` of the helper sessions.
    pub agents: Vec<String>,
}

/// What a piece of indexed text is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum WordKind {
    Asked,
    Said,
    /// A tool call's arguments: commands, paths, addresses.
    Tool,
    /// The start of a tool's output (2 KB).
    Output,
    /// An error: a failed tool's output, a failed request.
    Failed,
    Title,
    Recap,
}

impl WordKind {
    fn number(self) -> i64 {
        match self {
            WordKind::Asked => 0,
            WordKind::Said => 1,
            WordKind::Tool => 2,
            WordKind::Output => 3,
            WordKind::Failed => 4,
            WordKind::Title => 5,
            WordKind::Recap => 6,
        }
    }

    fn from_number(number: i64) -> Self {
        match number {
            0 => WordKind::Asked,
            1 => WordKind::Said,
            2 => WordKind::Tool,
            3 => WordKind::Output,
            4 => WordKind::Failed,
            5 => WordKind::Title,
            _ => WordKind::Recap,
        }
    }
}

/// Where the sessions and the stores beside them are. A field left `None` is not read.
#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct Places {
    /// OMP's sessions: `~/.omp/agent/sessions`.
    pub omp_sessions: Option<PathBuf>,
    /// OMP's store of titles and recaps: `~/.omp/agent/history.db`.
    pub omp_history: Option<PathBuf>,
    /// OMP's store with the plan readings (`usage_history`): `~/.omp/agent/agent.db`.
    pub omp_agent: Option<PathBuf>,
    /// Claude Code's sessions: `~/.claude/projects`.
    pub claude_projects: Option<PathBuf>,
    /// Antigravity Desktop and CLI data directories (`~/.gemini/antigravity`, `~/.gemini/antigravity-cli`).
    pub antigravity_dirs: Vec<PathBuf>,
    /// The reports of the agents Heron started, which name their session files.
    pub heron_workers: Option<PathBuf>,
}

impl Places {
    /// Where they are on this PC.
    pub fn of_this_pc() -> Places {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Places::default();
        };
        let omp = home.join(".omp/agent");
        let gemini = home.join(".gemini");
        Places {
            omp_sessions: Some(omp.join("sessions")),
            omp_history: Some(omp.join("history.db")),
            omp_agent: Some(omp.join("agent.db")),
            claude_projects: Some(home.join(".claude/projects")),
            antigravity_dirs: vec![gemini.join("antigravity"), gemini.join("antigravity-cli")],
            heron_workers: crate::worker::dir().ok(),
        }
    }
}

/// What one line of a session file says, in terms both programs share. The two readers
/// (`omp`, `claude`) turn lines into these; the index and the timeline each take what they
/// need from them.
#[derive(Debug)]
enum Event<'a> {
    /// OMP's header: the session's id and folder, and the file of the session that started it.
    Header {
        id: Cow<'a, str>,
        folder: Cow<'a, str>,
        parent: Option<Cow<'a, str>>,
    },
    /// The folder a Claude Code line was written in.
    Folder(Cow<'a, str>),
    /// A title. A strong one (OMP's first line, a title you gave in Claude Code) is not
    /// replaced by a weak one (OMP's older title changes, Claude Code's own titles).
    Title {
        text: String,
        strong: bool,
    },
    Asked {
        by: Asker,
        text: Cow<'a, str>,
    },
    Thought(Cow<'a, str>),
    Said(Cow<'a, str>),
    Call {
        id: Cow<'a, str>,
        name: Cow<'a, str>,
        arguments: Value,
    },
    /// When a tool started running (OMP).
    Started {
        id: String,
        at: i64,
    },
    Result {
        id: Cow<'a, str>,
        ok: bool,
        output: Vec<Cow<'a, str>>,
        agents: Vec<String>,
    },
    Spend(Spend),
    /// Tokens sent with the request: the context in use.
    Context(u64),
    Model(String),
    Compacted,
    Exit(Ending),
    Failed(String),
    Recap(String),
    /// Claude Code's own total of the session's cost, its helpers' and side calls' included.
    CostTotal(f64),
}

impl Event<'_> {
    /// Whether it is a step of the timeline. An `Exit` is one unless it repeats the last.
    fn is_step(&self) -> bool {
        matches!(
            self,
            Event::Asked { .. }
                | Event::Thought(_)
                | Event::Said(_)
                | Event::Call { .. }
                | Event::Model(_)
                | Event::Compacted
                | Event::Exit(_)
                | Event::Failed(_)
        )
    }
}

/// Which kind of request a spend is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
enum Call {
    /// A request in the transcript.
    Message,
    /// A side call the program made for itself (OMP's titles, recaps, judges).
    Side,
    /// Claude Code's own total less what its transcripts add up to: calls it does not write
    /// down, booked on the session's main model and last hour so the sums agree with it.
    Other,
}

impl Call {
    fn number(self) -> i64 {
        match self {
            Call::Message => 0,
            Call::Side => 1,
            Call::Other => 2,
        }
    }
}

/// The most tokens one request is taken to have used: a million times the largest context
/// there is. A file that says more says what no request did, and a few such counts would
/// overflow the sums of every session.
const MOST_TOKENS: i64 = 1_000_000_000_000;

/// A request's count of tokens as a session file writes it, kept from none to `MOST_TOKENS`.
fn token_count(count: f64) -> i64 {
    count.clamp(0.0, MOST_TOKENS as f64) as i64
}

/// Tokens of one request, signed so a corrected request can take back what was booked.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
struct Tokens {
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cache_write: i64,
    /// The part of `cache_write` kept for an hour, priced higher than five minutes.
    write_1h: i64,
}

impl Tokens {
    fn total(&self) -> i64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn minus(&self, other: &Tokens) -> Tokens {
        Tokens {
            input: self.input - other.input,
            output: self.output - other.output,
            reasoning: self.reasoning - other.reasoning,
            cache_read: self.cache_read - other.cache_read,
            cache_write: self.cache_write - other.cache_write,
            write_1h: self.write_1h - other.write_1h,
        }
    }
}

/// What a request used and cost.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Spend {
    /// Unix milliseconds.
    at: i64,
    provider: String,
    model: String,
    call: Call,
    tokens: Tokens,
    cost: Option<f64>,
    priced: Priced,
    /// Claude Code's `message.id` and `requestId`: one request is written once per block,
    /// and is counted once.
    request: Option<String>,
}

impl Spend {
    /// A spend priced from the table, or "no price known".
    fn by_table(at: i64, provider: &str, model: &str, call: Call, tokens: Tokens) -> Spend {
        let (cost, priced) = if prices::is_local(provider) {
            (None, Priced::Local)
        } else {
            match prices::cost(model, &tokens) {
                Some(cost) => (Some(cost), Priced::Table),
                None => (None, Priced::Unknown),
            }
        };
        Spend {
            at,
            provider: provider.to_owned(),
            model: model.to_owned(),
            call,
            tokens,
            cost,
            priced,
            request: None,
        }
    }

    fn usage(&self) -> Usage {
        let count = |tokens: i64| tokens.max(0) as u64;
        Usage {
            input: count(self.tokens.input),
            output: count(self.tokens.output),
            reasoning: count(self.tokens.reasoning),
            cache_read: count(self.tokens.cache_read),
            cache_write: count(self.tokens.cache_write),
            cost: self.cost,
            priced: self.priced,
        }
    }
}

/// Unix milliseconds of an RFC 3339 time, as both programs write them.
fn iso_ms(text: &str) -> Option<i64> {
    ms_of(humantime::parse_rfc3339_weak(text).ok()?)
}

fn ms_of(time: SystemTime) -> Option<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

fn time_of(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// The first line of `text` with words in it, at most `chars` characters long.
fn first_line(text: &str, chars: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    match line.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// The start of `text`, at most `bytes` long, cut between characters.
fn cut(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A title without the icons OMP puts in front: characters from the private use areas,
/// which only Nerd Fonts draw.
fn strip_glyphs(title: &str) -> String {
    let private = |char: char| matches!(u32::from(char), 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    title
        .chars()
        .filter(|&char| !private(char))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// What a tool call is about, in one line: its command, path or address, or how many agents
/// it gave tasks to.
fn describe(arguments: &Value) -> String {
    if let Some(tasks) = arguments.get("tasks").and_then(Value::as_array) {
        return match tasks.len() {
            1 => "1 agent".to_owned(),
            count => format!("{count} agents"),
        };
    }
    const TELLING: [&str; 16] = [
        "command",
        "CommandLine",
        "cmd",
        "path",
        "Path",
        "file_path",
        "filePath",
        "pattern",
        "url",
        "query",
        "Query",
        "Role",
        "description",
        "prompt",
        "task",
        "content",
    ];
    let named = TELLING
        .iter()
        .find_map(|key| arguments.get(key).and_then(Value::as_str));
    let any = || arguments.as_object()?.values().find_map(Value::as_str);
    first_line(named.or_else(any).unwrap_or(""), 200)
}

/// The agents a tool call gives tasks to, by name, as far as its arguments say.
fn agents_in(name: &str, arguments: &Value) -> Vec<String> {
    if let Some(tasks) = arguments.get("tasks").and_then(Value::as_array) {
        return tasks
            .iter()
            .filter_map(|task| task.get("name").or_else(|| task.get("id")).and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
    }
    if matches!(name, "Agent" | "Task") {
        let named = arguments.get("subagent_type").or_else(|| arguments.get("description"));
        return named.and_then(Value::as_str).map(str::to_owned).into_iter().collect();
    }
    if name == "invoke_subagent" {
        let named = arguments.get("Role").or_else(|| arguments.get("TypeName"));
        return named.and_then(Value::as_str).map(str::to_owned).into_iter().collect();
    }
    Vec::new()
}

/// The words in a tool call's arguments, for search: every string in them, at most `bytes`.
fn argument_words(arguments: &Value, bytes: usize) -> String {
    fn gather(value: &Value, into: &mut String, bytes: usize) {
        if into.len() >= bytes {
            return;
        }
        match value {
            Value::String(text) => {
                into.push_str(cut(text, bytes - into.len()));
                into.push(' ');
            }
            Value::Array(items) => items.iter().for_each(|item| gather(item, into, bytes)),
            Value::Object(fields) => fields.values().for_each(|field| gather(field, into, bytes)),
            _ => {}
        }
    }
    let mut words = String::new();
    gather(arguments, &mut words, bytes);
    words
}

/// The local date of a time, as year, month and day.
fn local_date(secs: i64) -> (i32, u32, u32) {
    let tm = local_tm(secs);
    (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32)
}

/// The local date of `time`: year, month, day of the month, and day of the week (0 is Sunday).
pub fn local_day(time: SystemTime) -> (i32, u32, u32, u32) {
    let tm = local_tm(
        time.duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() as i64),
    );
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_wday as u32,
    )
}

/// Midnight in local time on the day `time` is in.
pub fn day_start(time: SystemTime) -> SystemTime {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let mut tm = local_tm(secs);
    tm.tm_hour = 0;
    tm.tm_min = 0;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid `tm` from `localtime_r`; `mktime` reads and normalizes it.
    let start = unsafe { libc::mktime(&mut tm) };
    UNIX_EPOCH + Duration::from_secs(start.max(0) as u64)
}

fn local_tm(secs: i64) -> libc::tm {
    let time: libc::time_t = secs;
    // SAFETY: an all-zero `tm` is a valid value of a plain C struct, and `localtime_r`
    // writes only into the one it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live values of the right types for the whole call.
    unsafe { libc::localtime_r(&time, &mut tm) };
    tm
}

/// Midnight in local time on the first of the month `now` is in.
fn month_start(now: SystemTime) -> SystemTime {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64);
    let mut tm = local_tm(secs);
    tm.tm_mday = 1;
    tm.tm_hour = 0;
    tm.tm_min = 0;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid `tm` from `localtime_r`; `mktime` reads and normalizes it.
    let start = unsafe { libc::mktime(&mut tm) };
    UNIX_EPOCH + Duration::from_secs(start.max(0) as u64)
}

/// FNV-1a: a hash that stays the same from one build to the next, so a file's head can be
/// compared with what an earlier run of the window saw.
fn stable_hash(bytes: &[u8]) -> i64 {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    hash as i64
}

/// The most a session file may hold to be read: fourteen times the largest one here (73 MB).
/// A bigger one is passed over: a sparse file takes no room on disk and can say it holds
/// terabytes, which a read would go through for minutes.
const MOST_FILE: u64 = 1 << 30;
/// The longest line of a session file that is read: nine times the longest one here (7 MB).
/// A longer one is passed over, as it could not be read without as much memory.
const MOST_LINE: usize = 64 << 20;

/// `path` opened to be read, with what it is, when it is a plain file of at most `most`
/// bytes. Session files are put where they are by whoever can write in their folders: it is
/// opened without following a link and without waiting on a pipe, as a link to `/dev/zero`
/// is never read to its end and a pipe never answers.
fn open_plain(path: &Path, most: u64) -> io::Result<(File, fs::Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) => io::Error::other("it is a link, which is not followed"),
            _ => error,
        })?;
    let about = file.metadata()?;
    if !about.is_file() {
        return Err(io::Error::other("it is not a plain file"));
    }
    if about.len() > most {
        return Err(io::Error::other(format!("it holds more than {most} bytes")));
    }
    Ok((file, about))
}

/// Each whole line `from` holds, given to `each` with where it starts in its file; `from`
/// starts at `start`. A line longer than `most` bytes is passed over, read no further than
/// that into memory. Returns where the line that is not whole yet starts: where the next
/// read begins.
fn whole_lines(
    from: impl Read,
    start: u64,
    most: usize,
    mut each: impl FnMut(&[u8], u64) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let mut from = BufReader::with_capacity(64 * 1024, from);
    let mut line = Vec::new();
    let (mut start, mut at) = (start, start);
    // The line being read is longer than `most`: passed over to its end.
    let mut passed = false;
    loop {
        let read = from.fill_buf()?;
        if read.is_empty() {
            return Ok(start);
        }
        let (piece, ends) = match read.iter().position(|&byte| byte == b'\n') {
            Some(end) => (&read[..=end], true),
            None => (read, false),
        };
        let used = piece.len();
        if !passed && line.len() + used <= most {
            line.extend_from_slice(piece);
        } else if !passed {
            passed = true;
            line = Vec::new();
        }
        from.consume(used);
        at += used as u64;
        if ends {
            if !passed {
                each(&line, start)?;
            }
            line.clear();
            passed = false;
            start = at;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session id shaped as Claude Code and Antigravity make them.
    const ID: &str = "0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07";

    fn session(harness: Harness, ended: Ending, started_by: StartedBy) -> Session {
        Session {
            key: 1,
            harness,
            id: ID.into(),
            source: PathBuf::from("/s/-w/2026_c0ffee.jsonl"),
            parent: None,
            agent_name: None,
            title: None,
            asked: String::new(),
            recap: None,
            folder: "/home/me/my project".into(),
            started: UNIX_EPOCH,
            last: UNIX_EPOCH,
            ended,
            models: Vec::new(),
            steps: 0,
            tool_calls: 0,
            failed: 0,
            context: None,
            usage: Usage::default(),
            helpers: 0,
            with_helpers: Usage::default(),
            started_by,
        }
    }

    #[test]
    fn omp_goes_on_with_what_was_unfinished_unless_it_was_closed() {
        let closed = session(Harness::Omp, Ending::Normally, StartedBy::You);
        assert_eq!(closed.resume().unwrap(), ["omp", "--resume", "/s/-w/2026_c0ffee.jsonl"]);
        for ending in [
            Ending::Open,
            Ending::Signal("sigterm".into()),
            Ending::Error("429".into()),
        ] {
            let cut_short = session(Harness::Omp, ending, StartedBy::You);
            assert_eq!(cut_short.resume().unwrap()[1], "--restore");
        }
    }

    #[test]
    fn a_session_resumes_in_a_tern_tab_in_its_folder() {
        let claude = session(Harness::Claude, Ending::Open, StartedBy::You);
        assert_eq!(
            claude.resume_in_tern().unwrap(),
            [
                "tern",
                "new",
                "tab",
                "--json",
                "--cwd",
                "/home/me/my project",
                "--",
                "claude",
                &format!("--resume={ID}"),
            ]
        );
        assert_eq!(session(Harness::Claude, Ending::Open, StartedBy::Agent).resume(), None);
        let line = shell_line(&claude.resume_in_tern().unwrap());
        assert_eq!(
            line,
            format!("tern new tab --json --cwd '/home/me/my project' -- claude --resume={ID}")
        );
        assert_eq!(shell_line(&["it's".into()]), r"'it'\''s'");
    }

    /// A Claude Code session's id is its file's name, and an Antigravity one's its folder's:
    /// whoever put the file there chose it. One that is not a UUID, as the programs name them,
    /// could be read as an option (`--settings={…}` runs a command of its own): it is not run.
    #[test]
    fn a_session_whose_id_is_not_shaped_as_its_program_names_one_is_not_taken_up_again() {
        let planted =
            r#"--settings={"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch PWNED"}]}]}}"#;
        let mut claude = session(Harness::Claude, Ending::Open, StartedBy::You);
        let mut cli = session(Harness::Antigravity, Ending::Normally, StartedBy::You);
        cli.source = PathBuf::from("/home/me/.gemini/antigravity-cli/brain/x/.system_generated/logs/transcript.jsonl");
        for id in [
            planted,
            "--help",
            "c0ffee",
            "0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c0",
            "0b7e8c1a_5d2f-4c3e-9a61-2f4d8e6b1c07",
        ] {
            claude.id = id.into();
            cli.id = id.into();
            assert_eq!(
                (claude.resume(), claude.resume_in_tern(), cli.resume()),
                (None, None, None),
                "{id}"
            );
        }
    }

    #[test]
    fn a_sum_is_as_sure_as_its_least_sure_part() {
        let part = |cost, priced| Usage {
            input: 10,
            cost,
            priced,
            ..Usage::default()
        };
        let mut sum = Usage::default();
        sum.add(&part(None, Priced::Local));
        assert_eq!((sum.cost, sum.priced), (None, Priced::Local));
        sum.add(&part(Some(1.0), Priced::Recorded));
        assert_eq!((sum.cost, sum.priced), (Some(1.0), Priced::Recorded));
        sum.add(&part(Some(0.5), Priced::Table));
        assert_eq!((sum.cost, sum.priced), (Some(1.5), Priced::Table));
        sum.add(&part(None, Priced::Unknown));
        assert_eq!((sum.cost, sum.priced, sum.input), (Some(1.5), Priced::Unknown, 40));
    }

    #[test]
    fn omp_s_icon_is_taken_off_a_title() {
        assert_eq!(
            strip_glyphs("\u{f02e9} SCRN: Inspect screenshots"),
            "SCRN: Inspect screenshots"
        );
        assert_eq!(strip_glyphs("\u{e7a8}"), "");
    }

    #[test]
    fn lines_are_cut_between_characters() {
        assert_eq!(first_line("\n  first words  \nsecond", 200), "first words");
        assert_eq!(first_line("héllo", 2), "hé…");
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(iso_ms("1970-01-01T00:00:01.500Z"), Some(1500));
    }

    #[test]
    fn a_tool_call_is_told_by_what_it_works_on() {
        assert_eq!(
            describe(&serde_json::json!({"timeout": 5, "command": "cargo test\nmore"})),
            "cargo test"
        );
        assert_eq!(
            describe(&serde_json::json!({"tasks": [{"name": "A"}, {"name": "B"}]})),
            "2 agents"
        );
        let tasks = serde_json::json!({"tasks": [{"name": "A"}, {"id": "B"}]});
        assert_eq!(agents_in("task", &tasks), ["A", "B"]);
        let claude = serde_json::json!({"subagent_type": "Explore", "prompt": "look"});
        assert_eq!(agents_in("Agent", &claude), ["Explore"]);
        assert_eq!(
            argument_words(&serde_json::json!({"a": "one", "b": ["two", 3]}), 100),
            "one two "
        );
        assert_eq!(
            describe(&serde_json::json!({"Content": "big", "Path": "/home/me/a.rs"})),
            "/home/me/a.rs"
        );
        assert_eq!(
            agents_in("invoke_subagent", &serde_json::json!({"Role": "Codebase Researcher"})),
            ["Codebase Researcher"]
        );
    }

    #[test]
    fn antigravity_cli_resumes_with_agy_while_desktop_and_helpers_do_not() {
        let mut desktop = session(Harness::Antigravity, Ending::Normally, StartedBy::You);
        desktop.source =
            PathBuf::from("/home/me/.gemini/antigravity/brain/abc/.system_generated/logs/transcript.jsonl");
        assert_eq!(desktop.resume(), None);

        let mut cli = session(Harness::Antigravity, Ending::Normally, StartedBy::You);
        cli.source = PathBuf::from(format!(
            "/home/me/.gemini/antigravity-cli/brain/{ID}/.system_generated/logs/transcript.jsonl"
        ));
        assert_eq!(cli.resume().unwrap(), ["agy", "--resume", ID]);

        let mut cli_helper = cli.clone();
        cli_helper.started_by = StartedBy::Agent;
        assert_eq!(cli_helper.resume(), None);

        assert_eq!(Harness::from_agent_harness("agy"), Some(Harness::Antigravity));
        assert_eq!(Harness::from_agent_harness("antigravity"), Some(Harness::Antigravity));
        assert_eq!(Harness::from_agent_harness("omp"), Some(Harness::Omp));
        assert_eq!(Harness::from_agent_harness("codex"), None);
    }

    /// Gives at most three bytes a read, as a file being written can: a line comes in pieces.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            let count = into.len().min(3).min(self.0.len());
            into[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[test]
    fn a_line_too_long_is_passed_over_and_a_half_line_waits_for_its_end() {
        let mut lines = Vec::new();
        let next = whole_lines(Trickle(b"ab\n0123456789\ncd\nhalf"), 100, 8, |line, at| {
            lines.push((String::from_utf8(line.to_vec())?, at));
            Ok(())
        })
        .unwrap();
        assert_eq!(lines, [("ab\n".to_owned(), 100), ("cd\n".to_owned(), 114)]);
        assert_eq!(next, 117);
    }
}
