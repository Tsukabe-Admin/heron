//! Iced `canvas::Program` renderers for Heron Studio:
//! - `Scene`: the 1980s Japanese anime studio (320×180 virtual pixel art, laid out in `room`),
//!   Day/Night lighting, everything on the floor drawn back to front, the focus lens (the
//!   same room drawn again, closer), and click-to-lock hit testing. The CCTV tracking boxes,
//!   labels and lines are `overlay`'s.
//! - `Portrait`: the animated 4× mascot portrait inside the retro RPG dialogue box.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use iced::{
    Color, Element, Fill, Point, Rectangle, Renderer, Size, Theme, color, mouse,
    widget::{
        canvas::{self, Action, Event, Frame, Geometry, Image as CanvasImage, Path, Stroke, Text},
        image::FilterMethod,
        stack,
    },
};

use crate::{
    look::{self, Mode},
    settings::{SkyPhase, SolarBlend},
    studio::{
        Act, clay, overlay,
        room::{
            self, COOLER, COOLER_SPOT, DESKS, DOOR, DOOR_SPOT, PLANT, RACK, STATION, VENDING, VENDING_SPOT, VH, VW,
        },
        sim::{Activity, Facing, Routine, TrackingMode},
        sprites::{Carry, Pose, SpriteKind, draw_overhead, draw_sprite, px},
    },
};

/// Snapshot of one live agent needed to draw its desk, roaming sprite, and CCTV tracking box.
#[derive(Clone, Debug)]
pub struct AgentView {
    pub id: String,
    pub short_id: String,
    pub desk: usize,
    pub sprite: SpriteKind,
    pub activity: Activity,
    pub routine: Routine,
    pub x: f32,
    pub y: f32,
    pub at_desk: bool,
    /// On its way somewhere, not standing or sitting.
    pub walking: bool,
    /// Mirrored, because it last walked to the right.
    pub flip: bool,
    /// Four-way world facing for 3D claymation locomotion and prop interaction.
    pub facing: Facing,
    /// Continuous normalized stride phase (`0.0..1.0`) while walking.
    pub stride_phase: f32,
    /// The clock its sprite moves by (`draw_sprite`'s `tick`).
    pub clock: u64,
    pub stepped_out: bool,
    pub pose: Pose,
    pub carry: Carry,
    pub status_tag: &'static str,
    pub owns_sandbox: bool,
    pub uses_local_model: bool,
}

/// Snapshot of a running sandbox or local model runtime for the right-side hardware corner.
#[derive(Clone, Default, Debug)]
pub struct HardwareView {
    pub sandbox_label: Option<String>,
    pub sandbox_active: bool,
    pub local_label: Option<String>,
    pub local_detail: Option<String>,
}

/// Complete immutable frame data borrowed by the Studio `canvas::Program`.
pub struct Scene {
    /// Whether the clay room is the one drawn: it takes any scale, the pixel room whole ones.
    pub clay: bool,
    pub solar: SolarBlend,
    pub tracking: TrackingMode,
    pub yolo_props: bool,
    pub scanlines: bool,
    pub tick: u64,
    pub primary_id: Option<String>,
    pub agents: Vec<AgentView>,
    pub hardware: HardwareView,
    /// The part of the canvas Studio's readout lies over: no label or line is drawn there.
    pub covered: Option<Rectangle>,
    /// Smoothly animated interactive room prop intensities (`0.0..=1.0`).
    pub door_open: f32,
    pub vending_active: f32,
    pub cooler_active: f32,
}

/// Animated mascot portrait for the RPG dialogue box, Wall cards, and Agent detail sheet.
pub struct Portrait {
    pub kind: SpriteKind,
    pub mode: Mode,
    pub clay: bool,
    pub tick: u64,
    pub pose: Pose,
    pub carry: Carry,
}
struct RoomPalette {
    wall: Color,
    wall_shade: Color,
    baseboard: Color,
    floor: Color,
    floor_tile: Color,
    sunbeam: Option<Color>,
    window_sky: Color,
    window_sky2: Color,
    building: Color,
    building_lit: Color,
    blind: Color,
    blind_shade: Color,
    desk_top: Color,
    desk_edge: Color,
    desk_leg: Color,
    desk_mat: Color,
    crt_body: Color,
    crt_shade: Color,
    crt_off: Color,
    chair: Color,
    shelf: Color,
    shelf_dark: Color,
    rack: Color,
    rack_face: Color,
    lamp_glow: Option<Color>,
    cctv_tint: Color,
    scanline: Color,
    night: bool,
}

impl RoomPalette {
    fn of(mode: Mode) -> Self {
        match mode {
            Mode::LightGrey => Self {
                wall: color!(0xdcdcd2),
                wall_shade: color!(0xc7c7bc),
                baseboard: color!(0x9d9e94),
                floor: color!(0xcfcfc4),
                floor_tile: color!(0xc4c4b8),
                sunbeam: Some(color!(0xfffae0).scale_alpha(0.28)),
                window_sky: color!(0x9ec4d9),
                window_sky2: color!(0xc8e0eb),
                building: color!(0x7693a6),
                building_lit: color!(0xd5e4ec),
                blind: color!(0xecece4),
                blind_shade: color!(0xb5b7ae),
                desk_top: color!(0xd6b992),
                desk_edge: color!(0xa88760),
                desk_leg: color!(0x5e5e64),
                desk_mat: color!(0x4d7a66),
                crt_body: color!(0xd8d4c5),
                crt_shade: color!(0xa9a495),
                crt_off: color!(0x343b42),
                chair: color!(0x3d5478),
                shelf: color!(0x9c7b56),
                shelf_dark: color!(0x74593c),
                rack: color!(0x313b4d),
                rack_face: color!(0x222a38),
                lamp_glow: None,
                cctv_tint: color!(0x142a24).scale_alpha(0.04),
                scanline: color!(0x0f161c).scale_alpha(0.08),
                night: false,
            },
            Mode::Dark => Self {
                wall: color!(0x1e2638),
                wall_shade: color!(0x161d2c),
                baseboard: color!(0x101622),
                floor: color!(0x1a2232),
                floor_tile: color!(0x151c2a),
                sunbeam: None,
                window_sky: color!(0x0d1529),
                window_sky2: color!(0x192647),
                building: color!(0x0b1120),
                building_lit: color!(0xf5b61a),
                blind: color!(0x2b3752),
                blind_shade: color!(0x182135),
                desk_top: color!(0x6d5b49),
                desk_edge: color!(0x493c30),
                desk_leg: color!(0x252c3b),
                desk_mat: color!(0x21463b),
                crt_body: color!(0x767b87),
                crt_shade: color!(0x4b505c),
                crt_off: color!(0x131922),
                chair: color!(0x2a3f66),
                shelf: color!(0x564536),
                shelf_dark: color!(0x3b2e24),
                rack: color!(0x1d2638),
                rack_face: color!(0x121926),
                lamp_glow: Some(color!(0xf5c666).scale_alpha(0.14)),
                cctv_tint: color!(0x18403a).scale_alpha(0.07),
                scanline: Color::BLACK.scale_alpha(0.22),
                night: true,
            },
        }
    }
}

/// How many of the room's rows may be cut off to fit a whole-number scale: empty floor at the
/// bottom first, then bare wall above the window.
const SPARE_BELOW: f32 = 12.0;
const SPARE_ABOVE: f32 = 6.0;

/// How the 320×180 room lies on the canvas.
#[derive(Clone, Copy, Debug)]
pub(super) struct View {
    /// Where the room's top-left corner is drawn: above the canvas when rows are cut off.
    pub origin: Point,
    /// Canvas pixels to one of the room's. A whole number wherever the canvas has room for
    /// the room at twice its size or more, so that every pixel of a sprite is exactly as
    /// large as the next.
    pub scale: f32,
    /// The part of the canvas the room fills.
    pub rect: Rectangle,
}

/// The smallest whole-number scale the room is drawn at. A canvas too small for it gets the
/// room stretched to fit instead, its pixels uneven: at its own size the room is too small
/// to make anything out in.
const LEAST_WHOLE: f32 = 2.0;

/// Lays the room onto a canvas of `bounds`, centred: at the largest scale that fits its width
/// and all but the spare rows of its height. The pixel room takes whole numbers only; a
/// `smooth` room (the clay one, whose pictures are renders four times the room's size, drawn
/// filtered) takes any scale, so it fills the canvas from side to side at every width.
pub(super) fn viewport(bounds: Size, smooth: bool) -> View {
    let most = (bounds.width / VW).min(bounds.height / (VH - SPARE_BELOW - SPARE_ABOVE));
    let scale = if smooth {
        most.max(0.25)
    } else if most.floor() >= LEAST_WHOLE {
        most.floor()
    } else {
        (bounds.width / VW).min(bounds.height / VH).max(0.25)
    };
    // Rounded, not cut: `320 × (width / 320)` may come out a hair under `width`, and a cut
    // would leave one empty pixel at the side.
    let width = (VW * scale).round().min(bounds.width.floor());
    let all = (VH * scale).floor();
    let height = all.min(bounds.height.floor());
    let cut_above = (all - height - SPARE_BELOW * scale).max(0.0);
    let left = ((bounds.width - width) * 0.5).floor().max(0.0);
    let top = ((bounds.height - height) * 0.5).floor().max(0.0);
    View {
        origin: Point::new(left, top - cut_above),
        scale,
        rect: Rectangle::new(Point::new(left, top), Size::new(width, height)),
    }
}

/// The camera's own words in the top corners of its picture, and where they are.
pub(super) struct Hud {
    camera_text: String,
    pub camera: Rectangle,
    /// The clock, when the picture is wide enough for it beside the camera's name.
    pub clock: Option<Rectangle>,
}

impl Scene {
    /// The agent the camera follows, while the focus lens is shown for it.
    pub(super) fn focused(&self) -> Option<&AgentView> {
        if self.tracking == TrackingMode::Off {
            return None;
        }
        let primary = self
            .primary_id
            .as_deref()
            .and_then(|id| self.agents.iter().find(|a| a.id == id))?;
        let shown = !primary.stepped_out && (self.tracking == TrackingMode::All || primary.activity.is_active());
        shown.then_some(primary)
    }

    fn hud(&self, view: &View) -> Hud {
        let Rectangle { x, y, width, .. } = view.rect;
        // Compact below 480 px, so that it never runs into the clock.
        let camera_text = if width < 480.0 {
            format!("CAM 01 [{}]", self.tracking.hud_tag())
        } else {
            format!("CAM 01 - HERON STUDIO [{}]", self.tracking.hud_tag())
        };
        let camera = Rectangle::new(
            Point::new(x + 18.0, y + 14.0),
            Size::new(camera_text.chars().count() as f32 * 7.8 + 16.0, 22.0),
        );
        let clock_width = 176.0;
        let clock_x = x + (width - clock_width - 18.0).max(18.0);
        let clock = (camera.x + camera.width + 8.0 <= clock_x)
            .then(|| Rectangle::new(Point::new(clock_x, y + 14.0), Size::new(clock_width, 40.0)));
        Hud {
            camera_text,
            camera,
            clock,
        }
    }

    /// Resolves a canvas click position into the topmost clicked agent ID: the focus lens
    /// first (a click on it never reaches what it covers), then visible sprites from the
    /// front of the room to the back, then desks.
    fn hit_test(&self, bounds_size: Size, pos: Point) -> Option<String> {
        let view = viewport(bounds_size, self.clay);
        if let Some(agent) = self.focused()
            && overlay::Lens::of(agent, &view).outer.contains(pos)
        {
            return Some(agent.id.clone());
        }
        let vx = (pos.x - view.origin.x) / view.scale;
        let vy = (pos.y - view.origin.y) / view.scale;

        let mut visible: Vec<&AgentView> = self.agents.iter().filter(|a| !a.stepped_out).collect();
        visible.sort_by(|a, b| a.y.total_cmp(&b.y));
        for agent in visible.into_iter().rev() {
            if vx >= agent.x - 4.0 && vx <= agent.x + 24.0 && vy >= agent.y - 4.0 && vy <= agent.y + 20.0 {
                return Some(agent.id.clone());
            }
        }

        for agent in &self.agents {
            let (dx, dy, _) = DESKS[agent.desk % DESKS.len()];
            if vx >= dx - 4.0 && vx <= dx + 52.0 && vy >= dy - 10.0 && vy <= dy + 30.0 {
                return Some(agent.id.clone());
            }
        }
        None
    }
}

impl canvas::Program<Act> for Scene {
    type State = ();

    fn update(
        &self,
        _: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Act>> {
        let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event else {
            return None;
        };
        let pos = cursor.position_in(bounds)?;
        let id = self.hit_test(bounds.size(), pos)?;
        Some(Action::publish(Act::Lock(id)).and_capture())
    }

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let p = RoomPalette::of(self.solar.pixel_mode());
        let view = viewport(bounds.size(), self.clay);
        let hud = self.hud(&view);
        let lens = self.focused().map(|agent| (agent, overlay::Lens::of(agent, &view)));
        let mut layers = Vec::with_capacity(6);

        // Layer 0: the matte around the camera's picture, which is what Studio lies on
        let mut bg = Frame::new(renderer, bounds.size());
        bg.fill_rectangle(Point::ORIGIN, bounds.size(), look::DARK.wall);
        layers.push(bg.into_geometry());

        // Layer 1: the room, what stands in it, and the tracking boxes, labels and lines
        let mut stage = Frame::new(renderer, bounds.size());
        stage.with_clip(view.rect, |f| {
            self.draw_room(f, &p, view.origin, view.scale);
            self.draw_floor(f, &p, view.origin, view.scale);
            if self.tracking != TrackingMode::Off {
                overlay::draw(self, f, &view, lens.as_ref().map(|(_, lens)| lens), &hud);
            }
        });
        layers.push(stage.into_geometry());

        // Layers 2-4: the focus lens: its plate, the room again through it, its header and
        // rim. Each clip is a layer of its own: a clipped frame's shapes are drawn before its
        // parent's, whatever the order they were made in.
        if let Some((agent, lens)) = &lens {
            let mut plate = Frame::new(renderer, bounds.size());
            plate.with_clip(view.rect, |f| lens.draw_plate(f));
            layers.push(plate.into_geometry());

            let mut picture = Frame::new(renderer, bounds.size());
            picture.with_clip(lens.body, |f| {
                let origin = lens.origin();
                self.draw_room(f, &p, origin, lens.zoom);
                self.draw_floor(f, &p, origin, lens.zoom);
                lens.draw_sight(f, self.scanlines.then_some(p.scanline));
            });
            layers.push(picture.into_geometry());

            let mut chrome = Frame::new(renderer, bounds.size());
            chrome.with_clip(view.rect, |f| lens.draw_chrome(f, &view, agent));
            layers.push(chrome.into_geometry());
        }

        // Layer 5: tint, scanlines, viewfinder brackets, camera name and clock
        let mut top = Frame::new(renderer, bounds.size());
        top.with_clip(view.rect, |f| self.draw_cctv_chrome(f, &p, &view, &hud));
        layers.push(top.into_geometry());

        layers
    }
}

impl Scene {
    fn draw_room(&self, frame: &mut Frame, p: &RoomPalette, origin: Point, scale: f32) {
        let tick = self.tick;

        // Back wall & tiled 1980s office linoleum floor
        px(frame, origin, 0.0, 0.0, VW, 50.0, scale, p.wall);
        px(frame, origin, 0.0, 44.0, VW, 4.0, scale, p.wall_shade);
        px(frame, origin, 0.0, 48.0, VW, 3.0, scale, p.baseboard);
        px(frame, origin, 0.0, 51.0, VW, VH - 51.0, scale, p.floor);
        let mut ty = 52.0;
        while ty < VH {
            px(frame, origin, 0.0, ty, VW, 1.0, scale, p.floor_tile);
            ty += 16.0;
        }
        let mut tx = 0.0;
        while tx < VW {
            px(frame, origin, tx, 51.0, 1.0, VH - 51.0, scale, p.floor_tile);
            tx += 24.0;
        }

        // Back window with venetian blinds + 1980s Tokyo skyline
        px(frame, origin, 16.0, 7.0, 94.0, 34.0, scale, p.baseboard);
        px(frame, origin, 18.0, 9.0, 90.0, 30.0, scale, p.window_sky);
        px(frame, origin, 18.0, 24.0, 90.0, 15.0, scale, p.window_sky2);
        const BLDGS: [(f32, f32, f32, f32); 7] = [
            (20.0, 19.0, 10.0, 20.0),
            (31.0, 15.0, 12.0, 24.0),
            (45.0, 21.0, 9.0, 18.0),
            (56.0, 13.0, 14.0, 26.0),
            (72.0, 18.0, 11.0, 21.0),
            (85.0, 16.0, 10.0, 23.0),
            (96.0, 22.0, 11.0, 17.0),
        ];
        for (bx, by, bw, bh) in BLDGS {
            px(frame, origin, bx, by, bw, bh, scale, p.building);
            if p.night {
                let mut wy = by + 3.0;
                while wy < 36.0 {
                    let mut wx = bx + 2.0;
                    while wx < bx + bw - 2.0 {
                        let hash = (wx as u32) * 7 + (wy as u32) * 3;
                        if !hash.is_multiple_of(5) {
                            let win = if ((wx as u32) + (wy as u32)).is_multiple_of(7) {
                                color!(0xf3a0b6)
                            } else {
                                p.building_lit
                            };
                            px(frame, origin, wx, wy, 1.0, 1.0, scale, win);
                        }
                        wx += 3.0;
                    }
                    wy += 4.0;
                }
            }
        }
        let mut sy = 10.0;
        while sy < 37.0 {
            px(frame, origin, 18.0, sy, 90.0, 1.0, scale, p.blind);
            px(frame, origin, 18.0, sy + 1.0, 90.0, 1.0, scale, p.blind_shade);
            sy += 4.0;
        }
        px(frame, origin, 62.0, 9.0, 2.0, 30.0, scale, p.baseboard);
        px(frame, origin, 104.0, 11.0, 1.0, 26.0, scale, p.blind);
        if let Some(sun) = p.sunbeam {
            let beam = Path::new(|b| {
                b.move_to(Point::new(origin.x + 20.0 * scale, origin.y + 51.0 * scale));
                b.line_to(Point::new(origin.x + 106.0 * scale, origin.y + 51.0 * scale));
                b.line_to(Point::new(origin.x + 128.0 * scale, origin.y + 96.0 * scale));
                b.line_to(Point::new(origin.x + 36.0 * scale, origin.y + 96.0 * scale));
                b.close();
            });
            frame.fill(&beam, sun);
        }

        // Heron 9-square Ikko Tanaka poster
        px(frame, origin, 120.0, 10.0, 26.0, 28.0, scale, color!(0x1f2421));
        px(frame, origin, 121.0, 11.0, 24.0, 26.0, scale, color!(0xfafbf8));
        const SQUARES: [Color; 9] = [
            color!(0x23603f),
            color!(0xf5b61a),
            color!(0x223a70),
            color!(0xf3a0b6),
            color!(0xfafbf8),
            color!(0x58bfae),
            color!(0xe2452b),
            color!(0x223a70),
            color!(0x23603f),
        ];
        for r in 0..3 {
            for c in 0..3 {
                px(
                    frame,
                    origin,
                    124.0 + (c as f32) * 6.0,
                    13.0 + (r as f32) * 6.0,
                    6.0,
                    6.0,
                    scale,
                    SQUARES[r * 3 + c],
                );
            }
        }
        px(frame, origin, 132.0, 16.0, 2.0, 9.0, scale, color!(0x1f2421));
        px(frame, origin, 130.0, 17.0, 3.0, 2.0, scale, color!(0x1f2421));
        px(frame, origin, 132.0, 25.0, 1.0, 4.0, scale, color!(0x1f2421));
        px(frame, origin, 124.0, 33.0, 18.0, 2.0, scale, color!(0x1f2421));

        // Classic studio wall clock
        px(frame, origin, 152.0, 12.0, 13.0, 13.0, scale, color!(0x1f2421));
        px(frame, origin, 153.0, 13.0, 11.0, 11.0, scale, color!(0xfafbf8));
        px(frame, origin, 158.0, 15.0, 1.0, 4.0, scale, color!(0x1f2421));
        px(frame, origin, 158.0, 18.0, 4.0, 1.0, scale, color!(0xe2452b));

        // 80s anime studio shelf (RX-78, Eva-01, manga spines, VHS) & genga corkboard
        px(frame, origin, 172.0, 22.0, 62.0, 3.0, scale, p.shelf);
        px(frame, origin, 172.0, 25.0, 62.0, 2.0, scale, p.shelf_dark);
        // RX-78 silhouette
        px(frame, origin, 177.0, 11.0, 3.0, 2.0, scale, color!(0xf5b61a));
        px(frame, origin, 177.0, 12.0, 3.0, 2.0, scale, color!(0xfafbf8));
        px(frame, origin, 175.0, 14.0, 7.0, 4.0, scale, color!(0x3b65b8));
        px(frame, origin, 176.0, 15.0, 5.0, 2.0, scale, color!(0xe2452b));
        px(frame, origin, 174.0, 14.0, 1.0, 5.0, scale, color!(0xfafbf8));
        px(frame, origin, 182.0, 14.0, 1.0, 5.0, scale, color!(0xfafbf8));
        px(frame, origin, 176.0, 18.0, 2.0, 4.0, scale, color!(0xfafbf8));
        px(frame, origin, 179.0, 18.0, 2.0, 4.0, scale, color!(0xfafbf8));
        // Eva-01 silhouette
        px(frame, origin, 190.0, 10.0, 1.0, 2.0, scale, color!(0x784ba0));
        px(frame, origin, 189.0, 12.0, 3.0, 2.0, scale, color!(0x784ba0));
        px(frame, origin, 187.0, 13.0, 2.0, 4.0, scale, color!(0x784ba0));
        px(frame, origin, 192.0, 13.0, 2.0, 4.0, scale, color!(0x784ba0));
        px(frame, origin, 189.0, 14.0, 3.0, 4.0, scale, color!(0x58bfae));
        px(frame, origin, 189.0, 18.0, 1.0, 4.0, scale, color!(0x784ba0));
        px(frame, origin, 191.0, 18.0, 1.0, 4.0, scale, color!(0x784ba0));
        // Manga spines & VHS
        const SPINES: [Color; 7] = [
            color!(0xe2452b),
            color!(0xf5b61a),
            color!(0xfafbf8),
            color!(0x58bfae),
            color!(0xf3a0b6),
            color!(0x223a70),
            color!(0xe07a58),
        ];
        for (i, col) in SPINES.iter().enumerate() {
            let h = 7.0 + (i % 2) as f32;
            px(frame, origin, 200.0 + (i as f32) * 3.0, 22.0 - h, 2.0, h, scale, *col);
        }
        px(frame, origin, 223.0, 19.0, 9.0, 3.0, scale, color!(0x1f2421));
        px(frame, origin, 224.0, 20.0, 5.0, 1.0, scale, color!(0xf5b61a));
        // Corkboard with genga sheets
        px(frame, origin, 174.0, 29.0, 58.0, 15.0, scale, color!(0x8b6b47));
        px(frame, origin, 175.0, 30.0, 56.0, 13.0, scale, color!(0xa88358));
        px(frame, origin, 178.0, 32.0, 11.0, 9.0, scale, color!(0xf5e396));
        px(frame, origin, 193.0, 31.0, 13.0, 10.0, scale, color!(0xf3a0b6));
        px(frame, origin, 195.0, 33.0, 9.0, 5.0, scale, color!(0x223a70));
        px(frame, origin, 210.0, 32.0, 10.0, 9.0, scale, color!(0xfafbf8));
        px(frame, origin, 212.0, 34.0, 6.0, 4.0, scale, color!(0x58bfae));

        // Break corner: water cooler and red 1980s Japanese vending machine, against the wall
        let (cx, cy) = (COOLER.x, COOLER.y);
        px(frame, origin, cx, cy + 12.0, 14.0, 21.0, scale, color!(0x171c26));
        px(frame, origin, cx + 1.0, cy + 13.0, 12.0, 19.0, scale, color!(0xdfe5ec));
        px(frame, origin, cx + 2.0, cy, 10.0, 12.0, scale, color!(0x171c26));
        px(frame, origin, cx + 3.0, cy + 1.0, 8.0, 10.0, scale, color!(0x7ec8f7));
        px(frame, origin, cx + 4.0, cy + 2.0, 2.0, 7.0, scale, color!(0xcfeeff));
        px(frame, origin, cx + 3.0, cy + 16.0, 8.0, 6.0, scale, color!(0x2b3545));
        px(frame, origin, cx + 5.0, cy + 17.0, 2.0, 2.0, scale, color!(0x4d6bfe));
        px(frame, origin, cx + 8.0, cy + 17.0, 2.0, 2.0, scale, color!(0xe2452b));
        px(frame, origin, cx + 14.0, cy + 15.0, 3.0, 5.0, scale, color!(0xfafbf8));
        let at_cooler = self
            .agents
            .iter()
            .any(|a| a.routine == Routine::Cooler && (a.x - COOLER_SPOT.0).hypot(a.y - COOLER_SPOT.1) < 4.0);
        if at_cooler && tick.is_multiple_of(2) {
            px(frame, origin, cx + 5.0, cy + 19.0, 1.0, 3.0, scale, color!(0x7ec8f7));
        }

        let (vx, vy) = (VENDING.x, VENDING.y);
        px(frame, origin, vx, vy, VENDING.w, VENDING.h, scale, color!(0x1a202c));
        px(frame, origin, vx + 1.0, vy + 1.0, 24.0, 36.0, scale, color!(0xc93b2b));
        let glass = if p.night { color!(0xd6eef5) } else { color!(0xe8f2f5) };
        px(frame, origin, vx + 3.0, vy + 3.0, 20.0, 16.0, scale, glass);
        const CANS: [Color; 6] = [
            color!(0x223a70),
            color!(0x58bfae),
            color!(0xf5b61a),
            color!(0x23603f),
            color!(0x4d6bfe),
            color!(0xe07a58),
        ];
        for i in 0..6 {
            let can_x = vx + 4.0 + (i as f32) * 3.0;
            px(frame, origin, can_x, vy + 5.0, 2.0, 4.0, scale, CANS[i]);
            px(frame, origin, can_x, vy + 12.0, 2.0, 4.0, scale, CANS[(i + 2) % 6]);
        }
        px(frame, origin, vx + 3.0, vy + 23.0, 15.0, 9.0, scale, color!(0x1f2421));
        let at_vending = self
            .agents
            .iter()
            .any(|a| a.routine == Routine::Vending && (a.x - VENDING_SPOT.0).hypot(a.y - VENDING_SPOT.1) < 4.0);
        if at_vending {
            px(frame, origin, vx + 8.0, vy + 28.0, 4.0, 3.0, scale, color!(0xf5b61a));
        }
        let coin = if at_vending && tick.is_multiple_of(2) {
            color!(0x38d97c)
        } else {
            color!(0xf5b61a)
        };
        px(frame, origin, vx + 20.0, vy + 23.0, 3.0, 5.0, scale, coin);
    }

    /// The studio EXIT door in the left wall, with its green Japanese exit sign over it.
    fn draw_door(&self, frame: &mut Frame, p: &RoomPalette, origin: Point, scale: f32) {
        let (x, y) = (DOOR.x, DOOR.y);
        let door_busy = self
            .agents
            .iter()
            .any(|a| a.routine == Routine::Away && (a.x - DOOR_SPOT.0).hypot(a.y - DOOR_SPOT.1) < 18.0);
        px(frame, origin, x + 2.0, y - 9.0, 15.0, 7.0, scale, color!(0x101512));
        px(frame, origin, x + 3.0, y - 8.0, 13.0, 5.0, scale, color!(0x23603f));
        px(frame, origin, x + 5.0, y - 7.0, 3.0, 3.0, scale, color!(0xfafbf8));
        px(frame, origin, x + 10.0, y - 7.0, 4.0, 1.0, scale, color!(0xfafbf8));
        px(frame, origin, x + 10.0, y - 5.0, 3.0, 1.0, scale, color!(0xfafbf8));
        px(frame, origin, x, y, DOOR.w, DOOR.h, scale, color!(0x171c26));
        if door_busy {
            let hall = if p.night { color!(0x3b4863) } else { color!(0xf2efe4) };
            px(frame, origin, x + 1.0, y + 1.0, 8.0, 30.0, scale, hall);
            px(frame, origin, x + 6.0, y + 1.0, 3.0, 30.0, scale, color!(0x7c654d));
        } else {
            px(frame, origin, x + 1.0, y + 1.0, 8.0, 30.0, scale, color!(0x7c654d));
            px(frame, origin, x + 2.0, y + 3.0, 5.0, 11.0, scale, color!(0x69543e));
            px(frame, origin, x + 6.0, y + 17.0, 2.0, 2.0, scale, color!(0xf5b61a));
        }
    }

    /// The potted plant in the corner by the door.
    fn draw_plant(frame: &mut Frame, origin: Point, scale: f32) {
        let (x, y) = (PLANT.x, PLANT.y);
        px(frame, origin, x + 1.0, y + 12.0, 10.0, 8.0, scale, color!(0xb85c3a));
        px(frame, origin, x, y + 11.0, 12.0, 2.0, scale, color!(0xd17350));
        px(frame, origin, x + 2.0, y + 3.0, 8.0, 8.0, scale, color!(0x23603f));
        px(frame, origin, x, y + 5.0, 4.0, 4.0, scale, color!(0x2f7d53));
        px(frame, origin, x + 8.0, y + 4.0, 4.0, 5.0, scale, color!(0x2f7d53));
        px(frame, origin, x + 4.0, y, 4.0, 4.0, scale, color!(0x3ca16b));
    }

    /// The sandbox rack: three units, their lights on while a sandbox runs.
    fn draw_rack(&self, frame: &mut Frame, p: &RoomPalette, origin: Point, scale: f32) {
        let (x, y) = (RACK.x, RACK.y);
        let tick = self.tick;
        px(frame, origin, x, y, RACK.w, RACK.h, scale, color!(0x101512));
        px(
            frame,
            origin,
            x + 1.0,
            y + 1.0,
            RACK.w - 2.0,
            RACK.h - 2.0,
            scale,
            p.rack,
        );
        for row in 0..3 {
            let unit_y = y + 3.0 + (row as f32) * 8.0;
            px(frame, origin, x + 3.0, unit_y, RACK.w - 6.0, 6.0, scale, p.rack_face);
            let led = if self.hardware.sandbox_label.is_some() {
                if (tick + row as u64).is_multiple_of(2) {
                    color!(0x38d97c)
                } else {
                    color!(0x1d5234)
                }
            } else {
                color!(0x2a354a)
            };
            px(frame, origin, x + 5.0, unit_y + 2.0, 2.0, 2.0, scale, led);
            let led2 = if self.hardware.sandbox_label.is_some() && row == 0 {
                color!(0x58bfae)
            } else {
                color!(0x2e4783)
            };
            px(frame, origin, x + 9.0, unit_y + 2.0, 2.0, 2.0, scale, led2);
            px(
                frame,
                origin,
                x + 14.0,
                unit_y + 2.0,
                RACK.w - 20.0,
                2.0,
                scale,
                color!(0x2a354a),
            );
        }
    }

    /// The local model's station: a bench with a tower on it, and the llama when a model runs.
    fn draw_station(&self, frame: &mut Frame, p: &RoomPalette, origin: Point, scale: f32) {
        let (x, y) = (STATION.x, STATION.y);
        let tick = self.tick;
        px(frame, origin, x, y + 8.0, STATION.w, 18.0, scale, color!(0x101512));
        px(frame, origin, x + 1.0, y + 9.0, 44.0, 16.0, scale, p.desk_top);
        px(frame, origin, x + 1.0, y + 22.0, 44.0, 3.0, scale, p.desk_edge);
        px(frame, origin, x + 28.0, y, 16.0, 18.0, scale, color!(0x101512));
        px(frame, origin, x + 29.0, y + 1.0, 14.0, 16.0, scale, p.rack_face);
        let has_local = self.hardware.local_label.is_some();
        let lit = |on: Color| if has_local { on } else { color!(0x2a354a) };
        px(
            frame,
            origin,
            x + 31.0,
            y + 4.0,
            10.0,
            2.0,
            scale,
            lit(color!(0x58bfae)),
        );
        px(frame, origin, x + 31.0, y + 8.0, 7.0, 2.0, scale, lit(color!(0xf5b61a)));
        let pulse = if has_local && tick.is_multiple_of(2) {
            color!(0x38d97c)
        } else {
            color!(0x23603f)
        };
        px(frame, origin, x + 31.0, y + 12.0, 2.0, 2.0, scale, pulse);
        if has_local {
            draw_sprite(
                frame,
                SpriteKind::Local,
                origin,
                x + 3.0,
                y,
                tick,
                scale,
                Pose::Working,
                Carry::None,
                false,
            );
        }
    }

    /// Everything that stands on the floor, drawn from the back of the room to the front in
    /// the order of where its feet are, so that whatever stands behind something is hidden
    /// by it.
    fn draw_floor(&self, frame: &mut Frame, p: &RoomPalette, origin: Point, scale: f32) {
        enum Piece<'a> {
            Desk(usize),
            Plant,
            Door,
            Rack,
            Station,
            Sprite(&'a AgentView),
        }
        let mut pieces: Vec<(f32, Piece)> = Vec::with_capacity(DESKS.len() + 4 + self.agents.len());
        pieces.extend((0..DESKS.len()).map(|desk| (room::desk_box(desk).bottom(), Piece::Desk(desk))));
        pieces.push((PLANT.bottom(), Piece::Plant));
        pieces.push((DOOR.bottom(), Piece::Door));
        pieces.push((RACK.bottom(), Piece::Rack));
        pieces.push((STATION.bottom(), Piece::Station));
        for agent in self.agents.iter().filter(|a| !a.stepped_out) {
            // Never behind its own desk: it sits on the chair in front of it, and steps out
            // of that chair towards the camera.
            let own = room::desk_box(agent.desk);
            let mut feet = agent.y + room::SPRITE_H;
            if room::sprite_box(agent.x, agent.y).overlaps(own) {
                feet = feet.max(own.bottom() + 0.5);
            }
            pieces.push((feet, Piece::Sprite(agent)));
        }
        // (The sort keeps the order above for equal feet: furniture under sprites.)
        pieces.sort_by(|a, b| a.0.total_cmp(&b.0));

        for (_, piece) in pieces {
            match piece {
                Piece::Desk(desk) => {
                    let occupant = self.agents.iter().find(|a| a.desk == desk);
                    self.draw_desk(frame, p, desk, occupant, origin, scale);
                }
                Piece::Plant => Self::draw_plant(frame, origin, scale),
                Piece::Door => self.draw_door(frame, p, origin, scale),
                Piece::Rack => self.draw_rack(frame, p, origin, scale),
                Piece::Station => self.draw_station(frame, p, origin, scale),
                Piece::Sprite(agent) => draw_sprite(
                    frame,
                    agent.sprite,
                    origin,
                    agent.x,
                    agent.y,
                    agent.clock,
                    scale,
                    agent.pose,
                    agent.carry,
                    agent.flip,
                ),
            }
        }
    }

    fn draw_desk(
        &self,
        frame: &mut Frame,
        p: &RoomPalette,
        desk_idx: usize,
        agent: Option<&AgentView>,
        origin: Point,
        scale: f32,
    ) {
        let (dx, dy, _) = DESKS[desk_idx % DESKS.len()];
        let tick = self.tick;
        let active = agent.is_some_and(|a| matches!(a.activity, Activity::Working | Activity::Thinking));
        let watching_yt =
            agent.is_some_and(|a| a.activity == Activity::Waiting && a.routine == Routine::YouTube && a.at_desk);

        if let Some(glow) = p.lamp_glow
            && (active || watching_yt)
        {
            px(frame, origin, dx - 4.0, dy - 6.0, 56.0, 36.0, scale, glow);
        }

        px(
            frame,
            origin,
            dx + 2.0,
            dy + 24.0,
            44.0,
            4.0,
            scale,
            Color::BLACK.scale_alpha(0.20),
        );
        px(frame, origin, dx + 3.0, dy + 19.0, 3.0, 7.0, scale, p.desk_leg);
        px(frame, origin, dx + 42.0, dy + 19.0, 3.0, 7.0, scale, p.desk_leg);

        // Tabletop, cutting mat, animation papers, green tea mug
        px(frame, origin, dx, dy + 4.0, 48.0, 16.0, scale, color!(0x101512));
        px(frame, origin, dx + 1.0, dy + 5.0, 46.0, 12.0, scale, p.desk_top);
        px(frame, origin, dx + 1.0, dy + 17.0, 46.0, 2.0, scale, p.desk_edge);
        px(frame, origin, dx + 4.0, dy + 8.0, 22.0, 7.0, scale, p.desk_mat);
        px(frame, origin, dx + 36.0, dy + 7.0, 8.0, 7.0, scale, color!(0xfafbf8));
        px(frame, origin, dx + 37.0, dy + 9.0, 6.0, 1.0, scale, color!(0x9aa5b4));
        px(frame, origin, dx + 29.0, dy + 11.0, 4.0, 4.0, scale, color!(0xfafbf8));
        px(frame, origin, dx + 30.0, dy + 11.0, 2.0, 1.0, scale, color!(0x23603f));

        // Gooseneck desk lamp
        px(frame, origin, dx + 3.0, dy + 5.0, 3.0, 2.0, scale, color!(0x2e4783));
        px(frame, origin, dx + 4.0, dy, 1.0, 5.0, scale, color!(0x8b93a0));
        px(
            frame,
            origin,
            dx + 4.0,
            dy,
            4.0,
            2.0,
            scale,
            if active || watching_yt {
                color!(0xf5b61a)
            } else {
                color!(0x5e687a)
            },
        );

        // 1980s PC-98 CRT monitor
        px(frame, origin, dx + 14.0, dy - 6.0, 18.0, 13.0, scale, color!(0x101512));
        px(frame, origin, dx + 15.0, dy - 5.0, 16.0, 11.0, scale, p.crt_body);
        px(frame, origin, dx + 15.0, dy + 4.0, 16.0, 2.0, scale, p.crt_shade);

        match agent {
            None => px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 7.0, scale, p.crt_off),
            Some(a) if a.activity == Activity::Asking => {
                px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 7.0, scale, color!(0x3b3010));
                px(frame, origin, dx + 22.0, dy - 2.0, 2.0, 3.0, scale, color!(0xf5b61a));
                px(frame, origin, dx + 22.0, dy + 2.0, 2.0, 1.0, scale, color!(0xf5b61a));
            }
            Some(_) if active => {
                px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 7.0, scale, color!(0x102b20));
                let shift = tick % 3;
                px(
                    frame,
                    origin,
                    dx + 18.0,
                    dy - 2.0,
                    6.0 + if shift == 0 { 3.0 } else { 0.0 },
                    1.0,
                    scale,
                    color!(0x38d97c),
                );
                px(
                    frame,
                    origin,
                    dx + 18.0,
                    dy,
                    4.0 + if shift == 1 { 5.0 } else { 2.0 },
                    1.0,
                    scale,
                    color!(0x58bfae),
                );
                px(
                    frame,
                    origin,
                    dx + 18.0,
                    dy + 2.0,
                    5.0 + if shift == 2 { 4.0 } else { 1.0 },
                    1.0,
                    scale,
                    color!(0x9df9ec),
                );
            }
            Some(_) if watching_yt => {
                // Tiny YouTube video player on the CRT!
                px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 7.0, scale, color!(0x18181f));
                px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 1.0, scale, color!(0xe2452b));
                let vid = if tick.is_multiple_of(2) {
                    color!(0x2e4783)
                } else {
                    color!(0x4d6bfe)
                };
                px(frame, origin, dx + 18.0, dy - 1.0, 10.0, 4.0, scale, vid);
                px(frame, origin, dx + 22.0, dy, 2.0, 2.0, scale, color!(0xfafbf8));
                px(frame, origin, dx + 18.0, dy + 3.0, 10.0, 1.0, scale, color!(0x444444));
                px(
                    frame,
                    origin,
                    dx + 18.0,
                    dy + 3.0,
                    2.0 + (tick % 8) as f32,
                    1.0,
                    scale,
                    color!(0xe2452b),
                );
            }
            Some(_) => {
                px(frame, origin, dx + 17.0, dy - 3.0, 12.0, 7.0, scale, color!(0x16243d));
                px(
                    frame,
                    origin,
                    dx + 19.0 + (tick % 7) as f32,
                    dy,
                    2.0,
                    1.0,
                    scale,
                    color!(0xf3a0b6),
                );
            }
        }

        // Keyboard, chair, and "ON BREAK" sticky note when stepped out
        px(frame, origin, dx + 14.0, dy + 9.0, 14.0, 3.0, scale, p.crt_body);
        px(frame, origin, dx + 15.0, dy + 10.0, 12.0, 1.0, scale, p.crt_shade);
        px(frame, origin, dx + 18.0, dy + 19.0, 12.0, 5.0, scale, color!(0x101512));
        px(frame, origin, dx + 19.0, dy + 20.0, 10.0, 3.0, scale, p.chair);

        if agent.is_some_and(|a| a.stepped_out) {
            px(frame, origin, dx + 20.0, dy + 15.0, 8.0, 5.0, scale, color!(0x101512));
            px(frame, origin, dx + 21.0, dy + 16.0, 6.0, 3.0, scale, color!(0xf5b61a));
        }
    }

    fn draw_cctv_chrome(&self, frame: &mut Frame, p: &RoomPalette, view: &View, hud: &Hud) {
        let Rectangle {
            x: ox,
            y: oy,
            width: w,
            height: h,
        } = view.rect;
        frame.fill_rectangle(view.rect.position(), view.rect.size(), p.cctv_tint);
        if self.scanlines {
            let mut y = 0.0;
            while y < h {
                frame.fill_rectangle(Point::new(ox, oy + y), Size::new(w, 1.5), p.scanline);
                y += 4.0;
            }
        }
        if self.tracking == TrackingMode::Off {
            return;
        }

        // Viewfinder corner brackets
        let m = 10.0;
        let l = 16.0;
        let brackets = Path::new(|b| {
            b.move_to(Point::new(ox + m, oy + m + l));
            b.line_to(Point::new(ox + m, oy + m));
            b.line_to(Point::new(ox + m + l, oy + m));
            b.move_to(Point::new(ox + w - m - l, oy + m));
            b.line_to(Point::new(ox + w - m, oy + m));
            b.line_to(Point::new(ox + w - m, oy + m + l));
            b.move_to(Point::new(ox + m, oy + h - m - l));
            b.line_to(Point::new(ox + m, oy + h - m));
            b.line_to(Point::new(ox + m + l, oy + h - m));
            b.move_to(Point::new(ox + w - m - l, oy + h - m));
            b.line_to(Point::new(ox + w - m, oy + h - m));
            b.line_to(Point::new(ox + w - m, oy + h - m - l));
        });
        frame.stroke(
            &brackets,
            Stroke::default()
                .with_color(Color::WHITE.scale_alpha(0.45))
                .with_width(2.0),
        );

        // Top-left camera name
        frame.fill_rectangle(hud.camera.position(), hud.camera.size(), Color::BLACK.scale_alpha(0.62));
        frame.fill_text(Text {
            content: hud.camera_text.clone(),
            position: Point::new(hud.camera.x + 8.0, hud.camera.y + 4.0),
            color: color!(0xf4f7fb),
            size: 13.0.into(),
            font: look::MONO,
            ..Text::default()
        });

        // Top-right live timestamp + blinking RECORDING / STANDBY dot
        if let Some(clock) = hud.clock {
            let active_any = self.agents.iter().any(|a| a.activity.is_active());
            frame.fill_rectangle(clock.position(), clock.size(), Color::BLACK.scale_alpha(0.62));
            frame.fill_text(Text {
                content: local_timestamp(),
                position: Point::new(clock.x + 12.0, clock.y + 4.0),
                color: color!(0xf4f7fb),
                size: 13.0.into(),
                font: look::MONO,
                ..Text::default()
            });

            let dot_colour = if active_any {
                if self.tick.is_multiple_of(2) {
                    color!(0xe2452b)
                } else {
                    color!(0x7a2316)
                }
            } else {
                color!(0x6b7280)
            };
            frame.fill(
                &Path::circle(Point::new(clock.x + 92.0, clock.y + 30.0), 4.5),
                dot_colour,
            );
            frame.fill_text(Text {
                content: if active_any { "RECORDING" } else { "STANDBY" }.to_owned(),
                position: Point::new(clock.x + 102.0, clock.y + 24.0),
                color: if active_any { color!(0xff6b57) } else { color!(0x9ca3af) },
                size: 11.0.into(),
                font: look::MONO,
                ..Text::default()
            });
        }
    }
}

// =============================================================================
// Layered 3D Blender Clay Studio Renderer (true Iced 0.14 wgpu z-ordering via stack!)
// =============================================================================

#[derive(Clone, Copy, Debug)]
enum ClayPass {
    Backdrop,
    BackFx,
    BackCast,
    BackDecor,
    FrontDesks,
    FrontFx,
    FrontCast,
    Overlay,
    LensBack,
    LensBackFx,
    LensBackCast,
    LensBackDecor,
    LensFrontDesks,
    LensFrontFx,
    LensFrontCast,
    Chrome,
}

struct ClayLayer {
    scene: Arc<Scene>,
    pass: ClayPass,
}

/// Builds the multi-layer 3D Clay Heron Studio stage using `iced::widget::stack` so every raster
/// layer (3D room, back sprites + llama sorted by feet depth, transparent front-desk cutout, front
/// sprites, and the 2x Focus Lock lens) interleaves cleanly with live vector CRT screens, contact
/// shadows, depth-sorted decor, CCTV boxes, and HUD chrome.
pub fn clay_stage<'a>(scene: Scene) -> Element<'a, Act> {
    let shared = Arc::new(scene);
    let layer = |pass: ClayPass| -> Element<'a, Act> {
        canvas::Canvas::new(ClayLayer {
            scene: Arc::clone(&shared),
            pass,
        })
        .width(Fill)
        .height(Fill)
        .into()
    };
    stack![
        layer(ClayPass::Backdrop),
        layer(ClayPass::BackFx),
        layer(ClayPass::BackCast),
        layer(ClayPass::BackDecor),
        layer(ClayPass::FrontDesks),
        layer(ClayPass::FrontFx),
        layer(ClayPass::FrontCast),
        layer(ClayPass::Overlay),
        layer(ClayPass::LensBack),
        layer(ClayPass::LensBackFx),
        layer(ClayPass::LensBackCast),
        layer(ClayPass::LensBackDecor),
        layer(ClayPass::LensFrontDesks),
        layer(ClayPass::LensFrontFx),
        layer(ClayPass::LensFrontCast),
        layer(ClayPass::Chrome),
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn agent_feet_depth(agent: &AgentView) -> f32 {
    let own = room::desk_box(agent.desk);
    let mut feet = agent.y + room::SPRITE_H;
    if room::sprite_box(agent.x, agent.y).overlaps(own) {
        feet = feet.max(own.bottom() + 0.5);
    }
    feet
}

fn agent_clay_foot(agent: &AgentView) -> (f32, f32) {
    let cx = agent.x + room::SPRITE_W * 0.5;
    let fy = if agent.at_desk {
        agent.y + 14.5
    } else {
        agent.y + room::SPRITE_H
    };
    (cx, fy)
}

fn draw_clay_image(
    frame: &mut Frame,
    bounds: Rectangle,
    handle: iced::widget::image::Handle,
    rotation: iced::Radians,
    opacity: f32,
) {
    frame.draw_image(
        bounds,
        CanvasImage::new(handle)
            .filter_method(FilterMethod::Linear)
            .rotation(rotation)
            .opacity(opacity),
    );
}

fn draw_blended_room(frame: &mut Frame, bounds: Rectangle, solar: SolarBlend, scene: &Scene) {
    let pack = clay::rooms();
    draw_clay_image(frame, bounds, pack.room(solar.base), iced::Radians(0.0), 1.0);
    if let Some((over, alpha)) = solar.overlay {
        draw_clay_image(frame, bounds, pack.room(over), iced::Radians(0.0), alpha);
    }
    let origin = bounds.position();
    let scale = bounds.width / VW;
    let mut draw_prop =
        |intensity: f32,
         (vx, vy, vw, vh): (f32, f32, f32, f32),
         get: fn(&clay::InteractiveProps, SkyPhase) -> iced::widget::image::Handle| {
            if intensity <= 0.01 {
                return;
            }
            let rect = Rectangle::new(
                Point::new(origin.x + vx * scale, origin.y + vy * scale),
                Size::new(vw * scale, vh * scale),
            );
            draw_clay_image(frame, rect, get(&pack.props, solar.base), iced::Radians(0.0), intensity);
            if let Some((over, alpha)) = solar.overlay {
                draw_clay_image(
                    frame,
                    rect,
                    get(&pack.props, over),
                    iced::Radians(0.0),
                    intensity * alpha,
                );
            }
        };
    draw_prop(scene.door_open, clay::DOOR_OPEN_RECT, clay::InteractiveProps::door_open);
    draw_prop(
        scene.vending_active,
        clay::VENDING_ACTIVE_RECT,
        clay::InteractiveProps::vending_active,
    );
    draw_prop(
        scene.cooler_active,
        clay::COOLER_ACTIVE_RECT,
        clay::InteractiveProps::cooler_active,
    );
}

fn draw_blended_desks_front(frame: &mut Frame, bounds: Rectangle, solar: SolarBlend) {
    let pack = clay::rooms();
    draw_clay_image(frame, bounds, pack.desks_front(solar.base), iced::Radians(0.0), 1.0);
    if let Some((over, alpha)) = solar.overlay {
        draw_clay_image(frame, bounds, pack.desks_front(over), iced::Radians(0.0), alpha);
    }
}

fn draw_blended_handle(
    frame: &mut Frame,
    bounds: Rectangle,
    day: iced::widget::image::Handle,
    night: iced::widget::image::Handle,
    solar: SolarBlend,
    rotation: iced::Radians,
) {
    let n = solar.nightness.clamp(0.0, 1.0);
    if n <= 0.02 {
        draw_clay_image(frame, bounds, day, rotation, 1.0);
    } else if n >= 0.98 {
        draw_clay_image(frame, bounds, night, rotation, 1.0);
    } else {
        draw_clay_image(frame, bounds, day, rotation, 1.0);
        draw_clay_image(frame, bounds, night, rotation, n);
    }
}

fn draw_clay_agent(frame: &mut Frame, agent: &AgentView, origin: Point, scale: f32, solar: SolarBlend, tick: u64) {
    let pack = clay::anim_sheets();
    let (cx, fy) = agent_clay_foot(agent);
    let h_vx = clay::height_vx(agent.sprite);

    let day_sheet = pack.sheet(agent.sprite, Mode::LightGrey);
    let night_sheet = pack.sheet(agent.sprite, Mode::Dark);
    let (f_idx, flip) = clay::anim_frame(agent.sprite, agent.facing, agent.pose, agent.stride_phase, tick);
    let bob = clay::anim_bob(agent.sprite, agent.pose, agent.stride_phase, tick);
    let spr = day_sheet.frame(f_idx);
    let w_vx = h_vx * spr.aspect();
    let rect = Rectangle::new(
        Point::new(
            origin.x + (cx - w_vx * 0.5) * scale,
            origin.y + (fy + bob - h_vx) * scale,
        ),
        Size::new(w_vx * scale, h_vx * scale),
    );
    draw_blended_handle(
        frame,
        rect,
        day_sheet.frame(f_idx).handle(flip),
        night_sheet.frame(f_idx).handle(flip),
        solar,
        iced::Radians(0.0),
    );

    // Draw sculpted 3D Blender Cycles held prop right beside the mascot's hand (depth-sorted!).
    if let Some(prop_handle) = pack.held_prop(agent.carry, agent.pose) {
        let side = match agent.facing {
            Facing::Left => -1.0,
            Facing::Right => 1.0,
            _ => {
                if agent.flip {
                    -1.0
                } else {
                    1.0
                }
            }
        };
        let prop_sz = (h_vx * 0.36).clamp(5.5, 7.2) * scale;
        let px_x = rect.x + rect.width * (0.5 + side * 0.36) - prop_sz * 0.5;
        let px_y = rect.y + rect.height * 0.56 + bob * scale * 0.4 - prop_sz * 0.5;
        let prop_rect = Rectangle::new(Point::new(px_x, px_y), Size::new(prop_sz, prop_sz));
        draw_clay_image(frame, prop_rect, prop_handle, iced::Radians(0.0), 1.0);
    }
}

fn lerp_rgb(a: Color, b: Color, t: f32) -> Color {
    let u = t.clamp(0.0, 1.0);
    Color::from_rgb(a.r + (b.r - a.r) * u, a.g + (b.g - a.g) * u, a.b + (b.b - a.b) * u)
}

fn draw_clay_shadow(
    frame: &mut Frame,
    origin: Point,
    scale: f32,
    cx_vx: f32,
    fy_vx: f32,
    kind: SpriteKind,
    nightness: f32,
) {
    let w_vx = clay::height_vx(kind) * 0.62;
    let h_vx = 2.6;
    let n = nightness.clamp(0.0, 1.0);
    let alpha = 0.22 + 0.20 * n;
    let col = lerp_rgb(color!(0x1c1610), color!(0x070b14), n).scale_alpha(alpha);
    let rect = Rectangle::new(
        Point::new(
            origin.x + (cx_vx - w_vx * 0.5) * scale,
            origin.y + (fy_vx - 1.4) * scale,
        ),
        Size::new(w_vx * scale, h_vx * scale),
    );
    let oval = Path::rounded_rectangle(rect.position(), rect.size(), (h_vx * 0.5 * scale).into());
    frame.fill(&oval, col);
}
fn draw_clay_crt(frame: &mut Frame, desk_idx: usize, agent: Option<&AgentView>, tick: u64, origin: Point, scale: f32) {
    let (sx, sy, sw, sh) = clay::CRT_SCREENS[desk_idx % clay::CRT_SCREENS.len()];
    let active = agent.is_some_and(|a| matches!(a.activity, Activity::Working | Activity::Thinking));
    let watching_yt =
        agent.is_some_and(|a| a.activity == Activity::Waiting && a.routine == Routine::YouTube && a.at_desk);

    match agent {
        None => {}
        Some(a) if a.activity == Activity::Asking => {
            px(frame, origin, sx, sy, sw, sh, scale, color!(0x3b3010));
            let cx = sx + sw * 0.5 - 1.0;
            px(frame, origin, cx, sy + 0.8, 2.0, 2.4, scale, color!(0xf5b61a));
            px(frame, origin, cx, sy + 3.8, 2.0, 1.0, scale, color!(0xf5b61a));
        }
        Some(_) if active => {
            px(frame, origin, sx, sy, sw, sh, scale, color!(0x0f2a1f));
            let shift = tick % 3;
            px(
                frame,
                origin,
                sx + 1.0,
                sy + 0.9,
                5.2 + if shift == 0 { 2.8 } else { 0.0 },
                0.9,
                scale,
                color!(0x38d97c),
            );
            px(
                frame,
                origin,
                sx + 1.0,
                sy + 2.3,
                3.8 + if shift == 1 { 4.2 } else { 1.6 },
                0.9,
                scale,
                color!(0x58bfae),
            );
            px(
                frame,
                origin,
                sx + 1.0,
                sy + 3.7,
                4.4 + if shift == 2 { 3.6 } else { 1.0 },
                0.9,
                scale,
                color!(0x9df9ec),
            );
        }
        Some(_) if watching_yt => {
            px(frame, origin, sx, sy, sw, sh, scale, color!(0x18181f));
            px(frame, origin, sx, sy, sw, 0.9, scale, color!(0xe2452b));
            let vid = if tick.is_multiple_of(2) {
                color!(0x2e4783)
            } else {
                color!(0x4d6bfe)
            };
            px(frame, origin, sx + 0.9, sy + 1.3, sw - 1.8, 2.9, scale, vid);
            px(
                frame,
                origin,
                sx + sw * 0.5 - 0.8,
                sy + 2.1,
                1.6,
                1.4,
                scale,
                color!(0xfafbf8),
            );
            px(
                frame,
                origin,
                sx + 0.9,
                sy + sh - 0.9,
                sw - 1.8,
                0.7,
                scale,
                color!(0x444444),
            );
            px(
                frame,
                origin,
                sx + 0.9,
                sy + sh - 0.9,
                1.8 + (tick % 7) as f32 * 1.1,
                0.7,
                scale,
                color!(0xe2452b),
            );
        }
        Some(_) => {
            px(frame, origin, sx, sy, sw, sh, scale, color!(0x16243d));
            px(
                frame,
                origin,
                sx + 1.4 + (tick % 7) as f32 * 1.1,
                sy + sh * 0.45,
                1.8,
                0.9,
                scale,
                color!(0xf3a0b6),
            );
        }
    }

    // Sticky note on lower monitor bezel when agent stepped out on break
    if agent.is_some_and(|a| a.stepped_out) {
        px(
            frame,
            origin,
            sx + sw - 3.6,
            sy + sh - 2.6,
            3.2,
            2.2,
            scale,
            color!(0xf5b61a),
        );
    }
}

fn draw_clay_rack_leds(frame: &mut Frame, hardware: &HardwareView, tick: u64, origin: Point, scale: f32) {
    if hardware.sandbox_label.is_none() {
        return;
    }
    for (i, &(lx, ly)) in clay::RACK_LEDS.iter().enumerate() {
        let on = if hardware.sandbox_active {
            (tick + i as u64).is_multiple_of(2)
        } else {
            i % 3 == 0
        };
        if on {
            let col = if i % 3 == 2 { color!(0x58f0ff) } else { color!(0x38e88a) };
            let pos = Point::new(origin.x + lx * scale, origin.y + ly * scale);
            frame.fill(&Path::circle(pos, (0.7 * scale).max(1.5)), col);
        }
    }
}

impl ClayLayer {
    /// Draws either the back depth slice (`feet < FRONT_DEPTH_CUTOFF`, sorted together with the
    /// Ollama llama at `LLAMA_FOOT.1 = 102.8`) or the front depth slice (`feet >= FRONT_DEPTH_CUTOFF`).
    fn draw_sprites_slice(&self, frame: &mut Frame, origin: Point, scale: f32, front_only: bool) {
        enum Subject<'a> {
            Agent(&'a AgentView),
            Llama,
        }
        let mut visible: Vec<(f32, Subject<'_>)> = self
            .scene
            .agents
            .iter()
            .filter(|a| !a.stepped_out)
            .map(|a| (agent_feet_depth(a), Subject::Agent(a)))
            .filter(|(feet, _)| {
                if front_only {
                    *feet >= clay::FRONT_DEPTH_CUTOFF
                } else {
                    *feet < clay::FRONT_DEPTH_CUTOFF
                }
            })
            .collect();
        if !front_only && self.scene.hardware.local_label.is_some() {
            visible.push((clay::LLAMA_FOOT.1, Subject::Llama));
        }
        visible.sort_by(|a, b| a.0.total_cmp(&b.0));
        let pack = clay::anim_sheets();
        for (_, subject) in visible {
            match subject {
                Subject::Agent(agent) => {
                    draw_clay_agent(frame, agent, origin, scale, self.scene.solar, self.scene.tick);
                }
                Subject::Llama => {
                    let day_sheet = pack.sheet(SpriteKind::Local, Mode::LightGrey);
                    let night_sheet = pack.sheet(SpriteKind::Local, Mode::Dark);
                    let f_idx = if self.scene.tick.is_multiple_of(2) { 0 } else { 1 };
                    let bob = if self.scene.tick.is_multiple_of(2) { 0.0 } else { -0.35 };
                    let h_vx = clay::height_vx(SpriteKind::Local);
                    let spr = day_sheet.frame(f_idx);
                    let w_vx = h_vx * spr.aspect();
                    let rect = Rectangle::new(
                        Point::new(
                            origin.x + (clay::LLAMA_FOOT.0 - w_vx * 0.5) * scale,
                            origin.y + (clay::LLAMA_FOOT.1 + bob - h_vx) * scale,
                        ),
                        Size::new(w_vx * scale, h_vx * scale),
                    );
                    draw_blended_handle(
                        frame,
                        rect,
                        day_sheet.frame(f_idx).handle(false),
                        night_sheet.frame(f_idx).handle(false),
                        self.scene.solar,
                        iced::Radians(0.0),
                    );
                }
            }
        }
    }

    /// Draws overhead status emblems (`?`, thinking dots, chat bubble, music note) anchored above
    /// each 3D clay mascot's true sculpted height (`clay::height_vx`). Handheld items are rendered
    /// as real 3D clay props inside `draw_clay_agent` instead of 2D pixel boxes.
    fn draw_decor_slice(&self, frame: &mut Frame, origin: Point, scale: f32, front_only: bool) {
        for agent in self.scene.agents.iter().filter(|a| !a.stepped_out) {
            let in_slice = if front_only {
                agent_feet_depth(agent) >= clay::FRONT_DEPTH_CUTOFF
            } else {
                agent_feet_depth(agent) < clay::FRONT_DEPTH_CUTOFF
            };
            if !in_slice {
                continue;
            }
            let (_, fy) = agent_clay_foot(agent);
            let clay_top_vy = fy - clay::height_vx(agent.sprite);
            draw_overhead(frame, origin, agent.x, clay_top_vy, agent.clock, scale, agent.pose);
        }
    }

    fn draw_crts_range(&self, frame: &mut Frame, desks: std::ops::Range<usize>, origin: Point, scale: f32) {
        for desk in desks {
            let occupant = self.scene.agents.iter().find(|a| a.desk == desk);
            draw_clay_crt(frame, desk, occupant, self.scene.tick, origin, scale);
        }
    }

    fn draw_back_fx(&self, frame: &mut Frame, origin: Point, scale: f32, solar: SolarBlend) {
        self.draw_crts_range(frame, 0..3, origin, scale);
        draw_clay_rack_leds(frame, &self.scene.hardware, self.scene.tick, origin, scale);
        for agent in self.scene.agents.iter().filter(|a| !a.stepped_out) {
            if agent_feet_depth(agent) < clay::FRONT_DEPTH_CUTOFF {
                let (cx, fy) = agent_clay_foot(agent);
                draw_clay_shadow(frame, origin, scale, cx, fy, agent.sprite, solar.nightness);
            }
        }
        if self.scene.hardware.local_label.is_some() {
            draw_clay_shadow(
                frame,
                origin,
                scale,
                clay::LLAMA_FOOT.0,
                clay::LLAMA_FOOT.1,
                SpriteKind::Local,
                solar.nightness,
            );
        }
    }

    fn draw_front_fx(&self, frame: &mut Frame, origin: Point, scale: f32, solar: SolarBlend) {
        self.draw_crts_range(frame, 3..6, origin, scale);
        for agent in self.scene.agents.iter().filter(|a| !a.stepped_out) {
            if agent_feet_depth(agent) >= clay::FRONT_DEPTH_CUTOFF {
                let (cx, fy) = agent_clay_foot(agent);
                draw_clay_shadow(frame, origin, scale, cx, fy, agent.sprite, solar.nightness);
            }
        }
    }
}

impl canvas::Program<Act> for ClayLayer {
    type State = ();

    fn update(
        &self,
        _: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Act>> {
        if !matches!(self.pass, ClayPass::Chrome) {
            return None;
        }
        let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event else {
            return None;
        };
        let pos = cursor.position_in(bounds)?;
        let id = self.scene.hit_test(bounds.size(), pos)?;
        Some(Action::publish(Act::Lock(id)).and_capture())
    }

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let solar = self.scene.solar;
        let p = RoomPalette::of(solar.pixel_mode());
        let view = viewport(bounds.size(), self.scene.clay);
        let hud = self.scene.hud(&view);
        let lens = self
            .scene
            .focused()
            .map(|agent| (agent, overlay::Lens::of(agent, &view)));
        let room_bounds = Rectangle::new(view.origin, Size::new(VW * view.scale, VH * view.scale));

        match self.pass {
            ClayPass::Backdrop => {
                let mut bg = Frame::new(renderer, bounds.size());
                bg.fill_rectangle(Point::ORIGIN, bounds.size(), look::DARK.wall);
                let mut room_f = Frame::new(renderer, bounds.size());
                room_f.with_clip(view.rect, |f| draw_blended_room(f, room_bounds, solar, &self.scene));
                vec![bg.into_geometry(), room_f.into_geometry()]
            }
            ClayPass::BackFx => {
                let mut fx = Frame::new(renderer, bounds.size());
                fx.with_clip(view.rect, |f| self.draw_back_fx(f, view.origin, view.scale, solar));
                vec![fx.into_geometry()]
            }
            ClayPass::BackCast => {
                let mut cast = Frame::new(renderer, bounds.size());
                cast.with_clip(view.rect, |f| {
                    self.draw_sprites_slice(f, view.origin, view.scale, false);
                });
                vec![cast.into_geometry()]
            }
            ClayPass::BackDecor => {
                let mut dec = Frame::new(renderer, bounds.size());
                dec.with_clip(view.rect, |f| {
                    self.draw_decor_slice(f, view.origin, view.scale, false);
                });
                vec![dec.into_geometry()]
            }
            ClayPass::FrontDesks => {
                let mut desks = Frame::new(renderer, bounds.size());
                desks.with_clip(view.rect, |f| draw_blended_desks_front(f, room_bounds, solar));
                vec![desks.into_geometry()]
            }
            ClayPass::FrontFx => {
                let mut fx = Frame::new(renderer, bounds.size());
                fx.with_clip(view.rect, |f| self.draw_front_fx(f, view.origin, view.scale, solar));
                vec![fx.into_geometry()]
            }
            ClayPass::FrontCast => {
                let mut cast = Frame::new(renderer, bounds.size());
                cast.with_clip(view.rect, |f| {
                    self.draw_sprites_slice(f, view.origin, view.scale, true);
                });
                vec![cast.into_geometry()]
            }
            ClayPass::Overlay => {
                let mut layers = Vec::with_capacity(2);
                let mut ov = Frame::new(renderer, bounds.size());
                ov.with_clip(view.rect, |f| {
                    self.draw_decor_slice(f, view.origin, view.scale, true);
                    if self.scene.tracking != TrackingMode::Off {
                        overlay::draw(&self.scene, f, &view, lens.as_ref().map(|(_, l)| l), &hud);
                    }
                });
                layers.push(ov.into_geometry());
                if let Some((_, lens)) = &lens {
                    let mut plate = Frame::new(renderer, bounds.size());
                    plate.with_clip(view.rect, |f| lens.draw_plate(f));
                    layers.push(plate.into_geometry());
                }
                layers
            }
            ClayPass::LensBack => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut pic = Frame::new(renderer, bounds.size());
                pic.with_clip(lens.body, |f| {
                    let origin = lens.origin();
                    let z_bounds = Rectangle::new(origin, Size::new(VW * lens.zoom, VH * lens.zoom));
                    draw_blended_room(f, z_bounds, solar, &self.scene);
                });
                vec![pic.into_geometry()]
            }
            ClayPass::LensBackFx => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut fx = Frame::new(renderer, bounds.size());
                fx.with_clip(lens.body, |f| self.draw_back_fx(f, lens.origin(), lens.zoom, solar));
                vec![fx.into_geometry()]
            }
            ClayPass::LensBackCast => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut cast = Frame::new(renderer, bounds.size());
                cast.with_clip(lens.body, |f| {
                    self.draw_sprites_slice(f, lens.origin(), lens.zoom, false);
                });
                vec![cast.into_geometry()]
            }
            ClayPass::LensBackDecor => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut dec = Frame::new(renderer, bounds.size());
                dec.with_clip(lens.body, |f| {
                    self.draw_decor_slice(f, lens.origin(), lens.zoom, false);
                });
                vec![dec.into_geometry()]
            }
            ClayPass::LensFrontDesks => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut desks = Frame::new(renderer, bounds.size());
                desks.with_clip(lens.body, |f| {
                    let origin = lens.origin();
                    let z_bounds = Rectangle::new(origin, Size::new(VW * lens.zoom, VH * lens.zoom));
                    draw_blended_desks_front(f, z_bounds, solar);
                });
                vec![desks.into_geometry()]
            }
            ClayPass::LensFrontFx => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut fx = Frame::new(renderer, bounds.size());
                fx.with_clip(lens.body, |f| self.draw_front_fx(f, lens.origin(), lens.zoom, solar));
                vec![fx.into_geometry()]
            }
            ClayPass::LensFrontCast => {
                let Some((_, lens)) = &lens else {
                    return Vec::new();
                };
                let mut cast = Frame::new(renderer, bounds.size());
                cast.with_clip(lens.body, |f| {
                    self.draw_sprites_slice(f, lens.origin(), lens.zoom, true);
                });
                vec![cast.into_geometry()]
            }
            ClayPass::Chrome => {
                let mut layers = Vec::with_capacity(3);
                if let Some((agent, lens)) = &lens {
                    let mut inside = Frame::new(renderer, bounds.size());
                    inside.with_clip(lens.body, |f| {
                        self.draw_decor_slice(f, lens.origin(), lens.zoom, true);
                        lens.draw_sight(f, self.scene.scanlines.then_some(p.scanline));
                    });
                    layers.push(inside.into_geometry());

                    let mut chrome = Frame::new(renderer, bounds.size());
                    chrome.with_clip(view.rect, |f| lens.draw_chrome(f, &view, agent));
                    layers.push(chrome.into_geometry());
                }
                let mut top = Frame::new(renderer, bounds.size());
                top.with_clip(view.rect, |f| self.scene.draw_cctv_chrome(f, &p, &view, &hud));
                layers.push(top.into_geometry());
                layers
            }
        }
    }
}

impl<Message> canvas::Program<Message> for Portrait {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        if self.clay {
            let spr = clay::sprites().sprite(self.kind, self.mode);
            let (bob_vx, rot) = if self.tick > 0 {
                clay::motion(self.pose, self.tick)
            } else {
                (0.0, iced::Radians(0.0))
            };
            let pad = (bounds.width.min(bounds.height) * 0.06).max(1.0);
            let avail_w = (bounds.width - 2.0 * pad).max(4.0);
            let avail_h = (bounds.height - 2.0 * pad).max(4.0);
            let aspect = spr.aspect();
            let (w, h) = if avail_w / avail_h > aspect {
                (avail_h * aspect, avail_h)
            } else {
                (avail_w, avail_w / aspect)
            };
            let bob_px = bob_vx * (h / 18.0);
            let rect = Rectangle::new(
                Point::new((bounds.width - w) * 0.5, (bounds.height - h) * 0.5 + bob_px),
                Size::new(w, h),
            );
            draw_clay_image(&mut frame, rect, spr.handle(false), rot, 1.0);
            return vec![frame.into_geometry()];
        }
        let (scale, oy) = if self.pose.overhead() {
            // Reserve 11 virtual px above the sprite so overhead status badges stay inside bounds.
            let s = (bounds.width / 22.0).min(bounds.height / 28.0).floor().max(1.0);
            (s, (bounds.height - 16.0 * s - 4.0).floor().max(11.0 * s))
        } else {
            let s = (bounds.width / 22.0).min(bounds.height / 18.0).floor().max(1.0);
            (s, ((bounds.height - 16.0 * s) * 0.55).floor())
        };
        let ox = ((bounds.width - 20.0 * scale) * 0.5).floor();
        draw_sprite(
            &mut frame,
            self.kind,
            Point::new(ox, oy),
            0.0,
            0.0,
            self.tick,
            scale,
            self.pose,
            self.carry,
            false,
        );
        vec![frame.into_geometry()]
    }
}
/// Formats local wall-clock time as `YYYY-MM-DD HH:MM:SS` for the CCTV HUD using libc.
fn local_timestamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `secs` and `tm` are valid stack-allocated values; `localtime_r` is thread-safe.
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if ok {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    } else {
        "----/--/-- --:--:--".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_view(id: &str, desk: usize, x: f32, y: f32, activity: Activity) -> AgentView {
        AgentView {
            id: id.to_owned(),
            short_id: id.to_owned(),
            desk,
            sprite: SpriteKind::Neon,
            activity,
            routine: Routine::Desk,
            x,
            y,
            at_desk: (x, y) == room::seat_pos(desk),
            walking: false,
            flip: false,
            facing: Facing::Front,
            stride_phase: 0.0,
            clock: 0,
            stepped_out: false,
            pose: Pose::Working,
            carry: Carry::None,
            status_tag: "WORKING",
            owns_sandbox: false,
            uses_local_model: false,
        }
    }

    #[test]
    fn viewport_scales_below_one_without_negative_origin_when_crushed() {
        let view = viewport(Size::new(240.0, 120.0), false);
        assert!((0.25..1.0).contains(&view.scale));
        assert!(view.origin.x >= 0.0 && view.origin.y >= 0.0);
    }

    #[test]
    fn the_room_is_drawn_at_a_whole_number_scale_and_only_spare_rows_are_cut() {
        // The window Heron opens with leaves the canvas 1220×522: three times, the six rows
        // that do not fit cut from the empty floor at the bottom.
        let view = viewport(Size::new(1220.0, 522.0), false);
        assert_eq!((view.scale, view.origin.y, view.rect.height), (3.0, 0.0, 522.0));
        assert_eq!((view.rect.x, view.rect.width), (130.0, 960.0));
        // Shorter still: the floor gives its twelve rows, the wall the rest.
        let view = viewport(Size::new(1220.0, 490.0), false);
        assert_eq!((view.scale, view.origin.y, view.rect.height), (3.0, -14.0, 490.0));
        // With room to spare the whole room is shown, centred.
        let view = viewport(Size::new(1860.0, 802.0), false);
        assert_eq!((view.scale, view.rect.height, view.origin.y), (4.0, 720.0, 41.0));
        // The smallest window leaves the canvas about 840×282: too small for twice the
        // room's size, so the room is stretched to fit, all of it.
        let view = viewport(Size::new(840.0, 282.0), false);
        assert!(view.scale > 1.5 && view.scale < 1.6 && view.rect.height == 282.0 && view.origin.y == 0.0);
        for (width, height) in [(700.0, 330.0), (1000.0, 400.0), (2340.0, 1022.0), (3000.0, 1700.0)] {
            let view = viewport(Size::new(width, height), false);
            assert_eq!(view.scale.fract(), 0.0, "{width}×{height}");
            assert!(view.rect.x + view.rect.width <= width && view.rect.y + view.rect.height <= height);
            let rows_cut = VH - view.rect.height / view.scale;
            assert!(
                rows_cut <= SPARE_BELOW + SPARE_ABOVE,
                "{rows_cut} rows cut at {width}×{height}"
            );
        }
    }

    #[test]
    fn the_clay_room_fills_the_width_of_any_canvas_and_only_spare_rows_are_cut() {
        // A window a little narrower than the one Heron opens with, and much taller: the
        // pixel room would drop to three times its size and leave 148 pixels on either side.
        let view = viewport(Size::new(1257.0, 1300.0), true);
        assert_eq!((view.rect.x, view.rect.width), (0.0, 1257.0));
        assert_eq!(view.rect.height, (VH * view.scale).floor(), "all of the room, none cut");
        assert_eq!(view.rect.y, ((1300.0 - view.rect.height) * 0.5).floor());
        for (width, height) in [
            (900.0, 504.0),
            (1257.0, 600.0),
            (1280.0, 744.0),
            (2340.0, 1022.0),
            (700.0, 1400.0),
        ] {
            let view = viewport(Size::new(width, height), true);
            assert!(view.rect.x + view.rect.width <= width && view.rect.y + view.rect.height <= height);
            let rows_cut = VH - view.rect.height / view.scale;
            assert!(
                rows_cut <= SPARE_BELOW + SPARE_ABOVE + 0.01,
                "{rows_cut} rows cut at {width}×{height}"
            );
            let (left, below) = (view.rect.x, height - view.rect.y - view.rect.height);
            assert!(
                left <= 1.0 || below <= 1.0,
                "room to spare on both sides at {width}×{height}"
            );
        }
    }

    #[test]
    fn hit_test_prioritizes_the_lens_then_the_front_sprite_then_the_desk() {
        let bounds = Size::new(1280.0, 560.0);
        let view = viewport(bounds, false);
        let at = |x: f32, y: f32| Point::new(view.origin.x + x * view.scale, view.origin.y + y * view.scale);

        // a0 sits at desk 1 and a1 stands in front of that desk, inside its click area; a2
        // works at desk 3 and is followed; a3 walks through the corner the lens lies over.
        let (seat0, seat2) = (room::seat_pos(0), room::seat_pos(2));
        let a0 = agent_view("a0", 0, seat0.0, seat0.1, Activity::Waiting);
        let a1 = agent_view("a1", 1, 78.0, room::AISLE_Y, Activity::Waiting);
        let a2 = agent_view("a2", 2, seat2.0, seat2.1, Activity::Working);
        let a3 = agent_view("a3", 3, room::RIGHT_X, 140.0, Activity::Waiting);
        let mut scene = Scene {
            clay: false,
            solar: SolarBlend::fixed(SkyPhase::Night),
            tracking: TrackingMode::All,
            yolo_props: false,
            scanlines: false,
            tick: 0,
            primary_id: Some("a2".to_owned()),
            agents: vec![a0, a1, a2, a3],
            hardware: HardwareView::default(),
            covered: None,
            door_open: 0.0,
            vending_active: 0.0,
            cooler_active: 0.0,
        };

        // A click on the standing sprite hits it, not the desk it stands in front of.
        assert_eq!(scene.hit_test(bounds, at(88.0, 100.0)).as_deref(), Some("a1"));
        assert_eq!(scene.hit_test(bounds, at(50.0, 70.0)).as_deref(), Some("a0"));

        // The lens lies in the bottom right corner, over a3: a click there is the lens's.
        let lens = overlay::Lens::of(&scene.agents[2], &view);
        assert!(lens.outer.x > view.rect.center_x());
        let on_a3 = at(room::RIGHT_X + 10.0, 148.0);
        assert!(lens.outer.contains(on_a3));
        assert_eq!(scene.hit_test(bounds, on_a3).as_deref(), Some("a2"));

        // Followed itself, a3 is not hidden by its own lens: that moves to the other corner.
        scene.primary_id = Some("a3".to_owned());
        let lens = overlay::Lens::of(&scene.agents[3], &view);
        assert!(lens.outer.x + lens.outer.width < view.rect.center_x());
        assert_eq!(scene.hit_test(bounds, on_a3).as_deref(), Some("a3"));
    }
}
