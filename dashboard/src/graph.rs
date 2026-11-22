//! The drawings of the panel at the top of the wall: how busy the processor and the graphics
//! cards were over the last five minutes, as glowing waves, and how full a memory is, as a
//! dial. The waves are kept in a cache and drawn again only when a new sample has come.

use iced::{
    Color, Point, Radians, Rectangle, Renderer, Theme, mouse,
    widget::canvas::{self, Cache, Frame, Geometry, LineCap, LineJoin, Path, Stroke, gradient::Linear, path},
};

use crate::{look, model::Trace};

/// How many samples the width of the waves holds: five minutes, one every two seconds.
pub const SAMPLES: usize = 150;
/// Room kept free around the waves for their glow and for the dot on the newest value.
const INSET: f32 = 5.0;
/// How thick a dial's ring is.
const RING: f32 = 7.0;

/// How busy each of `traces` was, as overlapping waves, the newest value at the right edge.
pub struct Waves<'a> {
    pub traces: &'a [Trace],
    pub cache: &'a Cache,
}

impl<Message> canvas::Program<Message> for Waves<'_> {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        vec![self.cache.draw(renderer, bounds.size(), |frame| {
            grid(frame);
            for (trace, colour) in self.traces.iter().zip(look::TRACES.iter().cycle()) {
                wave(frame, &trace.percent, *colour);
            }
        })]
    }
}

/// Faint lines at a quarter, a half and three quarters busy.
fn grid(frame: &mut Frame) {
    let size = frame.size();
    let (top, bottom) = (INSET, size.height - INSET);
    for quarter in 1..4 {
        let y = (bottom - (bottom - top) * quarter as f32 / 4.0).round() + 0.5;
        let line = Path::line(Point::new(0.0, y), Point::new(size.width, y));
        frame.stroke(&line, Stroke::default().with_color(look::GRID).with_width(1.0));
    }
}

/// One wave: the area under a smooth curve through the values, strong in its colour near the
/// curve and fading to nothing at the foot; the curve itself as a bright line that glows; and
/// a dot on the newest value.
fn wave(frame: &mut Frame, percent: &[u8], colour: Color) {
    if percent.len() < 2 {
        return;
    }
    let size = frame.size();
    let (top, bottom, right) = (INSET, size.height - INSET, size.width - INSET);
    let step = right / (SAMPLES - 1) as f32;
    let first = SAMPLES.saturating_sub(percent.len());
    let points: Vec<Point> = percent
        .iter()
        .enumerate()
        .map(|(at, &value)| {
            let x = (first + at) as f32 * step;
            Point::new(x, bottom - (bottom - top) * f32::from(value.min(100)) / 100.0)
        })
        .collect();
    let (oldest, newest) = (points[0], points[points.len() - 1]);
    let line = Path::new(|builder| curve(builder, &points, top, bottom));
    let area = Path::new(|builder| {
        curve(builder, &points, top, bottom);
        builder.line_to(Point::new(newest.x, bottom));
        builder.line_to(Point::new(oldest.x, bottom));
        builder.close();
    });
    let crest = points.iter().map(|point| point.y).fold(bottom, f32::min);
    let fade = Linear::new(Point::new(0.0, crest), Point::new(0.0, bottom))
        .add_stop(0.0, colour.scale_alpha(0.45))
        .add_stop(1.0, colour.scale_alpha(0.03));
    frame.fill(&area, fade);
    let stroke = |width: f32, colour: Color| Stroke {
        line_join: LineJoin::Round,
        ..Stroke::default()
            .with_color(colour)
            .with_width(width)
            .with_line_cap(LineCap::Round)
    };
    // The glow: the curve drawn wide and faint, then narrower and stronger, then itself.
    frame.stroke(&line, stroke(10.0, colour.scale_alpha(0.08)));
    frame.stroke(&line, stroke(6.0, colour.scale_alpha(0.16)));
    frame.stroke(&line, stroke(2.0, look::lighter(colour)));
    let dot = Path::circle(newest, 4.0);
    frame.fill(&dot, look::PAPER);
    frame.stroke(&dot, stroke(2.0, colour));
}

/// A smooth curve through `points` (a Catmull-Rom spline as Bézier curves). Its handles are
/// kept between `top` and `bottom`, so that it never swings below no work or above all.
fn curve(builder: &mut path::Builder, points: &[Point], top: f32, bottom: f32) {
    let last = points.len() - 1;
    builder.move_to(points[0]);
    for at in 0..last {
        let (p0, p1, p2, p3) = (
            points[at.saturating_sub(1)],
            points[at],
            points[at + 1],
            points[(at + 2).min(last)],
        );
        let handle = |from: Point, dx: f32, dy: f32| Point::new(from.x + dx, (from.y + dy).clamp(top, bottom));
        let c1 = handle(p1, (p2.x - p0.x) / 6.0, (p2.y - p0.y) / 6.0);
        let c2 = handle(p2, -(p3.x - p1.x) / 6.0, -(p3.y - p1.y) / 6.0);
        builder.bezier_curve_to(c1, c2, p2);
    }
}

/// A dial: a ring three quarters round, open at the foot, filled in `colour` for `share`
/// of it, from 0 to 1, with a knob at the end.
pub struct Ring {
    pub share: f32,
    pub colour: Color,
}

impl<Message> canvas::Program<Message> for Ring {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let center = frame.center();
        let radius = bounds.width.min(bounds.height) / 2.0 - RING;
        let arc = |from: f32, to: f32| {
            Path::new(|builder| {
                builder.arc(path::Arc {
                    center,
                    radius,
                    start_angle: Radians(from.to_radians()),
                    end_angle: Radians(to.to_radians()),
                });
            })
        };
        let ring = |colour: Color| {
            Stroke::default()
                .with_color(colour)
                .with_width(RING)
                .with_line_cap(LineCap::Round)
        };
        // Angles are clockwise from the right: 135° is the foot on the left, 405° on the right.
        let end = 135.0 + 270.0 * self.share.clamp(0.0, 1.0);
        frame.stroke(&arc(135.0, 405.0), ring(look::WELL));
        if end > 136.0 {
            frame.stroke(&arc(135.0, end), ring(self.colour));
        }
        let knob = Point::new(
            center.x + radius * end.to_radians().cos(),
            center.y + radius * end.to_radians().sin(),
        );
        frame.fill(&Path::circle(knob, RING / 2.0 + 1.5), look::PAPER);
        vec![frame.into_geometry()]
    }
}
