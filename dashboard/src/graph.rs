//! The drawings of the panel at the top of the wall: how busy the processor and the graphics
//! cards were over the last five minutes, as waves of tinted glass, and how full a memory is,
//! as a dial. The waves are kept in a cache and drawn again only when a new sample has come.

use iced::{
    Color, Point, Radians, Rectangle, Renderer, Theme, mouse,
    widget::canvas::{self, Cache, Frame, Geometry, LineCap, LineJoin, Path, Stroke, gradient::Linear, path},
};

use crate::{
    look::{self, Square},
    model::Trace,
};

/// How many samples the width of the waves holds: five minutes, one every two seconds.
pub const SAMPLES: usize = 150;
/// Room kept free around the waves for the bead on the newest value.
const INSET: f32 = 5.0;
/// How thick a dial's ring is: thin enough to leave room inside for the number.
const RING: f32 = 6.0;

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

/// Faint lines at no work, a quarter, a half and three quarters busy, so that the waves stand
/// on a floor.
fn grid(frame: &mut Frame) {
    let size = frame.size();
    let (top, bottom) = (INSET, size.height - INSET);
    for quarter in 0..4 {
        let y = (bottom - (bottom - top) * quarter as f32 / 4.0).round() + 0.5;
        let line = Path::line(Point::new(0.0, y), Point::new(size.width, y));
        frame.stroke(&line, Stroke::default().with_color(look::GRID).with_width(1.0));
    }
}

/// One wave of tinted glass: a smooth line through the values evened out; under it a body in
/// the wave's colour, clear enough to see the other waves through, strongest near the line and
/// fading to nothing at the floor; a soft sheen just under the line, where the light it catches
/// shows inside the glass; the line itself as the bright rim of the glass; and a bead on the
/// newest value. No glow: nothing is drawn outside the glass.
fn wave(frame: &mut Frame, percent: &[u8], colour: Color) {
    if percent.len() < 2 {
        return;
    }
    let size = frame.size();
    let (top, bottom, right) = (INSET, size.height - INSET, size.width - INSET);
    let step = right / (SAMPLES - 1) as f32;
    let first = SAMPLES.saturating_sub(percent.len());
    let points: Vec<Point> = smoothed(percent)
        .into_iter()
        .enumerate()
        .map(|(at, value)| {
            let x = (first + at) as f32 * step;
            Point::new(x, bottom - (bottom - top) * value / 100.0)
        })
        .collect();
    let (oldest, newest) = (points[0], points[points.len() - 1]);
    let line = Path::new(|builder| curve(builder, &points));
    let stroke = |width: f32, colour: Color| Stroke {
        line_join: LineJoin::Round,
        ..Stroke::default()
            .with_color(colour)
            .with_width(width)
            .with_line_cap(LineCap::Round)
    };
    let body = Path::new(|builder| {
        curve(builder, &points);
        builder.line_to(Point::new(newest.x, bottom));
        builder.line_to(Point::new(oldest.x, bottom));
        builder.close();
    });
    let crest = points.iter().map(|point| point.y).fold(bottom, f32::min);
    let fade = Linear::new(Point::new(0.0, crest), Point::new(0.0, bottom))
        .add_stop(0.0, colour.scale_alpha(0.40))
        .add_stop(1.0, colour.scale_alpha(0.04));
    frame.fill(&body, fade);
    let lower: Vec<Point> = points
        .iter()
        .map(|point| Point::new(point.x, (point.y + 3.0).min(bottom)))
        .collect();
    let sheen = Path::new(|builder| curve(builder, &lower));
    frame.stroke(&sheen, stroke(5.0, Color::WHITE.scale_alpha(0.10)));
    frame.stroke(&line, stroke(1.5, look::lighter(colour)));
    let bead = Path::circle(newest, 3.5);
    frame.fill(&bead, look::lighter(colour));
    frame.stroke(&bead, stroke(1.5, Color::WHITE.scale_alpha(0.85)));
}

/// The values evened out for drawing: each one the weighted mean of itself and the two samples
/// on either side (1, 4, 6, 4, 1), so that the line has no jag from one sample to the next. The
/// legend keeps the true newest value.
fn smoothed(percent: &[u8]) -> Vec<f32> {
    const WEIGHTS: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    (0..percent.len())
        .map(|at| {
            let (sum, weight) = WEIGHTS
                .iter()
                .enumerate()
                .filter_map(|(k, weight)| Some((percent.get((at + k).checked_sub(2)?)?, weight)))
                .fold((0.0, 0.0), |(sum, total), (&value, weight)| {
                    (sum + weight * f32::from(value.min(100)), total + weight)
                });
            sum / weight
        })
        .collect()
}

/// A smooth line through `points`, which lie the same distance apart from left to right.
fn curve(builder: &mut path::Builder, points: &[Point]) {
    builder.move_to(points[0]);
    for ((first, second), to) in handles(points).into_iter().zip(&points[1..]) {
        builder.bezier_curve_to(first, second, *to);
    }
}

/// The two handles of each piece of a monotone cubic through `points` (Fritsch and Carlson):
/// the slope at each point is the mean of the slopes on either side, flat where the line turns,
/// and cut down where it would make the piece swing past its ends. So each piece stays between
/// the heights of its two points: the line never dips below no work or rises above all, and has
/// no kinks.
fn handles(points: &[Point]) -> Vec<(Point, Point)> {
    let last = points.len() - 1;
    let slopes: Vec<f32> = points
        .windows(2)
        .map(|pair| (pair[1].y - pair[0].y) / (pair[1].x - pair[0].x))
        .collect();
    let mut tangents: Vec<f32> = (0..=last)
        .map(|at| match at {
            0 => slopes[0],
            at if at == last => slopes[last - 1],
            at if slopes[at - 1] * slopes[at] <= 0.0 => 0.0,
            at => (slopes[at - 1] + slopes[at]) / 2.0,
        })
        .collect();
    for at in 0..last {
        if slopes[at] == 0.0 {
            tangents[at] = 0.0;
            tangents[at + 1] = 0.0;
            continue;
        }
        let (a, b) = (tangents[at] / slopes[at], tangents[at + 1] / slopes[at]);
        let length = a.hypot(b);
        if length > 3.0 {
            tangents[at] = 3.0 / length * a * slopes[at];
            tangents[at + 1] = 3.0 / length * b * slopes[at];
        }
    }
    (0..last)
        .map(|at| {
            let (from, to) = (points[at], points[at + 1]);
            let third = (to.x - from.x) / 3.0;
            (
                Point::new(from.x + third, from.y + tangents[at] * third),
                Point::new(to.x - third, to.y - tangents[at + 1] * third),
            )
        })
        .collect()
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

/// The mark of a card's fold control: a chevron in the card's ink that points down while the
/// card is open and to the right while it is folded, as an outline's folds do.
pub struct Chevron {
    pub folded: bool,
    pub of: Square,
}

impl<Message> canvas::Program<Message> for Chevron {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, theme: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let Point { x, y } = frame.center();
        let reach = 3.5;
        let [first, tip, last] = match self.folded {
            true => [(-reach / 2.0, -reach), (reach / 2.0, 0.0), (-reach / 2.0, reach)],
            false => [(-reach, -reach / 2.0), (0.0, reach / 2.0), (reach, -reach / 2.0)],
        }
        .map(|(dx, dy)| Point::new(x + dx, y + dy));
        let mark = Path::new(|builder| {
            builder.move_to(first);
            builder.line_to(tip);
            builder.line_to(last);
        });
        let stroke = Stroke {
            line_join: LineJoin::Round,
            ..Stroke::default()
                .with_color(look::card_ink(self.of, theme))
                .with_width(2.0)
                .with_line_cap(LineCap::Round)
        };
        frame.stroke(&mark, stroke);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A spike from nothing to all and back, as the cards make when a model answers: the line
    /// through it must stay on or above the floor and under the top, which a plain smooth
    /// curve does not (it dips below the floor beside a spike).
    #[test]
    fn the_waves_never_swing_past_their_samples() {
        let percent = [0, 0, 100, 0, 0, 3, 97, 2, 60, 61, 0, 100, 100, 0];
        let (top, bottom) = (5.0, 127.0);
        let points: Vec<Point> = smoothed(&percent)
            .into_iter()
            .enumerate()
            .map(|(at, value)| Point::new(at as f32 * 3.2, bottom - (bottom - top) * value / 100.0))
            .collect();
        for (at, (first, second)) in handles(&points).into_iter().enumerate() {
            let (from, to) = (points[at].y, points[at + 1].y);
            let (low, high) = (from.min(to) - 1e-3, from.max(to) + 1e-3);
            for handle in [first.y, second.y] {
                assert!(
                    (low..=high).contains(&handle),
                    "piece {at} swings to {handle}, past {from}..{to}"
                );
            }
        }
        assert!(smoothed(&percent).iter().all(|value| (0.0..=100.0).contains(value)));
    }
}
