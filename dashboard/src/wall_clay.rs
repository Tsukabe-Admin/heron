//! Sculpted 3D-clay monitor chassis (Blender Cycles 9-slice) and recessed dark CRT screen
//! for Heron's Monitor Wall (Direction B: Tinted Clay Chassis).
//!
//! Each of the 7 card tones (`green`, `yellow`, `pink`, `mint`, `navy`, `light_card`, `dark_card`)
//! embeds a compact 128×128 RGBA Blender Cycles matte polymer-clay render (`dashboard/assets/wall/`)
//! sliced once in a `LazyLock` into 9 GPU image handles (`SLICE = 20` px corners, stretchable
//! rails, and a flat palette center). Drawing the 9 slices inside a dedicated `Canvas` under
//! `iced::widget::stack!` respects `iced_wgpu 0.14`'s layer ordering (images draw after triangles
//! in a single layer), keeps zero corner distortion at any card aspect ratio, and adds zero idle
//! CPU overhead.

use std::sync::LazyLock;

use iced::{
    Color, Element, Length, Point, Rectangle, Renderer, Size, Theme, color, mouse,
    widget::{
        Stack, button, canvas, container,
        image::{self, FilterMethod},
    },
};

use crate::look::{self, Mode, Square};

/// Corner inset in pixels for the 128×128 Blender Cycles 9-slice clay shells.
/// All pixels at inset `>= 18` px are calibrated to Heron's exact flat palette RGB,
/// so slicing at `20` px guarantees seamless joins at every card aspect ratio.
pub const SLICE: u32 = 20;

/// Recessed dark phosphor CRT screen glass (`#121823`). Every ink drawn on it meets ≥ 8.2:1 contrast.
pub const CRT_SCREEN: Color = color!(0x121823);

/// Secondary phosphor text ink inside the CRT screen (`#b9c3dc`, 9.8:1 on `CRT_SCREEN`).
pub const CRT_SOFT: Color = look::ON_VIEW_SOFT;

/// Primary high-contrast phosphor text ink inside the CRT screen (`#eeefec`, 15.4:1 on `CRT_SCREEN`).
pub const CRT_INK: Color = look::PAPER;

/// Subtle upper inner-shadow band at the top edge of the recessed CRT glass (`#0b0f17`).
const CRT_TOP_SHADOW: Color = color!(0x0b0f17);

/// Inner padding around card contents inside the sculpted 3D clay monitor housing.
pub const CLAY_PAD_V: f32 = 10.0;
pub const CLAY_PAD_H: f32 = 12.0;
/// Fixed CRT viewport height on uniform (`even`) near-square monitor cards (`~296×234 px`, 1.26:1).
pub const CRT_HEIGHT: f32 = 152.0;
/// Compact CRT viewport height on non-uniform (`Not running`) cards.
pub const CRT_HEIGHT_COMPACT: f32 = 90.0;
/// Status-matched phosphor accent inside the `#121823` CRT viewport (all ≥ 8.2:1 contrast).
pub fn crt_accent(of: Square) -> Color {
    match of {
        Square::AtWork | Square::Runs => look::MINT,
        Square::Asks => look::YELLOW,
        Square::Waits | Square::Ended => look::PINK,
        Square::Open | Square::Stopped => look::PAPER,
    }
}

/// Pre-sliced 9-patch GPU handles from one 128×128 Blender Cycles clay shell PNG.
pub struct NineSlice {
    tl: image::Handle,
    t: image::Handle,
    tr: image::Handle,
    l: image::Handle,
    c: image::Handle,
    r: image::Handle,
    bl: image::Handle,
    b: image::Handle,
    br: image::Handle,
    #[cfg(test)]
    center_rgb: [u8; 3],
}

impl NineSlice {
    fn from_png(bytes: &[u8]) -> Self {
        let img = ::image::load_from_memory(bytes)
            .expect("bundled 3D clay monitor shell PNG is valid")
            .to_rgba8();
        let (w, h) = img.dimensions();
        assert!(
            w >= SLICE * 2 + 8 && h >= SLICE * 2 + 8,
            "9-slice shell too small: {w}x{h}"
        );
        let s = SLICE;
        let mw = w - s * 2;
        let mh = h - s * 2;

        let crop = |x0: u32, y0: u32, cw: u32, ch: u32| -> image::Handle {
            let mut raw = Vec::with_capacity((cw * ch * 4) as usize);
            for y in y0..y0 + ch {
                for x in x0..x0 + cw {
                    raw.extend_from_slice(&img.get_pixel(x, y).0);
                }
            }
            image::Handle::from_rgba(cw, ch, raw)
        };

        #[cfg(test)]
        let center_rgb = {
            let px = img.get_pixel(w / 2, h / 2).0;
            [px[0], px[1], px[2]]
        };

        Self {
            tl: crop(0, 0, s, s),
            t: crop(s, 0, mw, s),
            tr: crop(w - s, 0, s, s),
            l: crop(0, s, s, mh),
            c: crop(s, s, mw, mh),
            r: crop(w - s, s, s, mh),
            bl: crop(0, h - s, s, s),
            b: crop(s, h - s, mw, s),
            br: crop(w - s, h - s, s, s),
            #[cfg(test)]
            center_rgb,
        }
    }

    fn draw(&self, frame: &mut canvas::Frame, size: Size) {
        let w = size.width.round().max(2.0);
        let h = size.height.round().max(2.0);
        let s = (SLICE as f32).min((w * 0.5).floor()).min((h * 0.5).floor()).max(1.0);
        let mw = (w - 2.0 * s).max(0.0);
        let mh = (h - 2.0 * s).max(0.0);
        let x1 = s;
        let x2 = s + mw;
        let y1 = s;
        let y2 = s + mh;

        let blit = |frame: &mut canvas::Frame, x: f32, y: f32, rw: f32, rh: f32, handle: &image::Handle| {
            if rw <= 0.0 || rh <= 0.0 {
                return;
            }
            let img = canvas::Image::new(handle.clone()).filter_method(FilterMethod::Linear);
            frame.draw_image(Rectangle::new(Point::new(x, y), Size::new(rw, rh)), img);
        };

        // Corners (never stretched)
        blit(frame, 0.0, 0.0, s, s, &self.tl);
        blit(frame, x2, 0.0, s, s, &self.tr);
        blit(frame, 0.0, y2, s, s, &self.bl);
        blit(frame, x2, y2, s, s, &self.br);
        // Perimeter bevel rails (stretched along one axis only)
        blit(frame, x1, 0.0, mw, s, &self.t);
        blit(frame, x1, y2, mw, s, &self.b);
        blit(frame, 0.0, y1, s, mh, &self.l);
        blit(frame, x2, y1, s, mh, &self.r);
        // Flat palette center
        blit(frame, x1, y1, mw, mh, &self.c);
    }
}

/// Complete decoded 9-slice 3D clay monitor shell pack for all Heron card tones.
pub struct WallClayAssets {
    green: NineSlice,
    yellow: NineSlice,
    pink: NineSlice,
    mint: NineSlice,
    navy: NineSlice,
    light_card: NineSlice,
    dark_card: NineSlice,
}

static WALL_ASSETS: LazyLock<WallClayAssets> = LazyLock::new(WallClayAssets::decode_all);

pub fn assets() -> &'static WallClayAssets {
    &WALL_ASSETS
}

impl WallClayAssets {
    fn decode_all() -> Self {
        Self {
            green: NineSlice::from_png(include_bytes!("../assets/wall/shell_green.png")),
            yellow: NineSlice::from_png(include_bytes!("../assets/wall/shell_yellow.png")),
            pink: NineSlice::from_png(include_bytes!("../assets/wall/shell_pink.png")),
            mint: NineSlice::from_png(include_bytes!("../assets/wall/shell_mint.png")),
            navy: NineSlice::from_png(include_bytes!("../assets/wall/shell_navy.png")),
            light_card: NineSlice::from_png(include_bytes!("../assets/wall/shell_light_card.png")),
            dark_card: NineSlice::from_png(include_bytes!("../assets/wall/shell_dark_card.png")),
        }
    }

    pub fn shell(&self, of: Square, mode: Mode) -> &NineSlice {
        match of {
            Square::AtWork => &self.green,
            Square::Asks => &self.yellow,
            Square::Waits => &self.pink,
            Square::Runs => &self.mint,
            Square::Open => &self.navy,
            Square::Stopped | Square::Ended => match mode {
                Mode::LightGrey => &self.light_card,
                Mode::Dark => &self.dark_card,
            },
        }
    }
}

/// Canvas layer drawing only the Blender Cycles 9-slice sculpted clay housing.
struct ClayShell {
    of: Square,
    mode: Mode,
}

impl<Message> canvas::Program<Message> for ClayShell {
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
        assets().shell(self.of, self.mode).draw(&mut frame, bounds.size());
        vec![frame.into_geometry()]
    }
}

/// Canvas layer drawing a sculpted, recessed dark phosphor CRT screen well inside a clay chassis.
struct CrtBezel {
    of: Square,
    mode: Mode,
    cctv: bool,
}

impl<Message> canvas::Program<Message> for CrtBezel {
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
        let w = bounds.width.round().max(16.0);
        let h = bounds.height.round().max(16.0);
        let face = self.of.ground(self.mode.palette());

        let mix = |a: Color, b: Color, t: f32| {
            Color::from_rgb(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t)
        };

        // 1. Lower-right clay catch-light lip (matches top-left studio key light)
        let catch_light = mix(face, Color::WHITE, 0.34);
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::ORIGIN, Size::new(w, h), 8.0.into()),
            catch_light,
        );
        // 2. Upper-left shaded clay overhang lip
        let top_overhang = mix(face, Color::BLACK, 0.44);
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::ORIGIN, Size::new(w - 1.0, h - 1.5), 7.5.into()),
            top_overhang,
        );
        // 3. Recessed deep dark CRT bezel inset
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::new(1.5, 2.0), Size::new(w - 3.0, h - 3.5), 6.0.into()),
            CRT_TOP_SHADOW,
        );
        // 4. Flat matte dark phosphor CRT glass (`#121823`, pure palette ground for crisp text)
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::new(2.0, 3.5), Size::new(w - 4.0, h - 5.5), 5.0.into()),
            CRT_SCREEN,
        );

        // 5. Crisp 7 px CCTV corner reticle ticks on active / asking monitor screens
        if self.cctv {
            let stroke = canvas::Stroke::default()
                .with_color(crt_accent(self.of).scale_alpha(0.75))
                .with_width(1.5);
            let m = 5.0;
            let l = 7.0;
            let corners = [
                (Point::new(m, m + l), Point::new(m, m), Point::new(m + l, m)),
                (Point::new(w - m - l, m), Point::new(w - m, m), Point::new(w - m, m + l)),
                (Point::new(m, h - m - l), Point::new(m, h - m), Point::new(m + l, h - m)),
                (
                    Point::new(w - m - l, h - m),
                    Point::new(w - m, h - m),
                    Point::new(w - m, h - m - l),
                ),
            ];
            for (a, b, c) in corners {
                let mut path = canvas::path::Builder::new();
                path.move_to(a);
                path.line_to(b);
                path.line_to(c);
                frame.stroke(&path.build(), stroke);
            }
        }

        vec![frame.into_geometry()]
    }
}

/// Recessed dark phosphor CRT monitor viewport (`#121823`) layered cleanly under native Iced text.
/// Passing `fixed_height: Some(h)` locks every card in a row to identical monitor height while
/// clipping wrapped text cleanly inside the dark CRT glass.
pub fn crt_viewport<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    of: Square,
    mode: Mode,
    cctv: bool,
    fixed_height: Option<f32>,
) -> Element<'a, Message> {
    let mut inner = container(content).padding([8.0, 10.0]).width(Length::Fill).clip(true);
    if let Some(h) = fixed_height {
        inner = inner.height(Length::Fixed(h));
    }
    let mut stack = Stack::new()
        .push(inner)
        .push_under(
            canvas(CrtBezel { of, mode, cctv })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill);
    if let Some(h) = fixed_height {
        stack = stack.height(Length::Fixed(h));
    }
    stack.into()
}

/// Tactile 3D-clay monitor card: Blender Cycles 9-slice polymer-clay housing layered beneath
/// card contents via `Stack::push_under` (so the content determines the card's intrinsic height
/// inside a `scrollable`), wrapped in a clickable button with rounded clay drop shadow.
pub fn monitor_card<'a, Message: Clone + 'a>(
    content: impl Into<Element<'a, Message>>,
    of: Square,
    mode: Mode,
    opens: Message,
) -> Element<'a, Message> {
    let body = container(content).padding([CLAY_PAD_V, CLAY_PAD_H]).width(Length::Fill);
    let layered = Stack::new()
        .push(body)
        .push_under(canvas(ClayShell { of, mode }).width(Length::Fill).height(Length::Fill))
        .width(Length::Fill);
    button(layered)
        .padding(0)
        .width(Length::Fill)
        .style(look::clay_card(of))
        .on_press(opens)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seven_blender_9slice_clay_shells_decode_and_match_heron_palette() {
        let pack = assets();
        let expected = [
            (Square::AtWork, Mode::LightGrey, [0x23, 0x60, 0x3F]),
            (Square::Asks, Mode::LightGrey, [0xF5, 0xB6, 0x1A]),
            (Square::Waits, Mode::LightGrey, [0xF3, 0xA0, 0xB6]),
            (Square::Runs, Mode::LightGrey, [0x58, 0xBF, 0xAE]),
            (Square::Open, Mode::LightGrey, [0x22, 0x3A, 0x70]),
            (Square::Stopped, Mode::LightGrey, [0xF5, 0xF4, 0xEC]),
            (Square::Stopped, Mode::Dark, [0x24, 0x29, 0x33]),
        ];
        for (sq, mode, rgb) in expected {
            let slice = pack.shell(sq, mode);
            for c in 0..3 {
                let diff = (slice.center_rgb[c] as i16 - rgb[c] as i16).abs();
                assert!(
                    diff <= 1,
                    "{sq:?} {mode:?} channel {c} center {:?} vs palette {:?}",
                    slice.center_rgb,
                    rgb
                );
            }
        }
    }

    #[test]
    fn crt_screen_accents_all_exceed_high_contrast_threshold() {
        let lum = |c: Color| {
            let lin = |x: f32| {
                if x <= 0.03928 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        };
        let ratio = |a: Color, b: Color| {
            let (l1, l2) = (lum(a), lum(b));
            (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
        };
        assert!(ratio(CRT_INK, CRT_SCREEN) >= 14.0);
        assert!(ratio(CRT_SOFT, CRT_SCREEN) >= 8.0);
        for (sq, _) in Square::KEY {
            let r = ratio(crt_accent(sq), CRT_SCREEN);
            assert!(r >= 7.5, "{sq:?} CRT accent contrast {r:.2} < 7.5");
        }
    }
}
