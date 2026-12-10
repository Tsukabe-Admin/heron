//! The Settings side-view: Day & Night sync (time-of-day schedule or desktop theme, with a clear
//! stop switch), desktop alerts & keep-awake power controls, and Heron Studio options.

use iced::{
    Center, Element, Fill,
    widget::{Row, button, checkbox, column, container, row, text::Wrapping},
};

use super::{App, Message, part};
use crate::{
    look::{self, Mode, ON_VIEW, ON_VIEW_SOFT, Press, fact, typed},
    settings::{Act, STEP_MINUTES, SyncScope, SyncSource, format_minutes},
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
        let now_min = (self.clock_minutes)(self.now);

        // ---- 1. Day & Night sync ----
        let status =
            fact(s.status_line(self.mode, now_min, self.desktop_last), ON_VIEW).wrapping(Wrapping::WordOrGlyph);
        let stop_or_start = match s.enabled {
            true => compact_button("Stop sync", Message::Settings(Act::SetEnabled(false))),
            false => compact_button("Start sync", Message::Settings(Act::SetEnabled(true))),
        };
        let status_row = row![status.width(Fill), stop_or_start]
            .spacing(look::S8)
            .align_y(Center);

        // Segmented source selector: Off | Time of day | Desktop
        let source_row = row![
            view_pill("Off", !s.enabled, Message::Settings(Act::SetEnabled(false))),
            view_pill(
                SyncSource::Clock.label(),
                s.enabled && s.source == SyncSource::Clock,
                Message::Settings(Act::SetSource(SyncSource::Clock)),
            ),
            view_pill(
                SyncSource::Desktop.label(),
                s.enabled && s.source == SyncSource::Desktop,
                Message::Settings(Act::SetSource(SyncSource::Desktop)),
            ),
        ]
        .spacing(look::S4);

        let mut sync_body = column![
            status_row,
            column![fact("Sync source", ON_VIEW_SOFT), source_row].spacing(look::S4),
        ]
        .spacing(look::S8);

        // Schedule steppers whenever Clock is the active or remembered source.
        if s.source == SyncSource::Clock {
            sync_body = sync_body.push(
                column![
                    fact("Schedule (local time)", ON_VIEW_SOFT),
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
                .spacing(look::S4),
            );
        }

        // Scope selector: Whole window | Studio only
        let scope_row = Row::with_children(
            SyncScope::ALL
                .into_iter()
                .map(|scope| view_pill(scope.label(), s.scope == scope, Message::Settings(Act::SetScope(scope)))),
        )
        .spacing(look::S4);
        sync_body = sync_body.push(
            row![fact("Applies to", ON_VIEW_SOFT).width(Fill), scope_row]
                .spacing(look::S8)
                .align_y(Center),
        );

        // Manual palette selector (stops whole-window sync if active, or picks wall look under Studio-only).
        let look_heading = match (s.enabled, s.scope) {
            (true, SyncScope::Studio) => "Wall look",
            (true, SyncScope::Window) => "Manual look",
            (false, _) => "Window look",
        };
        let look_row = Row::with_children(
            Mode::BOTH
                .into_iter()
                .map(|(mode, words)| view_pill(words, self.mode == mode, Message::Look(mode))),
        )
        .spacing(look::S4);
        sync_body = sync_body.push(
            row![fact(look_heading, ON_VIEW_SOFT).width(Fill), look_row]
                .spacing(look::S8)
                .align_y(Center),
        );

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
            column![fact("CCTV tracking boxes", ON_VIEW_SOFT), tracking_row].spacing(look::S4),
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
                look::label("Day & Night sync").color(ON_VIEW_SOFT),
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
        .padding([look::S4, look::S12])
        .style(look::view_switch(is_on))
        .on_press(message)
        .into()
}

/// Compact flat action button inside a view hollow (for Stop/Start sync and schedule steppers).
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
