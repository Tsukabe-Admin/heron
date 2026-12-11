//! Throttled, unfocused-paused live terminal capture scheduler for the Monitor Wall.
//!
//! Keeps parked idle CPU near ~0.5–1% by:
//! 1. Pausing completely whenever the window is unfocused, not on the Agents tab, or covered by
//!    Studio / History / Settings (`is_polling` returns `false`, so no timer subscription runs).
//! 2. Capping captures to the top `VISIBLE_LIMIT` visible Tern panes on the Agents tab.
//! 3. Running at most one `tern capture` subprocess in flight at a time (`MAX_IN_FLIGHT = 1`),
//!    round-robin paced across panes with per-pane throttling (`ACTIVE_INTERVAL` / `IDLE_INTERVAL`),
//!    and skipping quiet panes whose `last_output` timestamp has not moved since the last capture.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Maximum number of visible Tern panes captured on the Monitor Wall (4×2 = 8 at 1280×800).
pub const VISIBLE_LIMIT: usize = 8;
/// Number of sanitized tail lines kept per Tern pane.
pub const CAPTURE_LINES: usize = 6;
/// Minimum interval between captures of the same active pane.
pub const ACTIVE_INTERVAL: Duration = Duration::from_secs(3);
/// Minimum interval between captures of the same quiet pane when its output stamp changes.
pub const IDLE_INTERVAL: Duration = Duration::from_secs(15);
/// Gentle scheduler cadence while the Monitor Wall is focused (ms).
pub const TICK_MS: u64 = 1500;

/// One candidate Tern pane visible on the Agents tab of the Monitor Wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneTarget {
    pub pane: u64,
    pub active: bool,
    pub last_output: Option<u64>,
}

#[derive(Clone, Debug)]
struct PaneEntry {
    lines: Vec<String>,
    captured_at: Instant,
    last_output_seen: Option<u64>,
}

/// Per-pane live capture cache and throttling scheduler.
#[derive(Default, Debug)]
pub struct WallFeed {
    entries: HashMap<u64, PaneEntry>,
    in_flight: Option<u64>,
    cursor: usize,
}

impl WallFeed {
    /// Whether the periodic live-capture scheduler needs an active timer subscription.
    /// Returns `false` when unfocused, off the Agents wall, or when every visible candidate pane
    /// is quiet and already captured with an unchanged `last_output` — avoiding idle wakeups.
    pub fn is_polling(&self, focused: bool, on_agents_wall: bool, candidates: &[PaneTarget]) -> bool {
        if !focused || !on_agents_wall || candidates.is_empty() {
            return false;
        }
        let capped = &candidates[..candidates.len().min(VISIBLE_LIMIT)];
        capped.iter().any(|target| match self.entries.get(&target.pane) {
            None => true,
            Some(entry) => {
                target.active
                    || entry.last_output_seen.is_none()
                    || (target.last_output.is_some() && target.last_output != entry.last_output_seen)
            }
        })
    }

    /// Picks at most one due Tern pane to capture now, respecting unfocused pause, single-flight
    /// concurrency, `VISIBLE_LIMIT`, per-pane throttling, and unchanged `last_output` skipping.
    pub fn next_due(
        &mut self,
        now: Instant,
        focused: bool,
        on_agents_wall: bool,
        candidates: &[PaneTarget],
    ) -> Option<PaneTarget> {
        if !focused || !on_agents_wall || self.in_flight.is_some() || candidates.is_empty() {
            return None;
        }
        let capped = &candidates[..candidates.len().min(VISIBLE_LIMIT)];
        let len = capped.len();
        let start = self.cursor % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            let target = capped[idx];
            if self.is_due(now, target) {
                self.in_flight = Some(target.pane);
                self.cursor = (idx + 1) % len;
                return Some(target);
            }
        }
        None
    }

    fn is_due(&self, now: Instant, target: PaneTarget) -> bool {
        let Some(entry) = self.entries.get(&target.pane) else {
            return true;
        };
        let min_gap = if target.active { ACTIVE_INTERVAL } else { IDLE_INTERVAL };
        if now.saturating_duration_since(entry.captured_at) < min_gap {
            return false;
        }
        // Quiet pane whose `last_output` hasn't moved since our last successful capture: skip!
        if !target.active && target.last_output.is_some() && target.last_output == entry.last_output_seen {
            return false;
        }
        true
    }

    /// Records the result of a capture attempt.
    /// - If `is_live` is `false` (pane closed while in flight), clears `in_flight` without
    ///   resurrecting a dead cache entry.
    /// - On transient error (`lines == None`), backs off via `captured_at = now` while keeping
    ///   `last_output_seen` unchanged (or `None` if unseen), so quiet panes retry cleanly instead
    ///   of staying blank forever.
    pub fn finish(
        &mut self,
        pane: u64,
        now: Instant,
        last_output: Option<u64>,
        lines: Option<Vec<String>>,
        is_live: bool,
    ) {
        if self.in_flight == Some(pane) {
            self.in_flight = None;
        }
        if !is_live {
            return;
        }
        match (self.entries.get_mut(&pane), lines) {
            (Some(entry), Some(fresh)) => {
                entry.lines = fresh;
                entry.captured_at = now;
                entry.last_output_seen = last_output;
            }
            (Some(entry), None) => {
                entry.captured_at = now;
            }
            (None, Some(fresh)) => {
                self.entries.insert(
                    pane,
                    PaneEntry {
                        lines: fresh,
                        captured_at: now,
                        last_output_seen: last_output,
                    },
                );
            }
            (None, None) => {
                self.entries.insert(
                    pane,
                    PaneEntry {
                        lines: Vec::new(),
                        captured_at: now,
                        last_output_seen: None,
                    },
                );
            }
        }
    }

    /// Drops cached lines for closed Tern panes.
    pub fn prune(&mut self, live_panes: &[u64]) {
        self.entries.retain(|pane, _| live_panes.contains(pane));
        if let Some(pane) = self.in_flight
            && !live_panes.contains(&pane)
        {
            self.in_flight = None;
        }
    }

    /// Cached sanitized lines for `pane`, if non-empty.
    pub fn lines(&self, pane: u64) -> Option<&[String]> {
        self.entries
            .get(&pane)
            .map(|entry| entry.lines.as_slice())
            .filter(|lines| !lines.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(pane: u64, active: bool, last_output: Option<u64>) -> PaneTarget {
        PaneTarget {
            pane,
            active,
            last_output,
        }
    }

    #[test]
    fn unfocused_window_pauses_polling_and_resumes_on_focus() {
        let mut feed = WallFeed::default();
        let now = Instant::now();
        let panes = [target(10, true, Some(100)), target(11, false, Some(90))];

        assert!(!feed.is_polling(false, true, &panes));
        assert!(!feed.is_polling(true, false, &panes));
        assert!(!feed.is_polling(true, true, &[]));
        assert!(feed.is_polling(true, true, &panes));

        assert_eq!(feed.next_due(now, false, true, &panes), None);
        assert_eq!(feed.next_due(now, true, false, &panes), None);
        let picked = feed.next_due(now, true, true, &panes);
        assert_eq!(picked, Some(target(10, true, Some(100))));
    }

    #[test]
    fn enforces_single_flight_round_robin_throttling_and_unchanged_idle_skip() {
        let mut feed = WallFeed::default();
        let t0 = Instant::now();
        let panes = [target(1, true, Some(50)), target(2, false, Some(40))];

        assert_eq!(feed.next_due(t0, true, true, &panes), Some(panes[0]));
        assert_eq!(feed.next_due(t0, true, true, &panes), None);

        feed.finish(1, t0, Some(50), Some(vec!["cargo test".to_owned()]), true);
        assert_eq!(feed.lines(1), Some(&["cargo test".to_owned()][..]));

        assert_eq!(feed.next_due(t0, true, true, &panes), Some(panes[1]));
        feed.finish(2, t0, Some(40), Some(vec!["quiet".to_owned()]), true);

        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(feed.next_due(t1, true, true, &panes), None);

        let t2 = t0 + Duration::from_secs(4);
        assert_eq!(feed.next_due(t2, true, true, &panes), Some(panes[0]));
        feed.finish(1, t2, Some(51), Some(vec!["ok 560 passed".to_owned()]), true);

        assert!(!feed.is_polling(true, true, &[panes[1]]));
        let t3 = t0 + Duration::from_secs(20);
        assert_eq!(feed.next_due(t3, true, true, &[panes[1]]), None);

        let moved = target(2, false, Some(60));
        assert!(feed.is_polling(true, true, &[moved]));
        assert_eq!(feed.next_due(t3, true, true, &[moved]), Some(moved));
    }

    #[test]
    fn transient_first_error_retries_and_closed_panes_are_not_resurrected() {
        let mut feed = WallFeed::default();
        let t0 = Instant::now();
        let idle = [target(9, false, Some(77))];

        assert_eq!(feed.next_due(t0, true, true, &idle), Some(idle[0]));
        feed.finish(9, t0, Some(77), None, true);
        assert!(feed.is_polling(true, true, &idle));
        assert_eq!(feed.next_due(t0 + Duration::from_secs(5), true, true, &idle), None);
        assert_eq!(feed.next_due(t0 + IDLE_INTERVAL, true, true, &idle), Some(idle[0]));

        feed.prune(&[]);
        feed.finish(9, t0 + IDLE_INTERVAL, Some(77), Some(vec!["ghost".to_owned()]), false);
        assert!(feed.lines(9).is_none());
    }

    #[test]
    fn caps_captures_at_visible_limit_and_prunes_closed_panes() {
        let mut feed = WallFeed::default();
        let t0 = Instant::now();
        let panes: Vec<PaneTarget> = (1..=10).map(|p| target(p, true, Some(p))).collect();

        let mut picked = Vec::new();
        while let Some(next) = feed.next_due(t0, true, true, &panes) {
            picked.push(next.pane);
            feed.finish(
                next.pane,
                t0,
                next.last_output,
                Some(vec![format!("pane {}", next.pane)]),
                true,
            );
        }
        assert_eq!(picked, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(feed.lines(9).is_none());

        feed.prune(&[1, 3]);
        assert!(feed.lines(1).is_some());
        assert!(feed.lines(2).is_none());
    }
}
