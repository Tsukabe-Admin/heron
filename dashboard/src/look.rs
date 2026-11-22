//! The look: paper, ink and one accent. `LOOK.md` has the rules; this file is where they
//! are kept, so that the rest of the window cannot break them by accident: every colour,
//! size and typeface used anywhere is named here.

use iced::{
    Background, Border, Color, Element, Font, Length, Shadow, Theme, color,
    font::{Family, Weight},
    overlay::menu,
    widget::{
        button, checkbox, container, pick_list, radio, scrollable, space,
        text::{self, LineHeight, Text, Wrapping},
        text_editor, text_input,
    },
};

/// The ground everything lies on.
pub const PAPER: Color = color!(0xeeefec);
/// The one other surface: the open view, and the thing on the wall it belongs to.
pub const SHEET: Color = color!(0xe2e4df);
/// Names, and whatever is read first.
pub const INK: Color = color!(0x1f2421);
/// Facts.
pub const INK_SOFT: Color = color!(0x434b46);
/// What matters least: things that are not running, explanations. Only on `PAPER`: on
/// `SHEET` thin letters in it fall under a contrast of 4.5 to 1.
pub const INK_FAINT: Color = color!(0x515853);
/// Something is at work right now. Nothing else is in this colour.
pub const ACCENT: Color = color!(0x23603f);

/// The three sizes, far enough apart to be told from one another at a glance.
pub const SMALL: f32 = 12.0;
pub const BODY: f32 = 17.0;
pub const LARGE: f32 = 24.0;

const SANS: &str = "Zen Kaku Gothic New";
/// For what is typed into a shell; fields that take a path use it too.
pub const MONO: Font = Font {
    family: Family::Name("JetBrains Mono"),
    ..Font::DEFAULT
};

fn sans(weight: Weight) -> Font {
    Font {
        family: Family::Name(SANS),
        weight,
        ..Font::DEFAULT
    }
}

/// The typeface the window falls back on for anything not styled here.
pub const DEFAULT_FONT: Font = Font {
    family: Family::Name(SANS),
    ..Font::DEFAULT
};

fn words<'a>(words: impl text::IntoFragment<'a>, size: f32, line: f32, font: Font) -> Text<'a> {
    iced::widget::text(words)
        .size(size)
        .line_height(LineHeight::Absolute(line.into()))
        .font(font)
        .wrapping(Wrapping::None)
}

/// A fact about something, in the small size.
pub fn fact<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    linked(text).color(tone)
}

/// Words that can be clicked. They take their colour from `link`, which changes it under
/// the pointer.
pub fn linked<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, 17.0, sans(Weight::Normal))
}

/// What something is called.
pub fn name<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    words(text, BODY, 24.0, sans(Weight::Medium)).color(tone)
}

/// The one name a part of the window is about.
pub fn title<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, LARGE, 31.0, sans(Weight::Medium)).color(INK)
}

/// Something that is typed into a shell: a command, a path, a line a program printed.
pub fn typed<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    typed_linked(text).color(tone)
}

/// A path or a command that can be clicked. Takes its colour from `link`, like `linked`.
pub fn typed_linked<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, 17.0, MONO)
}

/// A filled circle for what runs, in the accent while it is at work; a ring for what does not.
pub fn dot<'a, Message: 'a>(running: bool, at_work: bool) -> Element<'a, Message> {
    let (fill, edge) = match (running, at_work) {
        (true, true) => (Some(ACCENT), ACCENT),
        (true, false) => (Some(INK_SOFT), INK_SOFT),
        (false, _) => (None, INK_FAINT),
    };
    container(space())
        .width(Length::Fixed(8.0))
        .height(Length::Fixed(8.0))
        .style(move |_: &Theme| container::Style {
            background: fill.map(Background::Color),
            border: Border {
                color: edge,
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        })
        .into()
}

pub fn sheet(_: &Theme) -> container::Style {
    container::Style {
        background: Some(SHEET.into()),
        ..Default::default()
    }
}

/// Something on the wall that can be opened. It lies on the sheet's tone while its view is
/// open. Under the pointer nothing changes but the pointer itself: a tone there would put
/// the faint ink on the sheet, where it cannot be read well enough.
pub fn thing(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        background: open.then(|| SHEET.into()),
        text_color: INK,
        ..Default::default()
    }
}

/// Words that can be clicked: they get stronger under the pointer, and nothing else changes.
pub fn link(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: None,
        text_color: if lit { INK } else { INK_SOFT },
        ..Default::default()
    }
}

/// An entry on the sheet that can be clicked: under the pointer it lies on the paper's tone.
pub fn entry(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: lit.then(|| PAPER.into()),
        text_color: INK,
        ..Default::default()
    }
}

/// What a field is drawn with: the paper's tone, lying on the sheet. No frame: the change
/// of tone is the field's edge, and the text cursor says which one is being typed into.
const FIELD: Background = Background::Color(PAPER);
/// Text marked in a field.
const MARKED: Color = Color::from_rgba(0.12, 0.14, 0.13, 0.18);

/// A field to type a line into.
pub fn field(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: FIELD,
        border: Border::default(),
        icon: INK_SOFT,
        placeholder: INK_FAINT,
        value: INK,
        selection: MARKED,
    }
}

/// A field to type several lines into.
pub fn area(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: FIELD,
        border: Border::default(),
        placeholder: INK_FAINT,
        value: INK,
        selection: MARKED,
    }
}

/// One of several answers of which one is picked: a ring, filled when picked.
pub fn choice(_: &Theme, status: radio::Status) -> radio::Style {
    let hovered = matches!(status, radio::Status::Hovered { .. });
    radio::Style {
        background: FIELD,
        dot_color: INK,
        border_width: 1.0,
        border_color: if hovered { INK } else { INK_SOFT },
        text_color: Some(INK),
    }
}

/// One of several answers of which any can be picked: a square, filled when picked.
pub fn tick(_: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (checked, hovered) = match status {
        checkbox::Status::Active { is_checked } | checkbox::Status::Disabled { is_checked } => (is_checked, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true),
    };
    checkbox::Style {
        background: if checked { INK.into() } else { FIELD },
        icon_color: PAPER,
        border: Border {
            color: if checked || hovered { INK } else { INK_SOFT },
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(INK),
    }
}

/// A list that opens to pick one answer from.
pub fn list(_: &Theme, _: pick_list::Status) -> pick_list::Style {
    pick_list::Style {
        text_color: INK,
        placeholder_color: INK_FAINT,
        handle_color: INK_SOFT,
        background: FIELD,
        border: Border::default(),
    }
}

/// The answers of an open list: on the paper's tone, the one under the pointer on the sheet's.
pub fn menu(_: &Theme) -> menu::Style {
    menu::Style {
        background: FIELD,
        border: Border::default(),
        text_color: INK,
        selected_text_color: INK,
        selected_background: SHEET.into(),
        shadow: Shadow::default(),
    }
}

/// Width a list gives up to its scroll bar: the bar itself and the gap beside it.
pub const SCROLLBAR_ROOM: f32 = 3.0 + 9.0;

/// A thin bar beside the list, not on top of it.
pub fn scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(3).scroller_width(3).spacing(9))
}

pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.container = container::Style::default();
    for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
        rail.background = None;
        rail.border = Border::default();
        rail.scroller.background = INK_FAINT.scale_alpha(0.5).into();
        rail.scroller.border = Border::default();
    }
    style
}

/// How many characters of the proportional typeface fit in `width` at `size`, about.
pub fn fits(width: f32, size: f32) -> usize {
    (width / (size * 0.54)) as usize
}

/// How many characters of the mono typeface fit in `width` at the small size.
pub fn fits_typed(width: f32) -> usize {
    (width / (SMALL * 0.6)) as usize
}

/// `text` cut to `max` characters, ending in `…` when something was left out.
pub fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max.saturating_sub(1)) {
        Some((end, _)) if text[end..].chars().nth(1).is_some() => format!("{}…", &text[..end]),
        _ => text.to_owned(),
    }
}

/// An amount of memory, in the unit a person would say it in.
pub fn memory(mib: u64) -> String {
    match mib {
        0..1000 => format!("{mib} MB"),
        _ => format!("{:.1} GB", mib as f64 / 1024.0),
    }
}

/// How long, in steps coarse enough that the window need not redraw every second.
pub fn span(seconds: u64) -> String {
    match seconds {
        0..60 => "under a minute".to_owned(),
        60..3600 => format!("{} min", seconds / 60),
        3600..86_400 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86_400),
    }
}

/// The home folder is written `~`, as a shell shows it, wherever it stands in `text`.
pub fn short_path(text: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if home.len() > 1 => text.replace(&home, "~"),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_to_fit_and_marked() {
        assert_eq!(cut("make", 10), "make");
        assert_eq!(cut("exactly 10", 10), "exactly 10");
        assert_eq!(cut("cargo build --release", 10), "cargo bui…");
        assert_eq!(cut("héllo wörld", 6), "héllo…");
    }

    #[test]
    fn amounts_and_spans_are_said_the_way_a_person_would() {
        assert_eq!(memory(78), "78 MB");
        assert_eq!(memory(1300), "1.3 GB");
        assert_eq!(memory(11264), "11.0 GB");
        assert_eq!(span(59), "under a minute");
        assert_eq!(span(60 * 59 + 59), "59 min");
        assert_eq!(span(2 * 3600 + 5), "2 h");
        assert_eq!(span(3 * 86_400), "3 d");
    }

    /// Rule 4 of LOOK.md, for the colours as they are asked for. `measure-look.py` checks
    /// them again as they are drawn.
    #[test]
    fn every_ink_can_be_read_on_the_paper_it_is_used_on() {
        fn luminance(colour: Color) -> f32 {
            let linear = |c: f32| {
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(colour.r) + 0.7152 * linear(colour.g) + 0.0722 * linear(colour.b)
        }
        let contrast = |ink, paper| (luminance(paper) + 0.05) / (luminance(ink) + 0.05);
        for (ink, paper) in [
            (INK, PAPER),
            (INK_SOFT, PAPER),
            (INK_FAINT, PAPER),
            (ACCENT, PAPER),
            (INK, SHEET),
            (INK_SOFT, SHEET),
            (ACCENT, SHEET),
        ] {
            assert!(
                contrast(ink, paper) >= 5.5,
                "{ink:?} on {paper:?} is {}",
                contrast(ink, paper)
            );
        }
    }
}
