//! User settings and the Day & Night sync system.
//!
//! Heron can switch automatically between Light grey (Day) and Dark (Night) by the local clock
//! or by following the desktop's light/dark preference, for either the whole window or Heron
//! Studio alone. Turning sync off — or picking Day/Night manually — stops automatic switching
//! immediately while remembering the user's schedule and source so one click resumes it.
//!
//! Persisted atomically in `~/.config/heron/settings` as simple `key=value` lines (matching
//! `~/.config/heron/studio`). Default instances constructed without `load()` or `at()` keep
//! changes in memory only so tests never touch the user's config folder.

use std::{
    fs, io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{folds, look, look::Mode};

/// Default Day start: 07:00 (minutes since local midnight).
pub const DEFAULT_DAY_START: u16 = 7 * 60;
/// Default Night start: 19:00 (minutes since local midnight).
pub const DEFAULT_NIGHT_START: u16 = 19 * 60;
/// Step size for the schedule buttons in Settings (30 minutes).
pub const STEP_MINUTES: i16 = 30;
const MINUTES_PER_DAY: u16 = 24 * 60;

/// How Day & Night sync chooses between Light grey (Day) and Dark (Night).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SyncSource {
    /// Switch by local time of day (`day_start`..`night_start` is Day, rest is Night).
    #[default]
    Clock,
    /// Follow the desktop's `org.freedesktop.appearance` `color-scheme` portal setting.
    Desktop,
}

impl SyncSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Clock => "Time of day",
            Self::Desktop => "Desktop",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Desktop => "desktop",
        }
    }

    fn from_key(raw: &str) -> Option<Self> {
        match raw.trim() {
            "clock" => Some(Self::Clock),
            "desktop" => Some(Self::Desktop),
            _ => None,
        }
    }
}

/// Which surface(s) Day & Night sync drives.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SyncScope {
    /// Whole Heron window: wall, side views and Heron Studio switch together.
    #[default]
    Window,
    /// Heron Studio only: the wall keeps its manual Light grey / Dark pick.
    Studio,
}

impl SyncScope {
    pub const ALL: [Self; 2] = [Self::Window, Self::Studio];

    pub fn label(self) -> &'static str {
        match self {
            Self::Window => "Whole window",
            Self::Studio => "Studio only",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Studio => "studio",
        }
    }

    fn from_key(raw: &str) -> Option<Self> {
        match raw.trim() {
            "window" => Some(Self::Window),
            "studio" => Some(Self::Studio),
            _ => None,
        }
    }
}

/// User actions originating from the Settings view or quick Auto toggles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Flip Day & Night sync on or off without losing the chosen source/schedule.
    ToggleSync,
    /// Explicitly stop (`false`) or start (`true`) Day & Night sync.
    SetEnabled(bool),
    /// Switch between `Time of day` and `Follow desktop theme`, enabling sync.
    SetSource(SyncSource),
    /// Choose whether sync drives the whole window or Heron Studio only.
    SetScope(SyncScope),
    /// Move Day start time by `delta` minutes (wrapping 00:00..23:30, never colliding with Night).
    StepDay(i16),
    /// Move Night start time by `delta` minutes (wrapping 00:00..23:30, never colliding with Day).
    StepNight(i16),
}

/// Day & Night sync configuration held on `App`.
#[derive(Clone, Debug)]
pub struct DayNight {
    /// Whether automatic Day/Night switching is currently running.
    pub enabled: bool,
    /// Which automatic source to use when `enabled` is true (remembered even when stopped).
    pub source: SyncSource,
    /// Whole window vs. Studio only.
    pub scope: SyncScope,
    /// Local minutes since midnight (`0..1440`) when Day begins.
    pub day_start: u16,
    /// Local minutes since midnight (`0..1440`) when Night begins.
    pub night_start: u16,
    /// Manual Studio lighting override used only when `scope == SyncScope::Studio` and sync is stopped.
    pub studio_manual: Option<Mode>,
    /// Persistence path (`~/.config/heron/settings`); `None` keeps changes in memory (tests).
    file: Option<PathBuf>,
}

impl Default for DayNight {
    fn default() -> Self {
        Self {
            enabled: false,
            source: SyncSource::Clock,
            scope: SyncScope::Window,
            day_start: DEFAULT_DAY_START,
            night_start: DEFAULT_NIGHT_START,
            studio_manual: None,
            file: None,
        }
    }
}

impl DayNight {
    /// Loads saved Day & Night sync settings from `~/.config/heron/settings`.
    pub fn load() -> Self {
        look::config_dir().map_or_else(Self::default, |folder| Self::at(folder.join("settings")))
    }

    /// Loads settings from `file` (which need not exist yet) and remembers that path for saving.
    pub fn at(file: PathBuf) -> Self {
        let mut settings = Self::default();
        settings.apply_config(&fs::read_to_string(&file).unwrap_or_default());
        settings.file = Some(file);
        settings
    }

    fn apply_config(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "day_night_sync" => self.enabled = value.trim() == "true",
                "sync_source" => {
                    if let Some(source) = SyncSource::from_key(value) {
                        self.source = source;
                    }
                }
                "sync_scope" => {
                    if let Some(scope) = SyncScope::from_key(value) {
                        self.scope = scope;
                    }
                }
                "day_start" => {
                    if let Some(mins) = parse_hhmm(value) {
                        self.day_start = mins;
                    }
                }
                "night_start" => {
                    if let Some(mins) = parse_hhmm(value) {
                        self.night_start = mins;
                    }
                }
                "studio_manual" => {
                    self.studio_manual = match value.trim() {
                        "day" | "light grey" => Some(Mode::LightGrey),
                        "night" | "dark" => Some(Mode::Dark),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        // Guard against a hand-edited file with identical day and night times.
        if self.day_start == self.night_start {
            self.day_start = DEFAULT_DAY_START;
            self.night_start = DEFAULT_NIGHT_START;
        }
    }

    /// Persists the settings atomically if backed by a file.
    pub fn save(&self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let studio_manual = match self.studio_manual {
            Some(Mode::LightGrey) => "day",
            Some(Mode::Dark) => "night",
            None => "",
        };
        let body = format!(
            "day_night_sync={}\nsync_source={}\nsync_scope={}\nday_start={}\nnight_start={}\nstudio_manual={}\n",
            self.enabled,
            self.source.key(),
            self.scope.key(),
            format_minutes(self.day_start),
            format_minutes(self.night_start),
            studio_manual,
        );
        folds::write_whole(file, &body)
    }

    /// Whether the clock timer subscription should run.
    pub fn is_clock_sync(&self) -> bool {
        self.enabled && self.source == SyncSource::Clock
    }

    /// Whether the desktop portal watch should run.
    pub fn is_desktop_sync(&self) -> bool {
        self.enabled && self.source == SyncSource::Desktop
    }

    /// Mode for a given local minute of day (`0..1440`) under the configured schedule.
    /// Supports both daytime spans (`07:00..19:00`) and overnight spans (`22:00..06:00`).
    pub fn clock_mode_at(&self, now_min: u16) -> Mode {
        let now = now_min % MINUTES_PER_DAY;
        let is_day = if self.day_start < self.night_start {
            now >= self.day_start && now < self.night_start
        } else if self.day_start > self.night_start {
            now >= self.day_start || now < self.night_start
        } else {
            true
        };
        if is_day { Mode::LightGrey } else { Mode::Dark }
    }

    /// Resolves the synced Day/Night mode given local minutes and the latest desktop portal answer.
    /// Falls back to `fallback` when following the desktop and it states no preference.
    pub fn synced_mode(&self, now_min: u16, desktop: Option<Mode>, fallback: Mode) -> Mode {
        match self.source {
            SyncSource::Clock => self.clock_mode_at(now_min),
            SyncSource::Desktop => desktop.unwrap_or(fallback),
        }
    }

    /// Resolves the initial window `Mode` at startup without flashing the wrong palette.
    pub fn initial_window_mode(&self, saved_or_desktop: Mode, now_min: u16, desktop: Option<Mode>) -> Mode {
        if self.enabled && self.scope == SyncScope::Window {
            self.synced_mode(now_min, desktop, saved_or_desktop)
        } else {
            saved_or_desktop
        }
    }

    /// Resolves the lighting `Mode` Heron Studio should render right now.
    pub fn studio_mode(&self, window_mode: Mode, now_min: u16, desktop: Option<Mode>) -> Mode {
        match self.scope {
            SyncScope::Window => window_mode,
            SyncScope::Studio => {
                if self.enabled {
                    self.synced_mode(now_min, desktop, window_mode)
                } else {
                    self.studio_manual.unwrap_or(window_mode)
                }
            }
        }
    }

    /// Moves `day_start` by `delta` minutes, wrapping around 24h and never landing on `night_start`.
    pub fn step_day(&mut self, delta: i16) {
        self.day_start = step_avoiding(self.day_start, delta, self.night_start);
    }

    /// Moves `night_start` by `delta` minutes, wrapping around 24h and never landing on `day_start`.
    pub fn step_night(&mut self, delta: i16) {
        self.night_start = step_avoiding(self.night_start, delta, self.day_start);
    }

    /// Plain-language status line shown at the top of the Day & Night sync section in Settings.
    pub fn status_line(&self, window_mode: Mode, now_min: u16, desktop: Option<Mode>) -> String {
        if !self.enabled {
            return match self.scope {
                SyncScope::Window => format!("Sync is stopped · staying on {}.", mode_words(window_mode)),
                SyncScope::Studio => {
                    let studio = self.studio_manual.unwrap_or(window_mode);
                    format!(
                        "Sync is stopped · wall on {}, Studio on {}.",
                        mode_words(window_mode),
                        day_night_words(studio)
                    )
                }
            };
        }
        match self.source {
            SyncSource::Clock => {
                let active = self.clock_mode_at(now_min);
                let (now_label, next_label, next_at) = match active {
                    Mode::LightGrey => ("Day", "Night", self.night_start),
                    Mode::Dark => ("Night", "Day", self.day_start),
                };
                format!(
                    "Local time {} · {now_label} now · switches to {next_label} at {}.",
                    format_minutes(now_min),
                    format_minutes(next_at)
                )
            }
            SyncSource::Desktop => match desktop {
                Some(pref) => format!("Following desktop · desktop prefers {}.", mode_words(pref)),
                None => format!(
                    "Following desktop · desktop states no preference (using {}).",
                    mode_words(window_mode)
                ),
            },
        }
    }
}

fn step_avoiding(current: u16, delta: i16, avoid: u16) -> u16 {
    if delta == 0 {
        return current;
    }
    let step = |value: u16| (i32::from(value) + i32::from(delta)).rem_euclid(i32::from(MINUTES_PER_DAY)) as u16;
    let next = step(current);
    if next == avoid { step(next) } else { next }
}

/// Minutes since local midnight (`0..1440`) for `time`, using the PC's local time zone.
pub fn local_minutes(time: SystemTime) -> u16 {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let t: libc::time_t = secs;
    // SAFETY: an all-zero `libc::tm` is valid and `localtime_r` writes only into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    let hour = tm.tm_hour.clamp(0, 23) as u16;
    let min = tm.tm_min.clamp(0, 59) as u16;
    hour * 60 + min
}

/// Formats minutes since midnight (`0..1440`) as `HH:MM`.
pub fn format_minutes(minutes: u16) -> String {
    let m = minutes % MINUTES_PER_DAY;
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn parse_hhmm(raw: &str) -> Option<u16> {
    let (h, m) = raw.trim().split_once(':')?;
    let hour: u16 = h.parse().ok()?;
    let min: u16 = m.parse().ok()?;
    if hour < 24 && min < 60 {
        Some(hour * 60 + min)
    } else {
        None
    }
}

fn mode_words(mode: Mode) -> &'static str {
    match mode {
        Mode::LightGrey => "Light grey",
        Mode::Dark => "Dark",
    }
}

fn day_night_words(mode: Mode) -> &'static str {
    match mode {
        Mode::LightGrey => "Day",
        Mode::Dark => "Night",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_schedule_respects_exact_boundaries_and_overnight_windows() {
        let mut s = DayNight::default();
        // Default: Day 07:00 (420) .. 19:00 (1140)
        assert_eq!(s.clock_mode_at(0), Mode::Dark);
        assert_eq!(s.clock_mode_at(6 * 60 + 59), Mode::Dark);
        assert_eq!(s.clock_mode_at(7 * 60), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(12 * 60), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(18 * 60 + 59), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(19 * 60), Mode::Dark);
        assert_eq!(s.clock_mode_at(23 * 60 + 59), Mode::Dark);

        // Overnight / night-shift schedule: Day 22:00 .. 06:00
        s.day_start = 22 * 60;
        s.night_start = 6 * 60;
        assert_eq!(s.clock_mode_at(21 * 60 + 59), Mode::Dark);
        assert_eq!(s.clock_mode_at(22 * 60), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(0), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(5 * 60 + 59), Mode::LightGrey);
        assert_eq!(s.clock_mode_at(6 * 60), Mode::Dark);
        assert_eq!(s.clock_mode_at(14 * 60), Mode::Dark);
    }

    #[test]
    fn stepping_wraps_around_midnight_and_never_collides_day_and_night() {
        let mut s = DayNight {
            day_start: 0,
            night_start: 30,
            ..DayNight::default()
        };
        // Stepping day forward from 00:00 skips 00:30 (night_start) -> 01:00.
        s.step_day(STEP_MINUTES);
        assert_eq!(s.day_start, 60);
        // Stepping day back from 01:00 skips 00:30 -> 00:00.
        s.step_day(-STEP_MINUTES);
        assert_eq!(s.day_start, 0);
        // Stepping day back from 00:00 wraps to 23:30.
        s.step_day(-STEP_MINUTES);
        assert_eq!(s.day_start, 23 * 60 + 30);
        // Stepping night back from 00:30 wraps to 00:00, then past 23:30 to 23:00.
        s.step_night(-STEP_MINUTES);
        assert_eq!(s.night_start, 0);
        s.step_night(-STEP_MINUTES);
        assert_eq!(s.night_start, 23 * 60);
        assert_ne!(s.day_start, s.night_start);
    }

    #[test]
    fn settings_persist_atomically_and_reject_corrupt_values() {
        let folder = heron_core::test_tmp().join(format!("heron-settings-{}", std::process::id()));
        let file = folder.join("settings");
        let mut s = DayNight::at(file.clone());
        assert!(!s.enabled);
        assert_eq!(s.source, SyncSource::Clock);
        assert_eq!(s.scope, SyncScope::Window);
        assert_eq!(s.day_start, DEFAULT_DAY_START);
        assert_eq!(s.night_start, DEFAULT_NIGHT_START);

        s.enabled = true;
        s.source = SyncSource::Desktop;
        s.scope = SyncScope::Studio;
        s.day_start = 6 * 60 + 30;
        s.night_start = 20 * 60 + 30;
        s.studio_manual = Some(Mode::LightGrey);
        s.save().unwrap();

        let reloaded = DayNight::at(file.clone());
        assert!(reloaded.enabled);
        assert_eq!(reloaded.source, SyncSource::Desktop);
        assert_eq!(reloaded.scope, SyncScope::Studio);
        assert_eq!(reloaded.day_start, 6 * 60 + 30);
        assert_eq!(reloaded.night_start, 20 * 60 + 30);
        assert_eq!(reloaded.studio_manual, Some(Mode::LightGrey));

        // Corrupt / equal times fall back cleanly to valid defaults.
        fs::write(
            &file,
            "day_night_sync=true\nsync_source=bogus\nday_start=99:99\nnight_start=07:00\n",
        )
        .unwrap();
        let bad = DayNight::at(file.clone());
        assert!(bad.enabled);
        assert_eq!(bad.source, SyncSource::Clock);
        // day_start stayed 07:00 while night_start became 07:00 -> equal guard resets both.
        assert_eq!(bad.day_start, DEFAULT_DAY_START);
        assert_eq!(bad.night_start, DEFAULT_NIGHT_START);

        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn studio_only_scope_leaves_window_mode_alone_and_drives_studio() {
        let s = DayNight {
            enabled: true,
            source: SyncSource::Clock,
            scope: SyncScope::Studio,
            day_start: 7 * 60,
            night_start: 19 * 60,
            ..DayNight::default()
        };
        // At noon (720): window stays Dark, Studio switches to Day (LightGrey).
        assert_eq!(s.initial_window_mode(Mode::Dark, 12 * 60, None), Mode::Dark);
        assert_eq!(s.studio_mode(Mode::Dark, 12 * 60, None), Mode::LightGrey);
        // At 22:00 (1320): window stays LightGrey, Studio switches to Night (Dark).
        assert_eq!(s.initial_window_mode(Mode::LightGrey, 22 * 60, None), Mode::LightGrey);
        assert_eq!(s.studio_mode(Mode::LightGrey, 22 * 60, None), Mode::Dark);
    }

    #[test]
    fn status_line_describes_stopped_clock_and_desktop_states() {
        let mut s = DayNight::default();
        assert_eq!(
            s.status_line(Mode::Dark, 10 * 60, None),
            "Sync is stopped · staying on Dark."
        );
        s.enabled = true;
        assert_eq!(
            s.status_line(Mode::LightGrey, 10 * 60 + 15, None),
            "Local time 10:15 · Day now · switches to Night at 19:00."
        );
        assert_eq!(
            s.status_line(Mode::Dark, 22 * 60 + 5, None),
            "Local time 22:05 · Night now · switches to Day at 07:00."
        );
        s.source = SyncSource::Desktop;
        assert_eq!(
            s.status_line(Mode::Dark, 22 * 60, Some(Mode::Dark)),
            "Following desktop · desktop prefers Dark."
        );
        assert_eq!(
            s.status_line(Mode::Dark, 22 * 60, None),
            "Following desktop · desktop states no preference (using Dark)."
        );
    }
}
