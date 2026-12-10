//! The Settings side-view: decoupled Studio natural sky (smooth Day -> Sunset -> Night with one-click
//! stop/pin), opt-in whole-window Light/Dark theme sync, desktop alerts & keep-awake power controls,
//! and Heron Studio display options.

use iced::{
    Center, Element, Fill,
    widget::{Row, button, checkbox, column, container, row, text::Wrapping},
};

use super::{App, Message, part};
use crate::{
    look::{self, Mode, ON_VIEW, ON_VIEW_SOFT, Press, fact, typed},
    settings::{Act, STEP_MINUTES, SkyPhase, SyncSource, format_minutes},
    studio::{
        self,
        sim::{StudioStyle, TrackingMode},
    },
    switches::Switch,
};

impl App {
    /// Body of the `Settings` side-view, rendered inside `App::side`.
    pub(super) fn settings_view(&self) -> Element<'_, Message> {
        let s = &self.day_night;
        let now_min = self.current_minutes();

        // ---- 1. Studio sky & Day/Night ----
        let sky_status = fact(s.studio_status_line(now_min), ON_VIEW).wrapping(Wrapping::WordOrGlyph);
        let sky_toggle = match s.studio_sky_auto {
            true => compact_button("Stop sky", Message::Settings(Act::SetStudioSkyAuto(false))),
            false => compact_button("Auto sky", Message::Settings(Act::SetStudioSkyAuto(true))),
        };
        let sky_status_row = row![sky_status.width(Fill), sky_toggle]
            .spacing(look::S8)
            .align_y(Center);

        let mut sky_pills = Row::new()
            .push(view_pill(
                "Auto",
                s.studio_sky_auto,
                Message::Settings(Act::SetStudioSkyAuto(true)),
            ))
            .spacing(look::S4);
        for phase in SkyPhase::ALL {
            sky_pills = sky_pills.push(view_pill(
                phase.label(),
                !s.studio_sky_auto && s.studio_manual == phase,
                Message::Settings(Act::SetStudioSkyManual(phase)),
            ));
        }

        let schedule = column![
            time_stepper(
                "Day starts",
                s.day_start,
                Message::Settings(Act::StepDay(-STEP_MINUTES)),
                Message::Settings(Act::StepDay(STEP_MINUTES)),
            ),
            time_stepper(
                "Night starts",
                s.night_start,
                Message::Settings(Act::StepNight(-STEP_MINUTES)),
                Message::Settings(Act::StepNight(STEP_MINUTES)),
            ),
        ]
        .spacing(look::S4);

        // Decoupled whole-window theme sync (opt-in; never snaps UI unexpectedly).
        let win_status = fact(
            s.window_status_line(self.mode, now_min, self.desktop_last),
            ON_VIEW_SOFT,
        )
        .wrapping(Wrapping::WordOrGlyph);
        let win_sync_row = row![
            view_pill("Off", !s.window_sync, Message::Settings(Act::SetWindowSync(false))),
            view_pill(
                SyncSource::Clock.label(),
                s.window_sync && s.source == SyncSource::Clock,
                Message::Settings(Act::SetWindowSource(SyncSource::Clock)),
            ),
            view_pill(
                SyncSource::Desktop.label(),
                s.window_sync && s.source == SyncSource::Desktop,
                Message::Settings(Act::SetWindowSource(SyncSource::Desktop)),
            ),
        ]
        .spacing(look::S4);

        let look_row = Row::with_children(
            Mode::BOTH
                .into_iter()
                .map(|(mode, words)| view_pill(words, self.mode == mode, Message::Look(mode))),
        )
        .spacing(look::S4);

        let sync_body = column![
            sky_status_row,
            row![fact("Studio sky", ON_VIEW_SOFT).width(Fill), sky_pills]
                .spacing(look::S8)
                .align_y(Center),
            schedule,
            win_status,
            row![fact("Window sync", ON_VIEW_SOFT).width(Fill), win_sync_row]
                .spacing(look::S8)
                .align_y(Center),
            row![fact("Window look", ON_VIEW_SOFT).width(Fill), look_row]
                .spacing(look::S8)
                .align_y(Center),
        ]
        .spacing(look::S8);

        // ---- 2. Alerts & power ----
        let alerts_body = column![
            checkbox(self.switches.is_on(Switch::Notify))
                .label("Notify me when an agent waits")
                .on_toggle(|_| Message::Switch(Switch::Notify))
                .text_size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .text_wrapping(Wrapping::WordOrGlyph)
                .width(Fill)
                .style(look::tick),
            checkbox(self.switches.is_on(Switch::Awake))
                .label("Keep this PC awake while something runs")
                .on_toggle(|_| Message::Switch(Switch::Awake))
                .text_size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .text_wrapping(Wrapping::WordOrGlyph)
                .width(Fill)
                .style(look::tick),
        ]
        .spacing(look::S8);

        // ---- 3. Heron Studio ----
        let style_row = Row::with_children(StudioStyle::ALL.into_iter().map(|style| {
            view_pill(
                style.label(),
                self.studio.style == style,
                Message::Studio(studio::Act::Style(style)),
            )
        }))
        .spacing(look::S4);
        let tracking_row = Row::with_children(TrackingMode::ALL.into_iter().map(|mode| {
            view_pill(
                mode.label(),
                self.studio.tracking == mode,
                Message::Studio(studio::Act::Tracking(mode)),
            )
        }))
        .spacing(look::S4);
        let studio_body = column![
            row![fact("Style", ON_VIEW_SOFT).width(Fill), style_row]
                .spacing(look::S8)
                .align_y(Center),
            row![fact("Tracking", ON_VIEW_SOFT).width(Fill), tracking_row]
                .spacing(look::S8)
                .align_y(Center),
            checkbox(self.studio.yolo_props)
                .label("Show YOLO prop tags (in All mode)")
                .on_toggle(|_| Message::Studio(studio::Act::ToggleYoloProps))
                .text_size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .text_wrapping(Wrapping::WordOrGlyph)
                .width(Fill)
                .style(look::tick),
            checkbox(self.studio.scanlines)
                .label("CRT scanlines")
                .on_toggle(|_| Message::Studio(studio::Act::ToggleScanlines))
                .text_size(look::SMALL)
                .font(look::DEFAULT_FONT)
                .text_wrapping(Wrapping::WordOrGlyph)
                .width(Fill)
                .style(look::tick),
        ]
        .spacing(look::S8);

        column![
            column![
                look::label("Day & Night").color(ON_VIEW_SOFT),
                look::sunk(sync_body, look::Square::Open),
            ]
            .spacing(look::S8),
            part("Alerts & power", alerts_body),
            part("Heron Studio", studio_body),
            container(fact("Saved automatically in ~/.config/heron/.", ON_VIEW_SOFT))
                .padding(iced::Padding::ZERO.top(look::S8)),
        ]
        .into()
    }
}

/// One segmented choice pill inside a view hollow.
fn view_pill(words: &'static str, is_on: bool, message: Message) -> Element<'static, Message> {
    button(look::label(words))
        .padding([look::S4, look::S8])
        .style(look::view_switch(is_on))
        .on_press(message)
        .into()
}

/// Compact flat action button inside a view hollow (for Stop/Auto sky and schedule steppers).
fn compact_button(words: &'static str, message: Message) -> Element<'static, Message> {
    button(look::label(words))
        .padding([look::S4, look::S12])
        .style(look::press(Press::Plain))
        .on_press(message)
        .into()
}

/// One time-of-day row: label, `−`, monospace `HH:MM`, `+`.
fn time_stepper<'a>(label: &'a str, minutes: u16, earlier: Message, later: Message) -> Element<'a, Message> {
    row![
        fact(label, ON_VIEW).width(Fill),
        compact_button("−", earlier),
        container(typed(format_minutes(minutes), ON_VIEW))
            .width(52)
            .align_x(Center),
        compact_button("+", later),
    ]
    .spacing(look::S8)
    .align_y(Center)
    .into()
}
