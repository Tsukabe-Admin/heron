//! The look: the ASCII style with the Nord palette, dark, as in ~/Projects/init-native.
//!
//! One typeface at one size. What matters more is said with weight and tone, not with size.
//! Corners are square, surfaces are solid, and frames are one pixel wide. The frost colour is
//! kept for one thing only: where an AI is working right now.

use iced::{
    Border, Color, Font, Theme, color,
    font::{Family, Weight},
    widget::{
        button, container, scrollable,
        text::{self, LineHeight, Text, Wrapping},
    },
};

pub const GROUND: Color = color!(0x0c0c0c);
pub const PAPER: Color = color!(0x141414);
pub const PAPER_LIT: Color = color!(0x1d1d1d);
pub const FRAME: Color = color!(0x4a4a4a);
pub const FRAME_LIT: Color = color!(0x8a8a8a);
pub const INK: Color = color!(0xebebeb);
pub const INK_2: Color = color!(0xb7b7b7);
pub const INK_3: Color = color!(0x858585);
pub const FROST: Color = color!(0x90c8d8);
pub const GOOD: Color = color!(0x75d78d);
pub const WARN: Color = color!(0xeeb154);
pub const BAD: Color = color!(0xfda297);

pub const MONO: Font = Font {
    family: Family::Name("JetBrains Mono"),
    weight: Weight::Normal,
    ..Font::DEFAULT
};
pub const MONO_STRONG: Font = Font {
    family: Family::Name("JetBrains Mono"),
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

pub const SIZE: f32 = 13.0;
pub const LINE: f32 = 18.0;
/// How wide one character is: JetBrains Mono advances 0.6 of its size.
pub const CHAR: f32 = SIZE * 0.6;
pub const GAP: f32 = 12.0;

/// One line of text that is cut off, never wrapped: every row of the wall is one line tall.
pub fn line<'a>(words: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    iced::widget::text(words)
        .size(SIZE)
        .line_height(LineHeight::Absolute(LINE.into()))
        .color(tone)
        .wrapping(Wrapping::None)
}

pub fn strong<'a>(words: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    line(words, tone).font(MONO_STRONG)
}

/// Text that may run over several lines, for the side panel.
pub fn wrapped<'a>(words: impl text::IntoFragment<'a>, tone: Color) -> Text<'a> {
    line(words, tone).wrapping(Wrapping::WordOrGlyph)
}

/// `text` cut to `max` characters, ending in `…` when something was left out.
pub fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max.saturating_sub(1)) {
        Some((end, _)) if text[end..].chars().nth(1).is_some() => format!("{}…", &text[..end]),
        _ => text.to_owned(),
    }
}

pub const METER_CELLS: usize = 10;

/// The two halves of a `[=====>....]` meter: what is used and what is free.
pub fn meter(filled: usize) -> (String, String) {
    let filled = filled.min(METER_CELLS);
    let used = match filled {
        0 => String::new(),
        METER_CELLS => "=".repeat(METER_CELLS),
        some => format!("{}>", "=".repeat(some - 1)),
    };
    (used, ".".repeat(METER_CELLS - filled))
}

/// How many meter cells `used` out of `limit` fills. Anything in use shows at least one cell.
pub fn cells(used: u64, limit: u64) -> usize {
    if used == 0 || limit == 0 {
        return 0;
    }
    ((used * METER_CELLS as u64).div_ceil(limit) as usize).clamp(1, METER_CELLS)
}

/// How many meter cells `used` out of `limit` comes closest to. For CPU load, where a sandbox
/// at rest should read as empty.
pub fn nearest_cells(used: u64, limit: u64) -> usize {
    if limit == 0 {
        return 0;
    }
    (((used * METER_CELLS as u64 + limit / 2) / limit) as usize).min(METER_CELLS)
}

fn square(colour: Color) -> Border {
    Border {
        color: colour,
        width: 1.0,
        radius: 0.0.into(),
    }
}

pub fn framed(_: &Theme) -> container::Style {
    container::Style {
        background: Some(PAPER.into()),
        border: square(FRAME),
        ..Default::default()
    }
}

pub fn rule(_: &Theme) -> container::Style {
    container::Style {
        background: Some(FRAME.into()),
        ..Default::default()
    }
}

/// A sandbox tile. `working`: an AI is running something in it right now.
pub fn tile(working: bool, chosen: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let frame = match (working, chosen || hovered) {
            (true, _) => FROST,
            (false, true) => FRAME_LIT,
            (false, false) => FRAME,
        };
        button::Style {
            background: Some(if hovered || chosen { PAPER_LIT } else { PAPER }.into()),
            text_color: INK,
            border: square(frame),
            ..Default::default()
        }
    }
}

/// An entry of the history that can be clicked: it lights up under the pointer.
pub fn entry(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: lit.then(|| PAPER_LIT.into()),
        text_color: INK,
        ..Default::default()
    }
}

/// A `[ label ]` button.
pub fn bracket(_: &Theme, status: button::Status) -> button::Style {
    let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: None,
        text_color: if lit { INK } else { INK_2 },
        ..Default::default()
    }
}

/// Width a list gives up to its scroll bar: the bar itself and the gap beside it.
pub const SCROLLBAR_ROOM: f32 = 4.0 + 8.0;

/// A thin bar beside the list, not on top of it.
pub fn scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4).spacing(8))
}

pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.container = container::Style::default();
    for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
        rail.background = None;
        rail.border = Border::default();
        rail.scroller.background = FRAME.into();
        rail.scroller.border = Border::default();
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meter_is_always_ten_cells_and_points_at_where_it_ends() {
        assert_eq!(meter(0), (String::new(), "..........".to_owned()));
        assert_eq!(meter(1), (">".to_owned(), ".........".to_owned()));
        assert_eq!(meter(4), ("===>".to_owned(), "......".to_owned()));
        assert_eq!(meter(10), ("==========".to_owned(), String::new()));
        assert_eq!(meter(99), meter(10));
    }

    #[test]
    fn a_little_use_still_shows_and_full_means_full() {
        assert_eq!(cells(0, 8), 0);
        assert_eq!(cells(1, 120), 1);
        assert_eq!(cells(4, 8), 5);
        assert_eq!(cells(8, 8), 10);
        assert_eq!(cells(9, 8), 10);
        assert_eq!(cells(3, 0), 0);
    }

    #[test]
    fn long_text_is_cut_to_fit_and_marked() {
        assert_eq!(cut("make", 10), "make");
        assert_eq!(cut("exactly 10", 10), "exactly 10");
        assert_eq!(cut("cargo build --release", 10), "cargo bui…");
        assert_eq!(cut("héllo wörld", 6), "héllo…");
    }
}
