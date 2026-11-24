//! A small summary of what Heron sees right now, written to `~/.local/state/heron/now.json`
//! for the Skua top bar (or any other reader) to watch without starting Heron every second.
//!
//! The window writes it whenever something changes (and at least every ten seconds while open).
//! When the window is closed, the one-minute sample timer writes it with `open: false`, reading
//! only the cards and the running agents so it stays fast.

use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::{
    model::{Detail, Gauge, Meter, Sight},
    sources::{gpu, procs, tern, workers},
};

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
    /// Active hardware or model warnings (card too hot, card memory >= 95%, model spilled).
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
    /// What the window sees right now.
    pub fn from_sight(sight: &Sight, in_use: bool, at: u64) -> Self {
        let mut agents = 0;
        let mut asks = 0;
        let mut waiting = 0;
        let mut spilled_warnings = 0;
        for item in &sight.items {
            match &item.detail {
                Detail::Agent {
                    asks: open_asks,
                    worker,
                    pane,
                    ..
                } if item.running => {
                    agents += 1;
                    if !open_asks.is_empty() {
                        asks += 1;
                    } else if !item.active && (worker.is_some() || pane.is_some()) {
                        waiting += 1;
                    }
                }
                Detail::Model { loaded, .. } if item.running => {
                    spilled_warnings += loaded.iter().filter(|model| model.spilled().is_some()).count();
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
    /// the agents found from `/proc`, Tern and worker reports (no Docker or Incus calls).
    pub fn from_quick_look(cards_now: &[gpu::Now], at: u64) -> Self {
        let reports = workers::reports();
        let panes = tern::panes().unwrap_or_default();
        let processes = procs::Scanner::default().look();
        let mut agents = 0;
        let mut asks = 0;
        let mut waiting = 0;
        let mut in_use = false;
        let mut seen_pids = std::collections::HashSet::new();
        let mut seen_files = std::collections::HashSet::new();
        for report in &reports {
            if report.phase == crate::worker::Phase::Ended {
                continue;
            }
            agents += 1;
            if let Some(pid) = report.omp {
                seen_pids.insert(pid);
            }
            if let Some(file) = &report.session_file {
                seen_files.insert(file.clone());
            }
            if !report.asks.is_empty() {
                asks += 1;
            } else if report.phase == crate::worker::Phase::Waiting {
                waiting += 1;
            } else {
                in_use = true;
            }
        }
        for pane in &panes {
            let Some(file) = pane.session_file.as_deref() else {
                continue;
            };
            if !seen_files.insert(file.to_owned()) {
                continue;
            }
            agents += 1;
            if crate::sources::omp::open_question(file).is_some() {
                asks += 1;
            } else if pane.working {
                in_use = true;
            } else {
                waiting += 1;
            }
        }
        for proc in processes.all() {
            if seen_pids.contains(&proc.pid) {
                continue;
            }
            if matches!(proc.name.as_str(), "claude" | "codex" | "opencode") {
                agents += 1;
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

/// Where Heron writes its live summary: `~/.local/state/heron/now.json`.
pub fn path() -> Option<PathBuf> {
    Some(heron_core::state_dir().ok()?.join("now.json"))
}

/// Writes `now` atomically to `file` (mode 600, folder 700).
pub fn write(file: &Path, now: &Now) -> std::io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
        let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
    }
    let json = serde_json::to_vec(now).map_err(std::io::Error::other)?;
    let fresh = file.with_extension(format!("{}.new", std::process::id()));
    let mut handle = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&fresh)?;
    handle.write_all(&json)?;
    handle.write_all(b"\n")?;
    drop(handle);
    fs::rename(&fresh, file)
}

/// Writes `Now::from_quick_look` to the real state file; errors are ignored because this is
/// only a hint for the top bar.
pub fn write_from_sample(cards: &[gpu::Now]) {
    let Some(file) = path() else { return };
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let _ = write(&file, &Now::from_quick_look(cards, at));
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
                loaded: vec![Loaded {
                    name: "qwen".to_owned(),
                    in_ram_percent: Some(40),
                    ..Loaded::default()
                }],
            },
            ending: None,
        };
        let sight = Sight {
            items: vec![asking, waiting, ollama],
            meters: vec![Meter::new(Gauge::Ram, "RAM", 8000, 32000), card0],
            ..Sight::default()
        };
        let now = Now::from_sight(&sight, false, 1234);
        assert_eq!((now.agents, now.asks, now.waiting, now.warnings), (2, 1, 1, 2));
        assert_eq!(now.cards.len(), 1);
        assert!(now.cards[0].hot && now.cards[0].full);

        let dir = std::env::temp_dir().join(format!("heron-status-test-{}", std::process::id()));
        let file = dir.join("now.json");
        write(&file, &now).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(r#""asks":1"#) && text.contains(r#""warnings":2"#));
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }
}
