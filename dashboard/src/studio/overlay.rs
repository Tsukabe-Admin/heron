//! What the CCTV camera draws over the room: a box around each tracked thing with its label,
//! the lines that join an agent to its sandbox or its model, and the focus lens with its
//! leader line.
//!
//! Everything is laid out before anything is drawn. A label takes the first place beside its
//! box where it covers no other label, no tracked box, no agent that stands still, and not
//! the lens or the camera's own corner texts; a line finds the shortest way round all of
//! those, and round the desks.

use std::{cmp::Reverse, collections::BinaryHeap};

use iced::{
    Color, Point, Rectangle, Size, color,
    widget::canvas::{Frame, LineDash, Path, Stroke, Text},
};

use crate::{
    look,
    studio::{
        room::{self, COOLER, DESKS, PLANT, RACK, Rect, SPRITE_H, SPRITE_W, STATION, VENDING, VH, VW},
        scene::{AgentView, Hud, Scene, View},
        sim::{Activity, TrackingMode},
    },
};

/// How many times larger than the room the focus lens draws what it shows. The lens's own
/// scale is rounded up to a whole number of canvas pixels, so that the pixels in it are as
/// even as the room's; its header prints the times that came out (2.0 wherever the room
/// itself is drawn at a whole-number scale).
const LENS_TIMES: f32 = 2.0;

const LENS_MARGIN: f32 = 8.0;
const LENS_HEADER: f32 = 20.0;
const LENS_RIM: f32 = 2.0;
/// The least room the lens takes, header and rim included, however small the room is drawn.
const LENS_LEAST: Size = Size::new(176.0, 126.0);

/// The colour that says what an agent is doing.
pub(super) fn accent(activity: Activity) -> Color {
    match activity {
        Activity::Asking => color!(0xf5b61a),
        Activity::Working | Activity::Thinking => color!(0x38d97c),
        Activity::Waiting => color!(0xf3a0b6),
    }
}

/// The room's box `solid`, grown by `by` on every side, in canvas pixels.
fn on_canvas(view: &View, solid: Rect, by: f32) -> Rectangle {
    let left = (view.origin.x + (solid.x - by) * view.scale).round();
    let top = (view.origin.y + (solid.y - by) * view.scale).round();
    let right = (view.origin.x + (solid.right() + by) * view.scale).round();
    let bottom = (view.origin.y + (solid.bottom() + by) * view.scale).round();
    Rectangle::new(Point::new(left, top), Size::new(right - left, bottom - top))
}

/// The box the camera puts around `agent`: its whole desk while it sits there (or has left it
/// empty to step out), else the sprite itself.
fn tracked_box(agent: &AgentView, view: &View) -> Rectangle {
    if agent.at_desk || agent.stepped_out {
        on_canvas(view, room::desk_box(agent.desk), 2.0)
    } else {
        on_canvas(view, room::sprite_box(agent.x, agent.y), 2.0)
    }
}

/// The focus lens: a second, closer look at the room around the agent the camera follows.
pub(super) struct Lens {
    /// All of it: header, rim and picture.
    pub outer: Rectangle,
    /// The picture.
    pub body: Rectangle,
    /// Canvas pixels to one of the room's inside the picture.
    pub zoom: f32,
    /// The place in the room shown in the middle of the picture.
    focus: (f32, f32),
}

impl Lens {
    pub fn of(agent: &AgentView, view: &View) -> Self {
        let zoom = (view.scale * LENS_TIMES).ceil().max(2.0);
        // Its home is the free corner right of the front row. Only when the one it shows is
        // there itself does it move to the other corner: it never hides its own subject.
        let home = Self::corner(view, false);
        let outer = if home.intersects(&tracked_box(agent, view)) {
            Self::corner(view, true)
        } else {
            home
        };
        let body = Rectangle::new(
            Point::new(outer.x + LENS_RIM, outer.y + LENS_HEADER),
            Size::new(outer.width - 2.0 * LENS_RIM, outer.height - LENS_HEADER - LENS_RIM),
        );

        // In the middle: the sprite with what floats over its head, as far as that fits.
        let (columns, rows) = (body.width / zoom, body.height / zoom);
        let above = if agent.pose.overhead() { 11.0 } else { 3.0 };
        let wanted = above + SPRITE_H + 2.0;
        let middle = (agent.y - above) + wanted.min(rows) * 0.5;
        let within = |at: f32, shown: f32, all: f32| {
            if shown >= all {
                all * 0.5
            } else {
                at.clamp(shown * 0.5, all - shown * 0.5)
            }
        };
        let focus = (within(agent.x + SPRITE_W * 0.5, columns, VW), within(middle, rows, VH));
        Self {
            outer,
            body,
            zoom,
            focus,
        }
    }

    /// The lens's place in the bottom right corner of the room, or in the bottom left one:
    /// beside the front row of desks and below the GPU station, where it covers neither.
    fn corner(view: &View, left: bool) -> Rectangle {
        let beside = room::desk_box(5).right() + 4.0;
        let below = STATION.bottom() + 4.0;
        let bottom = view.rect.y + view.rect.height - LENS_MARGIN;
        let top = (view.origin.y + below * view.scale).min(bottom - LENS_LEAST.height);
        let (from, to) = if left {
            let from = view.rect.x + LENS_MARGIN;
            (
                from,
                (view.origin.x + (VW - beside) * view.scale).max(from + LENS_LEAST.width),
            )
        } else {
            let to = view.rect.x + view.rect.width - LENS_MARGIN;
            ((view.origin.x + beside * view.scale).min(to - LENS_LEAST.width), to)
        };
        Rectangle::new(
            Point::new(from.round(), top.round()),
            Size::new((to - from).round(), (bottom - top).round()),
        )
    }

    /// Where the room's top-left corner goes for the picture to show `focus` in its middle.
    pub fn origin(&self) -> Point {
        Point::new(
            (self.body.center_x() - self.focus.0 * self.zoom).round(),
            (self.body.center_y() - self.focus.1 * self.zoom).round(),
        )
    }

    /// The header's words: how many times larger than the room the picture really is.
    pub fn title(&self, view: &View, tag: &str) -> String {
        let times = self.zoom / view.scale;
        let room = ((self.outer.width - 8.0) / 6.7).floor().max(8.0) as usize;
        let full = format!("FOCUS LOCK {times:.1}x // {tag}");
        if full.chars().count() <= room {
            full
        } else {
            look::cut(&format!("LOCK {times:.1}x // {tag}"), room)
        }
    }

    /// The dark plate the picture lies on.
    pub fn draw_plate(&self, frame: &mut Frame) {
        frame.fill_rectangle(self.outer.position(), self.outer.size(), color!(0x050912));
    }

    /// The crosshair in the middle of the picture, and the scanlines over it.
    pub fn draw_sight(&self, frame: &mut Frame, scanline: Option<Color>) {
        let (cx, cy) = (self.body.center_x().round() + 0.5, self.body.center_y().round() + 0.5);
        let cross = Path::new(|b| {
            b.move_to(Point::new(cx - 10.0, cy));
            b.line_to(Point::new(cx - 4.0, cy));
            b.move_to(Point::new(cx + 4.0, cy));
            b.line_to(Point::new(cx + 10.0, cy));
            b.move_to(Point::new(cx, cy - 10.0));
            b.line_to(Point::new(cx, cy - 4.0));
            b.move_to(Point::new(cx, cy + 4.0));
            b.line_to(Point::new(cx, cy + 10.0));
        });
        frame.stroke(
            &cross,
            Stroke::default()
                .with_color(Color::WHITE.scale_alpha(0.24))
                .with_width(1.0),
        );
        if let Some(scanline) = scanline {
            let mut y = 0.0;
            while y < self.body.height {
                frame.fill_rectangle(
                    Point::new(self.body.x, self.body.y + y),
                    Size::new(self.body.width, 1.5),
                    scanline,
                );
                y += 4.0;
            }
        }
    }

    /// The header with its words, and the rim around everything.
    pub fn draw_chrome(&self, frame: &mut Frame, view: &View, agent: &AgentView) {
        let colour = accent(agent.activity);
        frame.fill_rectangle(
            self.outer.position(),
            Size::new(self.outer.width, LENS_HEADER - 1.0),
            colour,
        );
        frame.fill_text(Text {
            content: self.title(view, agent.sprite.tag()),
            position: Point::new(self.outer.x + 6.0, self.outer.y + 3.0),
            color: color!(0x0e141f),
            size: 11.0.into(),
            font: look::MONO,
            ..Text::default()
        });
        frame.stroke_rectangle(
            Point::new(self.outer.x + 1.0, self.outer.y + 1.0),
            Size::new(self.outer.width - 2.0, self.outer.height - 2.0),
            Stroke::default().with_color(colour).with_width(2.0),
        );
    }
}

/// How a label is drawn.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// An agent, or a piece of hardware: dark plate, a bar in its colour.
    Tag { primary: bool },
    /// One of the camera's guesses at a prop: a small plate in the guess's colour.
    Prop,
}

/// One thing the camera has a box around.
struct Tracked {
    rect: Rectangle,
    colour: Color,
    top: String,
    sub: Option<String>,
    kind: Kind,
    /// The label goes under the box if it can, not over it.
    under: bool,
}

impl Tracked {
    fn label_size(&self) -> Size {
        let longest = self
            .top
            .chars()
            .count()
            .max(self.sub.as_deref().map_or(0, |sub| sub.chars().count())) as f32;
        match self.kind {
            Kind::Tag { .. } => Size::new(longest * 6.5 + 14.0, if self.sub.is_some() { 28.0 } else { 16.0 }),
            Kind::Prop => Size::new(longest * 6.0 + 8.0, 14.0),
        }
    }
}

fn grown(rect: Rectangle, by: f32) -> Rectangle {
    Rectangle::new(
        Point::new(rect.x - by, rect.y - by),
        Size::new(rect.width + 2.0 * by, rect.height + 2.0 * by),
    )
}

/// How much of `rect` lies on any of `taken`.
fn covered(rect: Rectangle, taken: &[Rectangle]) -> f32 {
    taken
        .iter()
        .filter_map(|other| rect.intersection(other))
        .map(|shared| shared.width * shared.height)
        .sum()
}

/// The best place for a label of `size` beside `anchor`: the first of the places around the
/// box that lies inside `inside` and on nothing in `taken`, else the one that covers least.
/// Gives the place and how much it covers.
fn place(anchor: Rectangle, size: Size, under: bool, inside: Rectangle, taken: &[Rectangle]) -> (Rectangle, f32) {
    const GAP: f32 = 2.0;
    let (left, right) = (anchor.x, anchor.x + anchor.width - size.width);
    let (over, below) = (anchor.y - size.height - GAP, anchor.y + anchor.height + GAP);
    let (first, second) = if under { (below, over) } else { (over, below) };
    let beside_right = anchor.x + anchor.width + GAP;
    let beside_left = anchor.x - size.width - GAP;
    let low = anchor.y + anchor.height - size.height;
    let spots = [
        (left, first),
        (right, first),
        (left, second),
        (right, second),
        (beside_right, anchor.y),
        (beside_left, anchor.y),
        (beside_right, low),
        (beside_left, low),
    ];
    let mut best: Option<(Rectangle, f32)> = None;
    for (x, y) in spots {
        // A label never leaves the picture: it is pushed back in, and judged where it lands.
        let x = x.min(inside.x + inside.width - size.width - 4.0).max(inside.x + 4.0);
        let y = y.min(inside.y + inside.height - size.height - 4.0).max(inside.y + 4.0);
        let spot = Rectangle::new(Point::new(x.round(), y.round()), size);
        let cost = covered(spot, taken) + covered(spot, &[anchor]);
        if cost == 0.0 {
            return (spot, 0.0);
        }
        if best.is_none_or(|(_, least)| cost < least) {
            best = Some((spot, cost));
        }
    }
    best.expect("there are places around a box")
}

/// Lines are routed over a grid of cells this many of the room's pixels wide: narrow enough
/// for a line to pass between two desks.
const CELL: f32 = 6.0;
const COLUMNS: usize = (VW / CELL) as usize;
const ROWS: usize = (VH / CELL) as usize;
const CELLS: usize = COLUMNS * ROWS;

/// The cells lines have been drawn through, so that the next line keeps off them if it can.
type Used = [bool; CELLS];

/// A line from the box `from` to the box `to`, as its corners: the cheapest way over the grid,
/// where a step costs a little, a turn more, a cell another line runs through more still, and
/// a cell on one of `blocks` so much that it is only crossed when there is no way round.
/// Empty when the two boxes touch, or one of them lies outside the picture.
fn route(from: Rectangle, to: Rectangle, view: &View, blocks: &[Rectangle], used: &mut Used) -> Vec<Point> {
    const STEP: u32 = 2;
    const TURN: u32 = 10;
    const SHARED: u32 = 12;
    const BLOCKED: u32 = 400;
    const HEADINGS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];
    let middle = |cell: usize| {
        Point::new(
            (view.origin.x + ((cell % COLUMNS) as f32 + 0.5) * CELL * view.scale).round() + 0.5,
            (view.origin.y + ((cell / COLUMNS) as f32 + 0.5) * CELL * view.scale).round() + 0.5,
        )
    };

    // Dijkstra's shortest path over (cell, heading), from every cell of `from` at once.
    let mut spent = [u32::MAX; CELLS * 4];
    let mut came_from = [u16::MAX; CELLS * 4];
    let mut open = BinaryHeap::with_capacity(256);
    for cell in (0..CELLS).filter(|&cell| from.contains(middle(cell)) && view.rect.contains(middle(cell))) {
        for heading in 0..4 {
            spent[cell * 4 + heading] = 0;
            open.push(Reverse((0, (cell * 4 + heading) as u16)));
        }
    }
    let mut arrived = None;
    while let Some(Reverse((so_far, state))) = open.pop() {
        let state = usize::from(state);
        if so_far > spent[state] {
            continue;
        }
        let (cell, heading) = (state / 4, state % 4);
        if to.contains(middle(cell)) {
            arrived = Some(state);
            break;
        }
        for (turned, (across, down)) in HEADINGS.into_iter().enumerate() {
            let column = (cell % COLUMNS) as i32 + across;
            let row = (cell / COLUMNS) as i32 + down;
            if column < 0 || row < 0 || column >= COLUMNS as i32 || row >= ROWS as i32 {
                continue;
            }
            let next = row as usize * COLUMNS + column as usize;
            let at = middle(next);
            if !view.rect.contains(at) {
                continue;
            }
            let mut price = STEP;
            if turned != heading && so_far > 0 {
                price += TURN;
            }
            if used[next] {
                price += SHARED;
            }
            if blocks.iter().any(|block| block.contains(at)) {
                price += BLOCKED;
            }
            let reached = next * 4 + turned;
            if so_far + price < spent[reached] {
                spent[reached] = so_far + price;
                came_from[reached] = state as u16;
                open.push(Reverse((so_far + price, reached as u16)));
            }
        }
    }

    // Back from where it arrived: the cells between the two boxes, and one inside each.
    let mut cells = Vec::with_capacity(48);
    let mut state = arrived;
    while let Some(at) = state {
        cells.push(at / 4);
        state = (came_from[at] != u16::MAX).then(|| usize::from(came_from[at]));
    }
    cells.reverse();
    if cells.len() < 2 {
        return Vec::new();
    }
    for &cell in &cells {
        used[cell] = true;
    }
    // The line starts and ends on the boxes' edges, not at the middle of a cell inside them:
    // the first cell outside a box, moved straight back onto that box.
    let onto = |outside: Point, edge: Rectangle| {
        Point::new(
            outside.x.clamp(edge.x, edge.x + edge.width),
            outside.y.clamp(edge.y, edge.y + edge.height),
        )
    };
    let last = cells.len() - 1;
    let mut corners = Vec::with_capacity(8);
    corners.push(onto(middle(cells[1]), from));
    for at in 1..last {
        let (before, here, after) = (middle(cells[at - 1]), middle(cells[at]), middle(cells[at + 1]));
        let straight = (before.x == here.x && here.x == after.x) || (before.y == here.y && here.y == after.y);
        if !straight {
            corners.push(here);
        }
    }
    corners.push(onto(middle(cells[last - 1]), to));
    corners
}

fn draw_line(frame: &mut Frame, path: &[Point], colour: Color, dashed: bool) {
    let line = Path::new(|b| {
        b.move_to(path[0]);
        for &corner in &path[1..] {
            b.line_to(corner);
        }
    });
    let stroke = Stroke::default()
        .with_color(colour)
        .with_width(if dashed { 1.5 } else { 1.8 });
    frame.stroke(
        &line,
        if dashed {
            Stroke {
                line_dash: LineDash {
                    segments: &[5.0, 4.0],
                    offset: 0,
                },
                ..stroke
            }
        } else {
            stroke
        },
    );
    for end in [path[0], path[path.len() - 1]] {
        frame.fill(&Path::circle(end, 3.0), colour);
    }
}

fn draw_box(frame: &mut Frame, tracked: &Tracked) {
    let Rectangle { x, y, width, height } = tracked.rect;
    let (colour, thick, corners) = match tracked.kind {
        Kind::Tag { primary: true } => (tracked.colour, 2.2, true),
        Kind::Tag { primary: false } => (tracked.colour, 1.4, false),
        Kind::Prop => (tracked.colour.scale_alpha(0.82), 1.2, false),
    };
    frame.stroke_rectangle(
        Point::new(x + 0.5, y + 0.5),
        Size::new(width, height),
        Stroke::default().with_color(colour).with_width(thick),
    );
    if corners {
        let len = 12.0_f32.min(width * 0.35).min(height * 0.35);
        let marks = Path::new(|b| {
            b.move_to(Point::new(x, y + len));
            b.line_to(Point::new(x, y));
            b.line_to(Point::new(x + len, y));
            b.move_to(Point::new(x + width - len, y));
            b.line_to(Point::new(x + width, y));
            b.line_to(Point::new(x + width, y + len));
            b.move_to(Point::new(x, y + height - len));
            b.line_to(Point::new(x, y + height));
            b.line_to(Point::new(x + len, y + height));
            b.move_to(Point::new(x + width - len, y + height));
            b.line_to(Point::new(x + width, y + height));
            b.line_to(Point::new(x + width, y + height - len));
        });
        frame.stroke(&marks, Stroke::default().with_color(colour).with_width(3.2));
    }
}

/// Draws `tracked`'s label at `at`. Its words name what is on the PC, a local model among them,
/// and canvas text is Iced's plain text: they are drawn `drawable`.
fn draw_label(frame: &mut Frame, tracked: &Tracked, at: Rectangle) {
    let words = |text: &str| look::drawable(text).into_owned();
    match tracked.kind {
        Kind::Tag { primary } => {
            let plate = color!(0x0a101c).scale_alpha(if primary { 0.88 } else { 0.72 });
            frame.fill_rectangle(at.position(), at.size(), plate);
            frame.fill_rectangle(at.position(), Size::new(3.0, at.height), tracked.colour);
            frame.fill_text(Text {
                content: words(&tracked.top),
                position: Point::new(at.x + 7.0, at.y + 2.0),
                color: if primary { Color::WHITE } else { tracked.colour },
                size: 10.5.into(),
                font: look::MONO,
                ..Text::default()
            });
            if let Some(sub) = &tracked.sub {
                frame.fill_text(Text {
                    content: words(sub),
                    position: Point::new(at.x + 7.0, at.y + 15.0),
                    color: tracked.colour,
                    size: 9.5.into(),
                    font: look::MONO,
                    ..Text::default()
                });
            }
        }
        Kind::Prop => {
            frame.fill_rectangle(at.position(), at.size(), tracked.colour.scale_alpha(0.86));
            frame.fill_text(Text {
                content: words(&tracked.top),
                position: Point::new(at.x + 4.0, at.y + 1.0),
                color: Color::WHITE,
                size: 9.5.into(),
                font: look::MONO,
                ..Text::default()
            });
        }
    }
}

/// Draws every tracking box, label and line of `scene` onto `frame`, around `lens` and `hud`.
pub(super) fn draw(scene: &Scene, frame: &mut Frame, view: &View, lens: Option<&Lens>, hud: &Hud) {
    let everything = scene.tracking == TrackingMode::All;
    let is_primary = |agent: &AgentView| scene.primary_id.as_deref() == Some(agent.id.as_str());
    let follows = |agent: &AgentView| everything || agent.activity.is_active();

    // ---- What has a box: the one the camera follows first, since it gets the best place for
    // its label, then the other agents, the hardware, and last the guessed props. ----
    let mut tracked: Vec<Tracked> = Vec::with_capacity(scene.agents.len() + 6);
    let mut agents: Vec<&AgentView> = scene.agents.iter().filter(|agent| follows(agent)).collect();
    agents.sort_by_key(|agent| !is_primary(agent));
    for agent in &agents {
        let primary = is_primary(agent);
        let tag = agent.sprite.tag();
        let status = agent.status_tag;
        let (colour, top, sub, primary) = if agent.stepped_out {
            (
                color!(0x9aa5b4),
                format!("{tag} · {status}"),
                Some("SEAT VACANT".to_owned()),
                false,
            )
        } else if agent.at_desk && primary {
            (
                accent(agent.activity),
                format!("PRIMARY SUBJECT — {}", agent.short_id),
                Some(format!("{tag} // {status}")),
                true,
            )
        } else {
            (
                accent(agent.activity),
                format!("{tag} · {status}"),
                (primary && !agent.at_desk).then(|| format!("ID: {}", agent.short_id)),
                primary || (agent.at_desk && agent.activity == Activity::Asking),
            )
        };
        tracked.push(Tracked {
            rect: tracked_box(agent, view),
            colour,
            top,
            sub,
            kind: Kind::Tag { primary },
            // Over a back-row desk is the wall, where nobody walks; under a front-row desk is
            // the quietest strip of floor.
            under: (agent.at_desk || agent.stepped_out) && agent.desk >= DESKS.len() / 2,
        });
    }

    let active_agents = || {
        scene
            .agents
            .iter()
            .filter(|agent| follows(agent) && agent.activity.is_active())
    };
    let to_sandbox: Vec<&AgentView> = match scene.hardware.sandbox_label {
        Some(_) => active_agents()
            .filter(|agent| agent.owns_sandbox || (scene.hardware.sandbox_active && is_primary(agent)))
            .collect(),
        None => Vec::new(),
    };
    let to_local: Vec<&AgentView> = match scene.hardware.local_label {
        Some(_) => active_agents().filter(|agent| agent.uses_local_model).collect(),
        None => Vec::new(),
    };
    let rack = on_canvas(view, RACK, 2.0);
    let station = on_canvas(view, STATION, 2.0);
    let hardware = color!(0x58bfae);
    if let Some(label) = &scene.hardware.sandbox_label
        && (everything || !to_sandbox.is_empty())
    {
        tracked.push(Tracked {
            rect: rack,
            colour: hardware,
            top: format!("SANDBOX // {label}"),
            sub: Some(
                if scene.hardware.sandbox_active {
                    "INCUS · ACTIVE"
                } else {
                    "INCUS · RUNNING"
                }
                .to_owned(),
            ),
            kind: Kind::Tag { primary: false },
            under: false,
        });
    }
    if let Some(label) = &scene.hardware.local_label
        && (everything || !to_local.is_empty())
    {
        tracked.push(Tracked {
            rect: station,
            colour: hardware,
            top: label.clone(),
            sub: scene.hardware.local_detail.clone(),
            kind: Kind::Tag { primary: false },
            under: false,
        });
    }
    if everything && scene.yolo_props {
        let blue = color!(0x3a7bd5);
        for (solid, label, colour, under) in [
            (PLANT, "potted plant 0.91", blue, false),
            (
                Rect::new(174.0, 10.0, 22.0, 13.0),
                "mecha kit 0.96",
                color!(0xdb4c40),
                false,
            ),
            (COOLER, "cooler 0.93", blue, false),
            (VENDING, "vending 0.89", blue, false),
        ] {
            tracked.push(Tracked {
                rect: on_canvas(view, solid, 1.0),
                colour,
                top: label.to_owned(),
                sub: None,
                kind: Kind::Prop,
                under,
            });
        }
    }

    // ---- Where nothing may be drawn over: every box, every agent that stands or sits
    // somewhere (one walking past is gone in a moment), the lens, the camera's corner texts,
    // and what Studio's readout covers. ----
    let mut taken: Vec<Rectangle> = Vec::with_capacity(2 * tracked.len() + scene.agents.len() + 4);
    taken.push(hud.camera);
    taken.extend(hud.clock);
    taken.extend(lens.map(|lens| grown(lens.outer, 2.0)));
    taken.extend(scene.covered);
    taken.extend(tracked.iter().map(|tracked| tracked.rect));
    for agent in scene.agents.iter().filter(|agent| !agent.stepped_out && !agent.walking) {
        // What floats over its head belongs to it.
        let head = if agent.pose.overhead() { 11.0 } else { 0.0 };
        let body = Rect::new(agent.x, agent.y - head, SPRITE_W, SPRITE_H + head);
        taken.push(on_canvas(view, body, 1.0));
    }

    // ---- Labels, in the same order. A guessed prop with no free place goes without. ----
    let mut labels: Vec<Option<Rectangle>> = Vec::with_capacity(tracked.len());
    for tracked in &tracked {
        let (spot, cost) = place(tracked.rect, tracked.label_size(), tracked.under, view.rect, &taken);
        if tracked.kind == Kind::Prop && cost > 0.0 {
            labels.push(None);
        } else {
            taken.push(spot);
            labels.push(Some(spot));
        }
    }

    // ---- Lines: round everything above, and round the desks nobody is tracked at. A line
    // may touch the two boxes it joins, the labels that belong to them and what is in them. ----
    let mut blocks = taken;
    blocks.extend((0..DESKS.len()).map(|desk| on_canvas(view, room::desk_box(desk), 1.0)));
    for solid in [RACK, STATION] {
        blocks.push(on_canvas(view, solid, 1.0));
    }
    let mut used: Used = [false; CELLS];
    let mut join = |frame: &mut Frame, from: Rectangle, to: Rectangle, colour: Color, dashed: bool| {
        let apart = |block: &Rectangle| !grown(from, 4.0).intersects(block) && !grown(to, 4.0).intersects(block);
        let others: Vec<Rectangle> = blocks.iter().copied().filter(apart).collect();
        let line = route(from, to, view, &others, &mut used);
        if !line.is_empty() {
            draw_line(frame, &line, colour, dashed);
        }
    };
    // The leader first: it is the one line that is always there, so it gets the best way.
    if let Some(lens) = lens
        && let Some(followed) = agents.first().filter(|agent| is_primary(agent))
    {
        join(
            frame,
            tracked_box(followed, view),
            lens.outer,
            accent(followed.activity),
            false,
        );
    }
    for agent in &to_sandbox {
        join(frame, tracked_box(agent, view), rack, color!(0x38d97c), true);
    }
    for agent in &to_local {
        join(frame, tracked_box(agent, view), station, hardware, true);
    }

    // ---- Boxes over the lines, labels over the boxes. ----
    for tracked in &tracked {
        draw_box(frame, tracked);
    }
    for (tracked, label) in tracked.iter().zip(&labels) {
        if let Some(at) = label {
            draw_label(frame, tracked, *at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_takes_the_first_free_place_around_its_box_and_stays_in_the_picture() {
        let inside = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
        let anchor = Rectangle::new(Point::new(100.0, 100.0), Size::new(60.0, 40.0));
        let size = Size::new(80.0, 16.0);
        // Nothing in the way: over the box, at its left edge.
        let (spot, cost) = place(anchor, size, false, inside, &[]);
        assert_eq!((spot.x, spot.y, cost), (100.0, 82.0, 0.0));
        // Something lies there: the next place, at the box's right edge.
        let in_the_way = [Rectangle::new(Point::new(165.0, 80.0), Size::new(30.0, 20.0))];
        let (spot, cost) = place(anchor, size, false, inside, &in_the_way);
        assert_eq!((spot.x, spot.y, cost), (80.0, 82.0, 0.0));
        // A box in the picture's corner: the label is pushed back in rather than cut off.
        let corner = Rectangle::new(Point::new(360.0, 2.0), Size::new(38.0, 20.0));
        let (spot, _) = place(corner, size, false, inside, &[]);
        assert!(spot.x + spot.width <= 396.0 && spot.y >= 4.0, "{spot:?}");
        assert!(!spot.intersects(&corner));
    }

    #[test]
    fn a_line_goes_round_what_stands_between_two_boxes() {
        let view = crate::studio::scene::viewport(Size::new(960.0, 540.0), false);
        assert_eq!(view.scale, 3.0);
        let from = on_canvas(&view, room::desk_box(0), 2.0);
        let to = on_canvas(&view, RACK, 2.0);
        let desks: Vec<Rectangle> = (1..6).map(|desk| on_canvas(&view, room::desk_box(desk), 0.0)).collect();
        let path = route(from, to, &view, &desks, &mut [false; CELLS]);
        assert!(path.len() >= 2, "{path:?}");
        assert!(
            path[0].y == from.y || path[0].y == from.y + from.height || path[0].x == from.x + from.width,
            "the line starts on the first box's edge: {path:?}"
        );
        for pair in path.windows(2) {
            assert!(
                pair[0].x == pair[1].x || pair[0].y == pair[1].y,
                "the line {path:?} runs at a slant"
            );
            let line = Rectangle::new(
                Point::new(pair[0].x.min(pair[1].x), pair[0].y.min(pair[1].y)),
                Size::new(
                    (pair[0].x - pair[1].x).abs().max(1.0),
                    (pair[0].y - pair[1].y).abs().max(1.0),
                ),
            );
            assert!(
                desks.iter().all(|desk| !desk.intersects(&line)),
                "the line {path:?} crosses a desk"
            );
        }
    }
}
