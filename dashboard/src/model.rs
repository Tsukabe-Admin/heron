//! One shape for everything the window shows: an agent, a program that runs a language
//! model, a container, a virtual machine. Whatever a thing is, it says how far it is kept
//! apart from the rest of the PC, who started it, what it uses, what it is doing now, and
//! whether and how the window can end it.

use heron_core::incus::Usage;
use serde::{Deserialize, Serialize};

use crate::look;

/// How far a thing is kept apart from the rest of the PC. The wall is grouped by this.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    /// A plain program: it sees the files and the network that its user sees.
    Process,
    /// Its own file system and process list, on this PC's kernel.
    Container,
    /// A whole computer in software, with its own kernel.
    Vm,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// An AI that acts: a session of OMP or of another harness.
    Agent,
    /// A program that keeps language models loaded and answers with them.
    Model,
    /// A container or a virtual machine.
    Machine,
}

/// Where the facts about an item come from.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Process,
    Incus,
    Docker,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Item {
    /// The same for as long as the thing lives: `incus:ai-sandbox/debian-13-ab12cd`,
    /// `docker:ollama`, `process:5197`.
    pub id: String,
    pub source: Source,
    pub kind: Kind,
    pub isolation: Isolation,
    pub name: String,
    pub running: bool,
    /// In words: "Tern, tab 3", "systemd service ollama", "docker compose, project local-ai".
    pub started_by: String,
    /// The `id` of the agent that started it, when that is known.
    pub owner: Option<String>,
    pub uses: Uses,
    /// What it is doing now, in one line.
    pub now: String,
    /// Something in it is at work at this moment.
    pub active: bool,
    /// When it last did something, in seconds since 1970.
    pub since: Option<u64>,
    pub detail: Detail,
    /// How the window ends it, when it can.
    pub ending: Option<Ending>,
}

impl Item {
    /// Whether Heron knows this agent has finished its turn and waits for the user, rather than
    /// merely having a quiet processor: it started it, the agent runs in Tern, or the agent
    /// says so itself (Antigravity; Claude Code in its state file).
    pub fn knows_waiting(&self) -> bool {
        match &self.detail {
            Detail::Agent { worker: Some(_), .. }
            | Detail::Agent { pane: Some(_), .. }
            | Detail::Agent {
                state_file: Some(_), ..
            } => true,
            Detail::Agent { harness, .. } => harness == "antigravity",
            _ => false,
        }
    }
}

/// How the window ends a thing.
#[derive(Serialize, Clone, PartialEq, Eq, Hash, Debug)]
#[serde(tag = "how", rename_all = "kebab-case")]
pub enum Ending {
    /// A program: asked to stop, and made to when it has not within a few seconds. `started`
    /// (in clock ticks since the PC started) makes sure it is still the same program, and
    /// not a new one that was given its number.
    Process { pid: u32, started: u64 },
    /// An agent Heron started: the program that keeps it closes it.
    Worker { id: String },
    /// A program that a systemd service of the user keeps running: ending only the program
    /// would have it started again, so the service is stopped.
    UserService { unit: String },
    /// A program the system keeps running. Only root can stop it, so the window says how.
    SystemService { unit: String },
    /// A sandbox Heron's server made: deleted, with its snapshots.
    Sandbox { name: String },
    /// A Docker container: removed; its volumes stay. `id`: Docker's full id for it, which
    /// every `docker` command is given; a name that is gone would be taken as the start of
    /// another container's id. `compose`: the `docker compose` project that made it, which
    /// makes it again at its next `up`.
    Container {
        id: String,
        name: String,
        compose: Option<String>,
    },
}

/// What a machine may use, as far as it is known: what the window can change about it.
#[derive(Serialize, Clone, Copy, PartialEq, Default, Debug)]
pub struct Limits {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub disk_gib: Option<u64>,
}

/// A question an agent waits on an answer to.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Ask {
    /// The name OMP gave the question, when the window can answer it: for an agent Heron
    /// started. `None` for an agent in a terminal, which takes its answer only there.
    pub id: Option<String>,
    /// When it was asked, in seconds since 1970.
    pub at: u64,
    pub prompt: Prompt,
}

/// What a question looks like.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Prompt {
    /// The `ask` tool's question: a whole HTML form.
    Form { html: String },
    /// Pick one of a few answers. A tool that waits for approval asks this way.
    Pick { title: String, options: Vec<String> },
    /// Yes or no.
    Confirm { title: String, message: String },
    /// Some text: one line, or several when `lines`.
    Write {
        title: String,
        placeholder: Option<String>,
        prefill: Option<String>,
        lines: bool,
    },
    /// Heron's own question, from its sandbox server or its site filter, about what the user's
    /// rules say to ask about. Answered over `socket` in Heron's questions' folder, by the
    /// question's id (the `Ask`'s).
    Rule {
        socket: String,
        title: String,
        detail: String,
        choices: Vec<Choice>,
        /// The person may say why, for the agent to read.
        note: bool,
        /// When the asker refuses by itself, in seconds since 1970; `None` for a site, which
        /// waits as long as its sandbox lives.
        gives_up_at: Option<u64>,
        /// For a site: how often the sandbox tried it, and when it last did.
        tries: Option<u32>,
        last_tried_at: Option<u64>,
    },
}

/// One answer to Heron's own question: what it sends, and the words on its button.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
pub struct Choice {
    pub key: String,
    pub label: String,
}

/// What network a thing can reach.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase", from = "NetworkTold")]
pub enum NetworkUse {
    /// None at all.
    None,
    /// Only the web sites it was given, through Heron's site filter: how many lists and sites.
    Sites(u32),
    /// Whatever it likes: the whole internet, or all its user's network reaches.
    Full,
}

/// What `heron --json` said of a network, then and now: once only whether there was one.
#[derive(Deserialize)]
#[serde(untagged)]
enum NetworkTold {
    Before(bool),
    Now(NetworkNow),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum NetworkNow {
    None,
    Sites(u32),
    Full,
}

impl From<NetworkTold> for NetworkUse {
    fn from(told: NetworkTold) -> Self {
        match told {
            NetworkTold::Before(false) | NetworkTold::Now(NetworkNow::None) => Self::None,
            NetworkTold::Before(true) | NetworkTold::Now(NetworkNow::Full) => Self::Full,
            NetworkTold::Now(NetworkNow::Sites(count)) => Self::Sites(count),
        }
    }
}

/// What only an agent Heron started has.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Worker {
    pub id: String,
    /// The model it was told to use; `None` when it picks its own.
    pub model: Option<String>,
    /// What it was asked to do.
    pub task: String,
    /// What it said when it last finished a turn.
    pub said: Option<String>,
    /// Why it ended, when it ended by itself.
    pub ended: Option<String>,
}

/// A program an agent started that is still running.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Helper {
    pub command: String,
    pub ending: Ending,
}

/// Rounded to what a person can see, so that a change too small to notice does not redraw
/// the window.
#[derive(Serialize, Clone, Copy, PartialEq, Default, Debug)]
pub struct Uses {
    /// Of one processor core: 250 means two and a half cores.
    pub cpu_percent: Option<u32>,
    pub memory_mib: Option<u64>,
    pub gpu_mib: Option<u64>,
    /// What network it can reach.
    pub network: Option<NetworkUse>,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(tag = "what", rename_all = "kebab-case")]
pub enum Detail {
    Agent {
        /// `omp`, `claude`, `codex`, `opencode`, `agy`, `antigravity`.
        harness: String,
        pid: u32,
        folder: Option<String>,
        /// The Tern pane it runs in.
        pane: Option<u64>,
        /// Where the agent itself says whether it works, waits or asks, in any terminal: the
        /// file Claude Code keeps the state of its session in.
        #[serde(skip_serializing_if = "Option::is_none")]
        state_file: Option<String>,
        session_file: Option<String>,
        /// The last command it ran or file it changed: "bash cargo test".
        last_deed: Option<String>,
        /// Programs it started that are still running.
        helpers: Vec<Helper>,
        /// Questions it waits on answers to, oldest first.
        asks: Vec<Ask>,
        /// Set when Heron started it.
        worker: Option<Worker>,
    },
    Model {
        /// `ollama`, `llama.cpp`, `llama-swap`, `lm-studio`, `vllm`, or the program's own name.
        runtime: String,
        pid: u32,
        loaded: Vec<Loaded>,
    },
    Incus {
        project: String,
        /// The template it was made from; `None` when it was not made by the sandbox server.
        template: Option<String>,
        task: Option<String>,
        /// Seconds since 1970 at which the timer deletes it.
        expires_at: Option<u64>,
        snapshots: Vec<String>,
        limits: Limits,
        /// Questions about it that wait on an answer, oldest first: a site it tried.
        asks: Vec<Ask>,
    },
    Docker {
        container_id: String,
        image: String,
        ports: String,
    },
}

/// A language model that a runtime holds in memory.
#[derive(Serialize, Clone, PartialEq, Default, Debug)]
pub struct Loaded {
    pub name: String,
    /// How much memory it takes in all, as the runtime counts it; 0 where the runtime does not
    /// say (only Ollama does).
    pub memory_mib: u64,
    /// How much of that is on graphics cards.
    pub gpu_mib: u64,
    /// How many tokens it reads at once; 0 where the runtime does not say.
    pub context: u64,
    /// Seconds since 1970 at which the runtime drops it, unless it is used again.
    pub unloads_at: Option<u64>,
    /// How much of it lies in the PC's memory instead of on a graphics card, in percent. Ollama
    /// says so; for llama.cpp it is the share of the model's layers it was told to keep off the
    /// card. `None` where nobody tells.
    pub in_ram_percent: Option<u32>,
    /// The graphics cards it sits on, the first card first: what the process that runs it holds
    /// on each. Empty where the window cannot tell which process runs it.
    pub cards: Vec<OnCard>,
    /// How busy the runtime is with it and how fast it answers, as far as the runtime tells.
    pub speed: Speed,
}

impl Loaded {
    /// How much of it, in percent, the PC's memory holds rather than a graphics card. The
    /// processor works on that part, far slower than the card, and the card waits for it, so the
    /// whole model answers slower. `None` while all of it is on a card, or nobody tells.
    pub fn spilled(&self) -> Option<u32> {
        self.in_ram_percent.filter(|percent| *percent > 0)
    }

    /// Where it sits, in words: "9.1 GB in memory, 4.7 GB of it on card 1", "657 MB in memory,
    /// all of it on card 1", or where the runtime does not say how much it takes in all, what
    /// its process holds: "860 MB on card 1", "4.1 GB on card 0 and 3.2 GB on card 1". `None`
    /// where nothing is known of its memory.
    pub fn place(&self) -> Option<String> {
        let on = match self.cards.as_slice() {
            [] => "a graphics card".to_owned(),
            cards => {
                let names: Vec<String> = cards.iter().map(|on| format!("card {}", on.card)).collect();
                names.join(" and ")
            }
        };
        Some(match (self.memory_mib, self.gpu_mib) {
            (0, _) if self.cards.is_empty() => return None,
            (0, _) => {
                let held: Vec<String> = self
                    .cards
                    .iter()
                    .map(|on| format!("{} on card {}", look::memory(on.mib), on.card))
                    .collect();
                held.join(" and ")
            }
            (all, 0) => format!("{} in the PC's memory", look::memory(all)),
            (all, gpu) if gpu >= all => format!("{} in memory, all of it on {on}", look::memory(all)),
            (all, gpu) => format!("{} in memory, {} of it on {on}", look::memory(all), look::memory(gpu)),
        })
    }
}

/// How much of a model one graphics card holds.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct OnCard {
    /// The card's index, as `nvidia-smi` and the dials count them.
    pub card: u32,
    pub mib: u64,
}

/// How busy a runtime is with a model, and how fast it answers, as far as the runtime tells.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Speed {
    /// Tokens it writes a second while it answers, in two digits that count: the average since
    /// it started (llama.cpp, vLLM), or the middle one of its answers so far (llama-swap).
    pub tokens_per_second: Option<u32>,
    /// Requests it is answering now.
    pub answering: Option<u32>,
    /// Requests that wait for their turn.
    pub waiting: Option<u32>,
}

impl Speed {
    /// What it tells, a line each: "answering 2 requests, 1 waiting", "about 41 tokens a second
    /// when it answers". Nothing where it tells nothing: Ollama does not, and the window does not
    /// guess.
    pub fn words(&self) -> Vec<String> {
        let waiting = self
            .waiting
            .filter(|count| *count > 0)
            .map(|count| format!(", {count} waiting"))
            .unwrap_or_default();
        let busy = self.answering.map(|count| match count {
            0 if waiting.is_empty() => "answering nothing now".to_owned(),
            1 => format!("answering 1 request{waiting}"),
            count => format!("answering {count} requests{waiting}"),
        });
        let pace = self
            .tokens_per_second
            .map(|rate| format!("about {rate} tokens a second when it answers"));
        busy.into_iter().chain(pace).collect()
    }
}

/// A rate as `Speed` keeps it: whole, in two digits that count. `None` for one too small to be
/// a measurement, or none at all.
pub fn rate(per_second: f64) -> Option<u32> {
    (per_second.is_finite() && per_second >= 0.5).then(|| two_digits(per_second.round() as u64) as u32)
}

/// How much more memory than its file a model takes once loaded, as a share of the file: a
/// fifth. Beside its weights it keeps what it has read so far (the KV cache) and needs room to
/// work. Measured here: phi4 14B, an 8.4 GB file, took 9.9 GB of card 1 with two requests of
/// 3,072 tokens each, 17% more. A fifth leaves a little to spare; a model given a much longer
/// context needs more.
pub const ROOM_TO_WORK: u64 = 5;

/// What llama.cpp leaves free on every graphics card it puts a model on, in MiB: its "free
/// memory target", 1024 unless it is started with another. Ollama runs models with llama.cpp
/// and keeps that. Seen here on 2026-11-27: bge-m3 needed 657 MiB of a card that had 1,080
/// free, and "cannot meet free memory target of 1024 MiB" kept every layer of it in the PC's
/// memory.
pub const CARD_MARGIN: u64 = 1024;

/// The fewest graphics cards that would hold `need_mib` together with `CARD_MARGIN` left free
/// on each, the roomiest first, each with what it has free now; `None` when all of them
/// together would not. `free`: each card's index and the memory free on it.
pub fn room(need_mib: u64, free: &[(u32, u64)]) -> Option<Vec<(u32, u64)>> {
    let mut cards = free.to_vec();
    cards.sort_by_key(|&(index, mib)| (std::cmp::Reverse(mib), index));
    let mut holds = 0;
    let mut taken = 0;
    for (_, mib) in &cards {
        if holds >= need_mib {
            break;
        }
        holds += mib.saturating_sub(CARD_MARGIN);
        taken += 1;
    }
    cards.truncate(taken);
    (taken > 0 && holds >= need_mib).then_some(cards)
}

/// Whether a model whose file is `file_mib` would fit, and where, in words: "needs about 1.3
/// GB: fits on card 1, 10.2 GB free". What it needs is an estimate (`ROOM_TO_WORK`), and a card
/// has room for it only beside what llama.cpp leaves free (`CARD_MARGIN`); the view says both
/// once above all of them. `free`: each graphics card's index and the memory free on it;
/// `ram_free`: what the PC's own memory has free.
pub fn fit(file_mib: u64, free: &[(u32, u64)], ram_free: Option<u64>) -> String {
    let need = file_mib + file_mib / ROOM_TO_WORK;
    let verdict = match room(need, free).as_deref() {
        Some([(index, mib)]) => format!("fits on card {index}, {} free", look::memory(*mib)),
        Some(cards) => {
            let together = look::memory(cards.iter().map(|(_, mib)| mib).sum());
            match (cards.len(), free.len()) {
                (2, 2) => format!("needs both cards, {together} free on them"),
                (taken, _) => format!("needs {taken} cards together, {together} free on them"),
            }
        }
        None => {
            let on_cards: u64 = free.iter().map(|(_, mib)| mib.saturating_sub(CARD_MARGIN)).sum();
            match ram_free {
                Some(ram) if free.is_empty() && ram >= need => {
                    "no graphics card is seen, so it would run in the PC's memory, slowly".to_owned()
                }
                Some(ram) if on_cards + ram >= need => {
                    "too big for the cards, so part of it would be in the PC's memory and run slower".to_owned()
                }
                _ => "too big for the memory free now".to_owned(),
            }
        }
    };
    format!("needs about {}: {verdict}", look::memory(need))
}

/// One place the window reads from, and whether it answered.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct SourceState {
    pub name: &'static str,
    /// `None`: it answered. Otherwise why its part of the wall is empty: `NOT_INSTALLED` when
    /// its program is not on this PC.
    pub missing: Option<String>,
}

/// What a source says that could not be asked because its program is not on this PC.
pub const NOT_INSTALLED: &str = "not installed";
/// What a source says whose program is on this PC and has not been started. It is not asked:
/// nothing would answer, or the asking itself would start it (Docker behind `docker.socket`).
pub const NOT_RUNNING: &str = "not running";

impl SourceState {
    /// Its program is not on this PC: nothing is wrong, there is only nothing of it to show.
    pub fn is_absent(&self) -> bool {
        self.missing.as_deref() == Some(NOT_INSTALLED)
    }

    /// Its program is on this PC and has not been started: nothing is wrong.
    pub fn is_stopped(&self) -> bool {
        self.missing.as_deref() == Some(NOT_RUNNING)
    }

    /// It runs, and did not answer.
    pub fn failed(&self) -> Option<&str> {
        self.missing
            .as_deref()
            .filter(|why| ![NOT_INSTALLED, NOT_RUNNING].contains(why))
    }
}

/// Which memory a dial shows: the PC's own, or that of the graphics card with this index.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Gauge {
    Ram,
    Card(u32),
}

/// How much of something this PC has only so much of is in use: its memory, or the memory
/// of one graphics card.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Meter {
    pub gauge: Gauge,
    /// "RAM", or the card's model: "RTX 2080 Ti".
    pub name: String,
    pub used_mib: u64,
    pub total_mib: u64,
    /// How much of it is free. A graphics card says so itself: less than what is left of its
    /// total, by what its driver keeps for itself (about 450 MB of an RTX 2080 Ti).
    pub free_mib: u64,
    /// How a graphics card fares; `None` for the PC's memory.
    pub health: Option<Health>,
}

impl Meter {
    /// How full a graphics card's memory may get before the window warns, in percent: at 95%
    /// an 11 GB card has only ~550 MB left before a model spills into the PC's memory or fails.
    pub const FULL_PERCENT: u64 = 95;

    pub fn new(gauge: Gauge, name: impl Into<String>, used_mib: u64, total_mib: u64) -> Self {
        Self {
            gauge,
            name: name.into(),
            used_mib: shown(used_mib),
            total_mib,
            free_mib: total_mib.saturating_sub(used_mib),
            health: None,
        }
    }

    /// Which one it is, under its name: "this PC", or "card 0".
    pub fn which(&self) -> String {
        match self.gauge {
            Gauge::Ram => "this PC".to_owned(),
            Gauge::Card(index) => format!("card {index}"),
        }
    }

    /// Its name and which one it is, in one line: "RAM", or "RTX 2080 Ti (card 0)".
    pub fn full_name(&self) -> String {
        match self.gauge {
            Gauge::Ram => self.name.clone(),
            Gauge::Card(_) => format!("{} ({})", self.name, self.which()),
        }
    }

    /// How full a graphics card's memory is, in percent; `None` for the PC's memory.
    pub fn full_percent(&self) -> Option<u64> {
        matches!(self.gauge, Gauge::Card(_))
            .then(|| (self.total_mib > 0).then(|| (self.used_mib * 100) / self.total_mib))
            .flatten()
    }

    /// How full a graphics card's memory is when it is nearly full (`>= FULL_PERCENT`).
    pub fn almost_full(&self) -> Option<u64> {
        self.full_percent().filter(|&percent| percent >= Self::FULL_PERCENT)
    }

    /// The warning about a graphics card, in at most `letters`: too hot / slowed down first,
    /// else nearly full memory ("96% full"). `None` for RAM or a healthy card.
    pub fn card_warning(&self, letters: usize) -> Option<String> {
        if let Some(warning) = self.health.and_then(|health| health.warning(letters)) {
            return Some(warning);
        }
        self.almost_full().map(|percent| format!("{percent}% full"))
    }
}

/// How warm a graphics card may get before the window warns, in °C: past this. This PC's cards
/// (RTX 2080 Ti) are made to stay under 84 °C while they work, their "target temperature" in
/// `nvidia-smi -q`, and one held there reads 85 at times. A card past 85 can no longer keep
/// itself that cool, and lowers its speed; 89 °C is the most it is made to run at, and at 91 °C
/// it brakes hard.
pub const HOT: u32 = 85;

/// How a graphics card fares: how warm it is, the power it draws and may draw, how fast its
/// fan turns, and whether it slows itself down to protect itself. What a card does not tell
/// is `None`: a fan in the case cools some cards, and some cannot measure their power.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Health {
    pub celsius: Option<u32>,
    pub watts: Option<u32>,
    pub watts_limit: Option<u32>,
    pub fan_percent: Option<u32>,
    /// It runs slower because it is too hot, or because its hardware brakes it.
    pub slowed: bool,
}

impl Health {
    /// What to warn of, while there is something, in as many words as fit in `letters`: "86
    /// °C, too hot, slowed down to protect itself", "86 °C, too hot", or "86 °C"; "slowed
    /// down to protect itself", "slowed down", or "slowed".
    pub fn warning(&self, letters: usize) -> Option<String> {
        let hot = self.celsius.filter(|celsius| *celsius > HOT);
        let says = match (hot, self.slowed) {
            (Some(celsius), true) => vec![
                format!("{celsius} °C, too hot, slowed down to protect itself"),
                format!("{celsius} °C, too hot"),
                format!("{celsius} °C"),
            ],
            (Some(celsius), false) => vec![format!("{celsius} °C, too hot"), format!("{celsius} °C")],
            (None, true) => ["slowed down to protect itself", "slowed down", "slowed"]
                .map(str::to_owned)
                .into(),
            (None, false) => return None,
        };
        Some(longest(says, letters))
    }

    /// The rest of what is known, plainly, in as many words as fit in `letters`: "44 °C, 73 of
    /// 250 W, fan at 52%", "44 °C, 73 W", or "44 °C". The temperature is left out while
    /// `warning` names it. Empty when the card tells none of it.
    pub fn words(&self, letters: usize) -> String {
        let celsius = self
            .celsius
            .filter(|celsius| *celsius <= HOT)
            .map(|celsius| format!("{celsius} °C"));
        let watts = self.watts.map(|watts| format!("{watts} W"));
        let of_limit = match (self.watts, self.watts_limit) {
            (Some(watts), Some(limit)) => Some(format!("{watts} of {limit} W")),
            _ => watts.clone(),
        };
        let fan = self.fan_percent.map(|fan| format!("fan at {fan}%"));
        let join = |parts: &[&Option<String>]| {
            let parts: Vec<&str> = parts.iter().filter_map(|part| part.as_deref()).collect();
            parts.join(", ")
        };
        let says = vec![
            join(&[&celsius, &of_limit, &fan]),
            join(&[&celsius, &watts]),
            join(&[&celsius]),
        ];
        longest(says, letters)
    }
}

/// The first of `says`, longest first, that fits in `letters`; the last when none does.
fn longest(says: Vec<String>, letters: usize) -> String {
    let last = says.len() - 1;
    let mut says = says.into_iter().enumerate();
    says.find(|(at, words)| *at == last || words.chars().count() <= letters)
        .map(|(_, words)| words)
        .unwrap_or_default()
}

/// MiB kept in the steps the window shows memory in (a tenth of a gigabyte, ten megabytes
/// under one gigabyte, one under a hundred), so that a wobble below that is no news and
/// redraws nothing.
pub fn shown(mib: u64) -> u64 {
    let step = match mib {
        0..100 => 1,
        100..1000 => 10,
        _ => 100,
    };
    (mib + step / 2) / step * step
}

/// How busy something was, once every two seconds, oldest first, in percent: the processor,
/// or one graphics card.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Trace {
    /// "Processor", or the card's model.
    pub name: String,
    /// The card's index, for a graphics card.
    pub card: Option<u32>,
    pub percent: Vec<u8>,
}

impl Trace {
    /// What its legend says: "RTX 2080 Ti (card 0)", or where there is no room for that,
    /// "Card 0".
    pub fn label(&self, roomy: bool) -> String {
        match self.card {
            Some(index) if roomy => format!("{} (card {index})", self.name),
            Some(index) => format!("Card {index}"),
            None => self.name.clone(),
        }
    }
}

/// A program that holds memory: in the PC's RAM, or on a graphics card.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Holder {
    /// The kernel's short name for it (`zen`, `llama-server`); for a program of several
    /// processes, that of the first one.
    pub name: String,
    /// Its first process.
    pub pid: u32,
    /// How many processes it is.
    pub processes: u32,
    /// How it uses a graphics card: "computes", "draws" or "computes and draws".
    pub how: Option<&'static str>,
    /// How its first process was started, or the program's file when that cannot be read.
    pub command: String,
    /// In the steps of `shown`.
    pub mib: u64,
}

/// Everything the watcher sees at one moment.
#[derive(Serialize, Clone, PartialEq, Default, Debug)]
pub struct Sight {
    pub items: Vec<Item>,
    pub sources: Vec<SourceState>,
    /// How much of the sandboxes' shared budget is in use.
    pub budget: Usage,
    /// The PC's memory, then that of each graphics card.
    pub meters: Vec<Meter>,
    /// How busy the processor was over the last five minutes, then each graphics card.
    pub busy: Vec<Trace>,
}

/// A name without the icon characters that terminals put in titles: they belong to icon
/// fonts (Unicode's private use areas) and show as empty boxes anywhere else.
pub fn plain(title: &str) -> String {
    let private =
        |c: char| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}');
    title
        .chars()
        .filter(|c| !private(*c))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `value` rounded to two digits that count, so 1234 becomes 1200 and 87 stays 87.
pub fn two_digits(value: u64) -> u64 {
    let mut step = 1;
    while value / step >= 100 {
        step *= 10;
    }
    (value + step / 2) / step * step
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_dropped_from_a_title_and_the_words_are_kept() {
        assert_eq!(plain("\u{f0e84} RAG: Security check"), "RAG: Security check");
        assert_eq!(plain("~/chat - fish"), "~/chat - fish");
        assert_eq!(plain("\u{e7b0}"), "");
    }

    /// `heron --json` once said only whether a thing had a network; that still reads, and what
    /// it says now reads back as it was written.
    #[test]
    fn a_network_told_as_before_still_reads() {
        let read = |json: &str| serde_json::from_str::<Option<NetworkUse>>(json).unwrap();
        assert_eq!(read("false"), Some(NetworkUse::None));
        assert_eq!(read("true"), Some(NetworkUse::Full));
        assert_eq!(read("null"), None);
        for now in [NetworkUse::None, NetworkUse::Sites(3), NetworkUse::Full] {
            let written = serde_json::to_string(&now).unwrap();
            assert_eq!(read(&written), Some(now), "{written}");
        }
        assert_eq!(serde_json::to_string(&NetworkUse::Sites(3)).unwrap(), r#"{"sites":3}"#);
    }

    #[test]
    fn numbers_keep_two_digits_that_count() {
        assert_eq!(two_digits(0), 0);
        assert_eq!(two_digits(87), 87);
        assert_eq!(two_digits(1234), 1200);
        assert_eq!(two_digits(1296), 1300);
        assert_eq!(two_digits(11264), 11000);
    }

    #[test]
    fn where_a_model_sits_is_said_by_what_is_known_of_it() {
        let on = |card, mib| OnCard { card, mib };
        let model = |memory_mib, gpu_mib, cards: Vec<OnCard>| Loaded {
            name: "m".to_owned(),
            memory_mib,
            gpu_mib,
            cards,
            ..Loaded::default()
        };
        // Ollama says how much it takes; its runner says on which card.
        assert_eq!(
            model(657, 657, vec![on(1, 860)]).place().as_deref(),
            Some("657 MB in memory, all of it on card 1")
        );
        assert_eq!(
            model(9357, 4900, vec![on(1, 5100)]).place().as_deref(),
            Some("9.1 GB in memory, 4.8 GB of it on card 1")
        );
        assert_eq!(
            model(657, 657, Vec::new()).place().as_deref(),
            Some("657 MB in memory, all of it on a graphics card")
        );
        assert_eq!(
            model(4800, 0, Vec::new()).place().as_deref(),
            Some("4.7 GB in the PC's memory")
        );
        // The others say nothing of how much it takes: what its process holds is all there is.
        assert_eq!(
            model(0, 0, vec![on(0, 4200), on(1, 3277)]).place().as_deref(),
            Some("4.1 GB on card 0 and 3.2 GB on card 1")
        );
        assert_eq!(model(0, 0, Vec::new()).place(), None);
    }

    #[test]
    fn a_runtime_that_tells_nothing_of_its_speed_gets_no_words_for_it() {
        assert!(Speed::default().words().is_empty());
        let idle = Speed {
            answering: Some(0),
            tokens_per_second: Some(41),
            waiting: Some(0),
        };
        assert_eq!(
            idle.words(),
            ["answering nothing now", "about 41 tokens a second when it answers"]
        );
        let busy = Speed {
            answering: Some(3),
            ..Speed::default()
        };
        assert_eq!(busy.words(), ["answering 3 requests"]);
        assert_eq!(
            (rate(123.4), rate(41.3), rate(0.2), rate(f64::NAN)),
            (Some(120), Some(41), None, None)
        );
    }

    #[test]
    fn whether_a_model_fits_is_an_estimate_with_room_to_work() {
        // This PC: card 0 with 8.1 GB free, card 1 with 10.2 GB, 19 GB of RAM free.
        let cards = [(0, 8251), (1, 10396)];
        let ram = Some(19_456);
        // phi4 14B, an 8.4 GB file: a fifth more is 10.1 GB. Card 1 has that free, but not
        // beside the 1 GB llama.cpp leaves free on it.
        assert_eq!(
            fit(8633, &cards, ram),
            "needs about 10.1 GB: needs both cards, 18.2 GB free on them"
        );
        assert_eq!(
            fit(1104, &cards, ram),
            "needs about 1.3 GB: fits on card 1, 10.2 GB free"
        );
        // An 11.7 GB file needs both cards; a 13.7 GB one is too big for what they may hold.
        assert_eq!(
            fit(12_000, &cards, ram),
            "needs about 14.1 GB: needs both cards, 18.2 GB free on them"
        );
        assert_eq!(
            fit(14_000, &cards, ram),
            "needs about 16.4 GB: too big for the cards, so part of it would be in the PC's memory and run slower"
        );
        // qwen3.8 27B, a 16.5 GB file, does not fit on both.
        assert_eq!(
            fit(16_919, &cards, ram),
            "needs about 19.8 GB: too big for the cards, so part of it would be in the PC's memory and run slower"
        );
        assert_eq!(
            fit(40_000, &cards, ram),
            "needs about 46.9 GB: too big for the memory free now"
        );
        assert_eq!(
            fit(4000, &[], ram),
            "needs about 4.7 GB: no graphics card is seen, so it would run in the PC's memory, slowly"
        );
        // Three cards: the two roomiest hold it.
        assert_eq!(
            fit(12_000, &[(0, 6000), (1, 9000), (2, 9000)], None),
            "needs about 14.1 GB: needs 2 cards together, 17.6 GB free on them"
        );
        assert_eq!(
            fit(14_000, &[(0, 6000), (1, 9000), (2, 9000)], None),
            "needs about 16.4 GB: needs 3 cards together, 23.4 GB free on them"
        );
    }

    /// The night of 2026-11-27 and the hand test of the 28th, in llama.cpp's own numbers.
    #[test]
    fn a_card_has_room_only_beside_what_llama_cpp_leaves_free() {
        // bge-m3 needs 657 MiB of a card: 1,080 free was not enough, 1,681 is the least that is.
        assert_eq!(room(657, &[(1, 1080)]), None);
        assert_eq!(room(657, &[(1, 1680)]), None);
        assert_eq!(room(657, &[(1, 1681)]), Some(vec![(1, 1681)]));
        // With 1.3 GB free on each card it went to both, most of it into the PC's memory.
        assert_eq!(room(657, &[(0, 1299), (1, 1298)]), None);
        // The roomiest card alone, where one is enough; the fewest together, where not.
        assert_eq!(room(657, &[(0, 8477), (1, 9235)]), Some(vec![(1, 9235)]));
        assert_eq!(room(9000, &[(0, 8477), (1, 9235)]), Some(vec![(1, 9235), (0, 8477)]));
        assert_eq!(room(657, &[]), None);
    }
}
