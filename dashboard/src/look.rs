//! The look: the colours of the logo, on cards that stand off a paper wall. `LOOK.md` has the
//! rules; this file is where they are kept, so that the rest of the window cannot break them
//! by accident: every colour, size, corner and shadow used anywhere is named here.

use iced::{
    Background, Border, Color, Element, Font, Length, Shadow, Theme, Vector, border, color,
    font::{Family, Weight},
    overlay::menu,
    widget::{
        Row, button, checkbox, container, pick_list, radio, scrollable, space,
        text::{self, LineHeight, Text, Wrapping},
        text_editor, text_input,
    },
};

// The eight colours of the icon. Each says one thing (see `Square`).
/// The wall.
pub const PAPER: Color = color!(0xeeefec);
pub const INK: Color = color!(0x1f2421);
pub const NAVY: Color = color!(0x223a70);
pub const RED: Color = color!(0xe2452b);
pub const YELLOW: Color = color!(0xf5b61a);
pub const PINK: Color = color!(0xf3a0b6);
pub const MINT: Color = color!(0x58bfae);
pub const GREEN: Color = color!(0x23603f);

// The tones made from them.
/// A card that holds what is not running: paper a step lighter, so that it stands off the wall.
pub const WHITE: Color = color!(0xfafbf8);
/// Facts on the wall, and everything on a card of what is not running.
pub const INK_SOFT: Color = color!(0x434b46);
/// What is read first in a view. A view is navy.
pub const ON_VIEW: Color = PAPER;
/// Facts and the names of parts in a view.
pub const ON_VIEW_SOFT: Color = color!(0xb9c3dc);
/// What a field in a view lies in: the navy a step darker, like a hollow.
const WELL: Color = color!(0x1a2d58);
/// A button in a view that is not the one thing to do next: the navy a step lighter.
const GHOST: Color = color!(0x2e4783);
/// What shadows are made of: the ink, darker still.
const SHADE: Color = color!(0x101512);
/// What a meter lies in: the paper a step darker, like a groove.
const GROOVE: Color = color!(0xd9dcd6);

/// The three sizes, far enough apart to be told from one another at a glance.
pub const SMALL: f32 = 12.0;
pub const BODY: f32 = 17.0;
pub const LARGE: f32 = 24.0;

/// How round corners are. What lies inside something is less round than what holds it.
pub const ROUND_VIEW: f32 = 16.0;
pub const ROUND_CARD: f32 = 12.0;
pub const ROUND_BUTTON: f32 = 8.0;
/// Room around what is typed into a field.
pub const FIELD_PAD: [f32; 2] = [7.0, 10.0];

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

/// What a thing on the wall is doing. It decides the colour of its card.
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
    /// Every one of them, in the order the key at the foot of the wall names them, and the
    /// words it uses.
    pub const KEY: [(Self, &str); 7] = [
        (Self::AtWork, "at work"),
        (Self::Asks, "asks you"),
        (Self::Waits, "waits for you"),
        (Self::Runs, "runs"),
        (Self::Stopped, "stopped"),
        (Self::Ended, "ended by itself"),
        (Self::Open, "open"),
    ];

    pub fn ground(self) -> Color {
        match self {
            Self::AtWork => GREEN,
            Self::Asks => YELLOW,
            Self::Waits => PINK,
            Self::Runs => MINT,
            Self::Stopped | Self::Ended => WHITE,
            Self::Open => NAVY,
        }
    }

    /// The one ink everything on the card is written in.
    pub fn ink(self) -> Color {
        match self {
            Self::AtWork | Self::Open => PAPER,
            Self::Asks | Self::Waits | Self::Runs | Self::Ended => INK,
            Self::Stopped => INK_SOFT,
        }
    }

    /// The dash before the name. Red is never a ground for words: it only marks what ended.
    pub fn dash<'a, Message: 'a>(self) -> Element<'a, Message> {
        match self {
            Self::Stopped => dash(INK_SOFT, false),
            Self::Ended => dash(RED, true),
            _ => dash(self.ink(), true),
        }
    }

    /// The card's colour in small, for the key: a square as in the logo. A red dash for what
    /// ended by itself, since its card is as white as a stopped one's.
    pub fn sample<'a, Message: 'a>(self) -> Element<'a, Message> {
        let edge = match self {
            Self::Ended => return dash(RED, true),
            Self::Stopped => INK_SOFT,
            _ => self.ground(),
        };
        container(space())
            .width(Length::Fixed(12.0))
            .height(Length::Fixed(12.0))
            .style(move |_: &Theme| container::Style {
                background: Some(self.ground().into()),
                border: Border {
                    color: edge,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                snap: true,
                ..Default::default()
            })
            .into()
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

/// The words on a button, and the name of a part of a view. They take their colour from
/// what they stand on.
pub fn label<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, 17.0, sans(Weight::Medium))
}

/// What something is called.
pub fn name<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    words(text, BODY, 24.0, sans(Weight::Medium)).color(tone)
}

/// The name of a part of the wall, or the one name a view is about.
pub fn title<'a>(text: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    words(text, LARGE, 31.0, sans(Weight::Medium)).color(tone)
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

/// How full something is: a groove with ink in it for `share` of its length, from 0 to 1.
/// It takes no colour, because colours say what a thing does: how full is said by length,
/// and in numbers beside it.
pub fn meter<'a, Message: 'a>(share: f32) -> Element<'a, Message> {
    let filled = (share.clamp(0.0, 1.0) * 1000.0).round() as u16;
    let part = |colour: Color| {
        move |_: &Theme| container::Style {
            background: Some(colour.into()),
            border: border::rounded(3),
            snap: true,
            ..Default::default()
        }
    };
    let mut bar = Row::new().height(Length::Fixed(6.0));
    if filled > 0 {
        let ink = container(space())
            .width(Length::FillPortion(filled))
            .height(Length::Fill);
        bar = bar.push(ink.style(part(INK)));
    }
    if filled < 1000 {
        bar = bar.push(space().width(Length::FillPortion(1000 - filled)));
    }
    container(bar).width(Length::Fill).style(part(GROOVE)).into()
}

fn mixed(colour: Color, with: Color, share: f32) -> Color {
    let part = |from: f32, to: f32| from + (to - from) * share;
    Color::from_rgb(part(colour.r, with.r), part(colour.g, with.g), part(colour.b, with.b))
}

/// `colour` under the pointer: a little lighter.
fn lit(colour: Color) -> Color {
    mixed(colour, Color::WHITE, 0.05)
}

/// `colour` while it is pressed: a little darker.
fn pressed(colour: Color) -> Color {
    mixed(colour, Color::BLACK, 0.06)
}

/// The shadow of something that stands off its ground: how strong, how far down, how soft.
fn shade(strength: f32, down: f32, blur: f32) -> Shadow {
    Shadow {
        color: SHADE.scale_alpha(strength),
        offset: Vector::new(0.0, down),
        blur_radius: blur,
    }
}

/// What stands behind a raised thing, one pixel taller than its face: the wide soft shadow
/// it throws, and the light it catches along its top, which is that one pixel in a lighter
/// tone of the face. A dark face catches less light than a bright one. Both shapes are set
/// on whole pixels, or a hair of the lighter tone would show beside the face.
fn rim(face: Color, round: f32, shadow: Shadow) -> container::Style {
    let bright = 0.2126 * face.r + 0.7152 * face.g + 0.0722 * face.b > 0.4;
    container::Style {
        background: Some(mixed(face, Color::WHITE, if bright { 0.55 } else { 0.25 }).into()),
        border: border::rounded(round),
        shadow,
        snap: true,
        ..Default::default()
    }
}

/// A thing on the wall: a card of its colour that can be opened. Its rim goes around it.
pub fn card_rim(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |_| rim(of.ground(), ROUND_CARD, shade(0.13, 8.0, 28.0))
}

/// The face of a card. Under the pointer it rises, which shows in its shadow, and it sinks
/// back when pressed. Its colour is what the thing is doing, and stays.
pub fn card(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (ground, shadow) = match status {
            button::Status::Hovered => (lit(of.ground()), shade(0.26, 5.0, 12.0)),
            button::Status::Pressed => (pressed(of.ground()), shade(0.22, 0.5, 2.0)),
            _ => (of.ground(), shade(0.20, 1.5, 4.0)),
        };
        button::Style {
            background: Some(ground.into()),
            text_color: of.ink(),
            border: border::rounded(ROUND_CARD),
            shadow,
            snap: true,
        }
    }
}

/// The view of what was clicked: a navy sheet that stands higher than the cards.
pub fn view_rim(_: &Theme) -> container::Style {
    rim(NAVY, ROUND_VIEW, shade(0.22, 12.0, 44.0))
}

pub fn view(_: &Theme) -> container::Style {
    container::Style {
        background: Some(NAVY.into()),
        border: border::rounded(ROUND_VIEW),
        shadow: shade(0.25, 2.0, 6.0),
        ..Default::default()
    }
}

/// A kind of button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// On the wall: the way to something new.
    Main,
    /// On the wall, beside it.
    Second,
    /// In a view: the one thing to do next. Yellow, like the card of what asks.
    Go,
    /// In a view: anything else. It does not stand off the view.
    Plain,
}

impl Press {
    fn face(self) -> Color {
        match self {
            Self::Main => INK,
            Self::Second => WHITE,
            Self::Go => YELLOW,
            Self::Plain => GHOST,
        }
    }

    fn ink(self) -> Color {
        match self {
            Self::Main | Self::Plain => PAPER,
            Self::Second | Self::Go => INK,
        }
    }

    fn is_raised(self) -> bool {
        self != Self::Plain
    }
}

/// What goes around a button. One that does not stand off its ground has nothing around it.
pub fn press_rim(kind: Press) -> impl Fn(&Theme) -> container::Style {
    move |_| match kind.is_raised() {
        true => rim(kind.face(), ROUND_BUTTON, shade(0.16, 3.0, 10.0)),
        false => container::Style::default(),
    }
}

/// The face of a button: lighter under the pointer, darker and lower while pressed.
pub fn press(kind: Press) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (ground, shadow) = match status {
            button::Status::Hovered => (lit(kind.face()), shade(0.24, 2.0, 5.0)),
            button::Status::Pressed => (pressed(kind.face()), Shadow::default()),
            _ => (kind.face(), shade(0.22, 1.0, 2.0)),
        };
        button::Style {
            background: Some(ground.into()),
            text_color: kind.ink(),
            border: border::rounded(ROUND_BUTTON),
            shadow: if kind.is_raised() { shadow } else { Shadow::default() },
            snap: true,
        }
    }
}

/// Words in a view that lead somewhere: yellow, and the view's own ink under the pointer.
pub fn link(_: &Theme, status: button::Status) -> button::Style {
    let is_lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: None,
        text_color: if is_lit { ON_VIEW } else { YELLOW },
        ..Default::default()
    }
}

/// An entry in a view that can be clicked: under the pointer it lies on a button's tone.
pub fn entry(_: &Theme, status: button::Status) -> button::Style {
    let is_lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: is_lit.then(|| GHOST.into()),
        text_color: ON_VIEW,
        border: border::rounded(ROUND_BUTTON),
        ..Default::default()
    }
}

/// Text marked in a field.
const MARKED: Color = Color::from_rgba(0.93, 0.94, 0.93, 0.28);

/// A field to type a line into. No frame: it lies in the view like a hollow, and the text
/// cursor says which field is being typed into.
pub fn field(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: WELL.into(),
        border: border::rounded(ROUND_BUTTON),
        icon: ON_VIEW_SOFT,
        placeholder: ON_VIEW_SOFT,
        value: ON_VIEW,
        selection: MARKED,
    }
}

/// A field to type several lines into.
pub fn area(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: WELL.into(),
        border: border::rounded(ROUND_BUTTON),
        placeholder: ON_VIEW_SOFT,
        value: ON_VIEW,
        selection: MARKED,
    }
}

/// One of several answers of which one is picked: a ring, filled when picked.
pub fn choice(_: &Theme, status: radio::Status) -> radio::Style {
    let hovered = matches!(status, radio::Status::Hovered { .. });
    radio::Style {
        background: WELL.into(),
        dot_color: YELLOW,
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
        background: if checked { YELLOW } else { WELL }.into(),
        icon_color: INK,
        border: Border {
            color: match (checked, hovered) {
                (true, _) => YELLOW,
                (false, true) => ON_VIEW,
                (false, false) => ON_VIEW_SOFT,
            },
            width: 1.0,
            radius: 4.0.into(),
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
        background: WELL.into(),
        border: border::rounded(ROUND_BUTTON),
    }
}

/// The answers of an open list: the one under the pointer lies on a button's tone.
pub fn menu(_: &Theme) -> menu::Style {
    menu::Style {
        background: WELL.into(),
        border: border::rounded(ROUND_BUTTON),
        text_color: ON_VIEW,
        selected_text_color: ON_VIEW,
        selected_background: GHOST.into(),
        shadow: shade(0.3, 6.0, 16.0),
    }
}

/// Width a view gives up to its scroll bar: the bar itself and the gap beside it.
pub const SCROLLBAR_ROOM: f32 = 3.0 + 9.0;

/// A thin bar beside a view's words, not on top of them.
pub fn scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(3).scroller_width(3).spacing(9))
}

/// A thin bar over the right edge of the wall, in the room beside the cards.
pub fn scrollbar_over() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(3).scroller_width(3).margin(4))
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
            rail.scroller.border = border::rounded(2);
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
    /// for, also under the pointer and while pressed. `measure-look.py` checks them again as
    /// they are drawn, which is a little weaker: hence more is asked for here than the 4.5
    /// to 1 of the rule.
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
        // Cards and buttons change their tone under the pointer and while pressed.
        let on_cards = Square::KEY.map(|(square, _)| (square.ink(), square.ground()));
        let on_buttons = [Press::Main, Press::Second, Press::Go, Press::Plain].map(|kind| (kind.ink(), kind.face()));
        let pressable = on_cards.into_iter().chain(on_buttons);
        let pressable =
            pressable.flat_map(|(ink, ground)| [ground, lit(ground), pressed(ground)].map(|ground| (ink, ground)));
        let elsewhere = [
            (INK, PAPER),
            (INK_SOFT, PAPER),
            (ON_VIEW, NAVY),
            (ON_VIEW_SOFT, NAVY),
            (YELLOW, NAVY),
            (ON_VIEW, WELL),
            (ON_VIEW_SOFT, WELL),
        ];
        for (ink, ground) in pressable.chain(elsewhere) {
            assert!(
                contrast(ink, ground) >= 5.5,
                "{ink:?} on {ground:?} is {}",
                contrast(ink, ground)
            );
        }
    }
}
