//! A small summary of what Heron sees right now, written to `~/.local/state/heron/now.json`
//! for the Skua top bar (or any other reader) to watch without starting Heron every second.
//!
//! The window writes it whenever something changes (and at least every ten seconds while open).
//! When the window is closed, the one-minute sample timer writes it with `open: false`, reading
//! only the cards and the running agents so it stays fast.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use heron_core::asks::{Kind as AskKind, Question};
use serde::Serialize;

use crate::{
    accepted::Accepted,
    model::{Detail, Gauge, Meter, Sight},
    sight,
    sources::{
        antigravity, asks, gpu, omp,
        procs::{self, Procs},
        tern::{self, Pane},
        workers,
    },
    worker::{Phase, Report},
};

/// The turns of the writes this program makes: each takes the next.
static TURNS: AtomicU64 = AtomicU64::new(0);
/// The latest turn written to each file: an older one that ends after it is dropped.
static WRITTEN: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// Everything Skua's Heron pill shows, as JSON.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Now {
    /// When this snapshot was written, in seconds since 1970.
    pub at: u64,
    /// Whether Heron's window was open when this was written.
    pub open: bool,
    /// Whether anything counts as in use (the same sign as the light beside "Heron").
    pub in_use: bool,
    /// Running coding agents.
    pub agents: usize,
    /// Agents waiting on an answer to a question right now.
    pub asks: usize,
    /// Agents waiting for what you tell them next (not at work, no open question).
    pub waiting: usize,
    /// Active hardware or model warnings (card too hot, card memory >= 95%, model spilled and
    /// not accepted there).
    pub warnings: usize,
    /// Each graphics card's memory and warmth.
    pub cards: Vec<CardStatus>,
}

/// One graphics card in `Now`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct CardStatus {
    pub card: u32,
    pub used_mib: u64,
    pub total_mib: u64,
    pub celsius: Option<u32>,
    pub hot: bool,
    pub full: bool,
}

impl Now {
    /// What the window sees right now. A model the user accepted in the PC's memory is no
    /// warning: `accepted` says which.
    pub fn from_sight(sight: &Sight, accepted: &Accepted, in_use: bool, at: u64) -> Self {
        let mut agents = 0;
        let mut asks = 0;
        let mut waiting = 0;
        let mut spilled_warnings = 0;
        for item in &sight.items {
            match &item.detail {
                Detail::Agent { asks: open_asks, .. } if item.running => {
                    agents += 1;
                    if !open_asks.is_empty() {
                        asks += 1;
                    } else if !item.active && item.knows_waiting() {
                        waiting += 1;
                    }
                }
                Detail::Incus { asks: open_asks, .. } if !open_asks.is_empty() => {
                    asks += 1;
                }
                Detail::Model { runtime, loaded, .. } if item.running => {
                    spilled_warnings += loaded
                        .iter()
                        .filter_map(|model| accepted.spill(runtime, model))
                        .filter(|spill| spill.warns())
                        .count();
                }
                _ => {}
            }
        }
        let mut card_warnings = 0;
        let cards: Vec<CardStatus> = sight
            .meters
            .iter()
            .filter_map(|meter| {
                let Gauge::Card(card) = meter.gauge else {
                    return None;
                };
                let hot = meter.health.is_some_and(|health| health.warning(usize::MAX).is_some());
                let full = meter.almost_full().is_some();
                if hot || full {
                    card_warnings += 1;
                }
                Some(CardStatus {
                    card,
                    used_mib: meter.used_mib,
                    total_mib: meter.total_mib,
                    celsius: meter.health.and_then(|health| health.celsius),
                    hot,
                    full,
                })
            })
            .collect();
        Self {
            at,
            open: true,
            in_use,
            agents,
            asks,
            waiting,
            warnings: card_warnings + spilled_warnings,
            cards,
        }
    }

    /// A fast look taken by `heron --sample` when the window is closed: cards already read, plus
    /// the agents found from `/proc`, Tern, Antigravity and worker reports (no Docker or Incus calls).
    pub fn from_quick_look(cards_now: &[gpu::Now], at: u64) -> Self {
        let panes = tern::panes().unwrap_or_default();
        let processes = procs::Scanner::default().look();
        let antigravity_convs = if sight::antigravity_running(&processes) {
            antigravity::conversations(at).unwrap_or_default()
        } else {
            Vec::new()
        };
        let questions = asks::questions();
        let asking = |session_file: &str| {
            if antigravity::is_transcript(session_file) {
                antigravity::open_question(session_file).is_some()
            } else {
                omp::open_question(session_file).is_some()
            }
        };
        Self::quick(
            &workers::reports(),
            &panes,
            &processes,
            &antigravity_convs,
            asking,
            &questions,
            cards_now,
            at,
        )
    }

    /// `from_quick_look` from what was read, counting agents by the window's own rule: an agent
    /// Heron started that has not ended, a harness that runs in a terminal, and live Antigravity
    /// desktop conversations while Antigravity runs. `asking` says whether the session in a file
    /// waits on an answer.
    #[expect(clippy::too_many_arguments, reason = "testable snapshot inputs kept explicit")]
    fn quick(
        reports: &[Report],
        panes: &[Pane],
        processes: &Procs,
        antigravity_convs: &[antigravity::Conversation],
        asking: impl Fn(&str) -> bool,
        questions: &[Question],
        cards_now: &[gpu::Now],
        at: u64,
    ) -> Self {
        let mut agents = 0;
        let mut asks = 0;
        let mut waiting = 0;
        let mut in_use = false;
        let mut counted = HashSet::new();
        let mut matched = vec![false; questions.len()];
        for report in reports.iter().filter(|report| report.phase != Phase::Ended) {
            agents += 1;
            counted.extend(report.pid);
            let pid = report.pid.unwrap_or(0);
            let mut has_rule_ask = false;
            // A question makes one agent ask, as in the window: the first it matches.
            for (index, question) in questions.iter().enumerate() {
                if !matched[index] && matches_agent(question, pid, None) {
                    matched[index] = true;
                    has_rule_ask = true;
                }
            }
            if !report.asks.is_empty() || has_rule_ask {
                asks += 1;
            } else if report.phase == Phase::Waiting {
                waiting += 1;
            } else {
                in_use = true;
            }
        }
        let terminal_agents = processes
            .all()
            .filter(|proc| sight::is_agent(proc) && !counted.contains(&proc.pid));
        for proc in terminal_agents {
            agents += 1;
            // Only one in a Tern pane is known to wait for you; another's quiet says nothing.
            let pane = processes
                .about(proc.pid)
                .pane
                .and_then(|id| panes.iter().find(|pane| pane.id == id));
            let pane_id = pane.map(|pane| pane.id);
            let mut has_rule_ask = false;
            for (index, question) in questions.iter().enumerate() {
                if !matched[index] && matches_agent(question, proc.pid, pane_id) {
                    matched[index] = true;
                    has_rule_ask = true;
                }
            }
            let Some(pane) = pane else {
                if has_rule_ask {
                    asks += 1;
                }
                continue;
            };
            if pane.session_file.as_deref().is_some_and(&asking) || has_rule_ask {
                asks += 1;
            } else if pane.working {
                in_use = true;
            } else {
                waiting += 1;
            }
        }
        if sight::antigravity_running(processes) {
            for conv in antigravity_convs {
                agents += 1;
                if conv.session_file.as_deref().is_some_and(&asking) {
                    asks += 1;
                } else if conv.active {
                    in_use = true;
                } else {
                    waiting += 1;
                }
            }
        }
        let mut site_envs: HashSet<Option<&str>> = HashSet::new();
        for (index, question) in questions.iter().enumerate() {
            if matched[index] {
                continue;
            }
            match question.about.kind {
                AskKind::Site => {
                    if site_envs.insert(question.about.env_id.as_deref()) {
                        asks += 1;
                    }
                }
                AskKind::Tool => {
                    asks += 1;
                }
            }
        }
        let mut warnings = 0;
        let cards: Vec<CardStatus> = cards_now
            .iter()
            .map(|card| {
                let hot = card.health.warning(usize::MAX).is_some();
                let full = card.total_mib > 0 && (card.used_mib * 100) / card.total_mib >= Meter::FULL_PERCENT;
                if hot || full {
                    warnings += 1;
                }
                CardStatus {
                    card: card.index,
                    used_mib: card.used_mib,
                    total_mib: card.total_mib,
                    celsius: card.health.celsius,
                    hot,
                    full,
                }
            })
            .collect();
        Self {
            at,
            open: false,
            in_use,
            agents,
            asks,
            waiting,
            warnings,
            cards,
        }
    }

    /// Everything except the timestamp: used to avoid rewriting the file when nothing changed.
    pub fn same_body(&self, other: &Self) -> bool {
        self.open == other.open
            && self.in_use == other.in_use
            && self.agents == other.agents
            && self.asks == other.asks
            && self.waiting == other.waiting
            && self.warnings == other.warnings
            && self.cards == other.cards
    }
}

fn matches_agent(question: &Question, pid: u32, pane: Option<u64>) -> bool {
    if question.about.kind != AskKind::Tool {
        return false;
    }
    let Some(agent) = &question.agent else {
        return false;
    };
    let by_pane = pane.is_some() && agent.tern_pane.as_deref().and_then(|value| value.parse::<u64>().ok()) == pane;
    by_pane
        || (pid != 0
            && agent
                .ancestors
                .split(',')
                .filter_map(|entry| entry.split_once(':')?.0.parse::<u32>().ok())
                .any(|ancestor| ancestor == pid))
}

/// Where Heron writes its live summary: `~/.local/state/heron/now.json`.
pub fn path() -> Option<PathBuf> {
    Some(heron_core::state_dir().ok()?.join("now.json"))
}

/// The turn of a write about to be handed to another thread: take it when the summary is made.
pub fn turn() -> u64 {
    TURNS.fetch_add(1, Ordering::Relaxed) + 1
}

/// The file `turn` writes into before it takes `file`'s place: one of its own, so that writes
/// that overlap never mix.
fn fresh(file: &Path, turn: u64) -> PathBuf {
    file.with_extension(format!("{}.{turn}.new", std::process::id()))
}

/// Writes `now` atomically to `file` (mode 600, folder 700), unless a later `turn` has been
/// written already: writes made on threads of their own may end out of order.
pub fn write(file: &Path, now: &Now, turn: u64) -> std::io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
        let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
    }
    let json = serde_json::to_vec(now).map_err(std::io::Error::other)?;
    let fresh = fresh(file, turn);
    let mut handle = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&fresh)?;
    if let Err(error) = handle.write_all(&json).and_then(|()| handle.write_all(b"\n")) {
        drop(handle);
        let _ = fs::remove_file(&fresh);
        return Err(error);
    }
    drop(handle);
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let latest = written.entry(file.to_path_buf()).or_default();
    if turn < *latest {
        return fs::remove_file(&fresh);
    }
    if let Err(error) = fs::rename(&fresh, file) {
        let _ = fs::remove_file(&fresh);
        return Err(error);
    }
    *latest = turn;
    Ok(())
}

/// Writes `Now::from_quick_look` to the real state file; errors are ignored because this is
/// only a hint for the top bar.
pub fn write_from_sample(cards: &[gpu::Now]) {
    let Some(file) = path() else { return };
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let _ = write(&file, &Now::from_quick_look(cards, at), turn());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Ask, Health, Isolation, Item, Kind, Loaded, Prompt, Source, Uses, Worker};

    #[test]
    fn a_status_summary_counts_agents_questions_waiting_and_warnings() {
        let mut card0 = Meter::new(Gauge::Card(0), "RTX 2080 Ti", 10_800, 11_264);
        card0.health = Some(Health {
            celsius: Some(87),
            ..Health::default()
        });
        let asking = Item {
            id: "worker:a1".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "One".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "asks".to_owned(),
            active: false,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 1,
                folder: None,
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: vec![Ask {
                    id: Some("q1".to_owned()),
                    at: 100,
                    prompt: Prompt::Confirm {
                        title: "Go?".to_owned(),
                        message: String::new(),
                    },
                }],
                worker: Some(Worker {
                    id: "a1".to_owned(),
                    model: None,
                    task: "t".to_owned(),
                    said: None,
                    ended: None,
                }),
            },
            ending: None,
        };
        let mut waiting = asking.clone();
        waiting.id = "worker:a2".to_owned();
        if let Detail::Agent { asks, .. } = &mut waiting.detail {
            asks.clear();
        }
        let ollama = Item {
            id: "model:ollama".to_owned(),
            source: Source::Process,
            kind: Kind::Model,
            isolation: Isolation::Process,
            name: "Ollama".to_owned(),
            running: true,
            started_by: "systemd".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "running".to_owned(),
            active: false,
            since: None,
            detail: Detail::Model {
                runtime: "ollama".to_owned(),
                pid: 10,
                loaded: vec![
                    Loaded {
                        name: "qwen".to_owned(),
                        in_ram_percent: Some(40),
                        ..Loaded::default()
                    },
                    Loaded {
                        name: "bge-m3".to_owned(),
                        in_ram_percent: Some(93),
                        ..Loaded::default()
                    },
                ],
            },
            ending: None,
        };
        let sight = Sight {
            items: vec![asking, waiting, ollama],
            meters: vec![Meter::new(Gauge::Ram, "RAM", 8000, 32000), card0],
            ..Sight::default()
        };
        // A hot and full card, and two spilled models.
        let mut accepted = Accepted::default();
        let now = Now::from_sight(&sight, &accepted, false, 1234);
        assert_eq!((now.agents, now.asks, now.waiting, now.warnings), (2, 1, 1, 3));
        // One of them accepted: it is still in the PC's memory, and counts no longer. The
        // other still does.
        accepted.accept("ollama", "bge-m3", 93).unwrap();
        let now = Now::from_sight(&sight, &accepted, false, 1234);
        assert_eq!((now.agents, now.asks, now.waiting, now.warnings), (2, 1, 1, 2));
        // Accepted when far less of it was there: it counts again.
        accepted.accept("ollama", "bge-m3", 20).unwrap();
        assert_eq!(Now::from_sight(&sight, &accepted, false, 1234).warnings, 3);
        accepted.accept("ollama", "bge-m3", 93).unwrap();
        accepted.accept("ollama", "qwen", 40).unwrap();
        assert_eq!(Now::from_sight(&sight, &accepted, false, 1234).warnings, 1);
        accepted.warn_again("ollama", "qwen").unwrap();
        let now = Now::from_sight(&sight, &accepted, false, 1234);
        assert_eq!(now.warnings, 2);
        assert_eq!(now.cards.len(), 1);
        assert!(now.cards[0].hot && now.cards[0].full);

        let dir = heron_core::test_tmp().join(format!("heron-status-test-{}", std::process::id()));
        let file = dir.join("now.json");
        write(&file, &now, turn()).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(r#""asks":1"#) && text.contains(r#""warnings":2"#));
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    /// With the window closed, agents are counted as the window counts them: an `opencode
    /// serve` without a terminal is none, an `omp` in a terminal outside Tern is one, and a pane
    /// whose agent has gone is none.
    #[test]
    fn the_quick_look_counts_agents_as_the_window_does() {
        use crate::{harness::Harness, sources::procs::About};
        let in_pane = |pane| About {
            pane: Some(pane),
            ..About::default()
        };
        let processes = Procs::told(vec![
            (10, 1, "opencode", false, About::default()),
            (20, 1, "omp", true, in_pane(7)),
            (30, 1, "claude", true, About::default()),
            (40, 1, "omp", false, About::default()),
            (50, 1, "omp", true, in_pane(8)),
            (60, 1, "omp", true, About::default()),
        ]);
        let pane = |id, file: &str, working| Pane {
            id,
            tab: None,
            title: String::new(),
            folder: String::new(),
            session_file: Some(file.to_owned()),
            working,
            last_output: 0,
        };
        let panes = [
            pane(7, "/s/works.jsonl", true),
            pane(8, "/s/asks.jsonl", false),
            pane(9, "/s/gone.jsonl", false),
        ];
        let worker = Report {
            id: "ab12".to_owned(),
            keeper: 2,
            pid: Some(40),
            folder: "/w".to_owned(),
            task: "t".to_owned(),
            harness: Harness::Omp,
            model: None,
            started_at: 1,
            session_file: Some("/s/worker.jsonl".to_owned()),
            phase: Phase::Waiting,
            since: 1,
            asks: Vec::new(),
            said: None,
            ended: None,
        };
        let now = Now::quick(
            &[worker],
            &panes,
            &processes,
            &[],
            |file| file == "/s/asks.jsonl",
            &[],
            &[],
            9,
        );
        assert_eq!(
            (now.agents, now.asks, now.waiting, now.in_use),
            (5, 1, 1, true),
            "{now:?}"
        );
    }

    #[test]
    fn from_sight_and_quick_count_incus_and_pending_rule_asks() {
        use crate::{
            model::{Ask, Choice, Limits, Prompt},
            sources::procs::About,
        };
        let rule_ask = Ask {
            id: Some("q-1".to_owned()),
            at: 100,
            prompt: Prompt::Rule {
                socket: "proxy.sock".to_owned(),
                title: "Allow pypi.org?".to_owned(),
                detail: String::new(),
                choices: vec![Choice {
                    key: "deny".to_owned(),
                    label: "Deny".to_owned(),
                }],
                note: false,
                gives_up_at: None,
                tries: Some(1),
                last_tried_at: None,
            },
        };
        let sandbox = Item {
            id: "incus:ai-sandbox/debian-13-a1".to_owned(),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: "debian-13-a1".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "running".to_owned(),
            active: false,
            since: None,
            detail: Detail::Incus {
                project: "ai-sandbox".to_owned(),
                template: Some("debian-13".to_owned()),
                task: None,
                expires_at: None,
                snapshots: Vec::new(),
                limits: Limits::default(),
                asks: vec![rule_ask],
            },
            ending: None,
        };
        let from_sight = Now::from_sight(
            &Sight {
                items: vec![sandbox],
                ..Sight::default()
            },
            &Accepted::default(),
            false,
            10,
        );
        assert_eq!(from_sight.asks, 1);

        let q = |id: &str, kind: AskKind, env_id: Option<&str>, pane: Option<&str>, ancestors: &str| -> Question {
            serde_json::from_value(serde_json::json!({
                "v": 1,
                "id": id,
                "asked_at": 100,
                "gives_up_at": null,
                "asker": {"pid": 1, "started": 1, "socket": "s.sock"},
                "about": {"kind": match kind { AskKind::Site => "site", AskKind::Tool => "tool" }, "rule": "r", "env_id": env_id},
                "agent": {"ancestors": ancestors, "tern_pane": pane, "client": "omp"},
                "title": "t",
                "detail": "d",
                "choices": [{"key": "deny", "label": "Deny"}],
                "note": false
            }))
            .unwrap()
        };
        let processes = Procs::told(vec![(
            50,
            1,
            "omp",
            true,
            About {
                pane: Some(8),
                ..About::default()
            },
        )]);
        let panes = [Pane {
            id: 8,
            tab: None,
            title: String::new(),
            folder: String::new(),
            session_file: Some("/s/asks.jsonl".to_owned()),
            working: false,
            last_output: 0,
        }];
        let questions = [
            // Deduplicated with omp::open_question on pane 8.
            q("q-1", AskKind::Tool, None, Some("8"), "50:omp"),
            // Unmatched tool ask (e.g. non-harness caller).
            q("q-2", AskKind::Tool, None, None, "999:node"),
            // Two site asks in the same sandbox collapse to one asking sandbox.
            q("q-3", AskKind::Site, Some("debian-13-a1"), None, ""),
            q("q-4", AskKind::Site, Some("debian-13-a1"), None, ""),
            // Another sandbox's site ask counts separately.
            q("q-5", AskKind::Site, Some("debian-13-b2"), None, ""),
        ];
        let quick = Now::quick(
            &[],
            &panes,
            &processes,
            &[],
            |file| file == "/s/asks.jsonl",
            &questions,
            &[],
            9,
        );
        assert_eq!((quick.agents, quick.asks, quick.waiting), (1, 4, 0));

        // An agent started by another in the same pane: one question, asked by one of them.
        let in_pane_9 = || About {
            pane: Some(9),
            ..About::default()
        };
        let nested = Procs::told(vec![
            (60, 1, "omp", true, in_pane_9()),
            (61, 60, "omp", true, in_pane_9()),
        ]);
        let pane_9 = [Pane {
            id: 9,
            tab: None,
            title: String::new(),
            folder: String::new(),
            session_file: None,
            working: true,
            last_output: 0,
        }];
        let one = [q("q-6", AskKind::Tool, None, Some("9"), "61:omp,60:omp")];
        let quick = Now::quick(&[], &pane_9, &nested, &[], |_| false, &one, &[], 9);
        assert_eq!((quick.agents, quick.asks, quick.in_use), (2, 1, true));
    }

    #[test]
    fn antigravity_desktop_conversations_count_only_while_app_runs() {
        use crate::sources::{antigravity::Conversation, procs::About};

        let convs = vec![
            Conversation {
                id: "c1".to_owned(),
                title: "Working".to_owned(),
                folder: Some("/home/u/heron".to_owned()),
                session_file: Some("/a/c1/.system_generated/logs/transcript.jsonl".to_owned()),
                active: true,
                last_modified: 100,
            },
            Conversation {
                id: "c2".to_owned(),
                title: "Waiting".to_owned(),
                folder: Some("/home/u/heron".to_owned()),
                session_file: Some("/a/c2/.system_generated/logs/transcript.jsonl".to_owned()),
                active: false,
                last_modified: 90,
            },
            Conversation {
                id: "c3".to_owned(),
                title: "Asking".to_owned(),
                folder: Some("/home/u/heron".to_owned()),
                session_file: Some("/a/c3/.system_generated/logs/transcript.jsonl".to_owned()),
                active: true,
                last_modified: 95,
            },
        ];

        // App not running: conversations are ignored.
        let idle_procs = Procs::told(vec![]);
        let off = Now::quick(&[], &[], &idle_procs, &convs, |_| false, &[], &[], 100);
        assert_eq!((off.agents, off.asks, off.waiting, off.in_use), (0, 0, 0, false));

        // App running: one active (in_use), one waiting, one asking.
        let running_procs = Procs::told(vec![(400, 1, "antigravity", false, About::default())]);
        let on = Now::quick(
            &[],
            &[],
            &running_procs,
            &convs,
            |file| file.contains("/c3/"),
            &[],
            &[],
            100,
        );
        assert_eq!((on.agents, on.asks, on.waiting, on.in_use), (3, 1, 1, true));
    }

    #[test]
    fn write_cleans_up_temp_file_when_rename_fails() {
        let dir = heron_core::test_tmp().join(format!("heron-status-cleanup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("now.json");
        // Making target a directory guarantees fs::rename(&fresh, &target) fails.
        fs::create_dir_all(&target).unwrap();
        let now = Now {
            at: 1,
            open: true,
            in_use: false,
            agents: 0,
            asks: 0,
            waiting: 0,
            warnings: 0,
            cards: Vec::new(),
        };
        assert!(write(&target, &now, turn()).is_err());
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(left, ["now.json"]);
    }

    /// Two writes from one window never share a file, and the older of two that end out of
    /// order is dropped.
    #[test]
    fn a_write_that_ends_after_a_newer_one_is_dropped() {
        let dir = heron_core::test_tmp().join(format!("heron-status-order-{}", std::process::id()));
        let file = dir.join("now.json");
        let (older, newer) = (turn(), turn());
        assert_ne!(fresh(&file, older), fresh(&file, newer));
        let at = |at| Now {
            at,
            open: true,
            in_use: false,
            agents: 0,
            asks: 0,
            waiting: 0,
            warnings: 0,
            cards: Vec::new(),
        };
        write(&file, &at(2), newer).unwrap();
        write(&file, &at(1), older).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(text.contains(r#""at":2"#), "{text}");
        assert_eq!(left, ["now.json"]);
    }
}
