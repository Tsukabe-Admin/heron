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

/// Canvas layer drawing the 70s/80s/90s broadcast CRT monitor recess, deep Sony-PVM bezel, and
/// pure `#121823` dark phosphor CRT tube glass underneath the scrollable modal content.
struct ModalCrtBezel {
    of: Square,
    mode: Mode,
}

impl<Message> canvas::Program<Message> for ModalCrtBezel {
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
        let w = bounds.width.round().max(48.0);
        let h = bounds.height.round().max(48.0);
        let face = self.of.ground(self.mode.palette());
        let mix = |a: Color, b: Color, t: f32| {
            Color::from_rgb(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t)
        };

        // 1. Sculpted outer clay molding recess (top-left cast shadow, bottom-right warm catch-light)
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::ORIGIN, Size::new(w, h), 22.0.into()),
            mix(face, Color::WHITE, 0.34),
        );
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::ORIGIN, Size::new(w - 1.5, h - 2.0), 21.0.into()),
            mix(face, Color::BLACK, 0.50),
        );
        // 2. Deep charcoal-black broadcast CRT mask collar (`#0b0f17`, stepped inward like a Sony PVM)
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::new(3.0, 4.0), Size::new(w - 6.0, h - 7.0), 19.0.into()),
            CRT_TOP_SHADOW,
        );
        // 3. Molded inner tube flange catching subtle cool phosphor reflection
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::new(7.0, 8.0), Size::new(w - 14.0, h - 15.0), 17.0.into()),
            color!(0x1b2434),
        );
        // 4. Flat matte dark phosphor CRT glass (`#121823`, curved 70s/80s/90s tube corners)
        let gx = 9.0;
        let gy = 10.0;
        let gw = (w - 18.0).max(16.0);
        let gh = (h - 19.0).max(16.0);
        frame.fill(
            &canvas::Path::rounded_rectangle(Point::new(gx, gy), Size::new(gw, gh), 16.0.into()),
            CRT_SCREEN,
        );

        vec![frame.into_geometry()]
    }
}

/// Transparent CRT glass optical overlay rendered ABOVE the scrollable content inside the CRT tube
/// (zero mouse capture so every button, input, and scroll gesture passes straight through):
/// draws curved-tube inner perimeter vignette, top-left glass dome glare, delicate CRT scanlines,
/// and 70s/80s/90s CCTV viewfinder reticle brackets + safe-frame ticks.
struct ModalCrtGlass {
    of: Square,
    active: bool,
}

impl<Message> canvas::Program<Message> for ModalCrtGlass {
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
        let w = bounds.width.round().max(48.0);
        let h = bounds.height.round().max(48.0);
        let gx = 9.0;
        let gy = 10.0;
        let gw = (w - 18.0).max(16.0);
        let gh = (h - 19.0).max(16.0);

        // 1. Curved CRT glass perimeter shading (multi-step radial vignette simulating a convex tube)
        for (inset, width, rad, alpha) in [
            (1.5_f32, 6.0_f32, 15.0_f32, 0.50_f32),
            (5.5, 9.0, 13.0, 0.24),
            (10.5, 11.0, 10.0, 0.10),
            (16.0, 12.0, 8.0, 0.04),
        ] {
            frame.stroke(
                &canvas::Path::rounded_rectangle(
                    Point::new(gx + inset, gy + inset),
                    Size::new((gw - 2.0 * inset).max(8.0), (gh - 2.0 * inset).max(8.0)),
                    rad.into(),
                ),
                canvas::Stroke::default()
                    .with_color(Color::from_rgba(0.0, 0.0, 0.0, alpha))
                    .with_width(width),
            );
        }

        // 2. Curved CRT upper-left tube highlight arc (subtle studio reflection on glass dome)
        frame.fill(
            &canvas::Path::rounded_rectangle(
                Point::new(gx + 18.0, gy + 4.5),
                Size::new((gw * 0.34).min(210.0), 3.0),
                1.5.into(),
            ),
            Color::from_rgba(0.92, 0.96, 1.0, 0.13),
        );
        frame.fill(
            &canvas::Path::rounded_rectangle(
                Point::new(gx + 4.5, gy + 18.0),
                Size::new(2.5, (gh * 0.20).min(104.0)),
                1.25.into(),
            ),
            Color::from_rgba(0.92, 0.96, 1.0, 0.09),
        );

        // 3. Subtle 1 px horizontal CRT scanlines over the entire phosphor glass + content
        // (gentle 8% dark band every 3 px — unmistakably retro CRT while preserving >= 13:1 contrast)
        let scanline = Color::from_rgba(0.0, 0.0, 0.0, 0.08);
        let mut sy = gy + 3.0;
        while sy < gy + gh - 3.0 {
            frame.fill_rectangle(Point::new(gx + 4.0, sy), Size::new(gw - 8.0, 1.0), scanline);
            sy += 3.0;
        }

        // 4. Broadcast CCTV corner viewfinder brackets + mid-edge calibration tick marks
        let accent = crt_accent(self.of);
        let reticle = canvas::Stroke::default()
            .with_color(accent.scale_alpha(if self.active { 0.85 } else { 0.50 }))
            .with_width(1.5);
        let m = 7.0;
        let l = 10.0;
        let corners = [
            (
                Point::new(gx + m, gy + m + l),
                Point::new(gx + m, gy + m),
                Point::new(gx + m + l, gy + m),
            ),
            (
                Point::new(gx + gw - m - l, gy + m),
                Point::new(gx + gw - m, gy + m),
                Point::new(gx + gw - m, gy + m + l),
            ),
            (
                Point::new(gx + m, gy + gh - m - l),
                Point::new(gx + m, gy + gh - m),
                Point::new(gx + m + l, gy + gh - m),
            ),
            (
                Point::new(gx + gw - m - l, gy + gh - m),
                Point::new(gx + gw - m, gy + gh - m),
                Point::new(gx + gw - m, gy + gh - m - l),
            ),
        ];
        for (a, b, c) in corners {
            let mut path = canvas::path::Builder::new();
            path.move_to(a);
            path.line_to(b);
            path.line_to(c);
            frame.stroke(&path.build(), reticle);
        }
        // Faint broadcast safe-frame tick marks centered on top & bottom edges
        let tick = canvas::Stroke::default()
            .with_color(accent.scale_alpha(0.32))
            .with_width(1.0);
        let cx = (gx + gw * 0.5).round();
        for (y0, y1) in [(gy + m, gy + m + 5.0), (gy + gh - m - 5.0, gy + gh - m)] {
            let mut p = canvas::path::Builder::new();
            p.move_to(Point::new(cx, y0));
            p.line_to(Point::new(cx, y1));
            frame.stroke(&p.build(), tick);
        }

        vec![frame.into_geometry()]
    }
}

/// Canvas layer drawing tactile 70s/80s/90s monitor chin hardware details (ventilation louver slots,
/// recessed rotary brightness/contrast dial knobs, and a glowing status LED indicator).
struct MonitorChin {
    of: Square,
    mode: Mode,
    active: bool,
}

impl<Message> canvas::Program<Message> for MonitorChin {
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
        let w = bounds.width.round().max(120.0);
        let h = bounds.height.round().max(18.0);
        let cy = (h * 0.5).round();
        let p = self.mode.palette();
        let face = self.of.ground(p);
        let ink = self.of.ink(p);
        let mix = |a: Color, b: Color, t: f32| {
            Color::from_rgb(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t)
        };
        // Full chassis ink for molded louver recesses & rotary dial notches keeps crisp >= 4.5:1
        // hardware detail on every status housing (including yellow and pink).
        let slot_dark = ink;
        let slot_hi = mix(face, Color::WHITE, 0.34);

        // Left cooling vent louver slots (7 molded pill slots)
        for i in 0..7 {
            let sx = 6.0 + i as f32 * 8.0;
            frame.fill(
                &canvas::Path::rounded_rectangle(Point::new(sx, cy - 3.0), Size::new(4.0, 9.0), 2.0.into()),
                slot_hi,
            );
            frame.fill(
                &canvas::Path::rounded_rectangle(Point::new(sx, cy - 4.0), Size::new(4.0, 9.0), 2.0.into()),
                slot_dark,
            );
        }

        // Right tactile CRT control knobs (Brightness / Contrast / H-Hold) + status power LED
        let led_x = w - 16.0;
        frame.fill(&canvas::Path::circle(Point::new(led_x, cy), 5.0), slot_dark);
        let led_color = if self.active {
            crt_accent(self.of)
        } else {
            mix(crt_accent(self.of), Color::BLACK, 0.20)
        };
        frame.fill(&canvas::Path::circle(Point::new(led_x, cy), 3.2), led_color);
        frame.fill(
            &canvas::Path::circle(Point::new(led_x - 1.0, cy - 1.0), 1.0),
            Color::from_rgba(1.0, 1.0, 1.0, 0.72),
        );

        for i in 0..3 {
            let kx = w - 42.0 - i as f32 * 22.0;
            frame.fill(&canvas::Path::circle(Point::new(kx + 0.5, cy + 1.0), 6.5), slot_dark);
            frame.fill(&canvas::Path::circle(Point::new(kx, cy), 6.5), slot_dark);
            frame.fill(
                &canvas::Path::circle(Point::new(kx, cy), 4.8),
                mix(face, Color::WHITE, 0.16),
            );
            // Molded indicator notch on each rotary knob
            let ang = match i {
                0 => -0.6_f32,
                1 => 0.35,
                _ => -1.1,
            };
            let p1 = Point::new(kx + ang.cos() * 1.0, cy + ang.sin() * 1.0);
            let p2 = Point::new(kx + ang.cos() * 4.2, cy + ang.sin() * 4.2);
            let mut b = canvas::path::Builder::new();
            b.move_to(p1);
            b.line_to(p2);
            frame.stroke(
                &b.build(),
                canvas::Stroke::default().with_color(slot_dark).with_width(1.6),
            );
        }

        vec![frame.into_geometry()]
    }
}

/// Recessed dark phosphor CRT screen well inside a modal security monitor: blends a deep molded
/// Sony-PVM-style CRT casing underneath the scrollable content AND a click-through curved CRT
/// optical glass overlay (vignette, dome glint, subtle 3 px scanlines, CCTV reticles) on top.
pub fn modal_crt_screen<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    of: Square,
    mode: Mode,
    active: bool,
) -> Element<'a, Message> {
    let inner = container(content)
        .padding([22.0, 26.0])
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true);
    Stack::new()
        .push(inner)
        .push_under(
            canvas(ModalCrtBezel { of, mode })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .push(
            canvas(ModalCrtGlass { of, active })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}
/// Sculpted 70s/80s/90s 3D-clay security-monitor modal casing: Blender Cycles 9-slice clay chassis
/// in the monitor's status colour, recessed CRT screen bay with scanlines + viewfinder reticles,
/// and a hardware chin bearing cooling louver vents, rotary CRT dials, a model badge, and a status LED.
pub fn monitor_modal<'a, Message: 'a>(
    header: impl Into<Element<'a, Message>>,
    screen: impl Into<Element<'a, Message>>,
    badge: impl Into<Element<'a, Message>>,
    of: Square,
    mode: Mode,
    active: bool,
    size: Size,
) -> Element<'a, Message> {
    let chin = Stack::new()
        .push(
            container(badge)
                .width(Length::Fill)
                .height(Length::Fixed(22.0))
                .align_x(iced::Center)
                .align_y(iced::Center),
        )
        .push_under(
            canvas(MonitorChin { of, mode, active })
                .width(Length::Fill)
                .height(Length::Fixed(22.0)),
        )
        .width(Length::Fill)
        .height(Length::Fixed(22.0));

    let chassis = iced::widget::column![header.into(), modal_crt_screen(screen, of, mode, active), chin]
        .spacing(8.0)
        .padding([12.0, 18.0])
        .width(Length::Fill)
        .height(Length::Fill);

    let layered = Stack::new()
        .push(chassis)
        .push_under(canvas(ClayShell { of, mode }).width(Length::Fill).height(Length::Fill))
        .width(Length::Fixed(size.width))
        .height(Length::Fixed(size.height));

    container(layered)
        .width(Length::Fixed(size.width))
        .height(Length::Fixed(size.height))
        .style(look::clay_modal_shell)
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
