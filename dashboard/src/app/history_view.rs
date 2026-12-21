//! History: every past session of the agents on this PC, what they used, and what agents did
//! in sandboxes, in a view over the whole window with a tab for each.
//!
//! The sessions come from the index (`past::Index`). One thread writes it while History is
//! open (`write_index`): it reads what was added to the session files when History opens, every
//! five seconds after, and when the agents on the wall change. What the page shows is asked of
//! the index on threads of their own (`App::reading`), so the window never waits on the disk.
//! An open session's steps are read from its own file by a thread that follows the file while
//! it grows (`follow`).

use std::{
    collections::HashMap,
    fmt, fs,
    future::Future,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc as channel},
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, bail};
use iced::{
    Center, Color, Element, Fill, Padding, Point, Rectangle, Renderer, Size, Subscription, Task, Theme,
    alignment::Horizontal,
    futures::channel::mpsc,
    mouse,
    widget::{
        Column, Row, button, canvas, column, container,
        operation::{RelativeOffset, snap_to, snap_to_end},
        pick_list, rich_text, row, scrollable, space, stack,
        text::{self, LineHeight, Span as Piece, Wrapping},
        text_input,
    },
};
use serde_json::Value;

use super::{
    App, BETWEEN, BUTTON_PAD, GUTTER, LABEL, Message, Open, PAD, VIEW_EDGE, VIEW_GAP, VIEW_PAD, WIDE, ago, background,
    card, card_name, heading, link, part, press, show_in_tern,
};
use crate::{
    change, graph,
    look::{self, FIELD_PAD, ON_VIEW, ON_VIEW_SOFT, PROGRAMS, Press, Square, Tone, cut, fact, name, title, typed},
    model::{Detail, Item},
    past::{
        self, Asker, Bill, Changed, Dial, Ending, Filter, Found, Group, Harness, Hit, Index, Kind, Places, Plan, Plans,
        Priced, Progress, Session, Spent, StartedBy, Step, Timeline, Tool, Unfolded, Usage, WordKind,
    },
    prose,
};

/// How many steps of a session are shown at a time, and how many sessions of a list.
const STEPS: usize = 200;
const SESSIONS: usize = 60;
/// How many lines of a tool's output an unfolded step shows, and of its arguments.
const OUTPUT_LINES: usize = 60;
const ARGUMENT_LINES: usize = 20;
/// How many matching steps of a session a search shows.
const HITS: usize = 3;
/// How many rows each list of Usage has.
const ROWS: usize = 10;
/// How many folders the folder picker offers.
const PICKED_FOLDERS: usize = 40;
/// How often the index reads what was added while History is open, and how often the file
/// of an open session is looked at.
const REFRESH_EVERY: Duration = Duration::from_secs(5);
const FOLLOW_EVERY: Duration = Duration::from_secs(1);
/// How long a session that did not close may go unwritten before it counts as never closed.
const QUIET: Duration = Duration::from_secs(600);
/// How long a resume waits for the wall to show the agent it started, before the session may
/// be taken up again.
const RESUME_WAIT: Duration = Duration::from_secs(30);
/// A refresh says how far it is only once it has taken this long, and then at most this often:
/// the first one reads every session there is, the others take milliseconds.
const SLOW: Duration = Duration::from_millis(300);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// While the first refresh runs, the list is asked again this often, so it fills as it reads.
const LIST_WHILE_READING: Duration = Duration::from_secs(2);
/// A reading of a plan's limits older than this is left out: OMP has not looked since.
const STALE: Duration = Duration::from_secs(2 * 86_400);
/// What the scrollable of an open session goes by, so that it can be moved to its end.
const SESSION_PANE: &str = "history session";
/// How long a bar in a list of Usage is, and how wide the amount after it.
const BAR: f32 = look::S32 * 4.0;
const AMOUNT: f32 = look::S16 * 5.0;
/// How tall the bars of the days are, and the room above the highest for its rim.
const DAYS_TALL: f32 = 132.0;
const DAYS_INSET: f32 = 5.0;
/// How large a dial of a plan's limit is.
const DIAL: f32 = 88.0;
/// What Usage says when OMP's readings of the plans' limits cannot be read.
const LIMITS_UNREAD: &str = "OMP's readings of the plans' limits could not be read, so they are left out.";

/// Where History reads from and keeps its index. Left empty, it reads nothing: tests set it
/// to folders of their own.
#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct Sources {
    pub places: Places,
    /// The index (`~/.cache/heron/history.db`).
    pub index: Option<PathBuf>,
    /// How each provider is paid for (`~/.config/heron/plans`).
    pub plans: Option<PathBuf>,
}

impl Sources {
    pub fn of_this_pc() -> Sources {
        Sources {
            places: Places::of_this_pc(),
            index: Index::default_path(),
            plans: Plans::file(),
        }
    }
}

/// The parts of History, one tab each.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    #[default]
    Sessions,
    Usage,
    Sandboxes,
}

impl Tab {
    const ALL: [(Tab, &str); 3] = [
        (Tab::Sessions, "Sessions"),
        (Tab::Usage, "Usage"),
        (Tab::Sandboxes, "In sandboxes"),
    ];
}

/// How far back a list or a sum goes.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Span {
    Today,
    #[default]
    Week,
    Month,
    All,
}

impl Span {
    const ALL: [Span; 4] = [Span::Today, Span::Week, Span::Month, Span::All];

    /// The start of the span that ends `now`; `None` for all time.
    fn since(self, now: SystemTime) -> Option<SystemTime> {
        let days = |count: u64| now.checked_sub(Duration::from_secs(count * 86_400));
        match self {
            Span::Today => Some(past::day_start(now)),
            Span::Week => days(7),
            Span::Month => days(30),
            Span::All => None,
        }
    }

    /// How it ends a sentence: "No sessions in the last 7 days."
    fn in_words(self) -> &'static str {
        match self {
            Span::Today => "today",
            Span::Week => "in the last 7 days",
            Span::Month => "in the last 30 days",
            Span::All => "yet",
        }
    }

    /// The heading of what Usage adds up over it.
    fn heading(self) -> &'static str {
        match self {
            Span::Today => "Today",
            Span::Week => "In the last 7 days",
            Span::Month => "In the last 30 days",
            Span::All => "Since the first session",
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Span::Today => "Today",
            Span::Week => "7 days",
            Span::Month => "30 days",
            Span::All => "All",
        })
    }
}

/// What the program picker picks: every program, or one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Program(pub Option<Harness>);

impl fmt::Display for Program {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            None => formatter.write_str("Every program"),
            Some(harness) => harness.fmt(formatter),
        }
    }
}

/// What the folder picker picks: every folder, or one, with how many sessions it holds.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Place {
    pub folder: Option<String>,
    sessions: u32,
}

impl fmt::Display for Place {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.folder {
            None => formatter.write_str("Every folder"),
            // A folder's name comes from a past session's file, which an agent may have written.
            Some(folder) => write!(
                formatter,
                "{} ({})",
                look::drawable(look::short_path(folder)),
                self.sessions
            ),
        }
    }
}

/// What History shows first when the window opens on it.
#[derive(Clone, PartialEq, Debug)]
pub enum Start {
    Sessions,
    Usage,
    Sandboxes,
    /// The sessions that match these words.
    Search(String),
    /// The session kept in this file.
    Session(PathBuf),
}

/// What History holds while the window is open.
pub struct Page {
    pub sources: Sources,
    /// The index as the page reads it, opened on the first question; the writer has its own.
    reader: Arc<Mutex<Option<Index>>>,
    pub tab: Tab,
    /// How far the refresh that runs now is, while it takes a while.
    reading: Option<Progress>,
    /// The index has been brought up to date once.
    read: bool,
    /// Why the index could not be read.
    trouble: Option<String>,
    search: String,
    program: Option<Harness>,
    folder: Option<String>,
    span: Span,
    /// The last answer to what the list asked; `None` until one came.
    listing: Option<Result<Listing, String>>,
    /// How many times the list was asked for: only the answer to the last question counts.
    asked: u64,
    listed_at: Option<Instant>,
    /// How many sessions the list shows.
    shown: usize,
    /// The agents on the wall that may write a session, when the list was last asked for.
    live: Vec<Writer>,
    opened: Option<Opened>,
    /// How many sessions were opened: only facts read for the last one count.
    openings: u64,
    usage_span: Span,
    /// Whether the days of Usage count money; else tokens.
    money: bool,
    figures: Option<Result<Box<Figures>, String>>,
    summed: u64,
    /// The bars of the days, as last drawn.
    bars: canvas::Cache,
    /// How the last thing done from an open session went, a resume, a copy: by the session's
    /// key, and shown only under it.
    said: Option<(i64, String)>,
    /// The sessions taken up again in Tern, by key, with when: each until the wall shows its
    /// agent, or `RESUME_WAIT` has passed.
    resuming: HashMap<i64, Instant>,
}

impl Default for Page {
    fn default() -> Self {
        Page {
            sources: Sources::default(),
            reader: Arc::default(),
            tab: Tab::default(),
            reading: None,
            read: false,
            trouble: None,
            search: String::new(),
            program: None,
            folder: None,
            span: Span::default(),
            listing: None,
            asked: 0,
            listed_at: None,
            shown: SESSIONS,
            live: Vec::new(),
            opened: None,
            openings: 0,
            usage_span: Span::Month,
            money: true,
            figures: None,
            summed: 0,
            bars: canvas::Cache::new(),
            said: None,
            resuming: HashMap::new(),
        }
    }
}

/// What the list of sessions shows.
#[derive(Clone, Default, Debug)]
pub struct Listing {
    sessions: Vec<Session>,
    /// What a search found, when something is searched for.
    found: Option<Vec<Found>>,
    /// The sessions agents on the wall are writing now, each by the wall's item (`written_now`).
    live: Vec<(String, Session)>,
    /// The helpers of those that did not close, by key, each by the item of the agent that
    /// started them: they are written now too.
    helping: Vec<(String, i64)>,
    folders: Vec<(String, u32)>,
}

/// An agent on the wall that may write a session: its item, its program, its folder, and the
/// session file it is known to write.
#[derive(Clone, PartialEq, Debug)]
struct Writer {
    item: String,
    harness: Option<Harness>,
    folder: Option<String>,
    file: Option<String>,
}

/// A session open in History.
struct Opened {
    /// Its key in the index, once known.
    key: Option<i64>,
    /// Which program wrote it, and its file, once known: its steps are read from that.
    file: Option<(Harness, PathBuf)>,
    session: Option<Session>,
    helpers: Vec<Session>,
    /// The session of the agent that started it, for a helper.
    parent: Option<Session>,
    /// What its folder is to take it up again in.
    folder: Folder,
    /// Its steps, once read.
    steps: Option<Vec<Step>>,
    trouble: Option<String>,
    /// The steps shown: from `from` to `to`, or to the end while it is `None`.
    from: usize,
    to: Option<usize>,
    /// Where its file was found by a search: the step it opens at.
    at: Option<u64>,
    /// The step a search found, by its place in the steps.
    found: Option<usize>,
    /// Steps unfolded, by their place in the file: what they hold once read.
    unfolded: HashMap<(u64, u32), Option<Result<Unfolded, String>>>,
    /// Scrolled to its end: then it stays there as the session grows.
    at_end: bool,
}

impl Opened {
    fn new(key: Option<i64>, file: Option<(Harness, PathBuf)>, session: Option<Session>, at: Option<u64>) -> Opened {
        Opened {
            key,
            file,
            session,
            helpers: Vec::new(),
            parent: None,
            folder: Folder::Ours,
            steps: None,
            trouble: None,
            from: 0,
            to: None,
            at,
            found: None,
            unfolded: HashMap::new(),
            at_end: false,
        }
    }

    fn of(session: Session, at: Option<u64>) -> Opened {
        let file = Some((session.harness, session.source.clone()));
        Opened::new(Some(session.key), file, Some(session), at)
    }

    /// The steps shown, with the place of the first.
    fn shown(&self) -> (usize, &[Step]) {
        let steps = self.steps.as_deref().unwrap_or_default();
        let to = self.to.unwrap_or(steps.len()).min(steps.len());
        let from = self.from.min(to);
        (from, &steps[from..to])
    }

    /// Places the steps shown once they are read: those up to the step a search found, with a
    /// few after it, else the newest 200. Says whether the pane goes to its end, where the step
    /// found is.
    fn place(&mut self) -> bool {
        let steps = self.steps.as_deref().unwrap_or_default();
        let count = steps.len();
        self.found = self
            .at
            .take()
            .and_then(|offset| steps.iter().position(|step| step.offset >= offset));
        match self.found {
            Some(found) => {
                let to = (found + 4).min(count);
                self.to = (to < count).then_some(to);
                self.from = to.saturating_sub(STEPS);
                true
            }
            None => {
                self.to = None;
                self.from = count.saturating_sub(STEPS);
                false
            }
        }
    }
}

/// What the index says of an open session beyond its row.
#[derive(Clone, Debug)]
pub struct Facts {
    session: Option<Session>,
    helpers: Vec<Session>,
    parent: Option<Session>,
    folder: Folder,
}

/// What a session's folder is to take the session up again in. The agent takes what is in
/// it as its project's: an `AGENTS.md` to follow, an `.mcp.json` whose servers it starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Folder {
    /// There, and the user's or root's.
    Ours,
    Gone,
    /// Another account on this PC owns it, or the link at its path, and can put files in it:
    /// as `/tmp/<name>` is when another account made it again after `/tmp` was cleared.
    Shared,
}

/// What `folder` is to take a session up again in: it, and what a link there leads to, must be
/// the user's or root's.
fn folder_of(folder: &str) -> Folder {
    let (Ok(link), Ok(about)) = (fs::symlink_metadata(folder), fs::metadata(folder)) else {
        return Folder::Gone;
    };
    if !about.is_dir() {
        return Folder::Gone;
    }
    // SAFETY: geteuid takes nothing and cannot fail.
    let me = unsafe { libc::geteuid() };
    match another_account(me, [link.uid(), about.uid()]) {
        true => Folder::Shared,
        false => Folder::Ours,
    }
}

/// Whether a folder whose owners are `owners` (the folder's and the link's at its path) is
/// another account's: one that is neither the user's (`me`) nor root's. Root's `/tmp` is open
/// to every account, but a session there is one the user started there themself.
fn another_account(me: u32, owners: [u32; 2]) -> bool {
    owners.into_iter().any(|owner| owner != me && owner != 0)
}

/// Why a session is not taken up again in its folder `path`, which is `folder`.
fn why_not_in(folder: Folder, path: &str) -> Option<String> {
    let shown = look::short_path(path);
    match folder {
        Folder::Ours => None,
        Folder::Gone => Some(format!(
            "Its folder {shown} is gone, so it cannot be taken up again there."
        )),
        Folder::Shared => Some(format!(
            "Another account on this PC owns its folder {shown}, or the link to it, and can put files \
             there that the agent would take as its project's. It is not taken up again from here."
        )),
    }
}

/// What the Usage tab shows.
#[derive(Clone, Debug)]
pub struct Figures {
    now: SystemTime,
    /// The first day of the span.
    from: SystemTime,
    days: Vec<Spent>,
    models: Vec<Spent>,
    folders: Vec<Spent>,
    /// The sessions that used the most (by cost or by tokens), each with its program.
    sessions: Vec<(Spent, Option<Harness>)>,
    /// Full-span totals across all sessions in the span, used as denominator in `shares()`.
    sessions_cost: f64,
    sessions_tokens: f64,
    providers: Vec<Spent>,
    month: Vec<Bill>,
    plans: Plans,
    /// Why the plans file could not be read.
    plans_trouble: Option<String>,
    /// OMP's readings of the plans' limits, or why they could not be read.
    dials: Result<Vec<Dial>, String>,
}

/// What the writer of the index says.
#[derive(Clone, Debug)]
pub enum Indexing {
    /// How far a refresh that takes a while is.
    Reading(Progress),
    /// A refresh is done: what it changed, or why it could not be done.
    Read(Result<Changed, String>),
}

/// What the follower of an open session read of its file.
#[derive(Clone, Debug)]
pub enum Read {
    /// All its steps: the first time, or when the file was written anew.
    All(Vec<Step>),
    /// What changed since the last read: steps read before that are not done yet (a tool call
    /// without its answer, a request whose usage a later line completes), by their place, as
    /// they are now; and the steps added after them.
    More { again: Vec<(usize, Step)>, new: Vec<Step> },
}

/// Everything that happens on the History page.
#[derive(Clone, Debug)]
pub enum Act {
    Tab(Tab),
    Indexed(Indexing),
    /// The answer to the list's question number `.0`.
    Listed(u64, Result<Listing, String>),
    Search(String),
    Program(Program),
    Folder(Place),
    Span(Span),
    /// Shows more of the list.
    More,
    /// Opens a session by its key; at a step that a search found, by its place in the file.
    Open(i64),
    OpenAt(i64, u64),
    /// Opens the session in this file: "Whole session", from an agent's view on the wall.
    Whole(Harness, PathBuf),
    /// What the index says of the session opened as number `.0`.
    Facts(u64, Result<Box<Facts>, String>),
    /// What was read of the session in this file, as far as it is written.
    Steps(PathBuf, Result<Read, String>),
    Earlier,
    Later,
    /// The open session was scrolled; how far, from 0 at the top to 1 at the end.
    Scrolled(f32),
    /// Unfolds a step, by its place in the file, or folds it again.
    Unfold(u64, u32),
    /// What unfolding a step of the session in this file read.
    Unfolded(PathBuf, u64, u32, Result<Unfolded, String>),
    /// Back to the list, in a narrow window.
    Back,
    /// Takes the open session up again in a new Tern tab.
    Resume,
    /// Brings the Tern pane of a live session forward.
    ShowInTern(u64),
    /// Copies the command that takes the open session up again.
    Copy,
    /// How a resume or a showing of the session `.0` went.
    Done(i64, Result<String, String>),
    UsageSpan(Span),
    /// The days of Usage count money (`true`) or tokens.
    Money(bool),
    Used(u64, Result<Box<Figures>, String>),
}

/// Asks the writer to read the session files again now, if it runs.
static POKE: Mutex<Option<channel::Sender<()>>> = Mutex::new(None);

fn read_again() {
    if let Some(poke) = POKE.lock().ok().as_deref().and_then(Option::as_ref) {
        let _ = poke.send(());
    }
}

/// Builds the stream for `Subscription::run_with`: one thread that owns the index and writes
/// it, from now and every five seconds after, until History closes. It says how far it is
/// while a refresh takes a while, and when a refresh changed something.
fn write_index((path, places): &(PathBuf, Places)) -> mpsc::UnboundedReceiver<Indexing> {
    let (sender, receiver) = mpsc::unbounded();
    let (path, places) = (path.clone(), places.clone());
    thread::spawn(move || {
        let (poke, pokes) = channel::channel();
        if let Ok(mut slot) = POKE.lock() {
            *slot = Some(poke);
        }
        let mut index = match Index::open(&path) {
            Ok(index) => index,
            Err(error) => {
                let _ = sender.unbounded_send(Indexing::Read(Err(format!("{error:#}"))));
                return;
            }
        };
        let mut first = true;
        loop {
            let begun = Instant::now();
            let mut told = begun;
            let read = index.refresh(&places, &mut |progress| {
                if begun.elapsed() >= SLOW && told.elapsed() >= PROGRESS_EVERY {
                    told = Instant::now();
                    let _ = sender.unbounded_send(Indexing::Reading(progress));
                }
            });
            // Nothing new is not news: the window stays still.
            let news = first || read.as_ref().is_err() || read.as_ref().is_ok_and(|changed| !changed.is_empty());
            first = false;
            if news
                && sender
                    .unbounded_send(Indexing::Read(read.map_err(|error| format!("{error:#}"))))
                    .is_err()
            {
                return;
            }
            match pokes.recv_timeout(REFRESH_EVERY) {
                Ok(()) | Err(channel::RecvTimeoutError::Timeout) => {}
                // Another writer took its place.
                Err(channel::RecvTimeoutError::Disconnected) => return,
            }
            if sender.is_closed() {
                return;
            }
        }
    });
    receiver
}

/// Builds the stream for `Subscription::run_with`: the steps of the session in `source`, read
/// when it opens, and again each time the file changes, until the session is closed. After
/// the first read it sends only what changed (`Sent`).
fn follow((harness, source): &(Harness, PathBuf)) -> mpsc::UnboundedReceiver<(PathBuf, Result<Read, String>)> {
    let (sender, receiver) = mpsc::unbounded();
    let (harness, source) = (*harness, source.clone());
    thread::spawn(move || {
        let mut timeline: Option<Timeline> = None;
        let mut sent = Sent::default();
        let mut stamp = None;
        let mut tried = false;
        while !sender.is_closed() {
            let now = std::fs::metadata(&source)
                .ok()
                .map(|about| (about.modified().ok(), about.len()));
            if !tried || now != stamp {
                tried = true;
                stamp = now;
                let read = match &mut timeline {
                    None => Timeline::read(harness, &source).map(|read| Some(sent.all(&timeline.insert(read).steps))),
                    Some(read) => read.read_more().map(|more| more.then(|| sent.more(&read.steps))),
                };
                let told = match read {
                    Ok(Some(read)) => Some(Ok(read)),
                    Ok(None) => None,
                    Err(error) => Some(Err(format!("{error:#}"))),
                };
                if let Some(told) = told
                    && sender.unbounded_send((source.clone(), told)).is_err()
                {
                    return;
                }
            }
            thread::sleep(FOLLOW_EVERY);
        }
    });
    receiver
}

/// What the follower of a session has sent of its steps, so that it sends only what changed:
/// a session followed while it grows has tens of thousands.
#[derive(Default)]
struct Sent {
    /// How many steps, and the last of them by its place in the file: a file written anew
    /// holds another step there.
    count: usize,
    last: Option<(u64, u32)>,
    /// Steps sent that may still change: tool calls without their answer yet.
    unanswered: Vec<usize>,
    /// The newest step sent with a request's usage, which a later line of the same request may
    /// complete.
    used: Option<usize>,
}

impl Sent {
    /// All of `steps`, the steps sent from now on.
    fn all(&mut self, steps: &[Step]) -> Read {
        *self = Sent::default();
        self.note(steps);
        Read::All(steps.to_vec())
    }

    /// What changed in `steps` since they were last sent: all of them when the file was
    /// written anew.
    fn more(&mut self, steps: &[Step]) -> Read {
        let last = self.count.checked_sub(1).and_then(|last| steps.get(last));
        if steps.len() < self.count || last.map(|step| (step.offset, step.part)) != self.last {
            return self.all(steps);
        }
        let mut open: Vec<usize> = self.unanswered.iter().copied().chain(self.used).collect();
        open.sort_unstable();
        open.dedup();
        let again = open.into_iter().map(|place| (place, steps[place].clone())).collect();
        let new = steps[self.count..].to_vec();
        self.note(steps);
        Read::More { again, new }
    }

    /// Takes `steps` as sent, and notes those of them that may still change.
    fn note(&mut self, steps: &[Step]) {
        let unanswered = |step: &Step| matches!(&step.kind, Kind::Tool(Tool { ok: None, .. }));
        let new = self.count..steps.len();
        self.unanswered.retain(|&place| unanswered(&steps[place]));
        self.unanswered
            .extend(new.clone().filter(|&place| unanswered(&steps[place])));
        self.used = new.rev().find(|&place| steps[place].usage.is_some()).or(self.used);
        self.count = steps.len();
        self.last = steps.last().map(|step| (step.offset, step.part));
    }
}

/// Takes `session` up again in Tern: in a new tab of the Tern window that runs, brought
/// forward when Tern says which block it is; else, as `change::open_shell` does, in a Tern
/// window of its own, started in the session's folder. On a PC without Tern, in a window of
/// the desktop's terminal, in the session's folder.
pub fn take_up_again(session: &Session) -> anyhow::Result<String> {
    // Looked at again as it starts: the folder may have gone, or been made again by another
    // account, since the session was opened.
    if let Some(why) = why_not_in(folder_of(&session.folder), &session.folder) {
        bail!(why);
    }
    if !crate::terminal::has_tern() {
        let command = session.resume().context("it cannot be taken up again")?;
        let opened = crate::terminal::open(Path::new(&session.folder), &command)?;
        return Ok(format!("It is taken up again in a new {opened} window."));
    }
    let window_runs = change::tern_window_runs();
    let words = tern_words(session, window_runs).context("it cannot be taken up again")?;
    let (program, arguments) = words.split_first().context("there is no command")?;
    let mut tern = Command::new(program);
    tern.args(arguments).stdin(Stdio::null());
    if !window_runs {
        tern.current_dir(&session.folder);
        change::start_tern_window(tern)?;
        return Ok("It is taken up again in a new Tern window.".to_owned());
    }
    let out = tern.output().with_context(|| format!("could not run {program}"))?;
    if !out.status.success() {
        bail!(
            "Tern could not open a tab: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    if let Some(block) = serde_json::from_slice(&out.stdout).ok().as_ref().and_then(block_in) {
        let _ = Command::new("tern")
            .args(["focus", &block])
            .stdin(Stdio::null())
            .output();
    }
    Ok("It is taken up again in a new Tern tab.".to_owned())
}

/// The `tern` command line that takes `session` up again: in a new tab of the Tern window that
/// runs, when one does (`tern new tab --json …`); else in a Tern window of its own, whose tab
/// `tern -e` starts in the folder it is run in.
fn tern_words(session: &Session, window_runs: bool) -> Option<Vec<String>> {
    match window_runs {
        true => session.resume_in_tern(),
        // `-e` must come first.
        false => Some(
            ["tern", "-e"]
                .map(str::to_owned)
                .into_iter()
                .chain(session.resume()?)
                .collect(),
        ),
    }
}

/// The block Tern says it made, as far as its answer names one.
fn block_in(answer: &Value) -> Option<String> {
    for key in ["block", "block_id", "id"] {
        match answer.get(key) {
            Some(Value::Number(number)) => return Some(number.to_string()),
            Some(Value::String(id)) if !id.is_empty() => return Some(id.clone()),
            Some(inner @ Value::Object(_)) => return block_in(inner),
            _ => {}
        }
    }
    answer.as_object()?.values().find_map(|inner| match inner {
        Value::Object(_) => block_in(inner),
        _ => None,
    })
}

/// What the agents on the wall write now (design §7.4), as the list's `live` and `helping`:
/// by each agent's item, the session in the file it names; for an agent whose file is not known,
/// the newest session of its program in its folder that did not close, one for each such
/// agent. Then, by key, the helpers of those that did not close, which the same agents write.
fn written_now(index: &Index, writers: &[Writer]) -> anyhow::Result<Listing> {
    let mut now: Vec<(String, Session)> = Vec::new();
    for writer in writers {
        if let Some(file) = &writer.file
            && let Some(session) = index.session_at(Path::new(file))?
        {
            now.push((writer.item.clone(), session));
        }
    }
    for writer in writers {
        let (None, Some(harness), Some(folder)) = (&writer.file, writer.harness, &writer.folder) else {
            continue;
        };
        let filter = Filter {
            harness: Some(harness),
            folder: Some(folder.clone()),
            ..Filter::default()
        };
        let newest = index
            .sessions(&filter)?
            .into_iter()
            .find(|session| session.ended == Ending::Open && now.iter().all(|(_, held)| held.key != session.key));
        if let Some(session) = newest {
            now.push((writer.item.clone(), session));
        }
    }
    let mut helping = Vec::new();
    let mut parents: Vec<(String, i64)> = now.iter().map(|(item, session)| (item.clone(), session.key)).collect();
    while let Some((item, parent)) = parents.pop() {
        for helper in index.helpers(parent)? {
            if helper.ended == Ending::Open {
                parents.push((item.clone(), helper.key));
                helping.push((item.clone(), helper.key));
            }
        }
    }
    Ok(Listing {
        live: now,
        helping,
        ..Listing::default()
    })
}

impl App {
    /// The same window, reading History from `sources` and keeping its index there. Without
    /// this, History reads nothing: tests use that, so that they never read the user's sessions.
    pub fn reading_history(mut self, sources: Sources) -> Self {
        self.past.sources = sources;
        self
    }

    /// The same window, with History open from the start where `start` says.
    pub fn starting_history(mut self, start: Start) -> Self {
        self.open = Some(Open::History);
        match start {
            Start::Sessions => self.past.tab = Tab::Sessions,
            Start::Usage => self.past.tab = Tab::Usage,
            Start::Sandboxes => self.past.tab = Tab::Sandboxes,
            Start::Search(words) => self.past.search = words,
            Start::Session(file) => {
                self.past.opened = Some(Opened::new(None, Some((harness_of(&file), file)), None, None))
            }
        }
        self
    }

    /// What History asks for as it opens: the list, the sums when Usage is shown, and what is
    /// known of the open session.
    pub(super) fn enter_history(&mut self) -> Task<Message> {
        let mut tasks = vec![self.list()];
        if self.past.tab == Tab::Usage {
            tasks.push(self.sum_up());
        }
        if self.past.opened.is_some() {
            tasks.push(self.ask_facts());
        }
        Task::batch(tasks)
    }

    /// The threads History needs while it is open: the writer of the index, and the one that
    /// follows the open session's file.
    pub(super) fn history_subscriptions(&self) -> Vec<Subscription<Message>> {
        if self.open != Some(Open::History) {
            return Vec::new();
        }
        let mut all = Vec::new();
        if let Some(path) = &self.past.sources.index {
            let writer = (path.clone(), self.past.sources.places.clone());
            all.push(Subscription::run_with(writer, write_index).map(|indexing| Message::Past(Act::Indexed(indexing))));
        }
        all.extend(self.following());
        all
    }

    /// The thread that follows the open session's file, once its file is known.
    fn following(&self) -> Option<Subscription<Message>> {
        let file = self.past.opened.as_ref()?.file.clone()?;
        Some(Subscription::run_with(file, follow).map(|(source, read)| Message::Past(Act::Steps(source, read))))
    }

    /// When the agents on the wall changed while History is open: a resume whose agent the wall
    /// shows now is done, the list's "Now" is asked again, and the index reads what the agents
    /// wrote.
    pub(super) fn history_sees(&mut self) -> Task<Message> {
        if self.open != Some(Open::History) {
            return Task::none();
        }
        self.settle_resumes();
        if self.writers() == self.past.live {
            return Task::none();
        }
        read_again();
        self.list()
    }

    pub(super) fn history_act(&mut self, act: Act) -> Task<Message> {
        match act {
            Act::Tab(tab) => {
                self.past.tab = tab;
                match tab {
                    Tab::Usage => self.sum_up(),
                    Tab::Sessions | Tab::Sandboxes => Task::none(),
                }
            }
            Act::Indexed(Indexing::Reading(progress)) => {
                self.past.reading = Some(progress);
                match self.past.listed_at.is_none_or(|at| at.elapsed() >= LIST_WHILE_READING) {
                    true => self.list(),
                    false => Task::none(),
                }
            }
            Act::Indexed(Indexing::Read(Ok(changed))) => {
                let first = !self.past.read;
                self.past.read = true;
                self.past.reading = None;
                self.past.trouble = None;
                if !first && changed.is_empty() {
                    return Task::none();
                }
                let mut tasks = vec![self.list()];
                if self.past.tab == Tab::Usage {
                    tasks.push(self.sum_up());
                }
                let opened = self.past.opened.as_ref();
                if opened.is_some_and(|opened| opened.key.is_none_or(|key| changed.sessions.contains(&key))) {
                    tasks.push(self.ask_facts());
                }
                Task::batch(tasks)
            }
            Act::Indexed(Indexing::Read(Err(why))) => {
                self.past.reading = None;
                self.past.trouble = Some(why);
                Task::none()
            }
            Act::Listed(asked, listing) => {
                if asked == self.past.asked {
                    self.past.listing = Some(listing);
                    self.settle_resumes();
                }
                Task::none()
            }
            Act::Search(words) => {
                self.past.search = words;
                self.past.shown = SESSIONS;
                self.list()
            }
            Act::Program(Program(harness)) => {
                self.past.program = harness;
                self.list()
            }
            Act::Folder(place) => {
                self.past.folder = place.folder;
                self.list()
            }
            Act::Span(span) => {
                self.past.span = span;
                self.past.shown = SESSIONS;
                self.list()
            }
            Act::More => {
                self.past.shown += SESSIONS;
                Task::none()
            }
            Act::Open(key) => self.open_session(key, None),
            Act::OpenAt(key, offset) => self.open_session(key, Some(offset)),
            Act::Whole(harness, file) => {
                self.open = Some(Open::History);
                self.leave_view();
                self.past.tab = Tab::Sessions;
                let placed = self.reopen(Opened::new(None, Some((harness, file)), None, None));
                Task::batch([self.enter_history(), placed])
            }
            Act::Facts(opening, facts) => {
                let Some(opened) = self.past.opened.as_mut().filter(|_| opening == self.past.openings) else {
                    return Task::none();
                };
                match facts.map(|facts| *facts) {
                    Ok(facts) => {
                        if let Some(session) = &facts.session {
                            opened.key = Some(session.key);
                            opened
                                .file
                                .get_or_insert_with(|| (session.harness, session.source.clone()));
                        }
                        opened.session = facts.session.or(opened.session.take());
                        opened.helpers = facts.helpers;
                        opened.parent = facts.parent;
                        opened.folder = facts.folder;
                    }
                    Err(why) => opened.trouble = Some(why),
                }
                Task::none()
            }
            Act::Steps(source, read) => self.take_steps(&source, read),
            Act::Earlier => {
                if let Some(opened) = &mut self.past.opened {
                    opened.from = opened.from.saturating_sub(STEPS);
                }
                Task::none()
            }
            Act::Later => {
                if let Some(opened) = &mut self.past.opened {
                    let count = opened.steps.as_ref().map_or(0, Vec::len);
                    opened.to = opened.to.map(|to| to + STEPS).filter(|&to| to < count);
                }
                Task::none()
            }
            Act::Scrolled(down) => {
                if let Some(opened) = &mut self.past.opened {
                    opened.at_end = down >= 0.999;
                }
                Task::none()
            }
            Act::Unfold(offset, part) => self.unfold(offset, part),
            Act::Unfolded(source, offset, part, unfolded) => {
                // Folded again meanwhile, or another session opened: what was read is not
                // wanted. Told by the session's file, which stays the same while the session
                // is looked at again and again as it grows.
                if let Some(held) = self
                    .past
                    .opened
                    .as_mut()
                    .filter(|opened| opened.file.as_ref().is_some_and(|(_, file)| *file == source))
                    .and_then(|opened| opened.unfolded.get_mut(&(offset, part)))
                {
                    *held = Some(unfolded);
                }
                Task::none()
            }
            Act::Back => {
                self.past.opened = None;
                self.past.said = None;
                Task::none()
            }
            Act::Resume => {
                let session = self
                    .past
                    .opened
                    .as_ref()
                    .filter(|opened| opened.folder == Folder::Ours)
                    .and_then(|opened| opened.session.clone());
                // Once: until the wall shows the agent it starts, or that has had its time.
                let Some(session) = session.filter(|session| {
                    session.resume().is_some() && !self.resuming(session.key) && self.writer(session).is_none()
                }) else {
                    return Task::none();
                };
                let key = session.key;
                self.past.resuming.insert(key, Instant::now());
                let opening = match self.sees_tern() {
                    true => "Opening a Tern tab…",
                    false => "Opening a terminal…",
                };
                self.past.said = Some((key, opening.to_owned()));
                let launcher = self.launcher;
                Task::perform(
                    background(move || launcher(&session).map_err(|error| format!("{error:#}"))),
                    move |result| Message::Past(Act::Done(key, result)),
                )
            }
            Act::ShowInTern(pane) => {
                let Some(key) = self.past.opened.as_ref().and_then(|opened| opened.key) else {
                    return Task::none();
                };
                Task::perform(background(move || show_in_tern(pane)), move |result| {
                    Message::Past(Act::Done(key, result))
                })
            }
            Act::Copy => {
                let session = self.past.opened.as_ref().and_then(|opened| opened.session.as_ref());
                let Some((key, line)) = session.and_then(|session| Some((session.key, command_line(session)?))) else {
                    return Task::none();
                };
                self.past.said = Some((key, format!("Copied: {line}")));
                iced::clipboard::write(line)
            }
            Act::Done(key, result) => {
                // It did not start: it may be tried again.
                if result.is_err() {
                    self.past.resuming.remove(&key);
                }
                // Said under the session it was done for, and only there.
                if self.past.opened.as_ref().and_then(|opened| opened.key) == Some(key) {
                    self.past.said = match result {
                        Ok(words) if words.is_empty() => None,
                        Ok(words) | Err(words) => Some((key, words)),
                    };
                }
                Task::none()
            }
            Act::UsageSpan(span) => {
                self.past.usage_span = span;
                self.sum_up()
            }
            Act::Money(money) => {
                self.past.money = money;
                self.past.bars.clear();
                Task::none()
            }
            Act::Used(asked, figures) => {
                if asked == self.past.summed {
                    self.past.figures = Some(figures);
                    self.past.bars.clear();
                }
                Task::none()
            }
        }
    }

    /// Runs `work` on the index on a thread of its own, opening the index for reading the
    /// first time. A writer may be filling it meanwhile: reading does not wait for it.
    fn reading<T, Work>(&self, work: Work) -> impl Future<Output = Result<T, String>> + use<T, Work>
    where
        T: Send + 'static,
        Work: FnOnce(&Index) -> anyhow::Result<T> + Send + 'static,
    {
        let reader = self.past.reader.clone();
        let path = self.past.sources.index.clone();
        background(move || {
            let path = path.ok_or("History keeps no index here.")?;
            let mut held = reader.lock().map_err(|_| "The index could not be read.".to_owned())?;
            let index = match &mut *held {
                Some(index) => index,
                empty => empty.insert(Index::open_read_only(&path).map_err(|error| format!("{error:#}"))?),
            };
            work(index).map_err(|error| format!("{error:#}"))
        })
    }

    /// The agents on the wall that may write a session: those of a program History reads, and
    /// those that name their session file.
    fn writers(&self) -> Vec<Writer> {
        let writers = self
            .things()
            .iter()
            .filter(|item| item.running)
            .filter_map(|item| match &item.detail {
                Detail::Agent {
                    harness,
                    folder,
                    session_file,
                    ..
                } => {
                    let harness = Harness::from_agent_harness(harness);
                    (harness.is_some() || session_file.is_some()).then(|| Writer {
                        item: item.id.clone(),
                        harness,
                        folder: folder.clone(),
                        file: session_file.clone(),
                    })
                }
                _ => None,
            });
        writers.collect()
    }

    /// Asks the index for the list: the sessions the pickers let through, or what the search
    /// finds; the sessions agents on the wall write now; and the folders to pick from.
    fn list(&mut self) -> Task<Message> {
        self.past.asked += 1;
        self.past.listed_at = Some(Instant::now());
        self.past.live = self.writers();
        let asked = self.past.asked;
        let filter = Filter {
            harness: self.past.program,
            folder: self.past.folder.clone(),
            since: self.past.span.since(SystemTime::now()),
            until: None,
        };
        let words = self.past.search.trim().to_owned();
        let live = self.past.live.clone();
        Task::perform(
            self.reading(move |index| {
                let (sessions, found) = match words.is_empty() {
                    true => (index.sessions(&filter)?, None),
                    false => (Vec::new(), Some(index.search(&words, &filter)?)),
                };
                Ok(Listing {
                    sessions,
                    found,
                    folders: index.folders()?,
                    ..written_now(index, &live)?
                })
            }),
            move |listing| Message::Past(Act::Listed(asked, listing)),
        )
    }

    /// The session `key`, as far as the page knows it already.
    fn known(&self, key: i64) -> Option<&Session> {
        let listing = self.past.listing.as_ref().and_then(|listing| listing.as_ref().ok());
        let listed = listing.into_iter().flat_map(|listing| {
            let found = listing.found.iter().flatten().map(|found| &found.session);
            let live = listing.live.iter().map(|(_, session)| session);
            listing.sessions.iter().chain(found).chain(live)
        });
        let opened = self.past.opened.iter().flat_map(|opened| {
            let its_own = opened.session.iter().chain(&opened.parent);
            its_own.chain(&opened.helpers)
        });
        listed.chain(opened).find(|session| session.key == key)
    }

    fn open_session(&mut self, key: i64, at: Option<u64>) -> Task<Message> {
        let opened = match self.known(key).cloned() {
            Some(session) => Opened::of(session, at),
            None => Opened::new(Some(key), None, None, at),
        };
        let placed = self.reopen(opened);
        self.past.tab = Tab::Sessions;
        Task::batch([self.ask_facts(), placed])
    }

    /// Opens `new` in place of the open session, its pane at its top. The same session again
    /// keeps what was read of it, as its follower goes on and does not read it again: its steps
    /// are only placed anew, and the pane goes to the step `new` opens at, if it opens at one.
    fn reopen(&mut self, new: Opened) -> Task<Message> {
        let same =
            |old: &Opened| (old.key.is_some() && old.key == new.key) || (old.file.is_some() && old.file == new.file);
        match self.past.opened.as_mut().filter(|old| same(old)) {
            Some(old) => {
                old.key = old.key.or(new.key);
                old.file = old.file.take().or(new.file);
                old.session = new.session.or(old.session.take());
                old.at = new.at;
                old.at_end = false;
                if old.steps.is_some() && old.place() {
                    return snap_to_end(SESSION_PANE);
                }
            }
            None => {
                self.past.said = None;
                self.past.opened = Some(new);
            }
        }
        snap_to(SESSION_PANE, RelativeOffset::START)
    }

    /// Asks the index what it knows of the open session beyond its row: its helpers, the
    /// session that started it, and whether its folder is still there.
    fn ask_facts(&mut self) -> Task<Message> {
        let Some(opened) = &self.past.opened else {
            return Task::none();
        };
        self.past.openings += 1;
        let opening = self.past.openings;
        let (key, file) = (opened.key, opened.file.clone());
        Task::perform(
            self.reading(move |index| {
                // By its file where that is known: an index made anew gives its keys out again,
                // and the old key may name another session.
                let session = match (&file, key) {
                    (Some((_, source)), _) => index.session_at(source)?,
                    (None, Some(key)) => index.session(key)?,
                    (None, None) => None,
                };
                let Some(found) = &session else {
                    return Ok(Facts {
                        session,
                        helpers: Vec::new(),
                        parent: None,
                        folder: Folder::Ours,
                    });
                };
                let parent = match found.parent {
                    Some(parent) => index.session(parent)?,
                    None => None,
                };
                Ok(Facts {
                    helpers: index.helpers(found.key)?,
                    parent,
                    folder: folder_of(&found.folder),
                    session,
                })
            }),
            move |facts| Message::Past(Act::Facts(opening, facts.map(Box::new))),
        )
    }

    /// Takes what the follower read. The first time, the newest 200 steps are shown, or those
    /// up to the step a search found; after that, while the session is scrolled to its end, it
    /// stays there, showing the newest 200.
    fn take_steps(&mut self, source: &Path, read: Result<Read, String>) -> Task<Message> {
        let Some(opened) = self
            .past
            .opened
            .as_mut()
            .filter(|opened| opened.file.as_ref().is_some_and(|(_, file)| file == source))
        else {
            return Task::none();
        };
        let read = match read {
            Ok(read) => read,
            Err(why) => {
                opened.trouble = Some(why);
                return Task::none();
            }
        };
        let first = opened.steps.is_none();
        match (read, &mut opened.steps) {
            (Read::All(steps), held) => *held = Some(steps),
            (Read::More { again, new }, Some(steps)) => {
                for (place, step) in again {
                    if let Some(held) = steps.get_mut(place) {
                        *held = step;
                    }
                }
                steps.extend(new);
            }
            // Sent before this session was opened anew: its first read follows.
            (Read::More { .. }, None) => return Task::none(),
        }
        opened.trouble = None;
        let to_end = snap_to_end(SESSION_PANE);
        if first {
            return match opened.place() {
                true => to_end,
                false => Task::none(),
            };
        }
        let count = opened.steps.as_ref().map_or(0, Vec::len);
        if opened.at_end && opened.to.is_none() {
            opened.from = count.saturating_sub(STEPS);
        }
        opened.from = opened.from.min(count);
        match opened.at_end {
            true => to_end,
            false => Task::none(),
        }
    }

    fn unfold(&mut self, offset: u64, part: u32) -> Task<Message> {
        let Some(opened) = &mut self.past.opened else {
            return Task::none();
        };
        if opened.unfolded.remove(&(offset, part)).is_some() {
            return Task::none();
        }
        let step = opened
            .steps
            .iter()
            .flatten()
            .find(|step| step.offset == offset && step.part == part)
            .cloned();
        let (Some((harness, source)), Some(step)) = (opened.file.clone(), step) else {
            return Task::none();
        };
        let of = source.clone();
        opened.unfolded.insert((offset, part), None);
        Task::perform(
            background(move || past::unfold(harness, &source, &step).map_err(|error| format!("{error:#}"))),
            move |unfolded| Message::Past(Act::Unfolded(of.clone(), offset, part, unfolded)),
        )
    }

    /// Asks the index for what Usage shows over its span.
    fn sum_up(&mut self) -> Task<Message> {
        self.past.summed += 1;
        let asked = self.past.summed;
        let span = self.past.usage_span;
        let plans = self.past.sources.plans.clone();
        let agent = self.past.sources.places.omp_agent.clone();
        Task::perform(
            self.reading(move |index| figures(index, span, plans.as_deref(), agent.as_deref())),
            move |figures| Message::Past(Act::Used(asked, figures.map(Box::new))),
        )
    }

    /// The colour of the card of `session` in the list: the navy of what is open, its wall
    /// colour while an agent on the wall writes it, and else that of what does not run.
    fn session_square(&self, session: &Session) -> Square {
        let open = self.past.opened.as_ref().and_then(|opened| opened.key);
        if open == Some(session.key) {
            return Square::Open;
        }
        if let Some(item) = self.writer(session) {
            return self.square(item, &self.doing(item));
        }
        match ended_by_itself(session, self.now) {
            true => Square::Ended,
            false => Square::Stopped,
        }
    }

    /// The agent on the wall that writes `session` now, if one does: the one that names its
    /// file, or that the list found writing it (`written_now`); and for a session that did not
    /// close and was written in the last ten minutes, an agent of its program in its folder.
    fn writer(&self, session: &Session) -> Option<&Item> {
        let running = |item: &&Item| item.running;
        let names = self.things().iter().filter(running).find(|item| {
            matches!(&item.detail, Detail::Agent { session_file: Some(file), .. } if Path::new(file) == session.source)
        });
        if names.is_some() {
            return names;
        }
        let listing = self.past.listing.as_ref().and_then(|listing| listing.as_ref().ok());
        let listed = listing.and_then(|listing| {
            let live = listing.live.iter().map(|(item, live)| (item, live.key));
            let helping = listing.helping.iter().map(|(item, key)| (item, *key));
            live.chain(helping).find(|(_, key)| *key == session.key)
        });
        if let Some(item) = listed.and_then(|(item, _)| self.find(item)).filter(running) {
            return Some(item);
        }
        if session.ended != Ending::Open || ended_by_itself(session, self.now) {
            return None;
        }
        self.things().iter().filter(running).find(|item| match &item.detail {
            Detail::Agent {
                harness,
                folder: Some(folder),
                session_file: None,
                ..
            } => Harness::from_agent_harness(harness) == Some(session.harness) && *folder == session.folder,
            _ => false,
        })
    }

    /// Whether the session `key` is being taken up again: until the wall shows its agent, or
    /// `RESUME_WAIT` has passed.
    fn resuming(&self, key: i64) -> bool {
        self.past
            .resuming
            .get(&key)
            .is_some_and(|since| since.elapsed() < RESUME_WAIT)
    }

    /// Forgets the resumes whose agent the wall shows now, and those that waited long enough.
    fn settle_resumes(&mut self) {
        let settled: Vec<i64> = self
            .past
            .resuming
            .keys()
            .copied()
            .filter(|&key| !self.resuming(key) || self.known(key).is_some_and(|session| self.writer(session).is_some()))
            .collect();
        for key in settled {
            self.past.resuming.remove(&key);
        }
    }

    // ---- the page ---------------------------------------------------------------------------

    /// History, over the whole window `width` wide: its name and tabs, then the open tab.
    pub(super) fn history(&self, width: f32) -> Element<'_, Message> {
        let inner = width - 2.0 * VIEW_GAP - 2.0 * VIEW_EDGE;
        let pad = VIEW_PAD - VIEW_EDGE;
        let tabs = Tab::ALL.map(|(tab, words)| choice(words, tab == self.past.tab, Message::Past(Act::Tab(tab))));
        let head = row![
            title("History", ON_VIEW),
            Row::with_children(tabs).spacing(look::S8).align_y(Center),
            space().width(Fill),
            press("Close", Press::Plain, Message::Close),
        ]
        .spacing(look::S24)
        .align_y(Center);
        let body: Element<'_, Message> = match self.past.tab {
            Tab::Sessions => self.sessions_tab(width, inner, pad),
            Tab::Usage => pane(
                self.usage_tab(width, inner - 2.0 * pad - look::SCROLLBAR_ROOM),
                pad,
                None,
            ),
            Tab::Sandboxes => pane(self.log(inner - 2.0 * pad - look::SCROLLBAR_ROOM), pad, None),
        };
        let page = column![container(head).padding(Padding::new(pad).bottom(0)), body];
        let sheet = container(page)
            .padding(VIEW_EDGE)
            .width(Fill)
            .height(Fill)
            .style(look::view);
        container(container(sheet).padding(Padding::ZERO.top(1)).style(look::view_rim))
            .padding(VIEW_GAP)
            .width(width)
            .height(Fill)
            .into()
    }

    /// Sessions: in a wide window the list at the left, as wide as a column of the wall, and
    /// the open session beside it; in a narrow one, one of them at a time.
    fn sessions_tab(&self, width: f32, inner: f32, pad: f32) -> Element<'_, Message> {
        let room = |pane: f32| pane - 2.0 * pad - look::SCROLLBAR_ROOM;
        let opened = self.past.opened.as_ref();
        if width >= WIDE {
            // About a third of the window, wide enough for a card's words.
            let list_width = (width * 0.36).clamp(380.0, 560.0).floor();
            let list = container(pane(self.session_list(room(list_width)), pad, None)).width(list_width);
            let session: Element<'_, Message> = match opened {
                Some(opened) => pane(
                    self.session(opened, room(inner - list_width), false),
                    pad,
                    Some(SESSION_PANE),
                ),
                None => container(fact("Pick a session to see what it did.", ON_VIEW_SOFT))
                    .padding(Padding::new(pad).top(look::S12))
                    .into(),
            };
            return row![list, container(session).width(Fill)].into();
        }
        match opened {
            Some(opened) => pane(self.session(opened, room(inner), true), pad, Some(SESSION_PANE)),
            None => pane(self.session_list(room(inner)), pad, None),
        }
    }

    /// The list of sessions `room` wide: the search and the pickers, then what was found, or
    /// the live sessions and the others by day.
    fn session_list(&self, room: f32) -> Element<'_, Message> {
        let page = &self.past;
        let search = text_input("Search what was asked, said and run", &page.search)
            .on_input(|words| Message::Past(Act::Search(words)))
            .padding(FIELD_PAD)
            .size(look::SMALL)
            .style(look::field);
        let listing = page.listing.as_ref().and_then(|listing| listing.as_ref().ok());
        let mut places = vec![Place {
            folder: None,
            sessions: 0,
        }];
        places.extend(listing.into_iter().flat_map(|listing| {
            listing
                .folders
                .iter()
                .take(PICKED_FOLDERS)
                .map(|(folder, sessions)| Place {
                    folder: Some(folder.clone()),
                    sessions: *sessions,
                })
        }));
        let picked_place = places.iter().find(|place| place.folder == page.folder).cloned();
        let programs: Vec<Program> = std::iter::once(Program(None))
            .chain(Harness::ALL.map(|harness| Program(Some(harness))))
            .collect();
        let pickers = column![
            row![
                picker(programs, Program(page.program), Act::Program).width(Fill),
                picker(Span::ALL.to_vec(), page.span, Act::Span).width(look::S32 * 4.0),
            ]
            .spacing(look::S8),
            picker(
                places,
                picked_place.unwrap_or(Place {
                    folder: None,
                    sessions: 0
                }),
                Act::Folder
            )
            .width(Fill),
        ]
        .spacing(look::S8);
        let mut list = column![search, pickers].spacing(look::S8).width(Fill);
        if let Some(progress) = page.reading {
            list = list.push(fact(
                format!("Reading {} of {} sessions…", progress.files, progress.of_files),
                ON_VIEW_SOFT,
            ));
        }
        if let Some(why) = &page.trouble {
            list = list.push(said_plainly(format!("The sessions could not be read: {why}")));
        }
        let listing = match &page.listing {
            None => return list.push(fact("Reading…", ON_VIEW_SOFT)).into(),
            Some(Err(why)) => {
                return list
                    .push(said_plainly(format!("The list could not be read: {why}")))
                    .into();
            }
            Some(Ok(listing)) => listing,
        };
        let mut groups = Column::new().width(Fill);
        match &listing.found {
            Some(found) => {
                let words = match found.len() {
                    0 => "Nothing matches".to_owned(),
                    1 => "Found in 1 session".to_owned(),
                    count => format!("Found in {count} sessions"),
                };
                groups = groups.push(group_heading(words));
                let mut cards = Column::new().spacing(GUTTER);
                for found in found.iter().take(page.shown) {
                    cards = cards.push(self.session_card(&found.session, room, Some(&found.hits)));
                }
                groups = groups.push(cards);
                if found.len() > page.shown {
                    groups = groups.push(more_link());
                }
            }
            None => {
                if !listing.live.is_empty() {
                    let mut cards = Column::new().spacing(GUTTER);
                    for (_, session) in &listing.live {
                        cards = cards.push(self.session_card(session, room, None));
                    }
                    groups = groups.push(group_heading("Now".to_owned())).push(cards);
                }
                let live: Vec<i64> = listing.live.iter().map(|(_, session)| session.key).collect();
                let past = listing.sessions.iter().filter(|session| !live.contains(&session.key));
                let mut day = None;
                let mut cards = Column::new().spacing(GUTTER);
                let mut any = false;
                for session in past.clone().take(page.shown) {
                    any = true;
                    let its_day = past::local_day(session.last);
                    if day != Some(its_day) {
                        if day.is_some() {
                            groups = groups.push(std::mem::replace(&mut cards, Column::new().spacing(GUTTER)));
                        }
                        day = Some(its_day);
                        groups = groups.push(day_heading(its_day, self.now));
                    }
                    cards = cards.push(self.session_card(session, room, None));
                }
                groups = groups.push(cards);
                if !any && listing.live.is_empty() {
                    let none = format!("No sessions {}.", page.span.in_words());
                    groups = groups.push(space().height(look::S16)).push(fact(none, ON_VIEW_SOFT));
                }
                if past.count() > page.shown {
                    groups = groups.push(more_link());
                }
            }
        }
        list.push(groups).into()
    }

    /// A session as a card `width` wide: its dash and title, and in its hollow what it ran on,
    /// how long, how many steps and how it ended, or what the agent that writes it now does;
    /// what it was about; its folder; what it used. `hits`: the steps a search found in it, each
    /// of which opens the session there.
    fn session_card<'a>(&'a self, session: &'a Session, width: f32, hits: Option<&'a [Hit]>) -> Element<'a, Message> {
        let square = self.session_square(session);
        let ink = Tone::Card(square);
        let room = width - 2.0 * PAD - 2.0 * look::HOLLOW_PAD[1];
        let how = match self.writer(session) {
            Some(item) => self.doing(item).words,
            None => ending_words(session, self.now),
        };
        let mut first = vec![model_name(session.models.first().map_or("", String::as_str))];
        first.retain(|model| !model.is_empty());
        first.push(look::span(took(session).as_secs()));
        first.push(count(session.steps, "step", "steps"));
        first.push(how);
        let mut facts = column![look::status(
            cut(&first.join(" · "), look::fits(room, look::SMALL)),
            ink
        )];
        let about = session.recap.as_deref().unwrap_or(&session.asked);
        let about = about
            .lines()
            .map(prose::plain)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        if !about.is_empty() {
            facts = facts.push(fact(cut(&about, look::fits(room, look::SMALL)), ink));
        }
        facts = facts.push(typed(
            cut(&look::short_path(&session.folder), look::fits_typed(room)),
            ink,
        ));
        let numbers = plates_of(session);
        if !numbers.is_empty() {
            facts = facts.push(plates(numbers, square));
        }
        if let Some(hits) = hits {
            for hit in hits.iter().take(HITS) {
                facts = facts
                    .push(space().height(look::S8))
                    .push(self.hit(session, hit, square, room));
            }
            if hits.len() > HITS {
                let more = hits.len() - HITS;
                facts = facts.push(fact(count(more as u32, "more step matches", "more steps match"), ink));
            }
        }
        let sprite = crate::studio::sprites::SpriteKind::for_agent(
            session.harness.key(),
            session.models.first().map(String::as_str),
        );
        let named = card_name(
            &session_title(session),
            square,
            width,
            1.0,
            None,
            Some((
                sprite,
                self.mode,
                self.studio.style == crate::studio::sim::StudioStyle::Clay3d,
            )),
        );
        card(
            column![named, look::sunk(facts, square)],
            square,
            Message::Past(Act::Open(session.key)),
        )
    }

    /// A step a search found in `session`: what it is and when, then the words around the
    /// match, the matching words heavier. A click opens the session at that step.
    fn hit<'a>(&self, session: &Session, hit: &'a Hit, square: Square, room: f32) -> Element<'a, Message> {
        let ink = Tone::Card(square);
        let when = ago(self.now.duration_since(hit.at).unwrap_or_default().as_secs());
        let mut lines = column![fact(format!("{}, {when}", found_in(hit.kind)), ink)];
        if let Some(snippet) = &hit.snippet {
            let mut spans: Vec<Piece<'a, ()>> = Vec::new();
            let mut at = 0;
            for mark in &snippet.marks {
                if mark.start < at || mark.end > snippet.text.len() {
                    continue;
                }
                spans.push(Piece::new(snippet.text[at..mark.start].to_owned()));
                spans.push(Piece::new(snippet.text[mark.clone()].to_owned()).font(look::STRONG));
                at = mark.end;
            }
            spans.push(Piece::new(snippet.text[at..].to_owned()));
            let words = rich_text(spans)
                .size(look::SMALL)
                .line_height(LineHeight::Absolute(look::SMALL_LINE.into()))
                .font(look::TEXT)
                .wrapping(Wrapping::WordOrGlyph)
                .width(room)
                .style(move |theme: &Theme| text::Style {
                    color: Some(look::card_ink(square, theme)),
                });
            lines = lines.push(words);
        }
        button(lines)
            .padding(0)
            .style(look::fold(square))
            .on_press(Message::Past(Act::OpenAt(session.key, hit.offset)))
            .into()
    }

    /// The open session `room` wide: its facts, what can be done with it, its helpers, and
    /// its steps. `narrow`: the list is not beside it, and a button leads back to it.
    fn session<'a>(&'a self, opened: &'a Opened, room: f32, narrow: bool) -> Element<'a, Message> {
        let mut page = Column::new().width(Fill);
        let named = opened
            .session
            .as_ref()
            .map(session_title)
            .or_else(|| opened.file.as_ref().map(|(_, file)| file_name(file)))
            .unwrap_or_else(|| "A session".to_owned());
        let mut head = row![name(named, ON_VIEW).wrapping(Wrapping::WordOrGlyph).width(Fill)]
            .spacing(BETWEEN)
            .align_y(Center);
        if narrow {
            head = head.push(press("All sessions", Press::Plain, Message::Past(Act::Back)));
        }
        page = page.push(head).push(space().height(look::S12));
        match &opened.session {
            Some(session) => {
                page = page.push(self.session_facts(session, room));
                page = self.session_actions(page, opened, session);
            }
            None => page = page.push(fact("Reading what the index knows of it…", ON_VIEW_SOFT)),
        }
        if let Some(why) = &opened.trouble {
            page = page.push(space().height(look::S8)).push(said_plainly(why.clone()));
        }
        if let Some(parent) = &opened.parent {
            page = page.push(heading("Started by the session")).push(link(
                cut(&session_title(parent), look::fits(room, look::SMALL)),
                Message::Past(Act::Open(parent.key)),
            ));
        }
        if !opened.helpers.is_empty() {
            let names = opened.helpers.iter().map(|helper| {
                let named = helper.agent_name.as_deref().unwrap_or("A helper");
                link(named, Message::Past(Act::Open(helper.key)))
            });
            let helpers = Row::with_children(names)
                .spacing(look::S16)
                .wrap()
                .vertical_spacing(look::S4);
            page = page.push(heading("Its helpers")).push(helpers);
        }
        page = page.push(heading("What it did"));
        let Some(steps) = &opened.steps else {
            if opened.trouble.is_none() {
                return page.push(fact("Reading its steps…", ON_VIEW_SOFT)).into();
            }
            return page.into();
        };
        if steps.is_empty() {
            return page.push(fact("Nothing is written in it yet.", ON_VIEW_SOFT)).into();
        }
        let (from, shown) = opened.shown();
        if from > 0 {
            page = page
                .push(link(
                    count(from as u32, "earlier step", "earlier steps"),
                    Message::Past(Act::Earlier),
                ))
                .push(space().height(look::S8));
        }
        let started = opened.session.as_ref().map_or(steps[0].at, |session| session.started);
        let mut timeline = Column::new().spacing(look::S8);
        for (place, step) in shown.iter().enumerate() {
            let found = opened.found == Some(from + place);
            timeline = timeline.push(self.step(opened, step, started, room, found));
            if let Kind::Tool(tool) = &step.kind
                && let Some(agents) = self.agents_of(opened, tool)
            {
                timeline = timeline.push(agents);
            }
        }
        page = page.push(timeline);
        if opened.to.is_some_and(|to| to < steps.len()) {
            page = page
                .push(space().height(look::S8))
                .push(link("Later steps", Message::Past(Act::Later)));
        }
        page.into()
    }

    /// A session's facts in a hollow: how it ended, in the heavier weight, then each fact by
    /// its name.
    fn session_facts<'a>(&'a self, session: &'a Session, room: f32) -> Element<'a, Message> {
        let doing = self.writer(session).map(|item| self.doing(item).words);
        let status = match doing {
            Some(doing) => format!("Running now, {doing}"),
            None => ending_sentence(session, self.now),
        };
        let mut block = column![look::status(status, ON_VIEW).wrapping(Wrapping::WordOrGlyph)];
        if let Ending::Error(why) = &session.ended {
            block = block.push(fact(why.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
        }
        let value_room = room - 2.0 * look::HOLLOW_PAD[1] - LABEL - look::S12;
        let plain =
            |words: String| -> Element<'a, Message> { fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph).into() };
        let models: Vec<String> = session.models.iter().map(|model| model_name(model)).collect();
        let mut facts: Vec<(&str, Element<'a, Message>)> = vec![
            ("Program", plain(session.harness.to_string())),
            (
                "Model",
                match models.is_empty() {
                    true => fact("none named", ON_VIEW_SOFT).into(),
                    false => plain(models.join(", ")),
                },
            ),
            (
                "Folder",
                container(typed(
                    cut(&look::short_path(&session.folder), look::fits_typed(value_room)),
                    ON_VIEW,
                ))
                .clip(true)
                .into(),
            ),
            (
                "Started",
                plain(ago(self
                    .now
                    .duration_since(session.started)
                    .unwrap_or_default()
                    .as_secs())),
            ),
            ("Took", plain(look::span(took(session).as_secs()))),
            ("Started by", plain(started_by(session))),
        ];
        if let Some(context) = session.context {
            facts.push(("Context at end", plain(format!("{} tokens", tokens(context)))));
        }
        facts.push(("Steps", plain(steps_words(session))));
        facts.push(("Tokens", plain(tokens_words(&session.usage))));
        facts.push(("Money", plain(money_words(&session.usage))));
        if session.helpers > 0 {
            let with = &session.with_helpers;
            let words = format!("{} tokens; {}", tokens(with.tokens()), money_words(with));
            facts.push(("With helpers", plain(words)));
        }
        let mut named = Column::new();
        for (label, value) in facts {
            named = named.push(
                row![
                    container(fact(label, ON_VIEW_SOFT)).width(LABEL),
                    container(value).width(Fill)
                ]
                .spacing(look::S12),
            );
        }
        look::sunk(block.push(space().height(look::S8)).push(named), Square::Open)
    }

    /// What can be done with a session: show it in Tern while an agent writes it, else take it
    /// up again there, once at a time, and copy the command that does; or why it cannot be
    /// taken up again.
    fn session_actions<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        opened: &'a Opened,
        session: &'a Session,
    ) -> Column<'a, Message> {
        let mut buttons: Vec<Element<'a, Message>> = Vec::new();
        let mut why_not = None;
        match self.writer(session) {
            Some(item) => match &item.detail {
                Detail::Agent { pane: Some(pane), .. } => {
                    buttons.push(press("Show in Tern", Press::Go, Message::Past(Act::ShowInTern(*pane))));
                }
                _ => {
                    buttons.push(press(
                        "Open its view",
                        Press::Go,
                        Message::Open(Open::Thing(item.id.clone())),
                    ));
                    why_not = Some("It is still running, so it is not started a second time.".to_owned());
                }
            },
            None if session.resume().is_none() => {
                why_not = Some(
                    match (session.harness, session.started_by) {
                        (Harness::Antigravity, StartedBy::Agent) => {
                            "A helper of Antigravity has no session of its own to take up again."
                        }
                        (Harness::Antigravity, _) => "Open this conversation in Antigravity to continue it.",
                        (_, StartedBy::Agent) => "A helper of Claude Code has no session of its own to take up again.",
                        _ => {
                            "Its file is not named as Claude Code names a session (a UUID), so it is not taken up \
                             again from here."
                        }
                    }
                    .to_owned(),
                );
            }
            None if opened.folder == Folder::Gone => why_not = why_not_in(opened.folder, &session.folder),
            None if opened.folder == Folder::Shared => {
                // Run by hand, as the user chooses: as it would be had they gone there themselves.
                buttons.push(press("Copy the command", Press::Plain, Message::Past(Act::Copy)));
                why_not = why_not_in(opened.folder, &session.folder);
            }
            None => {
                // Not while it is taken up again: until the wall shows its agent.
                if !self.resuming(session.key) {
                    let again = match (session.harness, &session.ended) {
                        (Harness::Omp, ended) if *ended != Ending::Normally => "Pick up where it stopped",
                        _ if self.sees_tern() => "Resume in Tern",
                        _ => "Resume in a terminal",
                    };
                    buttons.push(press(again, Press::Go, Message::Past(Act::Resume)));
                }
                buttons.push(press("Copy the command", Press::Plain, Message::Past(Act::Copy)));
            }
        }
        if !buttons.is_empty() {
            page = page
                .push(space().height(look::S16))
                .push(Row::with_children(buttons).spacing(BETWEEN));
        }
        if let Some(why) = why_not {
            page = page.push(space().height(look::S16)).push(said_plainly(why));
        }
        if let Some((_, words)) = self.past.said.as_ref().filter(|(key, _)| *key == session.key) {
            page = page.push(space().height(look::S8)).push(said_plainly(words.clone()));
        }
        page
    }

    /// One step, in a hollow of its own: when, what it is in words, and how it went; then
    /// what it was about in one line, or all of it once it is unfolded by a click.
    fn step<'a>(
        &'a self,
        opened: &'a Opened,
        step: &'a Step,
        started: SystemTime,
        room: f32,
        found: bool,
    ) -> Element<'a, Message> {
        let room = room - 2.0 * look::HOLLOW_PAD[1];
        let since = step.at.duration_since(started).unwrap_or_default().as_secs();
        let when = match since {
            0..60 => "at the start".to_owned(),
            _ => format!("at {}", elapsed(since)),
        };
        let what = deed(&step.kind);
        let went = went(&step.kind);
        let what_tone = if found { look::STRONG } else { look::TEXT };
        let first = row![
            container(fact(when, ON_VIEW_SOFT)).width(look::S32 * 3.0),
            fact(what, ON_VIEW).font(what_tone),
            space().width(Fill),
            fact(went.unwrap_or_default(), ON_VIEW_SOFT),
        ]
        .spacing(look::S8);
        let mut entry = column![first];
        let is_typed = matches!(step.kind, Kind::Tool(_) | Kind::Model(_));
        let unfolded = opened.unfolded.get(&(step.offset, step.part));
        match unfolded {
            None if !step.summary.is_empty() => {
                entry = entry.push(match is_typed {
                    true => typed(cut(&step.summary, look::fits_typed(room)), ON_VIEW),
                    false => fact(cut(&step.summary, look::fits(room, look::SMALL)), ON_VIEW),
                });
            }
            None => {}
            Some(None) => entry = entry.push(fact("Reading…", ON_VIEW_SOFT)),
            Some(Some(Err(why))) => entry = entry.push(said_plainly(why.clone())),
            Some(Some(Ok(unfolded))) => entry = entry.push(unfolded_step(step, unfolded)),
        }
        let floor = button(entry.spacing(0).clip(true))
            .padding(look::HOLLOW_PAD)
            .width(Fill)
            .style(look::hollow_entry(Square::Open))
            .on_press(Message::Past(Act::Unfold(step.offset, step.part)));
        look::sunk_floor(floor, Square::Open)
    }

    /// The helpers a step gave tasks to, as yellow words that open each one's own steps.
    fn agents_of<'a>(&self, opened: &'a Opened, tool: &'a Tool) -> Option<Element<'a, Message>> {
        if tool.agents.is_empty() {
            return None;
        }
        let words = tool.agents.iter().map(|agent| {
            let helper = opened
                .helpers
                .iter()
                .find(|helper| helper.agent_name.as_deref() == Some(agent.as_str()));
            match helper {
                Some(helper) => link(agent.as_str(), Message::Past(Act::Open(helper.key))),
                None => fact(agent.as_str(), ON_VIEW_SOFT).into(),
            }
        });
        Some(
            Row::with_children(words)
                .spacing(look::S16)
                .wrap()
                .vertical_spacing(look::S4)
                .into(),
        )
    }

    /// Usage, `room` wide: the span, what was used in it and what it would cost, this month
    /// beside the plans, the plans' limits, each day, and the models, folders and sessions
    /// that used the most. In a wide window in two columns.
    fn usage_tab(&self, width: f32, room: f32) -> Element<'_, Message> {
        let page = &self.past;
        let spans = Span::ALL.map(|span| {
            choice(
                span.to_string(),
                span == page.usage_span,
                Message::Past(Act::UsageSpan(span)),
            )
        });
        let counts = [(true, "Money"), (false, "Tokens")]
            .map(|(money, words)| choice(words, money == page.money, Message::Past(Act::Money(money))));
        let controls = row![
            Row::with_children(spans).spacing(look::S8),
            space().width(Fill),
            Row::with_children(counts).spacing(look::S8),
        ]
        .align_y(Center);
        let figures = match &page.figures {
            None => return column![controls, space().height(look::S16), fact("Adding up…", ON_VIEW_SOFT)].into(),
            Some(Err(why)) => {
                let why = format!("Usage could not be added up: {why}");
                return column![controls, space().height(look::S16), said_plainly(why)].into();
            }
            Some(Ok(figures)) => figures,
        };
        let wide = width >= WIDE;
        let column_room = if wide { (room - look::S32) / 2.0 } else { room };
        let inside = column_room - 2.0 * look::HOLLOW_PAD[1];
        let left = column![
            part(page.usage_span.heading(), self.totals(figures)),
            part("This month", self.month(figures)),
            part("By day", self.days(figures, inside)),
            self.limits(figures, inside),
        ]
        .width(Fill);
        let money = page.money;
        let amount = |usage: &Usage| match money {
            true => usage.cost.unwrap_or(0.0),
            false => usage.tokens() as f64,
        };
        let say = |usage: &Usage| match money {
            true if usage.priced == Priced::Local => "on this PC".to_owned(),
            true if usage.cost.is_none() => "no price".to_owned(),
            true => dollars(usage.cost.unwrap_or(0.0)),
            false => tokens(usage.tokens()),
        };
        let models: Vec<Line> = figures
            .models
            .iter()
            .map(|spent| {
                let (provider, model) = spent.name.split_once('/').unwrap_or(("", &spent.name));
                Line {
                    name: model_name(model),
                    typed: false,
                    about: format!("{}, {}", provider_name(provider), requests(spent.requests)),
                    value: amount(&spent.usage),
                    amount: say(&spent.usage),
                    colour: ON_VIEW_SOFT,
                    opens: None,
                }
            })
            .collect();
        let folders: Vec<Line> = figures
            .folders
            .iter()
            .map(|spent| Line {
                name: match spent.name.is_empty() {
                    true => "No workspace".to_owned(),
                    false => look::short_path(&spent.name),
                },
                typed: !spent.name.is_empty(),
                about: requests(spent.requests),
                value: amount(&spent.usage),
                amount: say(&spent.usage),
                colour: ON_VIEW_SOFT,
                opens: None,
            })
            .collect();
        let sessions: Vec<Line> = figures
            .sessions
            .iter()
            .map(|(spent, harness)| Line {
                name: match spent.name.is_empty() {
                    true => "Untitled".to_owned(),
                    false => spent.name.clone(),
                },
                typed: false,
                about: format!(
                    "{}, {}",
                    harness.map_or_else(|| "a session".to_owned(), |harness| harness.to_string()),
                    requests(spent.requests)
                ),
                value: amount(&spent.usage),
                amount: say(&spent.usage),
                colour: harness.map_or(ON_VIEW_SOFT, program_colour),
                opens: spent.session.map(|key| Message::Past(Act::Open(key))),
            })
            .collect();
        let session_total = if money {
            figures.sessions_cost
        } else {
            figures.sessions_tokens
        };
        let mut right = column![
            part("By model", shares(models, inside, money, None)),
            part("By folder", shares(folders, inside, money, None)),
            part(
                "The sessions that used the most",
                shares(sessions, inside, money, Some(session_total)),
            ),
        ]
        .width(Fill);
        let unpriced: Vec<String> = figures
            .models
            .iter()
            .filter(|spent| spent.usage.priced == Priced::Unknown)
            .map(|spent| spent.name.clone())
            .collect();
        if !unpriced.is_empty() {
            let words = format!(
                "No price is known for {}: their tokens are counted, their cost is not.",
                unpriced.join(", ")
            );
            right = right.push(part("Not priced", said_plainly(words)));
        }
        let body: Element<'_, Message> = match wide {
            true => row![left, right].spacing(look::S32).into(),
            false => column![left, right].into(),
        };
        column![controls, body].into()
    }

    /// What was used over the span: what it would all cost at API prices, what of it is paid
    /// per token, and the tokens of models run on this PC.
    fn totals<'a>(&self, figures: &Figures) -> Element<'a, Message> {
        let mut at_api = 0.0;
        let mut per_token = 0.0;
        let mut paid_to = Vec::new();
        let mut here = 0;
        for spent in &figures.providers {
            let cost = spent.usage.cost.unwrap_or(0.0);
            at_api += cost;
            if spent.usage.priced == Priced::Local {
                here += spent.usage.tokens();
            }
            if figures.plans.of(&spent.name) == Some(&Plan::PerUse) {
                per_token += cost;
                paid_to.push(provider_name(&spent.name));
            }
        }
        let paid = match paid_to.is_empty() {
            true => "paid per token".to_owned(),
            false => format!("paid per token, to {}", paid_to.join(" and ")),
        };
        let figure = |amount: String, words: String| -> Element<'a, Message> {
            column![
                name(amount, ON_VIEW),
                fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph)
            ]
            .width(Fill)
            .into()
        };
        let figures = row![
            figure(dollars(at_api), "at API prices".to_owned()),
            figure(dollars(per_token), paid),
            figure(tokens(here), "tokens on this PC".to_owned()),
        ]
        .spacing(look::S16);
        let how = format!(
            "Costs are what OMP and Claude Code wrote down; Claude Code's and Antigravity's are priced per request at the prices of {}.",
            past::PRICES_CHECKED
        );
        column![figures, space().height(look::S8), said_softly(how)].into()
    }

    /// This month, by provider, beside how each is paid for: "$1 900 at API prices this month
    /// on your $100 Claude Max plan".
    fn month<'a>(&self, figures: &'a Figures) -> Element<'a, Message> {
        let mut lines = Column::new();
        for bill in &figures.month {
            let cost = dollars(bill.usage.cost.unwrap_or(0.0));
            let provider = provider_name(&bill.provider);
            let words = match (&bill.plan, bill.usage.priced) {
                (_, Priced::Local) => format!(
                    "{} tokens on this PC this month, with {provider}",
                    tokens(bill.usage.tokens())
                ),
                (Some(Plan::Monthly { name, dollars: price }), _) => {
                    format!(
                        "{cost} at API prices this month on your {} {name} plan",
                        dollars(*price)
                    )
                }
                (Some(Plan::PerUse), _) => format!("{cost} paid to {provider} this month, per token"),
                (None, _) => {
                    format!("{cost} at API prices this month with {provider}, which your plans file does not name")
                }
            };
            lines = lines.push(match bill.plan {
                Some(Plan::Monthly { .. }) => look::status(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                _ => fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
            });
        }
        if figures.month.is_empty() {
            lines = lines.push(fact("Nothing used this month yet.", ON_VIEW_SOFT));
        }
        let kept = match &figures.plans_trouble {
            Some(why) => format!("The plans file could not be read: {why}"),
            None => "How each provider is paid for is kept in ~/.config/heron/plans.".to_owned(),
        };
        lines
            .push(fact(kept, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph))
            .into()
    }

    /// The limits of the plans as OMP last read them, each a dial: how much of it is used,
    /// when it starts again, and how old the reading is.
    fn limits<'a>(&self, figures: &'a Figures, room: f32) -> Element<'a, Message> {
        let now = figures.now;
        let dials = match &figures.dials {
            Err(why) => {
                let said = column![
                    said_plainly(LIMITS_UNREAD.to_owned()),
                    said_softly(format!("OMP keeps them in ~/.omp/agent/agent.db: {why}")),
                ];
                return part("Plan limits", said);
            }
            Ok(dials) => dials,
        };
        let fresh: Vec<&Dial> = dials
            .iter()
            .filter(|dial| {
                // A balance is money left, not a share of a limit.
                let balance = dial.window.as_deref() == Some("balance") || dial.limit.ends_with(":balance");
                !balance && dial.used.is_some() && now.duration_since(dial.read_at).unwrap_or_default() < STALE
            })
            .collect();
        if fresh.is_empty() {
            return part(
                "Plan limits",
                fact("OMP has read no plan's limits in the last two days.", ON_VIEW_SOFT),
            );
        }
        let per_row = ((room / (DIAL + look::S32 * 2.0)).floor() as usize).max(1);
        let mut rows = Column::new().spacing(look::S16);
        for group in fresh.chunks(per_row) {
            let dials = group.iter().map(|dial| plan_dial(dial, now));
            rows = rows.push(Row::with_children(dials).spacing(look::S8));
        }
        let read = fresh.iter().map(|dial| dial.read_at).max().unwrap_or(now);
        let age = ago(now.duration_since(read).unwrap_or_default().as_secs());
        let rows = rows.push(fact(format!("As OMP read them, {age}."), ON_VIEW_SOFT));
        part("Plan limits", rows)
    }

    /// Each day of the span as a bar of tinted glass, a piece for each program, with the
    /// legend that names the programs' colours.
    fn days<'a>(&'a self, figures: &'a Figures, room: f32) -> Element<'a, Message> {
        let money = self.past.money;
        let days = day_values(figures, money);
        let mut totals = [0.0; Harness::ALL.len()];
        for day in &days {
            for (total, value) in totals.iter_mut().zip(day.1) {
                *total += value;
            }
        }
        let say = |value: f64| match money {
            true => dollars(value),
            false => tokens(value as u64),
        };
        let legend = Harness::ALL.iter().zip(totals).map(|(harness, total)| {
            row![
                look::chip(program_colour(*harness)),
                fact(format!("{harness} {}", say(total)), ON_VIEW)
            ]
            .spacing(look::S8)
            .align_y(Center)
            .into()
        });
        let bars = container(
            canvas(Bars {
                days: days.iter().map(|day| day.1).collect(),
                cache: &self.past.bars,
            })
            .width(Fill)
            .height(DAYS_TALL),
        )
        .padding(look::S4)
        .width(room)
        .style(look::scope_well);
        let highest = days.iter().map(|day| day.1.iter().sum::<f64>()).fold(0.0, f64::max);
        let label = |at: usize| days.get(at).map(|day| short_date(&day.0)).unwrap_or_default();
        let mut ticks = Row::new();
        let last = days.len().saturating_sub(1);
        for (number, at) in [0, last / 2, last].into_iter().enumerate() {
            if number > 0 {
                ticks = ticks.push(space().width(Fill));
            }
            if number == 0 || at > 0 {
                ticks = ticks.push(fact(label(at), ON_VIEW_SOFT));
            }
        }
        let top = match money {
            true => format!("The highest day: {}", dollars(highest)),
            false => format!("The highest day: {} tokens", tokens(highest as u64)),
        };
        column![
            Row::with_children(legend)
                .spacing(look::S16)
                .wrap()
                .vertical_spacing(look::S4),
            space().height(look::S8),
            fact(top, ON_VIEW_SOFT),
            space().height(look::S8),
            bars,
            space().height(look::S8),
            ticks,
        ]
        .into()
    }
}

/// A row of a list of Usage.
struct Line {
    name: String,
    /// The name is a path.
    typed: bool,
    about: String,
    value: f64,
    amount: String,
    colour: Color,
    opens: Option<Message>,
}

/// Rows like those of what holds a memory (LOOK.md rule 19): a name, a bar as long as its
/// share of all the rows (or `full_total` when given), and the amount; the first `ROWS`.
fn shares<'a>(lines: Vec<Line>, room: f32, money: bool, full_total: Option<f64>) -> Element<'a, Message> {
    let mut lines = lines;
    if !money {
        lines.sort_by(|a, b| b.value.total_cmp(&a.value));
    }
    if lines.is_empty() {
        return fact("Nothing in this span.", ON_VIEW_SOFT).into();
    }
    let total: f64 = full_total
        .unwrap_or_else(|| lines.iter().map(|line| line.value).sum())
        .max(f64::MIN_POSITIVE);
    let words = room - BAR - AMOUNT - 2.0 * look::S16;
    let mut list = Column::new().spacing(look::S8).width(Fill);
    for line in lines.into_iter().take(ROWS) {
        let named: Element<'a, Message> = match line.typed {
            true => typed(cut(&line.name, look::fits_typed(words)), ON_VIEW).into(),
            false => fact(cut(&line.name, look::fits(words, look::SMALL)), ON_VIEW).into(),
        };
        let row = row![
            column![
                named,
                fact(cut(&line.about, look::fits(words, look::SMALL)), ON_VIEW_SOFT)
            ]
            .width(Fill),
            look::bar((line.value / total) as f32, line.colour, BAR),
            container(fact(line.amount, ON_VIEW))
                .width(AMOUNT)
                .align_x(Horizontal::Right),
        ]
        .spacing(look::S16)
        .align_y(Center);
        list = list.push(match line.opens {
            Some(message) => button(row)
                .padding(0)
                .style(look::fold(Square::Open))
                .on_press(message)
                .into(),
            None => Element::from(row),
        });
    }
    list.into()
}

/// One limit of a plan as a dial: how much of it is used inside the ring, and under it what it
/// is and when it starts again. Yellow when OMP warns that it is near.
fn plan_dial<'a>(dial: &Dial, now: SystemTime) -> Element<'a, Message> {
    let used = dial.used.unwrap_or(0.0);
    let started_again = dial.resets.is_some_and(|resets| resets <= now);
    let share = if started_again { 0.0 } else { used };
    let warned = !started_again && dial.status.as_deref() == Some("warning");
    let colour = if warned { look::YELLOW } else { ON_VIEW_SOFT };
    let ring = canvas(graph::Ring {
        share: share as f32,
        colour,
    })
    .width(DIAL)
    .height(DIAL);
    let middle = container(name(format!("{:.0}%", share * 100.0), ON_VIEW))
        .width(DIAL)
        .height(DIAL)
        .align_x(Center)
        .align_y(Center);
    let again = match dial.resets {
        Some(resets) if started_again => format!(
            "again since {}",
            ago(now.duration_since(resets).unwrap_or_default().as_secs())
        ),
        Some(resets) => format!(
            "again in {}",
            look::span(resets.duration_since(now).unwrap_or_default().as_secs())
        ),
        None => String::new(),
    };
    let label = dial.label.replace(" Hour", " hours").replace(" Day", " days");
    let mut under = column![fact(label, ON_VIEW)].align_x(Center);
    if !again.is_empty() {
        under = under.push(fact(again, ON_VIEW_SOFT));
    }
    column![stack![ring, middle], under]
        .spacing(look::S4)
        .align_x(Center)
        .width(DIAL + look::S32 * 2.0)
        .into()
}

/// The days of the span with what each program used on each: money or tokens.
fn day_values(figures: &Figures, money: bool) -> Vec<(String, [f64; Harness::ALL.len()])> {
    let mut days: Vec<(String, [f64; Harness::ALL.len()])> = dates(figures.from, figures.now)
        .into_iter()
        .map(|date| (date, [0.0; Harness::ALL.len()]))
        .collect();
    for spent in &figures.days {
        let Some(program) = spent
            .harness
            .and_then(|harness| Harness::ALL.iter().position(|&each| each == harness))
        else {
            continue;
        };
        let value = match money {
            true => spent.usage.cost.unwrap_or(0.0),
            false => spent.usage.tokens() as f64,
        };
        match days.iter_mut().find(|(date, _)| *date == spent.name) {
            Some((_, values)) => values[program] += value,
            None => {
                let mut values = [0.0; Harness::ALL.len()];
                values[program] = value;
                days.push((spent.name.clone(), values));
            }
        }
    }
    days.sort_by(|a, b| a.0.cmp(&b.0));
    days
}

/// Every local date from `from` to `to`, as `2026-11-23`.
fn dates(from: SystemTime, to: SystemTime) -> Vec<String> {
    let mut dates: Vec<String> = Vec::new();
    // From noon to noon: a day that is 23 or 25 hours long is still met once.
    let mut at = past::day_start(from) + Duration::from_secs(12 * 3600);
    let end = past::day_start(to) + Duration::from_secs(86_400);
    while at < end {
        let (year, month, day, _) = past::local_day(at);
        let date = format!("{year:04}-{month:02}-{day:02}");
        if dates.last() != Some(&date) {
            dates.push(date);
        }
        at += Duration::from_secs(86_400);
    }
    dates
}

/// What the Usage tab adds up: over `span`, by day, model, folder, session and provider; this
/// month beside the plans in `plans`; and OMP's readings of the plans' limits in `agent`.
fn figures(index: &Index, span: Span, plans: Option<&Path>, agent: Option<&Path>) -> anyhow::Result<Figures> {
    let now = SystemTime::now();
    let from = match span.since(now) {
        Some(from) => from,
        // All of it: from the day the first session started.
        None => index
            .sessions(&Filter::default())?
            .iter()
            .map(|session| session.started)
            .min()
            .unwrap_or(now),
    };
    let (plans, plans_trouble) = match plans.map(Plans::load) {
        Some(Ok(plans)) => (plans, None),
        Some(Err(error)) => (Plans::default(), Some(format!("{error:#}"))),
        None => (Plans::default(), None),
    };
    let all_sessions = index.usage(Group::Session, from, now)?;
    let sessions_cost: f64 = all_sessions.iter().map(|s| s.usage.cost.unwrap_or(0.0)).sum();
    let sessions_tokens: f64 = all_sessions.iter().map(|s| s.usage.tokens() as f64).sum();
    // Keep top ROWS by cost union top ROWS by tokens so Tokens mode keeps high-token $0 sessions.
    let mut by_tokens: Vec<usize> = (0..all_sessions.len()).collect();
    by_tokens.sort_by(|&a, &b| {
        all_sessions[b]
            .usage
            .tokens()
            .cmp(&all_sessions[a].usage.tokens())
            .then_with(|| {
                all_sessions[b]
                    .usage
                    .cost
                    .unwrap_or(0.0)
                    .total_cmp(&all_sessions[a].usage.cost.unwrap_or(0.0))
            })
    });
    let mut kept = std::collections::BTreeSet::new();
    kept.extend(0..ROWS.min(all_sessions.len()));
    kept.extend(by_tokens.into_iter().take(ROWS));
    let sessions = kept
        .into_iter()
        .map(|idx| {
            let spent = all_sessions[idx].clone();
            let session = spent.session.and_then(|key| index.session(key).ok().flatten());
            (spent, session.map(|session| session.harness))
        })
        .collect();
    let dials = match agent {
        Some(agent) => past::dials(agent).map_err(|error| format!("{error:#}")),
        None => Ok(Vec::new()),
    };
    Ok(Figures {
        now,
        from,
        days: index.usage(Group::Day, from, now)?,
        models: index.usage(Group::Model, from, now)?,
        folders: index.usage(Group::Folder, from, now)?,
        sessions,
        sessions_cost,
        sessions_tokens,
        providers: index.usage(Group::Provider, from, now)?,
        month: index.month(&plans, now)?,
        plans,
        plans_trouble,
        dials,
    })
}

/// The bars of the days: for each day a stack of stepped LED bricks (3 px lit + 1 px dark gap),
/// one colour per program stacked on the last with a bright cap brick on top; pixel-dotted lines
/// at a quarter, a half and three quarters of the highest day, and along the floor.
struct Bars<'a> {
    days: Vec<[f64; Harness::ALL.len()]>,
    cache: &'a canvas::Cache,
}

impl<Message> canvas::Program<Message> for Bars<'_> {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        vec![self.cache.draw(renderer, bounds.size(), |frame| {
            let size = frame.size();
            let (top, bottom) = (DAYS_INSET, (size.height - 2.0).max(DAYS_INSET + 4.0));
            for quarter in 0..4 {
                let y = (bottom - (bottom - top) * quarter as f32 / 4.0).round();
                let mut gx = 2.0;
                while gx < size.width - 2.0 {
                    frame.fill_rectangle(Point::new(gx, y), Size::new(2.0, 1.0), look::GRID);
                    gx += 6.0;
                }
            }
            let highest = self.days.iter().map(|day| day.iter().sum::<f64>()).fold(0.0, f64::max);
            if highest <= 0.0 || self.days.is_empty() {
                return;
            }
            let pitch = 4.0;
            let brick_h = 3.0;
            let slot = size.width / self.days.len() as f32;
            let gap = (slot * 0.25).clamp(2.0, look::S8);
            let wide = (slot - gap).floor().max(2.0);
            for (at, day) in self.days.iter().enumerate() {
                let x = (at as f32 * slot + gap / 2.0).round();
                let mut floor = bottom.round();
                for (value, colour) in day.iter().zip(PROGRAMS) {
                    if *value <= 0.0 || floor <= top {
                        continue;
                    }
                    let raw = (((bottom - top) as f64) * value / highest) as f32;
                    let bricks = (raw / pitch).round().max(1.0) as usize;
                    let bright = look::lighter(colour);
                    let body = colour.scale_alpha(0.84);
                    let mut top_drawn = floor;
                    for step in 0..bricks {
                        let y = floor - (step as f32 + 1.0) * pitch + 1.0;
                        if y < top - 1.0 {
                            break;
                        }
                        let is_cap = step + 1 == bricks || (y - pitch) < top - 1.0;
                        let fill = if is_cap { bright } else { body };
                        frame.fill_rectangle(Point::new(x, y), Size::new(wide, brick_h), fill);
                        top_drawn = y;
                    }
                    floor = (top_drawn - 1.0).max(top);
                }
            }
        })]
    }
}

/// A scrollable part of the page, with room around it; `id` names it when it is moved by
/// the window.
fn pane<'a>(content: impl Into<Element<'a, Message>>, pad: f32, id: Option<&'static str>) -> Element<'a, Message> {
    let mut pane = scrollable(container(content).padding(Padding::new(pad).top(look::S12)))
        .direction(look::scrollbar())
        .width(Fill)
        .height(Fill)
        .style(look::scroll(ON_VIEW_SOFT));
    if let Some(id) = id {
        pane = pane
            .id(iced::widget::Id::new(id))
            .on_scroll(|viewport| Message::Past(Act::Scrolled(viewport.relative_offset().y)));
    }
    pane.into()
}

/// One of a few choices that lie side by side, like the tabs: the one picked lies pressed
/// into the view like a hollow, the others are flat buttons.
pub(super) fn choice<'a>(words: impl text::IntoFragment<'a>, picked: bool, message: Message) -> Element<'a, Message> {
    match picked {
        true => {
            // A flat button is 32 tall and stands on a pixel; the hollow's lips take three.
            let floor = container(look::label(words).color(ON_VIEW))
                .padding([5.0, BUTTON_PAD])
                .style(look::hollow(Square::Open));
            look::sunk_floor(floor, Square::Open)
        }
        false => press(words, Press::Plain, message),
    }
}

/// A picker of the list, in the look of a field.
fn picker<'a, T>(
    options: Vec<T>,
    picked: T,
    act: impl Fn(T) -> Act + 'a,
) -> pick_list::PickList<'a, T, Vec<T>, T, Message>
where
    T: ToString + PartialEq + Clone + 'a,
{
    pick_list(options, Some(picked), move |picked| Message::Past(act(picked)))
        .padding(FIELD_PAD)
        .text_size(look::SMALL)
        .font(look::DEFAULT_FONT)
        .style(look::list)
        .menu_style(look::menu)
}

/// The yellow words that show more of a list.
fn more_link<'a>() -> Element<'a, Message> {
    column![
        space().height(look::S12),
        link("More sessions", Message::Past(Act::More))
    ]
    .into()
}

/// Words in the view's full ink that may run over several lines.
fn said_plainly<'a>(words: String) -> Element<'a, Message> {
    fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph).into()
}

/// Facts in the view's softer ink that may run over several lines.
fn said_softly<'a>(words: String) -> Element<'a, Message> {
    fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph).into()
}

/// Numbers on plates in a card's hollow, going on to a second line where they do not fit.
fn plates<'a>(numbers: Vec<String>, of: Square) -> Element<'a, Message> {
    let plates = numbers.into_iter().map(|number| {
        let face = container(fact(number, Tone::Card(of)))
            .padding(look::PLATE_PAD)
            .style(look::plate(of));
        container(face)
            .padding(Padding::ZERO.top(1))
            .style(look::plate_rim(of))
            .into()
    });
    container(
        Row::with_children(plates)
            .spacing(look::S8)
            .wrap()
            .vertical_spacing(look::S8),
    )
    .padding(Padding::ZERO.top(look::S4))
    .into()
}

/// The heading of the sessions of one day: "Today", "Yesterday", "Monday 16 November".
fn day_heading<'a>(day: (i32, u32, u32, u32), now: SystemTime) -> Element<'a, Message> {
    let today = past::local_day(now);
    let yesterday = past::local_day(now - Duration::from_secs(86_400));
    let words = if day == today {
        "Today".to_owned()
    } else if day == yesterday {
        "Yesterday".to_owned()
    } else {
        let (year, month, date, weekday) = day;
        let mut words = format!(
            "{} {date} {}",
            WEEKDAYS[weekday as usize % 7],
            MONTHS[(month as usize + 11) % 12]
        );
        if year != today.0 {
            words.push_str(&format!(" {year}"));
        }
        words
    };
    group_heading(words)
}

/// The heading of a group of cards: 24 above it, and 16 from its cards, as on the wall.
fn group_heading<'a>(words: String) -> Element<'a, Message> {
    column![
        space().height(look::S24),
        look::label(words).color(ON_VIEW_SOFT),
        space().height(look::S16)
    ]
    .into()
}

/// How far into a session a step is: "12 min", "3 h 5 min", "1 d 4 h".
fn elapsed(seconds: u64) -> String {
    match seconds {
        0..3600 => look::span(seconds),
        3600..86_400 => match seconds % 3600 / 60 {
            0 => format!("{} h", seconds / 3600),
            minutes => format!("{} h {minutes} min", seconds / 3600),
        },
        _ => match seconds % 86_400 / 3600 {
            0 => format!("{} d", seconds / 86_400),
            hours => format!("{} d {hours} h", seconds / 86_400),
        },
    }
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `2026-11-23` as "23 Nov".
fn short_date(date: &str) -> String {
    let mut parts = date.split('-').skip(1).map(|part| part.parse::<usize>().unwrap_or(1));
    let (month, day) = (parts.next().unwrap_or(1), parts.next().unwrap_or(1));
    format!("{day} {}", &MONTHS[(month + 11) % 12][..3])
}

/// The colour a program has on the Usage page.
fn program_colour(harness: Harness) -> Color {
    PROGRAMS[Harness::ALL.iter().position(|&each| each == harness).unwrap_or(0) % PROGRAMS.len()]
}

/// Which program wrote the session in `file`: Antigravity transcripts live under
/// `.gemini/antigravity*/brain`, Claude Code keeps its sessions under `.claude`, else OMP.
fn harness_of(file: &Path) -> Harness {
    if crate::sources::antigravity::is_transcript(&file.to_string_lossy()) {
        Harness::Antigravity
    } else if file.components().any(|part| part.as_os_str() == ".claude") {
        Harness::Claude
    } else {
        Harness::Omp
    }
}

fn file_name(file: &Path) -> String {
    file.file_name().map_or_else(
        || file.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What a session is called: its title, else the first line of what it was asked.
fn session_title(session: &Session) -> String {
    match &session.title {
        Some(title) if !title.is_empty() => title.clone(),
        _ => match first_line_of(&session.asked) {
            line if line.is_empty() => "Untitled".to_owned(),
            line => line,
        },
    }
}

fn first_line_of(text: &str) -> String {
    text.lines()
        .map(prose::plain)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

fn took(session: &Session) -> Duration {
    session.last.duration_since(session.started).unwrap_or_default()
}

/// Whether a session ended by itself: a signal, an error, or no end written though nothing
/// was written to it for ten minutes. It gets the red dash.
fn ended_by_itself(session: &Session, now: SystemTime) -> bool {
    match &session.ended {
        Ending::Normally => false,
        Ending::Signal(_) | Ending::Error(_) => true,
        Ending::Open => now.duration_since(session.last).unwrap_or_default() > QUIET,
    }
}

/// How a session ended, in a few words for its card.
fn ending_words(session: &Session, now: SystemTime) -> String {
    match &session.ended {
        Ending::Normally => "ended normally".to_owned(),
        Ending::Signal(signal) if signal == "sighup" => "its terminal closed".to_owned(),
        Ending::Signal(signal) if signal == "sigterm" => "it was ended".to_owned(),
        Ending::Signal(signal) => format!("ended by {signal}"),
        Ending::Error(_) => "stopped on an error".to_owned(),
        Ending::Open if ended_by_itself(session, now) => "never closed".to_owned(),
        Ending::Open => "written to just now".to_owned(),
    }
}

/// How a session ended, as the first fact of its view: "Ended normally, 3 h ago".
fn ending_sentence(session: &Session, now: SystemTime) -> String {
    let when = ago(now.duration_since(session.last).unwrap_or_default().as_secs());
    let mut words = ending_words(session, now);
    if let Some(first) = words.get(..1) {
        words = first.to_uppercase() + &words[1..];
    }
    match &session.ended {
        Ending::Open if !ended_by_itself(session, now) => format!("{words}, {when}"),
        Ending::Open => format!("{words}; last written {when}"),
        _ => format!("{words}, {when}"),
    }
}

fn started_by(session: &Session) -> String {
    match session.started_by {
        StartedBy::You => "you".to_owned(),
        StartedBy::Heron => "Heron, as a task you gave it".to_owned(),
        StartedBy::Agent => match &session.agent_name {
            Some(agent) => format!("the agent that made the helper {agent}"),
            None => "another agent".to_owned(),
        },
    }
}

fn steps_words(session: &Session) -> String {
    let mut words = format!(
        "{}, {}",
        count(session.steps, "step", "steps"),
        count(session.tool_calls, "tool call", "tool calls")
    );
    if session.failed > 0 {
        words.push_str(&format!(", {} failed", session.failed));
    }
    if session.helpers > 0 {
        words.push_str(&format!(", {}", count(session.helpers, "helper", "helpers")));
    }
    words
}

fn tokens_words(usage: &Usage) -> String {
    format!(
        "{} new in, {} out, {} read again from the cache",
        tokens(usage.input),
        tokens(usage.output),
        tokens(usage.cache_read)
    )
}

/// What it would cost, said the way it is known.
fn money_words(usage: &Usage) -> String {
    match (usage.priced, usage.cost) {
        (Priced::Local, _) => "Nothing: it ran on this PC".to_owned(),
        (Priced::Unknown, Some(cost)) => format!("{} at API prices for what has a price; some has none", dollars(cost)),
        (_, None) => "No price is known for its model".to_owned(),
        (_, Some(cost)) => format!("{} at API prices", dollars(cost)),
    }
}

/// The numbers on a session's card: what it would cost, its tokens, its helpers, what failed.
fn plates_of(session: &Session) -> Vec<String> {
    let usage = &session.with_helpers;
    let mut numbers = Vec::new();
    if let Some(cost) = usage.cost.filter(|&cost| cost >= 0.005) {
        numbers.push(format!("{} at API prices", dollars(cost)));
    }
    if usage.tokens() > 0 {
        numbers.push(format!("{} tokens", tokens(usage.tokens())));
    }
    if session.helpers > 0 {
        numbers.push(count(session.helpers, "helper", "helpers"));
    }
    if session.failed > 0 {
        numbers.push(format!("{} failed", session.failed));
    }
    numbers
}

/// What a search matched, in words: "It ran", "In what a tool printed".
fn found_in(kind: WordKind) -> &'static str {
    match kind {
        WordKind::Asked => "Asked",
        WordKind::Said => "Said",
        WordKind::Tool => "Run",
        WordKind::Output => "In what a tool printed",
        WordKind::Failed => "In an error",
        WordKind::Title => "In its title",
        WordKind::Recap => "In its recap",
    }
}

/// What a step is, in words: "You asked", "It ran", "It gave 5 agents tasks".
fn deed(kind: &Kind) -> String {
    match kind {
        Kind::Asked(Asker::You) => "You asked".to_owned(),
        Kind::Asked(Asker::Agent) => "An agent asked".to_owned(),
        Kind::Thought => "It thought".to_owned(),
        Kind::Said => "It said".to_owned(),
        Kind::Tool(tool) => tool_deed(tool),
        Kind::Compacted => "Its memory was squeezed".to_owned(),
        Kind::Model(model) => format!("It switched to {}", model_name(model)),
        Kind::Ended(_) => "It ended".to_owned(),
        Kind::Failed(_) => "A request failed".to_owned(),
    }
}

fn tool_deed(tool: &Tool) -> String {
    let name = tool.name.to_ascii_lowercase();
    match name.as_str() {
        "bash" | "exec" | "shell" | "run" | "eval" => "It ran".to_owned(),
        "read" | "read_file" | "view" | "notebookread" => "It read".to_owned(),
        "edit" | "write" | "multiedit" | "write_file" | "ast_edit" | "notebookedit" | "apply_patch" => {
            "It changed".to_owned()
        }
        "web_search" | "websearch" => "It searched the web".to_owned(),
        "fetch" | "webfetch" | "web_fetch" => "It fetched a page".to_owned(),
        "grep" | "glob" | "find" | "search" => "It searched".to_owned(),
        "task" | "agent" => match tool.agents.len() {
            0 | 1 => "It gave an agent a task".to_owned(),
            agents => format!("It gave {agents} agents tasks"),
        },
        "ask" | "askuserquestion" => "It asked you".to_owned(),
        "todowrite" | "todo" => "It wrote down its to-dos".to_owned(),
        _ => format!("It used {}", tool.name),
    }
}

/// How a step went, where that says something: a tool that failed, how long one took.
fn went(kind: &Kind) -> Option<String> {
    match kind {
        Kind::Tool(Tool { ok: Some(false), .. }) => Some("failed".to_owned()),
        Kind::Tool(Tool {
            took: Some(took),
            ok: Some(true),
            ..
        }) => Some(match took.as_secs() {
            0 => "took under a second".to_owned(),
            seconds @ 1..60 => format!("took {seconds} s"),
            seconds => format!("took {}", look::span(seconds)),
        }),
        Kind::Tool(Tool { ok: None, .. }) => Some("no answer yet".to_owned()),
        Kind::Ended(ending) => Some(
            match ending {
                Ending::Normally => "normally",
                Ending::Signal(_) => "by a signal",
                Ending::Error(_) => "on an error",
                Ending::Open => "",
            }
            .to_owned(),
        )
        .filter(|words| !words.is_empty()),
        _ => None,
    }
}

/// All of an unfolded step: what was asked, thought or said, drawn as Markdown; a tool call's
/// arguments and the start of its output as code; an error in plain words.
fn unfolded_step<'a>(step: &Step, unfolded: &Unfolded) -> Element<'a, Message> {
    match &step.kind {
        Kind::Asked(_) | Kind::Thought | Kind::Said => {
            column![space().height(look::S8), prose::view(&unfolded.text, Message::Visit)].into()
        }
        Kind::Tool(_) => {
            let mut parts = column![
                space().height(look::S8),
                look::code(first_lines(&unfolded.text, ARGUMENT_LINES))
            ]
            .spacing(0);
            if let Some(output) = &unfolded.output {
                let lines = output.lines().count();
                parts = parts
                    .push(space().height(look::S8))
                    .push(fact("What it printed", ON_VIEW_SOFT))
                    .push(look::code(first_lines(output, OUTPUT_LINES)));
                if lines > OUTPUT_LINES {
                    parts = parts.push(fact(
                        count((lines - OUTPUT_LINES) as u32, "more line", "more lines"),
                        ON_VIEW_SOFT,
                    ));
                }
            }
            parts.into()
        }
        _ => said_plainly(unfolded.text.clone()),
    }
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join("\n")
}

/// The command that takes a session up again, from its folder, as one line for a shell.
fn command_line(session: &Session) -> Option<String> {
    let command = session.resume()?;
    Some(format!(
        "cd {} && {}",
        past::shell_line(std::slice::from_ref(&session.folder)),
        past::shell_line(&command)
    ))
}

/// A model's name as people say it: `claude-opus-5-5` is "Opus 5.5", `gemini-4-argon`
/// "Gemini 4 Argon". One of a family this does not know is left as it is written.
pub fn model_name(model: &str) -> String {
    let model = model.rsplit('/').next().unwrap_or(model);
    let mut words: Vec<&str> = model.split('-').collect();
    if words.first() == Some(&"claude") {
        words.remove(0);
    }
    // A date at the end: `claude-haiku-4-5-20251001`.
    if words
        .last()
        .is_some_and(|word| word.len() == 8 && word.bytes().all(|byte| byte.is_ascii_digit()))
    {
        words.pop();
    }
    const FAMILIES: [&str; 8] = [
        "opus", "sonnet", "haiku", "fable", "mythos", "gemini", "deepseek", "muse",
    ];
    if !words.first().is_some_and(|first| FAMILIES.contains(first)) {
        return model.to_owned();
    }
    let mut named: Vec<String> = Vec::new();
    let mut number = false;
    for word in words {
        let is_number = word.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.') && !word.is_empty();
        match (is_number, number, named.last_mut()) {
            (true, true, Some(last)) => {
                last.push('.');
                last.push_str(word);
            }
            (true, _, _) => named.push(word.to_owned()),
            (false, _, _) if word == "deepseek" => named.push("DeepSeek".to_owned()),
            (false, _, _) => {
                let mut letters = word.chars();
                named.push(
                    letters
                        .next()
                        .map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect()),
                );
            }
        }
        number = is_number;
    }
    named.join(" ")
}

/// A provider's name as people write it.
fn provider_name(provider: &str) -> String {
    match provider {
        "anthropic" => "Anthropic".to_owned(),
        "antigravity" => "Antigravity".to_owned(),
        "deepseek" => "DeepSeek".to_owned(),
        "google" => "Google".to_owned(),
        "ollama" => "Ollama".to_owned(),
        "openai" => "OpenAI".to_owned(),
        "" => "an unnamed provider".to_owned(),
        other => other.to_owned(),
    }
}

/// US dollars: cents under a hundred dollars, whole dollars from there, in groups of three.
pub fn dollars(amount: f64) -> String {
    if amount < 100.0 {
        return format!("${amount:.2}");
    }
    let whole = amount.round() as u64;
    let digits = whole.to_string();
    let mut grouped = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            grouped.push(' ');
        }
        grouped.push(digit);
    }
    format!("${grouped}")
}

/// A number of tokens: "840", "12 k", "4.1 M", "23.3 B".
pub fn tokens(count: u64) -> String {
    let count = count as f64;
    match count {
        ..1e3 => format!("{count}"),
        ..1e4 => format!("{:.1} k", count / 1e3),
        ..1e6 => format!("{:.0} k", count / 1e3),
        ..1e7 => format!("{:.1} M", count / 1e6),
        ..1e9 => format!("{:.0} M", count / 1e6),
        _ => format!("{:.1} B", count / 1e9),
    }
}

fn requests(count: u64) -> String {
    match count {
        1 => "1 request".to_owned(),
        count => format!("{count} requests"),
    }
}

fn count(number: u32, one: &str, many: &str) -> String {
    match number {
        1 => format!("1 {one}"),
        number => format!("{number} {many}"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use iced_test::{
        futures::{
            futures::{StreamExt, executor::block_on},
            subscription::{Tracker, into_recipes},
        },
        runtime::{Action, user_interface::Cache},
        selector,
    };

    use super::*;
    use crate::{
        app::tests::{ONE_AT_A_TIME, Ui, clicks, feed, found, outputs, redraw, renderer, shows, simulate, steps},
        look::Mode,
        lookout::Update,
        model::{Isolation, Item, Kind as ItemKind, Sight, Source, Uses},
        past::fixtures::{self, Fixture},
    };

    /// Where the sessions the tests write themselves are kept, under the fixture's OMP sessions.
    const CLOSED: &str = "-here/2026-11-23T10-00-00-000Z_s9.jsonl";
    const LONG: &str = "-here/2026-11-23T10-00-00-000Z_s4.jsonl";
    const MAIN: &str = "-here/2026-11-23T10-00-00-000Z_s7.jsonl";
    const HELPER: &str = "-here/2026-11-23T10-00-00-000Z_s7/Worker.jsonl";

    /// What the stand-in launcher was asked to run.
    static LAUNCHED: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());

    fn launched(session: &Session) -> anyhow::Result<String> {
        LAUNCHED.lock().unwrap().push(tern_words(session, true).unwrap());
        Ok("Opened.".to_owned())
    }

    /// What the stand-in launcher was asked to run for the session in `file`. Tests run side
    /// by side, each with files of its own.
    fn launched_for(file: &Path) -> Vec<Vec<String>> {
        let file = file.display().to_string();
        let all = LAUNCHED.lock().unwrap();
        all.iter().filter(|words| words.contains(&file)).cloned().collect()
    }

    /// The following of the open session's file, run as Iced runs a subscription: started when
    /// the window first asks for it, left running while it asks for the same, stopped when it
    /// no longer does.
    struct Following {
        tracker: Tracker,
        sender: mpsc::Sender<Message>,
        told: mpsc::Receiver<Message>,
    }

    impl Following {
        fn new() -> Following {
            let (sender, told) = mpsc::channel(100);
            Following {
                tracker: Tracker::new(),
                sender,
                told,
            }
        }

        /// Starts or stops the follower as `app` asks now.
        fn track(&mut self, app: &App) {
            let recipes = app.following().into_iter().flat_map(into_recipes);
            for run in self.tracker.update(recipes, self.sender.clone()) {
                thread::spawn(move || block_on(run));
            }
        }

        /// What the follower says next, if it says something within `wait`.
        fn next(&mut self, wait: Duration) -> Option<Message> {
            let until = Instant::now() + wait;
            loop {
                if let Ok(message) = self.told.try_recv() {
                    return Some(message);
                }
                if Instant::now() >= until {
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// A window that reads History from `fixture` and runs nothing, with the index brought up
    /// to date as its writer does when History opens.
    fn reading(fixture: &Fixture, agent_db: Option<PathBuf>) -> App {
        let mut app = App::new(None, Mode::LightGrey).reading_history(Sources {
            places: Places {
                omp_agent: agent_db,
                ..fixture.places.clone()
            },
            index: Some(fixture.index.clone()),
            plans: None,
        });
        app.launcher = launched;
        let mut index = Index::open(&fixture.index).unwrap();
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        app
    }

    /// Feeds `messages`, and what the work they set going ends in, as the window would.
    fn settle(app: &mut App, messages: Vec<Message>) {
        for message in messages {
            let more = outputs(app.update(message));
            settle(app, more);
        }
    }

    /// Opens History over every session there is.
    fn open_history(app: &mut App) {
        let opened = clicks(app, "History");
        assert!(matches!(&opened[..], [Message::Open(Open::History)]));
        settle(app, opened);
        settle(app, vec![Message::Past(Act::Span(Span::All))]);
    }

    /// The steps of the open session, as the thread that follows its file first reads them.
    fn follow_once(app: &mut App) {
        let file = app.past.opened.as_ref().and_then(|opened| opened.file.clone()).unwrap();
        let mut steps = follow(&file);
        let (source, read) = block_on(steps.next()).unwrap();
        settle(app, vec![Message::Past(Act::Steps(source, read))]);
    }

    /// An OMP agent on the wall at work in the session kept in `file`, in a Tern pane.
    fn agent_in(file: &Path) -> Item {
        Item {
            id: "process:77".to_owned(),
            source: Source::Process,
            kind: ItemKind::Agent,
            isolation: Isolation::Process,
            name: "FIX: First title".to_owned(),
            running: true,
            started_by: "you, in Tern tab 3".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "working".to_owned(),
            active: true,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 77,
                folder: Some("/w".to_owned()),
                pane: Some(3),
                session_file: Some(file.to_string_lossy().into_owned()),
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: None,
            },
            ending: None,
        }
    }

    /// A Claude Code agent on the wall at work in `folder`, in a Tern pane. Nothing says which
    /// of its sessions it writes.
    fn claude_in(folder: &Path) -> Item {
        let mut item = agent_in(Path::new(""));
        item.id = "process:88".to_owned();
        item.name = "claude in here".to_owned();
        item.detail = Detail::Agent {
            state_file: None,
            harness: "claude".to_owned(),
            pid: 88,
            folder: Some(folder.display().to_string()),
            pane: Some(5),
            session_file: None,
            last_deed: None,
            helpers: Vec::new(),
            asks: Vec::new(),
            worker: None,
        };
        item
    }

    /// The `count` prompts of a session, from `first` on, a second apart.
    fn prompts(first: usize, count: usize) -> Vec<String> {
        let prompt = |n: usize| {
            format!(
                r#"{{"type":"message","timestamp":"2026-11-23T10:{:02}:{:02}.000Z","message":{{"role":"user","content":"Step {n}","attribution":"user"}}}}"#,
                1 + n / 60,
                n % 60
            )
        };
        (first..first + count).map(prompt).collect()
    }

    /// An OMP session called `title`, kept in `file` under the fixture's OMP sessions and held
    /// in the fixture's own folder, which is there; a helper of the session in `parent`; with
    /// `asked` prompts, and closed when `closed`.
    fn omp_session(
        fixture: &Fixture,
        file: &str,
        title: &str,
        parent: Option<&Path>,
        asked: usize,
        closed: bool,
    ) -> PathBuf {
        let path = fixture.root.join("omp").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let parent = parent.map_or_else(String::new, |parent| {
            format!(r#","parentSession":"{}""#, parent.display())
        });
        let mut lines = vec![
            fixtures::omp_title(title),
            format!(
                r#"{{"type":"session","version":3,"id":"{}","timestamp":"2026-11-23T10:00:00.000Z","cwd":"{}"{parent}}}"#,
                file_name(&path),
                fixture.root.display()
            ),
        ];
        lines.extend(prompts(0, asked));
        if closed {
            lines.push(r#"{"type":"custom","customType":"session_exit","data":{"reason":"dispose","kind":"normal"},"timestamp":"2026-11-23T11:00:00.000Z"}"#.into());
        }
        fixtures::write(&path, &lines);
        path
    }

    /// The key of the session called `title` in the list.
    fn key_of(app: &App, title: &str) -> i64 {
        let listing = app
            .past
            .listing
            .as_ref()
            .and_then(|listing| listing.as_ref().ok())
            .unwrap();
        let session = listing.sessions.iter().find(|session| session_title(session) == title);
        session.unwrap_or_else(|| panic!("{title:?} is not listed")).key
    }

    /// Whether some words in the window hold `words`.
    fn says(app: &App, words: &str) -> bool {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let mut any = false;
        let _ = redraw(app, Cache::default(), &mut renderer, |ui, renderer, _| {
            let holds = |candidate: selector::Candidate<'_>| match candidate {
                selector::Candidate::Text { content, .. } if content.contains(words) => Some(()),
                _ => None,
            };
            any = !found(ui, renderer, holds).is_empty();
        });
        any
    }

    /// How far the open session's pane is scrolled down.
    fn session_scrolled(ui: &mut Ui<'_>, renderer: &iced::Renderer) -> f32 {
        let pane = iced::widget::Id::new(SESSION_PANE);
        let scrolled = |candidate: selector::Candidate<'_>| match candidate {
            selector::Candidate::Scrollable { id, translation, .. } if id == Some(&pane) => Some(translation.y),
            _ => None,
        };
        found(ui, renderer, scrolled)
            .first()
            .copied()
            .expect("the open session's pane")
    }

    #[test]
    fn history_lists_every_session_and_a_search_narrows_the_list_to_what_matches() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        assert!(
            shows(&app, "FIX: First title"),
            "OMP's session is listed by its title, its icon left out"
        );
        assert!(
            shows(&app, "My snapshot"),
            "Claude Code's session is listed by the title it was given"
        );
        // A helper is listed only inside the session that started it.
        assert!(!shows(&app, "Look at the dial"));

        settle(&mut app, vec![Message::Past(Act::Search("gpu dial".to_owned()))]);
        assert!(shows(&app, "Found in 1 session"));
        assert!(shows(&app, "FIX: First title"));
        assert!(!shows(&app, "My snapshot"));
        // A step it found opens the session at that step.
        let listing = app.past.listing.clone().unwrap().unwrap();
        let hit = &listing.found.as_ref().unwrap()[0].hits[0];
        let when = ago(SystemTime::now().duration_since(hit.at).unwrap_or_default().as_secs());
        let opened = clicks(&app, &format!("Asked, {when}"));
        let key = listing.found.as_ref().unwrap()[0].session.key;
        assert!(matches!(&opened[..], [Message::Past(Act::OpenAt(of, at))] if *of == key && *at == hit.offset));
        settle(&mut app, opened);
        follow_once(&mut app);
        let opened = app.past.opened.as_ref().unwrap();
        let found = opened.found.unwrap();
        assert_eq!(opened.steps.as_ref().unwrap()[found].offset, hit.offset);
        assert!(matches!(
            opened.steps.as_ref().unwrap()[found].kind,
            Kind::Asked(Asker::You)
        ));
    }

    #[test]
    fn a_session_shows_its_steps_its_helpers_and_why_it_cannot_be_taken_up_again() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "FIX: First title");
        assert!(matches!(&opened[..], [Message::Past(Act::Open(_))]));
        settle(&mut app, opened);
        follow_once(&mut app);
        for words in [
            "You asked",
            "It ran",
            "It thought",
            "It gave an agent a task",
            "Its helpers",
        ] {
            assert!(shows(&app, words), "the session does not show {words:?}");
        }
        assert!(
            shows(&app, "cargo test --workspace"),
            "a command is shown as it was typed"
        );
        // Its folder is not on this PC, so it is not offered to be taken up again.
        assert!(shows(
            &app,
            "Its folder /w is gone, so it cannot be taken up again there."
        ));
        assert!(!shows(&app, "Pick up where it stopped"));
        // A click unfolds a step: what the tool printed, as it printed it.
        // (Its hollow lies below the simulator's window, so its click is sent as it would be.)
        let steps = app
            .past
            .opened
            .as_ref()
            .and_then(|opened| opened.steps.clone())
            .unwrap();
        let ran = steps
            .iter()
            .find(|step| step.summary == "cargo test --workspace")
            .unwrap();
        settle(&mut app, vec![Message::Past(Act::Unfold(ran.offset, ran.part))]);
        assert!(shows(&app, "What it printed"));
        assert!(shows(&app, "error: snapshot incus failed"));
        // The helper it gave a task to opens its own steps.
        let helper = clicks(&app, "Helper");
        assert!(matches!(&helper[..], [Message::Past(Act::Open(_))]));
        settle(&mut app, helper);
        follow_once(&mut app);
        assert!(shows(&app, "An agent asked"));
        assert!(
            shows(&app, "FIX: First title"),
            "the helper names the session that started it"
        );
    }

    #[test]
    fn resume_takes_a_session_up_again_in_tern_through_the_launcher() {
        let fixture = Fixture::new();
        // A session that closed normally, in a folder that is there.
        let folder = fixture.root.clone();
        let file = omp_session(&fixture, CLOSED, "Closed one", None, 1, true);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "Closed one");
        settle(&mut app, opened);
        let resume = clicks(&app, "Resume in Tern");
        assert!(matches!(&resume[..], [Message::Past(Act::Resume)]));
        settle(&mut app, resume);
        let words: Vec<String> = ["tern", "new", "tab", "--json", "--cwd"]
            .into_iter()
            .map(str::to_owned)
            .chain([folder.display().to_string(), "--".to_owned(), "omp".to_owned()])
            .chain(["--resume".to_owned(), file.display().to_string()])
            .collect();
        assert_eq!(launched_for(&file), vec![words]);
        assert!(shows(&app, "Opened."), "how it went is said under the buttons");
        assert_eq!(
            command_line(app.past.opened.as_ref().unwrap().session.as_ref().unwrap()),
            Some(format!("cd {} && omp --resume {}", folder.display(), file.display()))
        );
    }

    /// On a PC without Tern the button names no Tern: it says a terminal.
    #[test]
    fn without_tern_a_session_is_resumed_in_a_terminal() {
        use crate::model::{NOT_INSTALLED, SourceState};
        let fixture = Fixture::new();
        omp_session(&fixture, CLOSED, "Closed one", None, 1, true);
        let mut app = reading(&fixture, None);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            sources: vec![SourceState {
                name: "tern",
                missing: Some(NOT_INSTALLED.to_owned()),
            }],
            ..Sight::default()
        })));
        open_history(&mut app);
        let opened = clicks(&app, "Closed one");
        settle(&mut app, opened);
        assert!(!shows(&app, "Resume in Tern"));
        let resume = clicks(&app, "Resume in a terminal");
        assert!(matches!(&resume[..], [Message::Past(Act::Resume)]));
    }

    #[test]
    fn a_live_session_is_listed_now_in_its_wall_colour_and_shown_in_tern() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent_in(&fixture.omp_main)],
            ..Sight::default()
        })));
        open_history(&mut app);
        assert!(shows(&app, "Now"));
        let listing = app.past.listing.clone().unwrap().unwrap();
        let [(_, session)] = &listing.live[..] else {
            panic!("the agent's session is not listed as live");
        };
        assert_eq!(app.session_square(session), Square::AtWork);
        // Not again among the past ones.
        assert!(!listing.sessions.is_empty());
        let opened = clicks(&app, "FIX: First title");
        settle(&mut app, opened);
        let shown = clicks(&app, "Show in Tern");
        assert!(matches!(&shown[..], [Message::Past(Act::ShowInTern(3))]));
        // Opened, its card is the navy of what is open.
        assert_eq!(app.session_square(session), Square::Open);
    }

    #[test]
    fn whole_session_in_an_agents_view_opens_its_steps_in_history() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        let item = agent_in(&fixture.omp_main);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item.clone()],
            ..Sight::default()
        })));
        feed(&mut app, vec![Message::Open(Open::Thing(item.id.clone()))]);
        let whole = clicks(&app, "Whole session");
        assert!(matches!(&whole[..], [Message::Past(Act::Whole(Harness::Omp, file))] if *file == fixture.omp_main));
        settle(&mut app, whole);
        assert_eq!(app.open, Some(Open::History));
        follow_once(&mut app);
        assert!(shows(&app, "You asked"));
        assert!(
            shows(&app, "Show in Tern"),
            "a session an agent writes now is shown, not started again"
        );
    }

    #[test]
    fn usage_adds_up_and_says_when_the_plan_readings_cannot_be_read() {
        let fixture = Fixture::new();
        // Not a database: as damaged as can be.
        let broken = fixture.root.join("agent.db");
        std::fs::write(&broken, "not a database").unwrap();
        let mut app = reading(&fixture, Some(broken));
        open_history(&mut app);
        settle(&mut app, vec![Message::Past(Act::Tab(Tab::Usage))]);
        settle(&mut app, vec![Message::Past(Act::UsageSpan(Span::All))]);
        let Some(Ok(figures)) = &app.past.figures else {
            panic!("Usage did not add up");
        };
        assert!(figures.dials.is_err());
        assert!(shows(&app, LIMITS_UNREAD));
        for words in [
            "Since the first session",
            "at API prices",
            "By day",
            "By model",
            "Opus 5.5",
        ] {
            assert!(shows(&app, words), "Usage does not show {words:?}");
        }
        // The days count tokens when asked to.
        let tokens = clicks(&app, "Tokens");
        settle(&mut app, tokens);
        assert!(!app.past.money);
    }

    #[test]
    fn numbers_and_names_are_said_the_way_people_say_them() {
        assert_eq!(model_name("anthropic/claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_name("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(model_name("gemini-4-argon"), "Gemini 4 Argon");
        assert_eq!(model_name("deepseek-flash"), "DeepSeek Flash");
        assert_eq!(model_name("qwen3.8:27b"), "qwen3.8:27b");
        assert_eq!(dollars(12.4), "$12.40");
        assert_eq!(dollars(1900.2), "$1 900");
        assert_eq!(dollars(6528.7), "$6 529");
        assert_eq!(tokens(840), "840");
        assert_eq!(tokens(4_100_000), "4.1 M");
        assert_eq!(tokens(23_300_000_000), "23.3 B");
        assert_eq!(elapsed(3 * 3600 + 5 * 60), "3 h 5 min");
        assert_eq!(elapsed(86_400 + 4 * 3600), "1 d 4 h");
        assert_eq!(short_date("2026-11-08"), "8 Nov");
        assert_eq!(
            block_in(&serde_json::json!({"block": {"id": 12}})),
            Some("12".to_owned())
        );
        assert_eq!(
            block_in(&serde_json::json!({"created": {"block": 7}})),
            Some("7".to_owned())
        );
    }

    /// An index made anew gives its keys out again: what is said of the open session, and
    /// what Resume takes up, stays with its file.
    #[test]
    fn the_open_session_stays_the_same_when_its_key_names_another() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "FIX: First title");
        settle(&mut app, opened);
        let index = Index::open(&fixture.index).unwrap();
        let other = index.session_at(&fixture.claude_main).unwrap().unwrap().key;
        let open = app.past.opened.as_mut().unwrap();
        let key = open.key.replace(other);
        assert_ne!(key, Some(other));
        let facts = outputs(app.ask_facts());
        settle(&mut app, facts);
        let open = app.past.opened.as_ref().unwrap();
        assert_eq!(open.key, key);
        assert_eq!(open.session.as_ref().unwrap().source, fixture.omp_main);
    }

    /// Opening the open session again (its card, a step a search found in it, its "Whole
    /// session") keeps the steps read: its follower goes on and reads nothing again, so no
    /// first read would come.
    #[test]
    fn opening_the_open_session_again_keeps_its_steps_and_goes_to_the_step_found() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "FIX: First title");
        settle(&mut app, opened);
        let mut following = Following::new();
        following.track(&app);
        let read = following
            .next(Duration::from_secs(5))
            .expect("the follower reads its steps");
        settle(&mut app, vec![read]);
        assert!(shows(&app, "You asked"));
        let key = app.past.opened.as_ref().and_then(|opened| opened.key).unwrap();
        let steps = app
            .past
            .opened
            .as_ref()
            .and_then(|opened| opened.steps.clone())
            .unwrap();
        let again = [
            Message::Past(Act::Open(key)),
            Message::Past(Act::Whole(Harness::Omp, fixture.omp_main.clone())),
        ];
        for message in again {
            settle(&mut app, vec![message]);
            following.track(&app);
            assert!(!shows(&app, "Reading its steps…"), "its steps were dropped");
            assert!(shows(&app, "You asked"));
        }
        // Two steps a search found in it, one after the other: each is gone to.
        let firsts: Vec<(usize, u64)> = steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.part == 0)
            .map(|(place, step)| (place, step.offset))
            .skip(1)
            .take(2)
            .collect();
        assert_eq!(firsts.len(), 2);
        for (place, offset) in firsts {
            settle(&mut app, vec![Message::Past(Act::OpenAt(key, offset))]);
            following.track(&app);
            assert_eq!(app.past.opened.as_ref().and_then(|opened| opened.found), Some(place));
        }
        assert!(
            following.next(Duration::from_millis(1500)).is_none(),
            "its file was read again from the start"
        );
    }

    /// A Claude Code session an agent on the wall writes (one runs in its folder, and it is the
    /// newest there that did not close) is shown in Tern, never started a second time.
    #[test]
    fn a_claude_code_session_its_agent_still_writes_is_shown_in_tern_and_not_resumed() {
        let fixture = Fixture::new();
        let folder = fixture.root.display().to_string();
        let file = fixture
            .root
            .join("claude/-here/0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        fixtures::write(
            &file,
            &[
                format!(
                    r#"{{"type":"user","origin":{{"kind":"human"}},"cwd":"{folder}","sessionId":"c9","timestamp":"2026-11-23T11:00:00.000Z","message":{{"role":"user","content":"Fix the dial now"}}}}"#
                ),
                format!(
                    r#"{{"type":"assistant","cwd":"{folder}","timestamp":"2026-11-23T11:00:05.000Z","requestId":"r9","message":{{"model":"claude-opus-5-5","id":"m9","content":[{{"type":"text","text":"On it."}}],"usage":{{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#
                ),
            ],
        );
        let mut app = reading(&fixture, None);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![claude_in(&fixture.root)],
            ..Sight::default()
        })));
        open_history(&mut app);
        assert!(shows(&app, "Now"), "it is not listed among what runs now");
        let opened = clicks(&app, "Fix the dial now");
        settle(&mut app, opened);
        assert!(
            !shows(&app, "Resume in Tern"),
            "a second Claude Code would be started on it"
        );
        let shown = clicks(&app, "Show in Tern");
        assert!(matches!(&shown[..], [Message::Past(Act::ShowInTern(5))]));
    }

    /// An OMP helper that a session on the wall started and that has not closed is written by
    /// that session's agent: it is shown in Tern, not picked up a second time.
    #[test]
    fn a_helper_of_a_live_session_is_shown_in_tern_and_not_picked_up_again() {
        let fixture = Fixture::new();
        let main = omp_session(&fixture, MAIN, "Main one", None, 1, false);
        omp_session(&fixture, HELPER, "", Some(&main), 1, false);
        let mut app = reading(&fixture, None);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent_in(&main)],
            ..Sight::default()
        })));
        open_history(&mut app);
        let opened = clicks(&app, "Main one");
        settle(&mut app, opened);
        let helper = clicks(&app, "Worker");
        settle(&mut app, helper);
        assert!(
            !shows(&app, "Pick up where it stopped"),
            "a second OMP would be started on its file"
        );
        let shown = clicks(&app, "Show in Tern");
        assert!(matches!(&shown[..], [Message::Past(Act::ShowInTern(3))]));
    }

    /// Resume starts one agent: a second click does nothing until the wall shows it, or until
    /// it has had long enough to show up.
    #[test]
    fn a_session_is_taken_up_again_once_until_the_wall_shows_its_agent() {
        let fixture = Fixture::new();
        let file = omp_session(&fixture, CLOSED, "Closed one", None, 1, true);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "Closed one");
        settle(&mut app, opened);
        let resume = clicks(&app, "Resume in Tern");
        settle(&mut app, resume.clone());
        assert!(
            !shows(&app, "Resume in Tern"),
            "it is offered again while its agent starts"
        );
        // A second click, sent before the button went.
        settle(&mut app, resume);
        assert_eq!(launched_for(&file).len(), 1);
        // The wall shows its agent: it is shown, not started.
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent_in(&file)],
            ..Sight::default()
        })));
        assert!(shows(&app, "Show in Tern"));
        // Its agent ended: it may be taken up again.
        let _ = app.update(Message::Watch(Update::Sight(Sight::default())));
        assert!(shows(&app, "Resume in Tern"));
        // One that never reaches the wall may be taken up again once it has had its time.
        settle(&mut app, vec![Message::Past(Act::Resume)]);
        assert!(!shows(&app, "Resume in Tern"));
        let key = app.past.opened.as_ref().and_then(|opened| opened.key).unwrap();
        let started = app.past.resuming.get_mut(&key).unwrap();
        *started = Instant::now().checked_sub(RESUME_WAIT).unwrap();
        assert!(shows(&app, "Resume in Tern"));
        assert_eq!(launched_for(&file).len(), 2);
    }

    #[test]
    fn without_a_tern_window_a_session_is_taken_up_again_in_a_tern_window_of_its_own() {
        let fixture = Fixture::new();
        let _ = reading(&fixture, None);
        let index = Index::open(&fixture.index).unwrap();
        let session = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!(tern_words(&session, true), session.resume_in_tern());
        let alone: Vec<String> = ["tern", "-e", "omp", "--restore"]
            .map(str::to_owned)
            .into_iter()
            .chain([fixture.omp_main.display().to_string()])
            .collect();
        assert_eq!(tern_words(&session, false), Some(alone));
    }

    /// A session in `/tmp`, which root owns, is the user's to take up again: anyone can put
    /// files there, but the user started the agent there themself. One in a folder another
    /// account owns (one made again after `/tmp` was cleared) is not taken up again from here:
    /// the agent would take what that account put there (an `AGENTS.md`, an `.mcp.json` it
    /// starts) as its project's. Its command can still be copied, to be run by hand.
    #[test]
    fn a_session_in_another_accounts_folder_is_not_taken_up_again_from_here() {
        let fixture = Fixture::new();
        let file = fixture.root.join("omp/-tmp/2026-11-23T10-00-00-000Z_s8.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut lines = vec![
            fixtures::omp_title("In tmp"),
            r#"{"type":"session","version":3,"id":"s8","timestamp":"2026-11-23T10:00:00.000Z","cwd":"/tmp"}"#.into(),
        ];
        lines.extend(prompts(0, 1));
        lines.push(r#"{"type":"custom","customType":"session_exit","data":{"reason":"dispose","kind":"normal"},"timestamp":"2026-11-23T11:00:00.000Z"}"#.into());
        fixtures::write(&file, &lines);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "In tmp");
        settle(&mut app, opened);
        assert!(shows(&app, "Resume in Tern"));
        // As `folder_of` finds a folder another account owns.
        app.past.opened.as_mut().unwrap().folder = Folder::Shared;
        assert!(!shows(&app, "Resume in Tern"));
        assert!(says(&app, "Another account on this PC owns its folder"));
        assert!(shows(&app, "Copy the command"));
        settle(&mut app, vec![Message::Past(Act::Resume)]);
        assert_eq!(launched_for(&file), Vec::<Vec<String>>::new());
    }

    #[test]
    fn a_folder_is_another_accounts_when_neither_the_user_nor_root_owns_it_or_the_link_to_it() {
        let (me, other) = (1000, 965);
        assert!(!another_account(me, [me, me]));
        assert!(!another_account(me, [0, 0]));
        assert!(!another_account(me, [me, 0]));
        assert!(another_account(me, [other, other]));
        assert!(another_account(me, [other, me]));
        assert!(another_account(me, [me, other]));
        assert_eq!(folder_of("/tmp"), Folder::Ours);
    }

    /// A Claude Code session is known by its file's name, which whoever put the file there
    /// chose; one not named as Claude Code names a session (a UUID) is not run.
    #[test]
    fn a_claude_code_file_not_named_as_claude_code_names_one_is_not_taken_up_again() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "My snapshot");
        settle(&mut app, opened);
        assert!(says(&app, "not named as Claude Code names a session"));
        assert!(!shows(&app, "Copy the command"));
    }

    /// A session a search finds while an agent on the wall waits for you in it is drawn in its
    /// wall colour, as the list's "Now" draws it: not as one that never closed.
    #[test]
    fn a_session_a_search_finds_is_drawn_live_while_its_agent_waits_for_you() {
        let fixture = Fixture::new();
        let mut app = reading(&fixture, None);
        let mut waiting = agent_in(&fixture.omp_main);
        waiting.active = false;
        waiting.now = "waiting for you".to_owned();
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
        waiting.since = Some(now.as_secs() - 3600);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![waiting],
            ..Sight::default()
        })));
        open_history(&mut app);
        settle(&mut app, vec![Message::Past(Act::Search("gpu dial".to_owned()))]);
        let listing = app.past.listing.clone().unwrap().unwrap();
        let found = &listing.found.as_ref().unwrap()[0].session;
        assert_eq!(app.session_square(found), Square::Waits);
        assert!(says(&app, "waiting for you, 1 h"));
        assert!(
            !says(&app, "never closed"),
            "a session its agent waits in is drawn as never closed"
        );
    }

    /// A session followed while it grows shows 200 steps at a time, the newest while it is
    /// scrolled to its end; and the follower sends only what was added to it.
    #[test]
    fn a_followed_session_shows_its_newest_200_steps_and_is_sent_only_what_was_added() {
        let fixture = Fixture::new();
        let file = omp_session(&fixture, LONG, "Long one", None, 250, false);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "Long one");
        settle(&mut app, opened);
        let mut following = Following::new();
        following.track(&app);
        let read = following
            .next(Duration::from_secs(5))
            .expect("the follower reads its steps");
        settle(&mut app, vec![read]);
        let shown = |app: &App| {
            let (from, shown) = app.past.opened.as_ref().unwrap().shown();
            (from, shown.len())
        };
        assert_eq!(shown(&app), (50, STEPS));
        // Scrolled to its end, it follows what is added.
        settle(&mut app, vec![Message::Past(Act::Scrolled(1.0))]);
        fixtures::append(&file, &(prompts(250, 30).join("\n") + "\n"));
        following.track(&app);
        let read = following
            .next(Duration::from_secs(5))
            .expect("the follower reads what was added");
        let Message::Past(Act::Steps(_, Ok(Read::More { again, new }))) = &read else {
            panic!("the follower sent more than what was added");
        };
        assert_eq!((again.len(), new.len()), (0, 30));
        settle(&mut app, vec![read]);
        assert_eq!(shown(&app), (80, STEPS));
    }

    /// How a resume went is said under the session it was for: one opened meanwhile does not
    /// show it.
    #[test]
    fn how_a_resume_went_is_said_only_under_its_session() {
        let fixture = Fixture::new();
        omp_session(&fixture, CLOSED, "Closed one", None, 1, true);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let opened = clicks(&app, "Closed one");
        settle(&mut app, opened);
        let resuming = app.update(Message::Past(Act::Resume));
        // Another session is opened before Tern answers.
        let other = key_of(&app, "FIX: First title");
        settle(&mut app, vec![Message::Past(Act::Open(other))]);
        settle(&mut app, outputs(resuming));
        assert!(
            !shows(&app, "Opened."),
            "how one session's resume went is said under another"
        );
    }

    /// A session opens at its top, whatever the one open before was scrolled to.
    #[test]
    fn a_session_opens_at_its_top_wherever_the_one_before_was_scrolled_to() {
        let fixture = Fixture::new();
        omp_session(&fixture, LONG, "First long one", None, 80, true);
        omp_session(&fixture, CLOSED, "Second long one", None, 80, true);
        let mut app = reading(&fixture, None);
        open_history(&mut app);
        let (first, second) = (key_of(&app, "First long one"), key_of(&app, "Second long one"));
        settle(&mut app, vec![Message::Past(Act::Open(first))]);
        follow_once(&mut app);
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: -30.0 },
        });
        let mut down = 0.0;
        let (kept, _) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
            let on_it = mouse::Cursor::Available(Point::new(500.0, 500.0));
            simulate(ui, renderer, messages, on_it, [wheel]);
            down = session_scrolled(ui, renderer);
        });
        assert!(down > 0.0, "the first session did not scroll");
        let mut moves = Vec::new();
        for step in steps(app.update(Message::Past(Act::Open(second)))) {
            match step {
                Action::Output(message) => settle(&mut app, vec![message]),
                Action::Widget(operation) => moves.push(operation),
                _ => {}
            }
        }
        follow_once(&mut app);
        let mut top = f32::NAN;
        let _ = redraw(&app, kept, &mut renderer, |ui, renderer, _| {
            for mut operation in moves {
                ui.operate(renderer, operation.as_mut());
            }
            top = session_scrolled(ui, renderer);
        });
        assert_eq!(top, 0.0, "the second session opened where the first was scrolled to");
    }

    /// F-41: A missing session file immediately surfaces an error instead of hanging on
    /// "Reading its steps…" forever.
    #[test]
    fn follow_surfaces_missing_session_file_error_immediately() {
        let fixture = Fixture::new();
        let missing = fixture.root.join("missing.jsonl");
        let mut steps = follow(&(Harness::Omp, missing.clone()));
        let (source, read) = block_on(steps.next()).expect("missing file should emit an immediate error");
        assert_eq!(source, missing);
        assert!(read.is_err());

        let mut app = reading(&fixture, None);
        app.open = Some(Open::History);
        app.past.opened = Some(Opened::new(None, Some((Harness::Omp, missing)), None, None));
        settle(&mut app, vec![Message::Past(Act::Steps(source, read))]);
        assert!(!shows(&app, "Reading its steps…"));
        assert!(app.past.opened.as_ref().and_then(|o| o.trouble.as_ref()).is_some());
    }

    /// F-42: A crashed unclosed OMP session is not claimed as written by another running OMP
    /// agent in the same folder that already knows its own `session_file`.
    #[test]
    fn crashed_omp_session_is_not_claimed_by_agent_with_known_session_file() {
        let fixture = Fixture::new();
        let crashed_file = omp_session(
            &fixture,
            "-here/2026-11-23T10-00-00-000Z_a.jsonl",
            "Crashed A",
            None,
            1,
            false,
        );
        let live_file = omp_session(
            &fixture,
            "-here/2026-11-23T10-05-00-000Z_b.jsonl",
            "Live B",
            None,
            1,
            false,
        );
        let now_secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut live_agent = agent_in(&live_file);
        if let Detail::Agent { folder, .. } = &mut live_agent.detail {
            *folder = Some(fixture.root.display().to_string());
        }

        let mut app = reading(&fixture, None);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![live_agent],
            ..Sight::default()
        })));
        open_history(&mut app);

        let index = Index::open(&fixture.index).unwrap();
        let mut session_a = index.session_at(&crashed_file).unwrap().unwrap();
        session_a.last = SystemTime::UNIX_EPOCH + Duration::from_secs(now_secs - 30);
        let session_b = index.session_at(&live_file).unwrap().unwrap();

        assert!(
            app.writer(&session_a).is_none(),
            "crashed A must not be claimed by agent B"
        );
        assert!(app.writer(&session_b).is_some(), "live B belongs to agent B");
        assert_eq!(app.session_square(&session_a), Square::Stopped);
    }

    /// F-43: Tokens mode keeps high-token $0 local sessions even with >10 costlier sessions and
    /// computes shares against the full-span total.
    #[test]
    fn tokens_mode_keeps_high_token_local_session_with_accurate_full_span_share() {
        let fixture = Fixture::new();
        let dir = fixture.root.join("omp/-here");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..11 {
            let path = dir.join(format!("costly_{i}.jsonl"));
            fixtures::write(
                &path,
                &[
                    fixtures::omp_title(&format!("Costly {i}")),
                    format!(r#"{{"type":"session","version":3,"id":"c{i}","timestamp":"2026-11-23T10:00:00.000Z","cwd":"/w"}}"#),
                    r#"{"type":"message","timestamp":"2026-11-23T10:00:01.000Z","message":{"role":"user","content":"go","attribution":"user"}}"#.into(),
                    r#"{"type":"message","timestamp":"2026-11-23T10:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"provider":"anthropic","model":"claude-opus-5-5","stopReason":"stop","usage":{"input":100,"output":100,"cacheRead":0,"cacheWrite":0,"cost":{"total":5.0}}}}"#.into(),
                ],
            );
        }
        let local_path = dir.join("local_big.jsonl");
        fixtures::write(
            &local_path,
            &[
                fixtures::omp_title("Local giant"),
                r#"{"type":"session","version":3,"id":"local1","timestamp":"2026-11-23T10:00:00.000Z","cwd":"/w"}"#.into(),
                r#"{"type":"message","timestamp":"2026-11-23T10:00:01.000Z","message":{"role":"user","content":"go","attribution":"user"}}"#.into(),
                r#"{"type":"message","timestamp":"2026-11-23T10:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"provider":"ollama","model":"qwen3","stopReason":"stop","usage":{"input":50000,"output":10000,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.0}}}}"#.into(),
            ],
        );

        let mut index = Index::open(&fixture.index).unwrap();
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let figs = figures(&index, Span::All, None, None).unwrap();
        assert!(
            figs.sessions.iter().any(|(s, _)| s.name == "Local giant"),
            "high-token $0 session was truncated before Tokens mode"
        );
        let expected_cost: f64 = index
            .usage(Group::Session, std::time::UNIX_EPOCH, SystemTime::now())
            .unwrap()
            .iter()
            .map(|s| s.usage.cost.unwrap_or(0.0))
            .sum();
        let expected_tokens: f64 = index
            .usage(Group::Session, std::time::UNIX_EPOCH, SystemTime::now())
            .unwrap()
            .iter()
            .map(|s| s.usage.tokens() as f64)
            .sum();
        assert!((figs.sessions_cost - expected_cost).abs() < 1e-6);
        assert!((figs.sessions_tokens - expected_tokens).abs() < 1e-6);

        let mut app = reading(&fixture, None);
        app.open = Some(Open::History);
        settle(
            &mut app,
            vec![
                Message::Past(Act::Tab(Tab::Usage)),
                Message::Past(Act::UsageSpan(Span::All)),
                Message::Past(Act::Money(false)),
            ],
        );
        assert!(shows(&app, "Local giant"));
        assert!(shows(&app, "60 k"));
    }

    /// F-66: a stale `Unfolded` reply for another session's file is ignored, and one for the
    /// open session still lands after the session was looked at again.
    #[test]
    fn stale_unfolded_reply_from_previous_opening_is_ignored() {
        let fixture = Fixture::new();
        omp_session(&fixture, LONG, "Session One", None, 2, true);
        let mut app = reading(&fixture, None);
        open_history(&mut app);

        let k1 = key_of(&app, "FIX: First title");
        let k2 = key_of(&app, "Session One");
        settle(&mut app, vec![Message::Past(Act::Open(k1))]);
        follow_once(&mut app);
        let step = app
            .past
            .opened
            .as_ref()
            .unwrap()
            .steps
            .as_ref()
            .unwrap()
            .iter()
            .find(|s| matches!(s.kind, Kind::Tool(_)))
            .unwrap()
            .clone();

        let held = |app: &App| {
            let opened = app.past.opened.as_ref().unwrap();
            opened.unfolded.get(&(step.offset, step.part)).cloned()
        };
        // The session is looked at again while the step is read, as every few seconds while it
        // grows: what was read still belongs to it, and is shown.
        let unfold = app.update(Message::Past(Act::Unfold(step.offset, step.part)));
        let _ = app.ask_facts();
        feed(&mut app, outputs(unfold));
        assert!(matches!(held(&app), Some(Some(Ok(_)))), "{:?}", held(&app));

        // Folded, and unfolded again: another session is opened before that is read.
        let _ = app.update(Message::Past(Act::Unfold(step.offset, step.part)));
        assert_eq!(held(&app), None);
        let unfold1 = app.update(Message::Past(Act::Unfold(step.offset, step.part)));
        settle(&mut app, vec![Message::Past(Act::Open(k2))]);
        follow_once(&mut app);
        // Simulate an unfolded slot at the same (offset, part) on session 2 waiting for its own reply.
        app.past
            .opened
            .as_mut()
            .unwrap()
            .unfolded
            .insert((step.offset, step.part), None);
        feed(&mut app, outputs(unfold1));
        assert!(
            app.past
                .opened
                .as_ref()
                .unwrap()
                .unfolded
                .get(&(step.offset, step.part))
                .unwrap()
                .is_none(),
            "stale Unfolded from opening1 overwrote opening2"
        );
    }

    #[test]
    fn antigravity_sessions_and_usage_render_with_three_program_legend() {
        let mut fixture = Fixture::new();
        let ag_base = fixture.root.join(".gemini/antigravity");
        let logs = ag_base.join("brain/conv-ui/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        fixtures::write(
            &transcript,
            &[
                r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T09:00:00Z","content":"<USER_REQUEST>\nCheck usage chart\n</USER_REQUEST>"}"#.into(),
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:00:05Z","model":"gemini-4-neon-xhigh","input_tokens":200000,"cache_read_tokens":500000,"output_tokens":10000,"content":"Chart verified."}"#.into(),
            ],
        );
        let db_path = ag_base.join("conversation_summaries.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    workspace_uris TEXT NOT NULL,
                    parent_conversation_id TEXT NOT NULL,
                    agent_name TEXT NOT NULL,
                    status TEXT NOT NULL,
                    not_fully_idle INTEGER NOT NULL,
                    killed INTEGER NOT NULL
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, '', '', 'CASCADE_RUN_STATUS_IDLE', 0, 0)",
                rusqlite::params!["conv-ui", "Antigravity Chart Check", r#"["file:///w"]"#],
            )
            .unwrap();
        }
        fixture.places.antigravity_dirs.push(ag_base);

        assert_eq!(harness_of(&transcript), Harness::Antigravity);

        let mut app = reading(&fixture, None);
        open_history(&mut app);
        assert!(shows(&app, "Antigravity Chart Check"));

        let key = key_of(&app, "Antigravity Chart Check");
        settle(&mut app, vec![Message::Past(Act::Open(key))]);
        follow_once(&mut app);
        assert!(shows(&app, "Open this conversation in Antigravity to continue it."));

        settle(
            &mut app,
            vec![
                Message::Past(Act::Tab(Tab::Usage)),
                Message::Past(Act::UsageSpan(Span::All)),
            ],
        );
        assert!(shows(&app, "Gemini 4 Neon Xhigh"));
        assert!(shows(&app, "Antigravity, 1 request"));
    }
}
