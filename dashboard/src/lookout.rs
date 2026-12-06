//! The lookout: a thread that keeps the facts fresh and tells the window only when what it
//! sees has changed. Every message redraws the window, so "nothing new" says nothing.
//!
//! Incus, Docker and Tern tell when something changes (see `sources::feed`), so they are
//! asked only then; so are the agents Heron started, whose keepers write a new report on
//! every change. What has no such feed is looked at every few seconds: the process table,
//! Ollama, and the numbers that move by themselves (how busy things are). Those numbers are
//! also written down, a sample a minute, for the panel's longer spans (see `samples`).

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs, io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self as wake, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use heron_core::{
    audit,
    incus::{self, Usage},
};
use iced::futures::channel::mpsc;

use crate::{
    model::{Gauge, Meter, NOT_INSTALLED, NOT_RUNNING, Sight, SourceState, Trace},
    samples::{self, Recorder, Store},
    sight::{self, Facts, Load},
    sources::{
        antigravity, asks, claude, docker, feed, gpu, ollama, omp,
        procs::{self, Scanner},
        tern, workers,
    },
};

/// How long the lookout sleeps when no feed has news. The action log is checked this often,
/// which costs one `stat` call.
const TICK: Duration = Duration::from_millis(500);
/// How much of the end of the action log is read when the window opens.
const BACKLOG_BYTES: u64 = 512 * 1024;
/// How often the numbers that move by themselves are read, while something is there to move.
const METERS: Duration = Duration::from_secs(2);
/// How often the process table and Ollama are looked at: nothing tells when they change.
const GLANCE: Duration = Duration::from_secs(10);
/// How soon Tern is asked again while an agent keeps writing to its session.
const AGAIN: Duration = Duration::from_secs(3);
/// How often Tern is asked whether an agent that was working still is, when its session
/// is silent: a long command keeps an agent working without a word.
const STILL: Duration = Duration::from_secs(20);
/// How often the graphics cards are asked who holds memory on them, and a source is tried
/// again that did not answer.
const NOW_AND_THEN: Duration = Duration::from_secs(60);
/// How often how busy the processor and the cards are is sampled, and how many samples are
/// kept: five minutes.
const SAMPLE: Duration = Duration::from_secs(2);
const HISTORY: usize = 150;
/// How old a card's reading may be and still be shown. nvidia-smi tells every two seconds: a
/// card it has not told of for three of those has stopped being told of.
const STALE: Duration = Duration::from_secs(6);
/// How often a source is asked that tells of its changes itself, in case one was missed.
const SELDOM: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Src {
    Processes,
    Tern,
    Incus,
    Docker,
    Ollama,
    Cards,
    Workers,
    /// Antigravity desktop conversations, read from its local summary store.
    Antigravity,
    /// Heron's own questions, in a folder whose changes tell when to look again.
    Asks,
    /// What each session of Claude Code says it does, in files whose changes tell when to look
    /// again.
    Claude,
}

const ALL: [Src; 10] = [
    Src::Processes,
    Src::Claude,
    Src::Tern,
    Src::Incus,
    Src::Docker,
    Src::Ollama,
    Src::Cards,
    Src::Workers,
    Src::Antigravity,
    Src::Asks,
];

/// How the window asks the lookout to look again at once, after it has ended something or
/// started an agent. Set while a lookout runs.
static POKE: Mutex<Option<wake::Sender<Src>>> = Mutex::new(None);

/// Asks the lookout to look at the processes, the agents Heron started and Ollama's models
/// again now.
pub fn look_again() {
    if let Some(poke) = POKE.lock().ok().as_deref().and_then(Option::as_ref) {
        let _ = poke.send(Src::Processes);
        let _ = poke.send(Src::Workers);
        let _ = poke.send(Src::Antigravity);
        let _ = poke.send(Src::Ollama);
        let _ = poke.send(Src::Asks);
    }
}

/// A feed: what to ask again after one of its lines, the program that prints a line per
/// change with what it is given, and whether the program may be started now.
type Feed = (Src, &'static str, &'static [&'static str], fn() -> bool);

const FEEDS: [Feed; 3] = [
    (
        Src::Incus,
        "incus",
        &["monitor", "--type=lifecycle", "--all-projects", "--format=json"],
        || true,
    ),
    (
        Src::Docker,
        "docker",
        &[
            "events",
            "--filter=type=container",
            "--filter=event=create",
            "--filter=event=start",
            "--filter=event=die",
            "--filter=event=destroy",
            "--filter=event=rename",
            "--filter=event=pause",
            "--filter=event=unpause",
            "--format={{.Action}}",
        ],
        docker::runs,
    ),
    (Src::Tern, "tern", &["events", "--filter", tern::EVENTS], || true),
];

#[derive(Clone)]
pub enum Update {
    Sight(Sight),
    Log(Vec<audit::Entry>),
    /// A minute is over, and has been written down by this window or another.
    Recorded,
}

/// Builds the stream for `Subscription::run_with`. The thread ends when the window closes.
pub fn start(_: &()) -> mpsc::UnboundedReceiver<Update> {
    let (sender, receiver) = mpsc::unbounded();
    thread::spawn(move || run(&sender));
    receiver
}

fn run(sender: &mpsc::UnboundedSender<Update>) {
    let Ok(mut lookout) = Lookout::new() else { return };
    let (poke, pokes) = wake::channel();
    if let Ok(mut slot) = POKE.lock() {
        *slot = Some(poke.clone());
    }
    for (source, program, args, ready) in FEEDS {
        let poke = poke.clone();
        let snapshots_told = Arc::clone(&lookout.snapshots_told);
        feed::follow(program, args, ready, move |line| {
            // Snapshots are read again when Incus tells of a change to them, and when its feed
            // starts again, having perhaps missed one.
            if source == Src::Incus && line.is_none_or(changes_snapshots) {
                snapshots_told.store(true, Ordering::Relaxed);
            }
            poke.send(source).is_ok()
        });
    }
    let (card_now, cards) = wake::channel();
    feed::follow(
        "nvidia-smi",
        gpu::EVERY_TWO_SECONDS,
        || true,
        move |line| match line.map(gpu::now) {
            Some(Some(card)) => card_now.send(card).is_ok(),
            _ => true,
        },
    );
    lookout.cards_feed = Some(cards);
    lookout.recorder = Store::real().ok().map(Recorder::new);
    let mut log = audit::Tail::of_log(BACKLOG_BYTES).ok();
    let mut news: HashSet<Src> = ALL.into();
    let mut shown = None;
    let mut workers_at = workers::changed_at();
    let mut antigravity_at = antigravity::changed_at();
    let mut asks_at = asks::changed_at();
    while !sender.is_closed() {
        let changed = workers::changed_at();
        if changed != workers_at {
            workers_at = changed;
            news.insert(Src::Workers);
        }
        let agy_changed = antigravity::changed_at();
        if agy_changed != antigravity_at {
            antigravity_at = agy_changed;
            news.insert(Src::Antigravity);
        }
        let asked = asks::changed_at();
        if asked != asks_at {
            asks_at = asked;
            news.insert(Src::Asks);
        }
        // A log that cannot be read is tried again on the next round.
        let entries = log.as_mut().and_then(|log| log.read_new().ok()).unwrap_or_default();
        if !entries.is_empty() {
            // Whatever a tool call did, it did to a sandbox.
            news.insert(Src::Incus);
            if sender.unbounded_send(Update::Log(entries)).is_err() {
                return;
            }
        }
        // Putting the items together reads files, so it is done only after something was asked.
        if lookout.refresh(&mut news) {
            let sight = lookout.sight();
            if shown.as_ref() != Some(&sight) {
                shown = Some(sight.clone());
                if sender.unbounded_send(Update::Sight(sight)).is_err() {
                    return;
                }
            }
        }
        if std::mem::take(&mut lookout.recorded) && sender.unbounded_send(Update::Recorded).is_err() {
            return;
        }
        match pokes.recv_timeout(TICK) {
            Ok(source) => {
                // One change often prints several lines: take them together.
                thread::sleep(Duration::from_millis(150));
                news.extend(std::iter::once(source).chain(pokes.try_iter()));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(TICK),
        }
    }
}

/// One look at everything, for `--json`. It looks twice, a moment apart, because how busy
/// something is can only be told from two looks.
pub fn once() -> anyhow::Result<Sight> {
    let mut lookout = Lookout::new()?;
    // No feed runs for one look: the cards are asked once, preserving each card's real index.
    let now = Instant::now();
    for card in gpu::cards_now().unwrap_or_default() {
        lookout.cards.insert(card.index, (card, now));
    }
    lookout.refresh(&mut ALL.into());
    thread::sleep(Duration::from_millis(500));
    lookout.meters_at = None;
    lookout.sampled_at = None;
    // Incus is asked again sooner than it may be: how busy each machine is takes two looks.
    lookout.asked.remove(&Src::Incus);
    lookout.refresh(&mut [Src::Processes, Src::Incus].into());
    Ok(lookout.sight())
}

struct Lookout {
    /// Runs the shared Incus code, which is asynchronous.
    runtime: tokio::runtime::Runtime,
    facts: Facts,
    asked: HashMap<Src, Instant>,
    scanner: Scanner,
    docker_load: docker::Load,
    meters_at: Option<Instant>,
    /// When `Src::Incus` last updated `facts.instances`, and which poll `read_meters` already consumed.
    incus_at: Option<Instant>,
    incus_polled_at: Option<Instant>,
    /// Processor time each Incus instance had used, and when that was read.
    incus_cpu: HashMap<String, (u64, Instant)>,
    /// Incus told of a change while it had been asked too lately to be asked again: it is asked
    /// as soon as it may be (see `incus_turn`).
    incus_held: bool,
    /// When the snapshots of every Incus instance were last read: between reads, each instance
    /// keeps those it had (see `snapshots_due`).
    snapshots_at: Option<Instant>,
    /// Set by Incus's feed when it tells of a change to some snapshots.
    snapshots_told: Arc<AtomicBool>,
    /// The budget in use, and what it was counted from: it changes only when that does, as when
    /// a sandbox comes or goes or the window gives one more processors. `None`: count it again.
    budget: Usage,
    budget_for: Option<Allowances>,
    /// When each session's file of deeds was last changed.
    deeds_at: HashMap<String, SystemTime>,
    /// When each agent's session file was last written to.
    sessions_at: HashMap<String, SystemTime>,
    /// When each Tern agent's session file was last looked at for an open question.
    questions_at: HashMap<String, SystemTime>,
    /// When each Antigravity conversation's transcript was last read (mtime, length).
    antigravity_at: HashMap<String, (SystemTime, u64)>,
    /// The file each session of Claude Code keeps its state in, by its process (`None` where
    /// that cannot be told), and when it was last written to.
    claude_at: HashMap<u32, (Option<PathBuf>, Option<SystemTime>)>,
    kinds: gpu::Kinds,
    /// What the graphics cards were last asked about: the model runtimes and their models.
    cards_for: (Vec<u32>, Vec<String>),
    /// How much of the PC's memory is in use.
    memory: Option<Meter>,
    /// Each graphics card as it was told last, by its number, and when that was.
    cards: BTreeMap<u32, (gpu::Now, Instant)>,
    /// Where the cards are told from, every two seconds while the window is open.
    cards_feed: Option<wake::Receiver<gpu::Now>>,
    /// When the last sample was taken, and the processor's time then.
    sampled_at: Option<Instant>,
    processor_then: Option<(u64, u64)>,
    /// How busy the processor and each card were, one value per sample, oldest first.
    processor_busy: VecDeque<u8>,
    cards_busy: BTreeMap<u32, VecDeque<u8>>,
    /// Writes a sample a minute while the window is open; `None` for one look and in tests.
    recorder: Option<Recorder>,
    /// A minute was written down since the window was last told.
    recorded: bool,
}

impl Lookout {
    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            runtime: tokio::runtime::Builder::new_current_thread().enable_all().build()?,
            facts: Facts::default(),
            asked: HashMap::new(),
            scanner: Scanner::default(),
            docker_load: docker::Load::default(),
            meters_at: None,
            incus_at: None,
            incus_polled_at: None,
            incus_cpu: HashMap::new(),
            incus_held: false,
            snapshots_at: None,
            snapshots_told: Arc::new(AtomicBool::new(false)),
            budget: Usage::default(),
            budget_for: None,
            deeds_at: HashMap::new(),
            sessions_at: HashMap::new(),
            questions_at: HashMap::new(),
            antigravity_at: HashMap::new(),
            claude_at: HashMap::new(),
            kinds: gpu::Kinds::default(),
            cards_for: Default::default(),
            memory: None,
            cards: BTreeMap::new(),
            cards_feed: None,
            sampled_at: None,
            processor_then: None,
            processor_busy: VecDeque::new(),
            cards_busy: BTreeMap::new(),
            recorder: None,
            recorded: false,
        })
    }

    /// Asks every source that has news or whose turn it is, and says whether any was asked.
    /// `news` is emptied.
    fn refresh(&mut self, news: &mut HashSet<Src>) -> bool {
        let written = [
            (Src::Tern, self.sessions_changed()),
            (Src::Antigravity, self.antigravity_transcripts_changed()),
            (Src::Claude, self.claude_changed()),
        ];
        let written: Vec<Src> = written
            .into_iter()
            .filter_map(|(source, changed)| changed.then_some(source))
            .collect();
        let mut asked = ask_due(self, news, &written, Instant::now);
        let machines = self
            .facts
            .instances
            .iter()
            .flatten()
            .any(|instance| instance.is_running())
            || self
                .facts
                .containers
                .iter()
                .flatten()
                .any(|container| container.is_running());
        // Once more after the last one has stopped, so that its numbers go away.
        if (machines || !self.facts.load.is_empty()) && self.meters_at.is_none_or(|at| at.elapsed() >= METERS) {
            self.meters_at = Some(Instant::now());
            self.read_meters();
            asked = true;
        }
        if self.sampled_at.is_none_or(|at| at.elapsed() >= SAMPLE) {
            let at = Instant::now();
            self.sampled_at = Some(at);
            self.sample(at);
            asked = true;
        }
        asked
    }

    /// Whether an agent has written to its session since the last look. OMP does that
    /// whenever the agent says or does something, and Tern has no event for "started
    /// working", so this is the sign to ask Tern again. Costs one `stat` call per agent.
    fn sessions_changed(&mut self) -> bool {
        if self.asked.get(&Src::Tern).is_some_and(|at| at.elapsed() < AGAIN) {
            return false;
        }
        let mut changed = false;
        for session in self
            .facts
            .panes
            .iter()
            .flatten()
            .filter_map(|pane| pane.session_file.as_ref())
        {
            let Ok(written) = fs::metadata(session).and_then(|about| about.modified()) else {
                continue;
            };
            changed |= self.sessions_at.insert(session.clone(), written) != Some(written);
        }
        changed
    }

    /// Whether any watched Antigravity conversation has appended to its transcript since our
    /// last read. Does not update `antigravity_at`; `read_antigravity` updates it once parsed.
    fn antigravity_transcripts_changed(&self) -> bool {
        self.facts
            .antigravity
            .iter()
            .filter_map(|conv| conv.session_file.as_ref())
            .any(|session| file_stamp(session).is_some_and(|stamp| self.antigravity_at.get(session) != Some(&stamp)))
    }

    fn period(&self, source: Src) -> Duration {
        let facts = &self.facts;
        match source {
            Src::Processes => GLANCE,
            Src::Ollama if facts.loaded.is_ok() || self.ollama_runs() => GLANCE,
            // Tern has no event for an agent stopping.
            Src::Tern if facts.panes.iter().flatten().any(|pane| pane.working) => STILL,
            // The numbers of a running instance come with the list; Docker's do not.
            Src::Incus if facts.instances.iter().flatten().any(|instance| instance.is_running()) => METERS,
            Src::Tern if facts.panes.is_ok() => SELDOM,
            Src::Incus if facts.instances.is_ok() => SELDOM,
            Src::Docker if facts.containers.is_ok() => SELDOM,
            // A keeper that dies says nothing: the process table is looked at as often. Nor
            // does a server or a site filter that dies with a question open.
            Src::Workers | Src::Antigravity | Src::Asks | Src::Claude => GLANCE,
            _ => NOW_AND_THEN,
        }
    }

    fn ollama_runs(&self) -> bool {
        self.facts.procs.all().any(|proc| proc.name == "ollama")
    }

    /// Whether Docker's own daemon runs: see `docker::is_daemon`.
    fn docker_runs(&self) -> bool {
        self.facts
            .procs
            .all()
            .any(|proc| proc.name == docker::DAEMON && docker::is_daemon(proc.pid))
    }

    /// Whether a session of Claude Code has written down a new state since it was last read.
    /// Costs one `stat` call per session.
    fn claude_changed(&self) -> bool {
        self.claude_at
            .values()
            .any(|(file, at)| file.as_deref().is_some_and(|file| written(file) != *at))
    }

    /// Reads what each session of Claude Code in a terminal says it does.
    fn read_claude(&mut self) {
        let sessions: Vec<u32> = self
            .facts
            .procs
            .all()
            .filter(|proc| sight::is_claude(proc))
            .map(|proc| proc.pid)
            .collect();
        self.claude_at.retain(|pid, _| sessions.contains(pid));
        self.facts.claude.retain(|pid, _| sessions.contains(pid));
        for pid in sessions {
            let (file, at) = self
                .claude_at
                .entry(pid)
                .or_insert_with(|| (claude::state_file(pid), None));
            let Some(file) = file else { continue };
            *at = written(file);
            match claude::read(file, pid) {
                Some(state) => self.facts.claude.insert(pid, state),
                None => self.facts.claude.remove(&pid),
            };
        }
    }

    fn ask(&mut self, source: Src) {
        let said = |error: anyhow::Error| match not_installed(&error) {
            true => NOT_INSTALLED.to_owned(),
            false => format!("{error:#}"),
        };
        match source {
            Src::Processes => {
                let agy_was_running = sight::antigravity_running(&self.facts.procs);
                let docker_was_running = self.docker_runs();
                self.facts.procs = self.scanner.look();
                self.read_claude();
                self.read_deeds();
                if sight::antigravity_running(&self.facts.procs) != agy_was_running {
                    self.asked.remove(&Src::Antigravity);
                }
                // Docker that was started or stopped is asked in this same round.
                if self.docker_runs() != docker_was_running {
                    self.asked.remove(&Src::Docker);
                }
                // A model runtime that came or went changes what is on the cards.
                let runtimes = sight::runtime_roots(&self.facts.procs, &[]);
                if runtimes != self.cards_for.0 {
                    self.cards_for.0 = runtimes;
                    self.asked.remove(&Src::Cards);
                }
            }
            Src::Tern => {
                let before = self.facts.panes.as_deref().unwrap_or(&[]);
                let mut panes = tern::panes().map_err(said);
                // "Quiet since" is worked out from "quiet for", so it wobbles by a second
                // from one answer to the next. A wobble is not news.
                for pane in panes.iter_mut().flatten() {
                    let known = before
                        .iter()
                        .find(|known| known.id == pane.id)
                        .map(|known| known.last_output);
                    if let Some(known) = known.filter(|known| known.abs_diff(pane.last_output) <= 2) {
                        pane.last_output = known;
                    }
                }
                self.facts.panes = panes;
                self.read_deeds();
                self.read_questions();
            }
            Src::Workers => {
                self.facts.workers = workers::reports();
                self.read_deeds();
            }
            Src::Antigravity => {
                if sight::antigravity_running(&self.facts.procs) {
                    // Keep the previous snapshot on transient SQLite lock/busy errors so live
                    // Antigravity cards and completion notifications are never wiped out.
                    if let Ok(convs) = antigravity::conversations(antigravity::now_secs()) {
                        self.facts.antigravity = convs;
                    }
                } else {
                    self.facts.antigravity = Vec::new();
                }
                self.read_antigravity();
            }
            Src::Asks => self.facts.rule_asks = asks::questions(),
            // Never asked while its daemon is down: see `docker::runs`.
            Src::Docker => {
                self.facts.containers = if self.docker_runs() {
                    docker::containers().map_err(said)
                } else {
                    Err(NOT_RUNNING.to_owned())
                };
            }
            Src::Incus => {
                let now = Instant::now();
                let told = self.snapshots_told.swap(false, Ordering::Relaxed);
                let fresh = snapshots_due(self.snapshots_at, told, now);
                // Between reads of the snapshots, each instance keeps those it had.
                let known = match (&self.facts.instances, fresh) {
                    (Ok(known), false) => known.as_slice(),
                    _ => &[],
                };
                let listed = self.runtime.block_on(incus::list_everything(known)).map_err(said);
                if fresh {
                    // Snapshots that could not be read now are read at the next look.
                    self.snapshots_at = listed.is_ok().then_some(now);
                }
                self.facts.instances = listed;
                if self.facts.instances.is_ok() {
                    self.incus_at = Some(Instant::now());
                }
                self.count_budget();
            }
            Src::Ollama => {
                self.facts.loaded = if self.ollama_runs() {
                    ollama::loaded().map_err(said)
                } else {
                    Err(NOT_RUNNING.to_owned())
                };
                let models: Vec<String> = self
                    .facts
                    .loaded
                    .iter()
                    .flatten()
                    .map(|model| model.name.clone())
                    .collect();
                if models != self.cards_for.1 {
                    self.cards_for.1 = models;
                    self.asked.remove(&Src::Cards);
                }
            }
            Src::Cards => self.facts.gpu = self.kinds.apps().map_err(said),
            Src::Claude => self.read_claude(),
        }
    }

    /// One sample, taken `at`: how busy the processor and the cards are now, and how much
    /// memory is in use. The processor is told by its time since the sample before. What was
    /// read goes to the recorder too.
    fn sample(&mut self, at: Instant) {
        let memory = procs::memory();
        self.memory = memory.map(|(used, all)| Meter::new(Gauge::Ram, "RAM", used, all));
        if let Some(feed) = &self.cards_feed {
            for card in feed.try_iter() {
                self.cards.insert(card.index, (card, at));
            }
            // A card nvidia-smi no longer tells of shows nothing, not its last reading as if new.
            // Without a feed, as for `--json`, the cards were asked once for this one look, and
            // their readings stay however long the other looks take.
            self.cards.retain(|_, (_, told)| at.duration_since(*told) < STALE);
        }
        let cards = &self.cards;
        self.cards_busy.retain(|index, _| cards.contains_key(index));
        let now = procs::processor();
        let busy = match (now, self.processor_then) {
            (Some((worked, all)), Some((worked_then, all_then))) if all > all_then => {
                Some((worked.saturating_sub(worked_then) * 100 / (all - all_then)).min(100) as u8)
            }
            _ => None,
        };
        if let Some(busy) = busy {
            keep(&mut self.processor_busy, busy);
        }
        self.processor_then = now;
        for (card, _) in self.cards.values() {
            keep(self.cards_busy.entry(card.index).or_default(), card.busy_percent);
        }
        if let Some(recorder) = &mut self.recorder {
            let reading = samples::Reading {
                processor: busy,
                ticks: now.map(|(worked, all)| [worked, all]),
                ram: memory.map(|(used, total)| samples::Memory { used, total }),
                cards: self
                    .cards
                    .values()
                    .map(|(card, _)| samples::Card {
                        card: card.index,
                        busy: card.busy_percent,
                        used: card.used_mib,
                        total: card.total_mib,
                    })
                    .collect(),
            };
            self.recorded |= recorder.add(SystemTime::now(), reading);
        }
    }

    /// How busy and how big the containers and virtual machines are.
    fn read_meters(&mut self) {
        let mut load = HashMap::new();
        let containers = self.facts.containers.as_deref().unwrap_or(&[]);
        let by_id = self.docker_load.of(containers);
        for container in containers {
            if let Some(&(cpu_percent, memory_mib)) = by_id.get(&container.id) {
                let memory_mib = Some(memory_mib);
                load.insert(
                    sight::docker_id(container),
                    Load {
                        cpu_percent,
                        memory_mib,
                    },
                );
            }
        }
        let instances = self.facts.instances.as_deref().unwrap_or(&[]);
        load.extend(incus_loads(
            instances,
            self.incus_at,
            &mut self.incus_polled_at,
            &mut self.incus_cpu,
            &self.facts.load,
        ));
        self.facts.load = load;
    }

    /// The last thing each agent's session did, read again only when its file has changed.
    fn read_deeds(&mut self) {
        let in_tern = self
            .facts
            .panes
            .iter()
            .flatten()
            .filter_map(|pane| pane.session_file.as_ref());
        let from_heron = self
            .facts
            .workers
            .iter()
            .filter_map(|report| report.session_file.as_ref());
        for session in in_tern.chain(from_heron) {
            let changed = fs::metadata(omp::deeds_file(session))
                .and_then(|about| about.modified())
                .ok();
            if changed.is_some() && self.deeds_at.get(session) != changed.as_ref() {
                self.deeds_at.insert(session.clone(), changed.unwrap_or(UNIX_EPOCH));
                match omp::latest(session, 1).pop() {
                    Some(deed) => self.facts.deeds.insert(session.clone(), deed),
                    None => self.facts.deeds.remove(session),
                };
            }
        }
    }

    /// Whether each agent in Tern waits on an answer to a question, read again only when its
    /// session file has changed. The agents Heron started say so in their reports.
    fn read_questions(&mut self) {
        let sessions = self
            .facts
            .panes
            .iter()
            .flatten()
            .filter_map(|pane| pane.session_file.as_ref());
        for session in sessions {
            let Ok(written) = fs::metadata(session).and_then(|about| about.modified()) else {
                continue;
            };
            if self.questions_at.insert(session.clone(), written) != Some(written) {
                match omp::open_question(session) {
                    Some(ask) => self.facts.questions.insert(session.clone(), ask),
                    None => self.facts.questions.remove(session),
                };
            }
        }
    }

    /// Reads the latest deed and any open question from each active Antigravity conversation's
    /// transcript, only when the transcript's timestamp or size changed.
    fn read_antigravity(&mut self) {
        for session in self
            .facts
            .antigravity
            .iter()
            .filter_map(|conv| conv.session_file.as_ref())
        {
            let Some(stamp) = file_stamp(session) else {
                continue;
            };
            if self.antigravity_at.insert(session.clone(), stamp) != Some(stamp) {
                match antigravity::latest(session, 1).pop() {
                    Some(deed) => self.facts.deeds.insert(session.clone(), deed),
                    None => self.facts.deeds.remove(session),
                };
                match antigravity::open_question(session) {
                    Some(ask) => self.facts.questions.insert(session.clone(), ask),
                    None => self.facts.questions.remove(session),
                };
            }
        }
    }

    fn count_budget(&mut self) {
        let allowed = allowances(self.facts.instances.as_deref().unwrap_or(&[]));
        if self.budget_for.as_ref() == Some(&allowed) {
            return;
        }
        let counted = match allowed.is_empty() {
            true => Ok(Usage::default()),
            false => self.runtime.block_on(incus::usage()),
        };
        // A count that failed is tried again at the next look.
        self.budget_for = counted.is_ok().then_some(allowed);
        self.budget = counted.unwrap_or_default();
    }

    fn sight(&self) -> Sight {
        let state = |name, missing: Option<&String>| SourceState {
            name,
            missing: missing.cloned(),
        };
        let facts = &self.facts;
        Sight {
            items: sight::assemble(facts),
            sources: vec![
                state("processes", None),
                state("tern", facts.panes.as_ref().err()),
                state("incus", facts.instances.as_ref().err()),
                state("docker", facts.containers.as_ref().err()),
                state("ollama", facts.loaded.as_ref().err()),
                state("graphics cards", facts.gpu.as_ref().err()),
            ],
            budget: self.budget.clone(),
            meters: self
                .memory
                .iter()
                .cloned()
                .chain(self.cards.values().map(|(card, _)| Meter {
                    health: Some(card.health),
                    free_mib: card.free_mib,
                    ..Meter::new(Gauge::Card(card.index), &card.model, card.used_mib, card.total_mib)
                }))
                .collect(),
            busy: std::iter::once(Trace {
                name: "Processor".to_owned(),
                card: None,
                percent: self.processor_busy.iter().copied().collect(),
            })
            .chain(self.cards_busy.iter().map(|(index, busy)| {
                Trace {
                    name: self
                        .cards
                        .get(index)
                        .map_or_else(String::new, |(card, _)| card.model.clone()),
                    card: Some(*index),
                    percent: busy.iter().copied().collect(),
                }
            }))
            .collect(),
        }
    }
}

/// A lookout as `ask_due` sees it: which sources it asks can then be tried without asking any.
trait Sources {
    /// How long after it was last asked a source's turn comes again.
    fn every(&self, source: Src) -> Duration;
    /// Asks `source`, which may make the turn of another that comes later in `ALL` come at once.
    fn ask_now(&mut self, source: Src);
    /// When each source was last asked.
    fn asked(&mut self) -> &mut HashMap<Src, Instant>;
    /// Incus told of a change that is not seen yet: see `incus_turn`.
    fn incus_held(&mut self) -> &mut bool;
}

impl Sources for Lookout {
    fn every(&self, source: Src) -> Duration {
        self.period(source)
    }

    fn ask_now(&mut self, source: Src) {
        self.ask(source);
    }

    fn asked(&mut self) -> &mut HashMap<Src, Instant> {
        &mut self.asked
    }

    fn incus_held(&mut self) -> &mut bool {
        &mut self.incus_held
    }
}

/// Asks, in the order of `ALL`, each of `sources` that has news or whose turn has come at `now()`,
/// and says whether any was asked. `news` is emptied. News from a feed usually means new
/// processes too; files that were `written` do not. Incus tells of every change, and a guest can
/// make it tell without end (it says it is ready, again and again): it is asked at most once per
/// `METERS`, and what it told meanwhile is seen at that look (see `incus_turn`).
fn ask_due(sources: &mut impl Sources, news: &mut HashSet<Src>, written: &[Src], now: impl Fn() -> Instant) -> bool {
    let incus_asked = sources.asked().get(&Src::Incus).copied();
    let held = sources.incus_held();
    let (incus_now, still) = incus_turn(news.remove(&Src::Incus), *held, incus_asked, now());
    *held = still;
    if incus_now {
        news.insert(Src::Incus);
    }
    if !news.is_empty() {
        news.insert(Src::Processes);
    }
    news.extend(written);
    let mut asked = false;
    for source in ALL {
        let at = now();
        let last = sources.asked().get(&source).copied();
        let due = last.is_none_or(|then| at.duration_since(then) >= sources.every(source));
        if news.remove(&source) || due {
            sources.asked().insert(source, at);
            sources.ask_now(source);
            asked = true;
        }
    }
    asked
}

/// Whether Incus is asked now, when it told of a change (`news`) or had told of one that is
/// not seen yet (`held`) and was last asked `asked_at`; and whether a change is still to be seen
/// then. However often it tells, it is asked at most once per `METERS`: what it tells meanwhile
/// is held, and seen at the first look that may be.
fn incus_turn(news: bool, held: bool, asked_at: Option<Instant>, now: Instant) -> (bool, bool) {
    let told = news || held;
    let may = asked_at.is_none_or(|at| now.duration_since(at) >= METERS);
    (told && may, told && !may)
}

/// Whether the snapshots of every Incus instance are read at this look: when Incus told of a
/// change to some (`told`), and every `SELDOM` in case it was missed. They change only when
/// someone takes, restores or deletes one, which Incus tells of.
fn snapshots_due(read_at: Option<Instant>, told: bool, now: Instant) -> bool {
    told || read_at.is_none_or(|at| now.duration_since(at) >= SELDOM)
}

/// Whether a line of `incus monitor --type=lifecycle` tells of a change to an instance's
/// snapshots: one taken, renamed, restored or deleted, or an instance made, renamed or deleted
/// with its own. A guest can tell of none of these.
fn changes_snapshots(line: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Event {
        metadata: Lifecycle,
    }
    #[derive(serde::Deserialize)]
    struct Lifecycle {
        action: String,
    }
    let Ok(Event { metadata }) = serde_json::from_str(line) else {
        return false;
    };
    let action = metadata.action.as_str();
    action.starts_with("instance-snapshot-")
        || [
            "instance-created",
            "instance-deleted",
            "instance-renamed",
            "instance-restored",
        ]
        .contains(&action)
}

/// Computes CPU% and memory usage for running Incus instances. CPU% deltas are only computed
/// when `incus_at` holds a fresh poll timestamp not yet consumed in `last_polled_at`; otherwise
/// the previously known CPU% is preserved instead of overwriting it with `0%`.
fn incus_loads(
    instances: &[incus::Instance],
    incus_at: Option<Instant>,
    last_polled_at: &mut Option<Instant>,
    incus_cpu: &mut HashMap<String, (u64, Instant)>,
    previous_load: &HashMap<String, Load>,
) -> HashMap<String, Load> {
    let fresh_at = incus_at.filter(|&at| Some(at) != *last_polled_at);
    if let Some(at) = fresh_at {
        *last_polled_at = Some(at);
    }
    let mut load = HashMap::new();
    let mut cpu = HashMap::new();
    for instance in instances.iter().filter(|instance| instance.is_running()) {
        let id = sight::incus_id(instance);
        let memory_mib = instance.memory_bytes().map(|bytes| bytes >> 20);
        let known = previous_load.get(&id).and_then(|load| load.cpu_percent);
        let cpu_percent = if let Some(at) = fresh_at {
            let nanos = instance.cpu_nanos();
            let pct = nanos.zip(incus_cpu.get(&id)).and_then(|(nanos, &(before, then))| {
                let passed = at.duration_since(then).as_nanos() as u64;
                (passed > 0 && nanos >= before).then(|| ((nanos - before) * 100 / passed) as u32)
            });
            if let Some(nanos) = nanos {
                // Rapid duplicate readings within a couple hundred ms keep the earlier timestamp.
                match incus_cpu.get(&id) {
                    Some(&(before, then))
                        if nanos == before && at.duration_since(then) < Duration::from_millis(200) =>
                    {
                        cpu.insert(id.clone(), (before, then));
                    }
                    _ => {
                        cpu.insert(id.clone(), (nanos, at));
                    }
                }
            }
            pct.or(known)
        } else {
            known
        };
        load.insert(
            id,
            Load {
                cpu_percent,
                memory_mib,
            },
        );
    }
    if fresh_at.is_some() {
        *incus_cpu = cpu;
    } else {
        incus_cpu.retain(|id, _| load.contains_key(id));
    }
    load
}

/// Modification time and byte length of `path`, used to notice appends within the same second.
fn file_stamp(path: &str) -> Option<(SystemTime, u64)> {
    let about = fs::metadata(path).ok()?;
    Some((about.modified().ok()?, about.len()))
}

/// Adds `value` to `history`, and lets the oldest go once it holds five minutes.
fn keep(history: &mut VecDeque<u8>, value: u8) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

/// Each sandbox and what it may use: what Incus counts the budget in use from. The window can
/// give a sandbox more processors, memory or disk without its name changing.
type Allowances = Vec<(String, Option<u32>, Option<u64>, Option<u64>)>;

fn allowances(instances: &[incus::Instance]) -> Allowances {
    instances
        .iter()
        .filter(|instance| instance.project == incus::PROJECT)
        .map(|instance| {
            (
                instance.name.clone(),
                instance.cpus(),
                instance.memory_mib(),
                instance.disk_gib(),
            )
        })
        .collect()
}

/// When `file` was last written to.
fn written(file: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(file).and_then(|about| about.modified()).ok()
}

/// Whether `error` comes of a program that is not on this PC.
fn not_installed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A program that is not on this PC is told from one that is there and fails, as the
    /// sources run them.
    #[test]
    fn a_program_not_on_this_pc_is_told_from_one_that_fails() {
        use anyhow::Context;
        let missing = feed::output_within("heron-no-such-program", &[], Duration::from_secs(1))
            .context("could not run `heron-no-such-program`")
            .expect_err("no such program");
        assert!(not_installed(&missing));
        let refused = anyhow::anyhow!("Cannot connect to the Docker daemon. Is the docker daemon running?");
        assert!(!not_installed(&refused));
    }

    #[test]
    fn the_budget_is_counted_again_when_a_sandbox_may_use_more() {
        let sandboxes = |cpus: &str, memory: &str, disk: &str| -> Vec<incus::Instance> {
            serde_json::from_value(json!([
                {"name": "debian-13-ab12cd", "status": "Running", "project": "ai-sandbox",
                 "config": {"limits.cpu": cpus, "limits.memory": memory},
                 "devices": {"root": {"path": "/", "pool": "default", "size": disk}}},
                {"name": "by-hand", "status": "Running", "project": "default", "config": {"limits.cpu": "16"}},
            ]))
            .unwrap()
        };
        let counted_for = allowances(&sandboxes("1", "2048MiB", "10GiB"));
        assert_eq!(allowances(&sandboxes("1", "2048MiB", "10GiB")), counted_for);
        // The name stays the same; what it may use does not.
        assert_ne!(allowances(&sandboxes("4", "2048MiB", "10GiB")), counted_for);
        assert_ne!(allowances(&sandboxes("1", "4096MiB", "10GiB")), counted_for);
        assert_ne!(allowances(&sandboxes("1", "2048MiB", "14GiB")), counted_for);
        assert_eq!(
            counted_for.len(),
            1,
            "a machine outside the sandboxes' project is not in the budget"
        );
    }

    #[test]
    fn a_card_no_longer_told_of_shows_no_reading() {
        let mut lookout = Lookout::new().unwrap();
        let (told, feed) = wake::channel();
        lookout.cards_feed = Some(feed);
        let card = gpu::Now {
            index: 0,
            used_mib: 3080,
            total_mib: 11264,
            free_mib: 7734,
            busy_percent: 97,
            health: Default::default(),
            model: "RTX 2080 Ti".to_owned(),
        };
        let start = Instant::now();
        told.send(card.clone()).unwrap();
        lookout.sample(start);
        // A sample that comes before the next line still shows the last one.
        lookout.sample(start + SAMPLE);
        assert_eq!(lookout.cards.get(&0).map(|(card, _)| card), Some(&card));
        assert_eq!(lookout.cards_busy[&0], [97, 97]);

        // nvidia-smi says nothing more that can be read.
        lookout.sample(start + SAMPLE * 4);
        assert!(lookout.cards.is_empty(), "no dial for the card");
        assert!(lookout.cards_busy.is_empty(), "no wave for the card");

        // It comes back: its wave starts again.
        told.send(card).unwrap();
        lookout.sample(start + SAMPLE * 5);
        assert_eq!(lookout.cards_busy[&0], [97]);
    }

    #[test]
    fn a_card_asked_once_is_shown_however_long_the_other_looks_take() {
        // `--json` runs no feed: it asks the cards once, before the looks that may be slow.
        let mut lookout = Lookout::new().unwrap();
        let card = gpu::Now {
            index: 0,
            used_mib: 3080,
            total_mib: 11264,
            free_mib: 7734,
            busy_percent: 97,
            health: Default::default(),
            model: "RTX 2080 Ti".to_owned(),
        };
        let start = Instant::now();
        lookout.cards.insert(0, (card.clone(), start));
        lookout.sample(start + STALE * 2);
        assert_eq!(lookout.cards.get(&0).map(|(card, _)| card), Some(&card));
        assert_eq!(lookout.cards_busy[&0], [97]);
    }

    #[test]
    fn incus_cpu_percent_preserves_known_load_when_incus_was_not_polled() {
        let vm = |cpu_ns: u64| -> incus::Instance {
            serde_json::from_value(json!({
                "name": "vm1",
                "status": "Running",
                "project": "ai-sandbox",
                "state": {
                    "cpu": { "usage": cpu_ns },
                    "memory": { "usage": 1024 * 1024 * 512 }
                }
            }))
            .unwrap()
        };
        let id = "incus:ai-sandbox/vm1";
        let t0 = Instant::now();
        let mut last_polled = None;
        let mut incus_cpu = HashMap::new();
        let mut prev_load = HashMap::new();

        // First poll records baseline.
        prev_load = incus_loads(
            &[vm(1_000_000_000)],
            Some(t0),
            &mut last_polled,
            &mut incus_cpu,
            &prev_load,
        );
        assert_eq!(prev_load[id].cpu_percent, None);

        // Second poll 2s later with 1s CPU used -> 50%.
        let t1 = t0 + Duration::from_secs(2);
        prev_load = incus_loads(
            &[vm(2_000_000_000)],
            Some(t1),
            &mut last_polled,
            &mut incus_cpu,
            &prev_load,
        );
        assert_eq!(prev_load[id].cpu_percent, Some(50));

        // Meter refresh without a new Src::Incus poll (same t1 timestamp, stale cpu_ns) must preserve 50%, not 0%.
        prev_load = incus_loads(
            &[vm(2_000_000_000)],
            Some(t1),
            &mut last_polled,
            &mut incus_cpu,
            &prev_load,
        );
        assert_eq!(prev_load[id].cpu_percent, Some(50));
        assert_eq!(incus_cpu.get(id), Some(&(2_000_000_000, t1)));

        // A real new poll 2s later with 1s more CPU used uses real incus_at delta (50%).
        let t2 = t1 + Duration::from_secs(2);
        prev_load = incus_loads(
            &[vm(3_000_000_000)],
            Some(t2),
            &mut last_polled,
            &mut incus_cpu,
            &prev_load,
        );
        assert_eq!(prev_load[id].cpu_percent, Some(50));
    }

    /// A lookout that asks nothing, and writes down what it was made to ask.
    #[derive(Default)]
    struct Asking {
        asked: HashMap<Src, Instant>,
        incus_held: bool,
        made: Vec<Src>,
    }

    impl Sources for Asking {
        fn every(&self, _: Src) -> Duration {
            SELDOM
        }

        fn ask_now(&mut self, source: Src) {
            self.made.push(source);
        }

        fn asked(&mut self) -> &mut HashMap<Src, Instant> {
            &mut self.asked
        }

        fn incus_held(&mut self) -> &mut bool {
            &mut self.incus_held
        }
    }

    /// However often Incus tells of a change, as a guest that says it is ready again and again
    /// makes it, it is asked at most once per `METERS`; and the last change it told of is still
    /// seen, at the first look that may be, though nothing more is told.
    #[test]
    fn incus_is_asked_at_most_once_a_turn_and_no_change_it_told_of_is_lost() {
        let start = Instant::now();
        // Every source was just asked: from here on only news has one asked.
        let mut lookout = Asking {
            asked: ALL.map(|source| (source, start)).into(),
            ..Asking::default()
        };
        let mut look = |millis: u64, news: &[Src]| {
            lookout.made.clear();
            let at = start + Duration::from_millis(millis);
            ask_due(&mut lookout, &mut news.iter().copied().collect(), &[], || at);
            lookout.made.clone()
        };
        assert_eq!(look(2_000, &[Src::Incus]), [Src::Processes, Src::Incus]);
        // Told again 150 ms after each look, for ten seconds.
        let mut asked_at = Vec::new();
        for millis in (2_150..=12_000).step_by(150) {
            match look(millis, &[Src::Incus]).as_slice() {
                [] => {}
                [Src::Processes, Src::Incus] => asked_at.push(millis),
                other => panic!("{other:?} asked at {millis}"),
            }
        }
        assert_eq!(asked_at, [4_100, 6_200, 8_300, 10_400]);
        // What it told after that look is seen as soon as it may be, though it tells no more.
        assert!(look(12_300, &[]).is_empty());
        assert_eq!(look(12_400, &[]), [Src::Processes, Src::Incus]);
        assert!(look(12_550, &[]).is_empty());
        // Another feed's news is not held with it.
        assert_eq!(look(12_700, &[Src::Docker]), [Src::Processes, Src::Docker]);
    }

    /// The snapshots are read at the first look, when Incus tells of a change to them, and every
    /// `SELDOM`: not at every look. A guest can tell of no change to them.
    #[test]
    fn snapshots_are_read_when_incus_tells_of_a_change_to_them_and_seldom_else() {
        let start = Instant::now();
        assert!(snapshots_due(None, false, start));
        assert!(!snapshots_due(Some(start), false, start + METERS));
        assert!(!snapshots_due(Some(start), false, start + SELDOM - METERS));
        assert!(snapshots_due(Some(start), false, start + SELDOM));
        assert!(snapshots_due(Some(start), true, start + METERS));
        let event = |action: &str| {
            json!({"type": "lifecycle", "project": "default", "metadata": {
                "action": action, "source": "/1.0/instances/c1/snapshots/s1", "project": "default"}})
            .to_string()
        };
        let snapshots = [
            "instance-snapshot-created",
            "instance-snapshot-deleted",
            "instance-snapshot-renamed",
            "instance-restored",
            "instance-created",
            "instance-deleted",
        ];
        for action in snapshots {
            assert!(changes_snapshots(&event(action)), "{action}");
        }
        for action in [
            "instance-ready",
            "instance-started",
            "instance-shutdown",
            "instance-updated",
        ] {
            assert!(!changes_snapshots(&event(action)), "{action}");
        }
        assert!(!changes_snapshots("instance-snapshot-created"));
    }
}
