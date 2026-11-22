//! The look: the colours of the logo, laid out in squares, and the lettering of its name.
//! `LOOK.md` has the rules; this file is where they are kept, so that the rest of the window
//! cannot break them by accident: every colour, size and typeface used anywhere is named here.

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

// The eight colours of the icon. Nothing in the window is in any other, but for the three
// tones named after them below.
pub const PAPER: Color = color!(0xeeefec);
pub const INK: Color = color!(0x1f2421);
pub const NAVY: Color = color!(0x223a70);
pub const RED: Color = color!(0xe2452b);
pub const YELLOW: Color = color!(0xf5b61a);
pub const PINK: Color = color!(0xf3a0b6);
pub const MINT: Color = color!(0x58bfae);
pub const GREEN: Color = color!(0x23603f);

/// On paper only, for what is not running: an ink weak enough to step back.
pub const INK_FAINT: Color = color!(0x515853);
/// What is read first in a view. A view lies on navy.
pub const ON_VIEW: Color = PAPER;
/// Facts and the names of parts in a view.
pub const ON_VIEW_SOFT: Color = color!(0xb9c3dc);
/// What a field in a view lies on: the navy a step darker. No frame: the change of tone is
/// the field's edge, and the text cursor says which one is being typed into.
const FIELD: Color = color!(0x1a2d58);

/// The three sizes, far enough apart to be told from one another at a glance.
pub const SMALL: f32 = 12.0;
pub const BODY: f32 = 17.0;
pub const LARGE: f32 = 24.0;
/// The size the headings are set at: their typeface is all capitals, and at this size they
/// are as tall as the capitals of a name in the large size.
const HEADING: f32 = 26.0;

const SANS: &str = "Zen Kaku Gothic New";
/// For what is typed into a shell; fields that take a path use it too.
pub const MONO: Font = Font {
    family: Family::Name("JetBrains Mono"),
    ..Font::DEFAULT
};
/// The lettering of the name in the logo, for the few headings that name a part of the
/// window. It has the letters A to Z only, and shows small letters as capitals.
const CAPS: Font = Font {
    family: Family::Name("Heron Caps"),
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

/// What a thing on the wall is doing. It decides the colour of its square.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Square {
    /// Work is going on in it right now.
    AtWork,
    /// It waits on an answer to a question.
    Asks,
    /// An agent that has finished and waits for what it is told next.
    Waits,
    /// It runs and has nothing to do.
    Runs,
    Stopped,
    /// It ended by itself and says why.
    Ended,
    /// Its view is open: it takes the view's colour.
    Open,
}

impl Square {
    pub fn ground(self) -> Color {
        match self {
            Self::AtWork => GREEN,
            Self::Asks => YELLOW,
            Self::Waits => PINK,
            Self::Runs => MINT,
            Self::Stopped | Self::Ended => PAPER,
            Self::Open => NAVY,
        }
    }

    /// The one ink everything on the square is written in.
    pub fn ink(self) -> Color {
        match self {
            Self::AtWork | Self::Open => PAPER,
            Self::Asks | Self::Waits | Self::Runs | Self::Ended => INK,
            Self::Stopped => INK_FAINT,
        }
    }

    /// The dash before the name. Red is never a ground for words: it only marks what ended.
    pub fn dash<'a, Message: 'a>(self) -> Element<'a, Message> {
        match self {
            Self::Stopped => dash(INK_FAINT, false),
            Self::Ended => dash(RED, true),
            _ => dash(self.ink(), true),
        }
    }
}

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

/// The one name a view is about.
pub fn title<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, LARGE, 31.0, sans(Weight::Medium)).color(ON_VIEW)
}

/// The name of a part of the wall, in the lettering of the logo.
pub fn heading<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, HEADING, 31.0, CAPS).color(PAPER)
}

/// Something that is typed into a shell: a command, a path, a line a program printed.
pub fn typed<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    typed_linked(text).color(tone)
}

/// A path or a command that can be clicked. Takes its colour from `link`, like `linked`.
pub fn typed_linked<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, 17.0, MONO)
}

/// The dash of the logo's name, before the name of a thing: filled for what runs, an
/// outline for what does not.
fn dash<'a, Message: 'a>(ink: Color, filled: bool) -> Element<'a, Message> {
    container(space())
        .width(Length::Fixed(14.0))
        .height(Length::Fixed(5.0))
        .style(move |_: &Theme| container::Style {
            background: filled.then_some(Background::Color(ink)),
            border: Border {
                color: ink,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// A flat ground of one colour.
pub fn ground(colour: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(colour.into()),
        ..Default::default()
    }
}

/// A thing on the wall: a square of its colour that can be opened. Under the pointer nothing
/// changes but the pointer itself: the colour is what the thing is doing, and stays.
pub fn square(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        background: Some(of.ground().into()),
        text_color: of.ink(),
        ..Default::default()
    }
}

/// Words in a view that do something: yellow, and the view's own ink under the pointer.
pub fn link(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: None,
        text_color: if lit { ON_VIEW } else { YELLOW },
        ..Default::default()
    }
}

/// Words in the foot of the wall that do something: the other way round.
pub fn foot_link(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: None,
        text_color: if lit { YELLOW } else { PAPER },
        ..Default::default()
    }
}

/// An entry in a view that can be clicked: under the pointer it lies on the field's tone.
pub fn entry(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: lit.then(|| FIELD.into()),
        text_color: ON_VIEW,
        ..Default::default()
    }
}

/// Text marked in a field.
const MARKED: Color = Color::from_rgba(0.93, 0.94, 0.93, 0.28);

/// A field to type a line into.
pub fn field(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: FIELD.into(),
        border: Border::default(),
        icon: ON_VIEW_SOFT,
        placeholder: ON_VIEW_SOFT,
        value: ON_VIEW,
        selection: MARKED,
    }
}

/// A field to type several lines into.
pub fn area(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: FIELD.into(),
        border: Border::default(),
        placeholder: ON_VIEW_SOFT,
        value: ON_VIEW,
        selection: MARKED,
    }
}

/// One of several answers of which one is picked: a ring, filled when picked.
pub fn choice(_: &Theme, status: radio::Status) -> radio::Style {
    let hovered = matches!(status, radio::Status::Hovered { .. });
    radio::Style {
        background: FIELD.into(),
        dot_color: ON_VIEW,
        border_width: 1.0,
        border_color: if hovered { ON_VIEW } else { ON_VIEW_SOFT },
        text_color: Some(ON_VIEW),
    }
}

/// One of several answers of which any can be picked: a square, filled when picked.
pub fn tick(_: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (checked, hovered) = match status {
        checkbox::Status::Active { is_checked } | checkbox::Status::Disabled { is_checked } => (is_checked, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true),
    };
    checkbox::Style {
        background: if checked { ON_VIEW } else { FIELD }.into(),
        icon_color: NAVY,
        border: Border {
            color: if checked || hovered { ON_VIEW } else { ON_VIEW_SOFT },
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(ON_VIEW),
    }
}

/// A list that opens to pick one answer from.
pub fn list(_: &Theme, _: pick_list::Status) -> pick_list::Style {
    pick_list::Style {
        text_color: ON_VIEW,
        placeholder_color: ON_VIEW_SOFT,
        handle_color: ON_VIEW_SOFT,
        background: FIELD.into(),
        border: Border::default(),
    }
}

/// The answers of an open list: on the field's tone, the one under the pointer on the view's.
pub fn menu(_: &Theme) -> menu::Style {
    menu::Style {
        background: FIELD.into(),
        border: Border::default(),
        text_color: ON_VIEW,
        selected_text_color: ON_VIEW,
        selected_background: NAVY.into(),
        shadow: Shadow::default(),
    }
}

/// Width a view gives up to its scroll bar: the bar itself and the gap beside it.
pub const SCROLLBAR_ROOM: f32 = 3.0 + 9.0;

/// A thin bar beside a view, not on top of it.
pub fn scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(3).scroller_width(3).spacing(9))
}

/// A thin bar over the right edge of the wall, whose squares run from edge to edge.
pub fn scrollbar_over() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(3).scroller_width(3))
}

/// A scroll bar with no rail, in `colour`.
pub fn scroll(colour: Color) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    move |theme, status| {
        let mut style = scrollable::default(theme, status);
        style.container = container::Style::default();
        for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
            rail.background = None;
            rail.border = Border::default();
            rail.scroller.background = colour.scale_alpha(0.5).into();
            rail.scroller.border = Border::default();
        }
        style
    }
}

/// How wide a letter of the proportional typeface is, about, as a part of its size.
const LETTER: f32 = 0.54;

/// How many characters of the proportional typeface fit in `width` at `size`, about.
pub fn fits(width: f32, size: f32) -> usize {
    (width / (size * LETTER)) as usize
}

/// How wide `letters` characters of the proportional typeface are at `size`, about.
pub fn takes(letters: usize, size: f32) -> f32 {
    letters as f32 * size * LETTER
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

    /// The rule of LOOK.md that every text can be read, for the colours as they are asked
    /// for. `measure-look.py` checks them again as they are drawn, which is a little weaker:
    /// hence more is asked for here than the 4.5 to 1 of the rule.
    #[test]
    fn every_ink_can_be_read_on_the_ground_it_is_used_on() {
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
        let contrast = |a, b| {
            let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
            a.max(b) / a.min(b)
        };
        let squares = [
            Square::AtWork,
            Square::Asks,
            Square::Waits,
            Square::Runs,
            Square::Stopped,
            Square::Ended,
            Square::Open,
        ];
        let on_squares = squares.map(|square| (square.ink(), square.ground()));
        let elsewhere = [
            (PAPER, INK),
            (YELLOW, INK),
            (ON_VIEW, NAVY),
            (ON_VIEW_SOFT, NAVY),
            (YELLOW, NAVY),
            (ON_VIEW, FIELD),
            (ON_VIEW_SOFT, FIELD),
        ];
        for (ink, ground) in on_squares.into_iter().chain(elsewhere) {
            assert!(
                contrast(ink, ground) >= 5.5,
                "{ink:?} on {ground:?} is {}",
                contrast(ink, ground)
            );
        }
    }
}
