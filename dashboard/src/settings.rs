//! User settings, Studio's smooth natural Day → Sunset → Night solar lighting, and opt-in
//! whole-window Light/Dark theme sync.
//!
//! Studio's sky and lighting are decoupled from the main window's Light grey / Dark theme:
//! - By default, **Heron Studio** smoothly cross-fades Day → Golden Hour / Sunset → Dusk → Night
//!   (and Dawn → Day) following the local clock, without abruptly snapping the main UI theme.
//! - **Whole-window Light/Dark theme sync** is strictly opt-in (`Off` by default), so the wall
//!   and side views stay on whichever Light grey / Dark theme you picked unless you explicitly
//!   turn on `Time of day` or `Desktop` window sync.
//! - Both can be stopped or overridden in one click from Settings, Studio's top bar, or the wall
//!   footer.
//!
//! Persisted atomically in `~/.config/heron/settings` as simple `key=value` lines. Default
//! instances constructed without `load()` or `at()` keep changes in memory only so tests never
//! touch the user's config folder.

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

/// One rendered lighting state of the 3D Blender Clay Studio room.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SkyPhase {
    #[default]
    Day,
    Sunset,
    Night,
}

impl SkyPhase {
    pub const ALL: [Self; 3] = [Self::Day, Self::Sunset, Self::Night];

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "Day",
            Self::Sunset => "Sunset",
            Self::Night => "Night",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Day => Self::Sunset,
            Self::Sunset => Self::Night,
            Self::Night => Self::Day,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Sunset => "sunset",
            Self::Night => "night",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim() {
            "day" | "light grey" => Some(Self::Day),
            "sunset" | "golden" | "dusk" => Some(Self::Sunset),
            "night" | "dark" => Some(Self::Night),
            _ => None,
        }
    }

    pub fn nightness(self) -> f32 {
        match self {
            Self::Day => 0.0,
            Self::Sunset => 0.35,
            Self::Night => 1.0,
        }
    }
}

/// Smoothly blended Studio sky/lighting frame computed from local time of day or a pinned phase.
///
/// The renderer draws `base` at full opacity (`1.0`), then (when `overlay` is `Some((next, a))`)
/// cross-fades `next` right over it via `CanvasImage::opacity(a)`. At pure Day, Sunset, or Night
/// `overlay` is `None`, avoiding extra GPU draw calls.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SolarBlend {
    pub base: SkyPhase,
    pub overlay: Option<(SkyPhase, f32)>,
    /// Continuous darkness factor `0.0` (bright Day) .. `1.0` (deep Night).
    pub nightness: f32,
}

impl SolarBlend {
    pub const fn fixed(phase: SkyPhase) -> Self {
        let nightness = match phase {
            SkyPhase::Day => 0.0,
            SkyPhase::Sunset => 0.35,
            SkyPhase::Night => 1.0,
        };
        Self {
            base: phase,
            overlay: None,
            nightness,
        }
    }

    #[cfg(test)]
    pub fn from_mode(mode: Mode) -> Self {
        match mode {
            Mode::LightGrey => Self::fixed(SkyPhase::Day),
            Mode::Dark => Self::fixed(SkyPhase::Night),
        }
    }

    /// Equivalent two-state palette for Pixel Retro mode and RPG portrait tinting.
    pub fn pixel_mode(self) -> Mode {
        if self.nightness >= 0.5 {
            Mode::Dark
        } else {
            Mode::LightGrey
        }
    }

    /// Nearest discrete phase (used when pinning/cycling manually from an auto-blended state).
    pub fn nearest_phase(self) -> SkyPhase {
        match self.overlay {
            Some((over, alpha)) if alpha > 0.5 => over,
            _ => self.base,
        }
    }

    /// Plain-language sky name for Settings and Studio's top bar.
    pub fn phase_label(self) -> &'static str {
        match (self.base, self.overlay) {
            (SkyPhase::Day, None) => "Day",
            (SkyPhase::Sunset, None) => "Sunset",
            (SkyPhase::Night, None) => "Night",
            (SkyPhase::Day, Some((SkyPhase::Sunset, _))) => "Golden hour",
            (SkyPhase::Sunset, Some((SkyPhase::Day, _))) => "Dawn",
            (SkyPhase::Sunset, Some((SkyPhase::Night, _))) => "Dusk",
            (SkyPhase::Night, Some((SkyPhase::Sunset, _))) => "Dawn",
            (base, _) => base.label(),
        }
    }
}

/// How optional whole-window Light/Dark theme sync chooses between Light grey and Dark.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SyncSource {
    /// Switch by local time of day (`day_start`..`night_start` is Light grey, rest is Dark).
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

/// User actions originating from Settings, Wall footer Auto toggle, or Studio sky controls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Flip whole-window Light/Dark theme sync on or off (wall footer `Auto`).
    ToggleWindowSync,
    /// Explicitly stop (`false`) or start (`true`) whole-window Light/Dark theme sync.
    SetWindowSync(bool),
    /// Pick whole-window sync source (`Clock` or `Desktop`), enabling whole-window sync.
    SetWindowSource(SyncSource),
    /// Flip Studio's natural Day -> Sunset -> Night sky sync on or off (Studio top bar `Auto`).
    ToggleStudioSky,
    /// Explicitly enable (`true`) or stop (`false`) Studio's automatic time-of-day sky sync.
    SetStudioSkyAuto(bool),
    /// Pin Studio manually to `Day`, `Sunset`, or `Night` (stops Studio sky auto-sync).
    SetStudioSkyManual(SkyPhase),
    /// Move Day start time by `delta` minutes (wrapping 00:00..23:30, never colliding with Night).
    StepDay(i16),
    /// Move Night start time by `delta` minutes (wrapping 00:00..23:30, never colliding with Day).
    StepNight(i16),
}

/// Decoupled Studio sky + whole-window Day/Night configuration held on `App`.
#[derive(Clone, Debug)]
pub struct DayNight {
    /// Whether Heron Studio smoothly follows local time of day (Day -> Sunset -> Dusk -> Night).
    /// Enabled by default without changing the main window's Light grey / Dark theme.
    pub studio_sky_auto: bool,
    /// Pinned Studio sky phase used when `studio_sky_auto == false`.
    pub studio_manual: SkyPhase,
    /// Whether the main Heron window's Light grey / Dark UI theme auto-switches (opt-in, off by default).
    pub window_sync: bool,
    /// Source used when `window_sync == true` (`Clock` or `Desktop`).
    pub source: SyncSource,
    /// Local minutes since midnight (`0..1440`) when Day begins.
    pub day_start: u16,
    /// Local minutes since midnight (`0..1440`) when Night begins.
    pub night_start: u16,
    /// Persistence path (`~/.config/heron/settings`); `None` keeps changes in memory (tests).
    file: Option<PathBuf>,
}

impl Default for DayNight {
    fn default() -> Self {
        Self {
            studio_sky_auto: true,
            studio_manual: SkyPhase::Day,
            window_sync: false,
            source: SyncSource::Clock,
            day_start: DEFAULT_DAY_START,
            night_start: DEFAULT_NIGHT_START,
            file: None,
        }
    }
}

impl DayNight {
    /// Loads saved Day & Night settings from `~/.config/heron/settings`.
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
        let mut legacy_enabled: Option<bool> = None;
        let mut legacy_scope_window: Option<bool> = None;
        let mut has_new_window_sync = false;
        let mut has_new_studio_auto = false;

        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "studio_sky_auto" => {
                    if let Some(on) = parse_bool(value) {
                        self.studio_sky_auto = on;
                        has_new_studio_auto = true;
                    }
                }
                "studio_sky" | "studio_manual" => {
                    if let Some(phase) = SkyPhase::from_key(value) {
                        self.studio_manual = phase;
                    }
                }
                "window_sync" => {
                    if let Some(on) = parse_bool(value) {
                        self.window_sync = on;
                        has_new_window_sync = true;
                    }
                }
                "sync_source" => {
                    if let Some(source) = SyncSource::from_key(value) {
                        self.source = source;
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
                // Backwards compatibility with earlier settings file format.
                "day_night_sync" => {
                    if let Some(on) = parse_bool(value) {
                        legacy_enabled = Some(on);
                    }
                }
                "sync_scope" => match value.trim() {
                    "window" => legacy_scope_window = Some(true),
                    "studio" => legacy_scope_window = Some(false),
                    _ => {}
                },
                _ => {}
            }
        }
        if !has_new_window_sync && let Some(on) = legacy_enabled {
            let was_window = legacy_scope_window.unwrap_or(true);
            self.window_sync = on && was_window;
            if !has_new_studio_auto && !was_window {
                self.studio_sky_auto = on;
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
        let body = format!(
            "studio_sky_auto={}\nstudio_sky={}\nwindow_sync={}\nsync_source={}\nday_start={}\nnight_start={}\n",
            self.studio_sky_auto,
            self.studio_manual.key(),
            self.window_sync,
            self.source.key(),
            format_minutes(self.day_start),
            format_minutes(self.night_start),
        );
        folds::write_whole(file, &body)
    }

    /// Whether the main window is actively syncing to the local clock.
    pub fn is_window_clock_sync(&self) -> bool {
        self.window_sync && self.source == SyncSource::Clock
    }

    /// Whether the main window is actively watching the desktop light/dark portal.
    pub fn is_window_desktop_sync(&self) -> bool {
        self.window_sync && self.source == SyncSource::Desktop
    }

    /// Discrete Light/Dark mode for the main UI under the configured local schedule.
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

    /// Smooth Day -> Golden Hour/Sunset -> Dusk -> Night -> Dawn cross-fade for `now_min` (`0..1440`).
    ///
    /// With default `07:00` / `19:00`:
    /// - `08:00..17:30`: pure Day (`12:00` = 100% Day)
    /// - `17:30..18:30`: smooth Day -> Sunset (`18:30` = 100% Golden Hour / Sunset)
    /// - `18:30..20:00`: smooth Sunset -> Night (`19:15` = 50% Sunset / 50% Night Dusk)
    /// - `20:00..05:30`: pure Night (`23:00` = 100% Night)
    /// - `05:30..07:00`: smooth Night -> Dawn (`07:00` = peak Golden Dawn)
    /// - `07:00..08:00`: smooth Dawn -> Day
    pub fn solar_blend_at(&self, now_min: u16) -> SolarBlend {
        let now = now_min % MINUTES_PER_DAY;
        let day_len = cyclic_dist(self.day_start, self.night_start).max(1);
        let night_len = (MINUTES_PER_DAY - day_len).max(1);

        // Ramp spans shrink gracefully on very short custom schedules so Dawn and Sunset never overlap.
        let dawn_out = 60u16.min(day_len / 4);
        let sunset_offset = 30u16.min(day_len / 4);
        let golden_in = 60u16.min(day_len.saturating_sub(dawn_out + sunset_offset) / 2);
        let dusk_out = 90u16.min(night_len / 3);
        let dawn_in = 90u16.min(night_len / 3);

        // Position along the 24h cycle starting at `day_start` (`0..1440`).
        let pos = cyclic_dist(self.day_start, now);
        let sunset_peak = day_len.saturating_sub(sunset_offset);
        let golden_start = sunset_peak.saturating_sub(golden_in);
        let dusk_end = (sunset_peak + dusk_out).min(MINUTES_PER_DAY);
        let dawn_start = MINUTES_PER_DAY.saturating_sub(dawn_in);

        if pos < dawn_out && dawn_out > 0 {
            let t = smoothstep(pos as f32 / dawn_out as f32);
            blend_pair(SkyPhase::Sunset, SkyPhase::Day, t)
        } else if pos < golden_start {
            SolarBlend::fixed(SkyPhase::Day)
        } else if pos < sunset_peak && golden_in > 0 {
            let t = smoothstep((pos - golden_start) as f32 / golden_in as f32);
            blend_pair(SkyPhase::Day, SkyPhase::Sunset, t)
        } else if pos == sunset_peak {
            SolarBlend::fixed(SkyPhase::Sunset)
        } else if pos < dusk_end && dusk_out > 0 {
            let t = smoothstep((pos - sunset_peak) as f32 / dusk_out as f32);
            blend_pair(SkyPhase::Sunset, SkyPhase::Night, t)
        } else if pos < dawn_start {
            SolarBlend::fixed(SkyPhase::Night)
        } else if dawn_in > 0 {
            let t = smoothstep((pos - dawn_start) as f32 / dawn_in as f32);
            blend_pair(SkyPhase::Night, SkyPhase::Sunset, t)
        } else {
            SolarBlend::fixed(SkyPhase::Night)
        }
    }

    /// Resolves the Studio `SolarBlend` right now (smooth local sun when `studio_sky_auto`, else pinned).
    pub fn studio_solar(&self, now_min: u16) -> SolarBlend {
        if self.studio_sky_auto {
            self.solar_blend_at(now_min)
        } else {
            SolarBlend::fixed(self.studio_manual)
        }
    }

    /// Resolves the synced main-window `Mode` when whole-window sync is enabled.
    pub fn synced_window_mode(&self, now_min: u16, desktop: Option<Mode>, fallback: Mode) -> Mode {
        match self.source {
            SyncSource::Clock => self.clock_mode_at(now_min),
            SyncSource::Desktop => desktop.unwrap_or(fallback),
        }
    }

    /// Resolves the initial window `Mode` at startup without flashing the wrong palette.
    pub fn initial_window_mode(&self, saved_or_desktop: Mode, now_min: u16, desktop: Option<Mode>) -> Mode {
        if self.window_sync {
            self.synced_window_mode(now_min, desktop, saved_or_desktop)
        } else {
            saved_or_desktop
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

    /// Plain-language status line for Studio's sky in Settings.
    pub fn studio_status_line(&self, now_min: u16) -> String {
        if !self.studio_sky_auto {
            return format!("Studio sky stopped · pinned to {}.", self.studio_manual.label());
        }
        let blend = self.solar_blend_at(now_min);
        format!(
            "Local time {} · {} in Studio (smooth sun).",
            format_minutes(now_min),
            blend.phase_label()
        )
    }

    /// Plain-language status line for optional whole-window Light/Dark theme sync.
    pub fn window_status_line(&self, window_mode: Mode, now_min: u16, desktop: Option<Mode>) -> String {
        if !self.window_sync {
            return format!("Window theme stays on {} (manual).", mode_words(window_mode));
        }
        match self.source {
            SyncSource::Clock => {
                let active = self.clock_mode_at(now_min);
                let (now_label, next_label, next_at) = match active {
                    Mode::LightGrey => ("Light grey", "Dark", self.night_start),
                    Mode::Dark => ("Dark", "Light grey", self.day_start),
                };
                format!(
                    "Window follows clock · {now_label} now · {next_label} at {}.",
                    format_minutes(next_at)
                )
            }
            SyncSource::Desktop => match desktop {
                Some(pref) => format!("Window follows desktop · desktop prefers {}.", mode_words(pref)),
                None => format!(
                    "Window follows desktop · no preference set (staying on {}).",
                    mode_words(window_mode)
                ),
            },
        }
    }
}

fn cyclic_dist(from: u16, to: u16) -> u16 {
    (MINUTES_PER_DAY + (to % MINUTES_PER_DAY) - (from % MINUTES_PER_DAY)) % MINUTES_PER_DAY
}

fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn blend_pair(base: SkyPhase, target: SkyPhase, alpha: f32) -> SolarBlend {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.005 {
        SolarBlend::fixed(base)
    } else if a >= 0.995 {
        SolarBlend::fixed(target)
    } else {
        SolarBlend {
            base,
            overlay: Some((target, a)),
            nightness: base.nightness() + (target.nightness() - base.nightness()) * a,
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

/// Optional `HERON_STUDIO_TIME=HH:MM` override (for deterministic time-of-day verification shots).
pub fn env_override_minutes() -> Option<u16> {
    std::env::var("HERON_STUDIO_TIME").ok().and_then(|v| parse_hhmm(&v))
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

pub fn parse_hhmm(raw: &str) -> Option<u16> {
    let (h, m) = raw.trim().split_once(':')?;
    let hour: u16 = h.parse().ok()?;
    let min: u16 = m.parse().ok()?;
    if hour < 24 && min < 60 {
        Some(hour * 60 + min)
    } else {
        None
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn mode_words(mode: Mode) -> &'static str {
    match mode {
        Mode::LightGrey => "Light grey",
        Mode::Dark => "Dark",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solar_blend_transitions_smoothly_across_day_sunset_dusk_night_and_dawn() {
        let s = DayNight::default(); // 07:00 Day .. 19:00 Night

        // 12:00 -> pure Day
        let noon = s.solar_blend_at(12 * 60);
        assert_eq!(noon.base, SkyPhase::Day);
        assert_eq!(noon.overlay, None);
        assert_eq!(noon.nightness, 0.0);
        assert_eq!(noon.phase_label(), "Day");

        // 18:00 -> midway Day -> Sunset (Golden hour)
        let golden = s.solar_blend_at(18 * 60);
        assert_eq!(golden.base, SkyPhase::Day);
        let Some((SkyPhase::Sunset, a_gold)) = golden.overlay else {
            panic!("expected Day -> Sunset blend at 18:00, got {golden:?}");
        };
        assert!((a_gold - 0.5).abs() < 0.01, "18:00 alpha = {a_gold}");

        // 18:30 -> peak Sunset
        let sunset = s.solar_blend_at(18 * 60 + 30);
        assert_eq!(sunset.base, SkyPhase::Sunset);
        assert_eq!(sunset.overlay, None);
        assert_eq!(sunset.phase_label(), "Sunset");

        // 19:15 -> exact midpoint Dusk (50% Sunset / 50% Night)
        let dusk = s.solar_blend_at(19 * 60 + 15);
        assert_eq!(dusk.base, SkyPhase::Sunset);
        let Some((SkyPhase::Night, a_dusk)) = dusk.overlay else {
            panic!("expected Sunset -> Night blend at 19:15, got {dusk:?}");
        };
        assert!((a_dusk - 0.5).abs() < 0.01, "19:15 dusk alpha = {a_dusk}");
        assert_eq!(dusk.phase_label(), "Dusk");

        // 23:00 -> pure Night
        let night = s.solar_blend_at(23 * 60);
        assert_eq!(night.base, SkyPhase::Night);
        assert_eq!(night.overlay, None);
        assert_eq!(night.nightness, 1.0);
        assert_eq!(night.phase_label(), "Night");

        // 06:15 -> midpoint Dawn (50% Night -> Sunset)
        let dawn = s.solar_blend_at(6 * 60 + 15);
        assert_eq!(dawn.base, SkyPhase::Night);
        let Some((SkyPhase::Sunset, a_dawn)) = dawn.overlay else {
            panic!("expected Night -> Sunset dawn blend at 06:15, got {dawn:?}");
        };
        assert!((a_dawn - 0.5).abs() < 0.01, "06:15 dawn alpha = {a_dawn}");
    }

    #[test]
    fn clock_schedule_respects_exact_boundaries_and_overnight_windows() {
        let mut s = DayNight::default();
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
        s.step_day(STEP_MINUTES);
        assert_eq!(s.day_start, 60);
        s.step_day(-STEP_MINUTES);
        assert_eq!(s.day_start, 0);
        s.step_day(-STEP_MINUTES);
        assert_eq!(s.day_start, 23 * 60 + 30);
        s.step_night(-STEP_MINUTES);
        assert_eq!(s.night_start, 0);
        s.step_night(-STEP_MINUTES);
        assert_eq!(s.night_start, 23 * 60);
        assert_ne!(s.day_start, s.night_start);
    }

    #[test]
    fn settings_persist_atomically_and_decouple_studio_sky_from_window_theme() {
        let folder = heron_core::test_tmp().join(format!("heron-settings-{}", std::process::id()));
        let file = folder.join("settings");
        let mut s = DayNight::at(file.clone());
        // Default: Studio smoothly follows sun, main UI stays manual (never snaps unexpectedly).
        assert!(s.studio_sky_auto);
        assert!(!s.window_sync);
        assert_eq!(s.initial_window_mode(Mode::Dark, 12 * 60, None), Mode::Dark);
        assert_eq!(s.studio_solar(12 * 60).base, SkyPhase::Day);

        s.studio_sky_auto = false;
        s.studio_manual = SkyPhase::Sunset;
        s.window_sync = true;
        s.source = SyncSource::Desktop;
        s.day_start = 6 * 60 + 30;
        s.night_start = 20 * 60 + 30;
        s.save().unwrap();

        let reloaded = DayNight::at(file.clone());
        assert!(!reloaded.studio_sky_auto);
        assert_eq!(reloaded.studio_manual, SkyPhase::Sunset);
        assert!(reloaded.window_sync);
        assert_eq!(reloaded.source, SyncSource::Desktop);
        assert_eq!(reloaded.day_start, 6 * 60 + 30);
        assert_eq!(reloaded.night_start, 20 * 60 + 30);

        // Corrupt / equal times fall back cleanly to valid defaults.
        fs::write(
            &file,
            "window_sync=true\nsync_source=bogus\nday_start=99:99\nnight_start=07:00\n",
        )
        .unwrap();
        let bad = DayNight::at(file.clone());
        assert!(bad.window_sync);
        assert_eq!(bad.source, SyncSource::Clock);
        assert_eq!(bad.day_start, DEFAULT_DAY_START);
        assert_eq!(bad.night_start, DEFAULT_NIGHT_START);

        fs::remove_dir_all(folder).unwrap();
    }
}
