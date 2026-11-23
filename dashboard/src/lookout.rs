//! The lookout: a thread that keeps the facts fresh and tells the window only when what it
//! sees has changed. Every message redraws the window, so "nothing new" says nothing.
//!
//! Incus, Docker and Tern tell when something changes (see `sources::feed`), so they are
//! asked only then; so are the agents Heron started, whose keepers write a new report on
//! every change. What has no such feed is looked at every few seconds: the process table,
//! Ollama, and the numbers that move by themselves (how busy things are).

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    sync::{
        Mutex,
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
    model::{Gauge, Meter, Sight, SourceState, Trace},
    sight::{self, Facts, Load},
    sources::{
        docker, feed, gpu, ollama, omp,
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
/// How often a source is asked that tells of its changes itself, in case one was missed.
const SELDOM: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Src {
    Processes,
    Tern,
    Incus,
    Docker,
    Ollama,
    Cards,
    Workers,
}

const ALL: [Src; 7] = [
    Src::Processes,
    Src::Tern,
    Src::Incus,
    Src::Docker,
    Src::Ollama,
    Src::Cards,
    Src::Workers,
];

/// How the window asks the lookout to look again at once, after it has ended something or
/// started an agent. Set while a lookout runs.
static POKE: Mutex<Option<wake::Sender<Src>>> = Mutex::new(None);

/// Asks the lookout to look at the processes and the agents Heron started again now.
pub fn look_again() {
    if let Some(poke) = POKE.lock().ok().as_deref().and_then(Option::as_ref) {
        let _ = poke.send(Src::Processes);
        let _ = poke.send(Src::Workers);
    }
}

/// The feeds: the program that prints a line per change, and what to ask again after one.
const FEEDS: [(Src, &str, &[&str]); 3] = [
    (
        Src::Incus,
        "incus",
        &["monitor", "--type=lifecycle", "--all-projects", "--format=json"],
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
    ),
    (Src::Tern, "tern", &["events", "--filter", tern::EVENTS]),
];

#[derive(Clone)]
pub enum Update {
    Sight(Sight),
    Log(Vec<audit::Entry>),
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
    for (source, program, args) in FEEDS {
        let poke = poke.clone();
        feed::follow(program, args, move |_| poke.send(source).is_ok());
    }
    let (card_now, cards) = wake::channel();
    feed::follow("nvidia-smi", gpu::EVERY_TWO_SECONDS, move |line| {
        match line.map(gpu::now) {
            Some(Some(card)) => card_now.send(card).is_ok(),
            _ => true,
        }
    });
    lookout.cards_feed = Some(cards);
    let mut log = audit::Tail::of_log(BACKLOG_BYTES).ok();
    let mut news: HashSet<Src> = ALL.into();
    let mut shown = None;
    let mut workers_at = workers::changed_at();
    while !sender.is_closed() {
        let changed = workers::changed_at();
        if changed != workers_at {
            workers_at = changed;
            news.insert(Src::Workers);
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
    // No feed runs for one look: the cards are asked once.
    let cards = gpu::cards().unwrap_or_default();
    for (index, card) in (0..).zip(&cards) {
        let now = gpu::Now {
            index,
            used_mib: card.used_mib,
            total_mib: card.total_mib,
            busy_percent: card.busy_percent.min(100) as u8,
            model: card.name.clone(),
        };
        lookout.cards.insert(index, now);
    }
    lookout.refresh(&mut ALL.into());
    thread::sleep(Duration::from_millis(500));
    lookout.meters_at = None;
    lookout.sampled_at = None;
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
    /// Processor time each Incus instance had used, and when that was read.
    incus_cpu: HashMap<String, (u64, Instant)>,
    /// The budget in use, and the sandboxes it was counted for: it changes only when they do.
    budget: Usage,
    budget_for: Vec<String>,
    /// When each session's file of deeds was last changed.
    deeds_at: HashMap<String, SystemTime>,
    /// When each agent's session file was last written to.
    sessions_at: HashMap<String, SystemTime>,
    /// When each Tern agent's session file was last looked at for an open question.
    questions_at: HashMap<String, SystemTime>,
    kinds: gpu::Kinds,
    /// What the graphics cards were last asked about: the model runtimes and their models.
    cards_for: (Vec<u32>, Vec<String>),
    /// How much of the PC's memory is in use.
    memory: Option<Meter>,
    /// Each graphics card as it was told last, by its number.
    cards: BTreeMap<u32, gpu::Now>,
    /// Where the cards are told from, every two seconds while the window is open.
    cards_feed: Option<wake::Receiver<gpu::Now>>,
    /// When the last sample was taken, and the processor's time then.
    sampled_at: Option<Instant>,
    processor_then: Option<(u64, u64)>,
    /// How busy the processor and each card were, one value per sample, oldest first.
    processor_busy: VecDeque<u8>,
    cards_busy: BTreeMap<u32, VecDeque<u8>>,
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
            incus_cpu: HashMap::new(),
            budget: Usage::default(),
            budget_for: Vec::new(),
            deeds_at: HashMap::new(),
            sessions_at: HashMap::new(),
            questions_at: HashMap::new(),
            kinds: gpu::Kinds::default(),
            cards_for: Default::default(),
            memory: None,
            cards: BTreeMap::new(),
            cards_feed: None,
            sampled_at: None,
            processor_then: None,
            processor_busy: VecDeque::new(),
            cards_busy: BTreeMap::new(),
        })
    }

    /// Asks every source that has news or whose turn it is, and says whether any was asked.
    /// `news` is emptied.
    fn refresh(&mut self, news: &mut HashSet<Src>) -> bool {
        // News from a feed usually means new processes too.
        if !news.is_empty() {
            news.insert(Src::Processes);
        }
        if self.sessions_changed() {
            news.insert(Src::Tern);
        }
        let mut asked = false;
        for source in ALL {
            let due = self
                .asked
                .get(&source)
                .is_none_or(|at| at.elapsed() >= self.period(source));
            if news.remove(&source) || due {
                self.asked.insert(source, Instant::now());
                self.ask(source);
                asked = true;
            }
        }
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
            self.sampled_at = Some(Instant::now());
            self.sample();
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
            // A keeper that dies says nothing: the process table is looked at as often.
            Src::Workers => GLANCE,
            _ => NOW_AND_THEN,
        }
    }

    fn ollama_runs(&self) -> bool {
        self.facts.procs.all().any(|proc| proc.name == "ollama")
    }

    fn ask(&mut self, source: Src) {
        let said = |error: anyhow::Error| format!("{error:#}");
        match source {
            Src::Processes => {
                self.facts.procs = self.scanner.look();
                self.read_deeds();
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
            Src::Docker => self.facts.containers = docker::containers().map_err(said),
            Src::Incus => {
                self.facts.instances = self.runtime.block_on(incus::list_everything()).map_err(said);
                self.count_budget();
            }
            Src::Ollama => {
                self.facts.loaded = if self.ollama_runs() {
                    ollama::loaded().map_err(said)
                } else {
                    Err("not running".to_owned())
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
        }
    }

    /// One sample: how busy the processor and the cards are now, and how much memory is in
    /// use. The processor is told by its time since the sample before.
    fn sample(&mut self) {
        self.memory = procs::memory().map(|(used, all)| Meter::new(Gauge::Ram, "RAM", used, all));
        if let Some(feed) = &self.cards_feed {
            for card in feed.try_iter() {
                self.cards.insert(card.index, card);
            }
        }
        let now = procs::processor();
        if let (Some((worked, all)), Some((worked_then, all_then))) = (now, self.processor_then)
            && all > all_then
        {
            let busy = worked.saturating_sub(worked_then) * 100 / (all - all_then);
            keep(&mut self.processor_busy, busy.min(100) as u8);
        }
        self.processor_then = now;
        for card in self.cards.values() {
            keep(self.cards_busy.entry(card.index).or_default(), card.busy_percent);
        }
    }

    /// How busy and how big the containers and virtual machines are.
    fn read_meters(&mut self) {
        let now = Instant::now();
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
        let mut cpu = HashMap::new();
        for instance in self
            .facts
            .instances
            .iter()
            .flatten()
            .filter(|instance| instance.is_running())
        {
            let id = sight::incus_id(instance);
            let nanos = instance.cpu_nanos();
            let cpu_percent = nanos.zip(self.incus_cpu.get(&id)).and_then(|(nanos, &(before, then))| {
                let passed = now.duration_since(then).as_nanos() as u64;
                (passed > 0 && nanos >= before).then(|| ((nanos - before) * 100 / passed) as u32)
            });
            // The same reading asked about twice says nothing new: keep the older one.
            match (nanos, self.incus_cpu.get(&id)) {
                (Some(nanos), Some(&(before, then))) if nanos == before => cpu.insert(id.clone(), (before, then)),
                (Some(nanos), _) => cpu.insert(id.clone(), (nanos, now)),
                (None, _) => None,
            };
            let memory_mib = instance.memory_bytes().map(|bytes| bytes >> 20);
            let known = self.facts.load.get(&id).and_then(|load| load.cpu_percent);
            load.insert(
                id,
                Load {
                    cpu_percent: cpu_percent.or(known),
                    memory_mib,
                },
            );
        }
        self.incus_cpu = cpu;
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

    fn count_budget(&mut self) {
        let sandboxes = self
            .facts
            .instances
            .iter()
            .flatten()
            .filter(|instance| instance.project == incus::PROJECT);
        let names: Vec<String> = sandboxes.map(|instance| instance.name.clone()).collect();
        if names != self.budget_for {
            self.budget = match names.is_empty() {
                true => Usage::default(),
                false => self.runtime.block_on(incus::usage()).unwrap_or_default(),
            };
            self.budget_for = names;
        }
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
                .chain(
                    self.cards
                        .values()
                        .map(|card| Meter::new(Gauge::Card(card.index), &card.model, card.used_mib, card.total_mib)),
                )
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
                        .map_or_else(String::new, |card| card.model.clone()),
                    card: Some(*index),
                    percent: busy.iter().copied().collect(),
                }
            }))
            .collect(),
        }
    }
}

/// Adds `value` to `history`, and lets the oldest go once it holds five minutes.
fn keep(history: &mut VecDeque<u8>, value: u8) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}
