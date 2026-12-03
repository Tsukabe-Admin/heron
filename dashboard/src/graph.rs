//! The drawings of the panel at the top of the wall: how busy the processor and the graphics
//! cards were, as separate horizontal Pixel LED lanes (one strip per device so traces never
//! overlap or muddy each other) over the last five minutes or a longer span, and how full a
//! memory is, as a segmented LED dial. A "how busy" lane that stayed low is drawn closer, and
//! says so. The graphs are kept in a cache and drawn again only when a new sample has come.

use iced::{
    Color, Point, Rectangle, Renderer, Size, Theme,
    alignment::{Horizontal, Vertical},
    mouse,
    widget::canvas::{self, Cache, Frame, Geometry, LineCap, LineJoin, Path, Stroke, Text},
};

use crate::{
    look::{self, Square},
    model::Trace,
    samples::Series,
};

/// How many samples the width of the live graph holds: five minutes, one every two seconds.
pub const SAMPLES: usize = 150;
/// Left margin inside the scope canvas reserved for the colour bar + device tag (`CPU`, `Card 0`).
pub const LANE_LEFT: f32 = 68.0;
/// Right margin inside the scope canvas reserved for the live `%` readout (`100%`).
pub const LANE_RIGHT: f32 = 42.0;
/// Vertical gap between adjacent device lanes.
const LANE_GAP: f32 = 4.0;
/// Horizontal pitch of each Pixel LED column (4 px lit brick + 2 px dark gap).
const LED_COL_PITCH: f32 = 6.0;
const LED_COL_WIDTH: f32 = 4.0;
/// Vertical pitch of each stacked LED brick (2 px lit brick + 1 px dark gap).
const LED_ROW_PITCH: f32 = 3.0;
const LED_ROW_HEIGHT: f32 = 2.0;
/// How thick a dial's segmented LED ring is: crisp enough to leave clear room inside.
const RING: f32 = 6.5;
/// Number of discrete radial LED blocks around a 270° memory dial.
const DIAL_SEGMENTS: usize = 20;

/// How busy each of `traces` was over the last five minutes, one Pixel LED lane per device.
pub struct Waves<'a> {
    pub traces: &'a [Trace],
    pub cache: &'a Cache,
}

impl<Message> canvas::Program<Message> for Waves<'_> {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        vec![self.cache.draw(renderer, bounds.size(), |frame| {
            let plot_w = (frame.size().width - LANE_LEFT - LANE_RIGHT - 4.0).max(LED_COL_PITCH);
            let cols = ((plot_w / LED_COL_PITCH).floor() as usize).max(2);
            let lanes: Vec<Lane> = self
                .traces
                .iter()
                .map(|trace| {
                    let label = match trace.card {
                        Some(index) => format!("Card {index}"),
                        None => "CPU".to_owned(),
                    };
                    let latest = trace.percent.last().map(|&v| format!("{v}%"));
                    let bins = live_bins(&trace.percent, cols);
                    Lane {
                        label,
                        colour: look::trace_colour(trace.card),
                        latest,
                        bins,
                        highlight_newest: true,
                        close_range: true,
                    }
                })
                .collect();
            draw_lanes(frame, &lanes);
        })]
    }
}

/// How busy or how full each of `series` was over a span longer than five minutes, one Pixel LED
/// lane per device. Where nothing was recorded, columns stay dark.
pub struct Stretch<'a> {
    pub series: &'a [Series],
    pub primary_label: &'static str,
    /// A lane that stayed low may be drawn closer: for how busy, never for how full.
    pub close_range: bool,
    pub cache: &'a Cache,
}

impl<Message> canvas::Program<Message> for Stretch<'_> {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        vec![self.cache.draw(renderer, bounds.size(), |frame| {
            let plot_w = (frame.size().width - LANE_LEFT - LANE_RIGHT - 4.0).max(LED_COL_PITCH);
            let cols = ((plot_w / LED_COL_PITCH).floor() as usize).max(2);
            let lanes: Vec<Lane> = self
                .series
                .iter()
                .map(|series| {
                    let label = match series.card {
                        Some(index) => format!("Card {index}"),
                        None => self.primary_label.to_owned(),
                    };
                    let latest = series
                        .values
                        .iter()
                        .rev()
                        .flatten()
                        .next()
                        .map(|v| format!("{:.0}%", v.clamp(0.0, 100.0)));
                    let bins = thinned(&series.values, cols);
                    let highlight_newest = bins.last().is_some_and(Option::is_some);
                    Lane {
                        label,
                        colour: look::trace_colour(series.card),
                        latest,
                        bins,
                        highlight_newest,
                        close_range: self.close_range,
                    }
                })
                .collect();
            draw_lanes(frame, &lanes);
        })]
    }
}

struct Lane {
    label: String,
    colour: Color,
    latest: Option<String>,
    bins: Vec<Option<f32>>,
    highlight_newest: bool,
    /// Whether it may be drawn closer when everything in it is low.
    close_range: bool,
}

/// The least height of a lane that has room for its range under its name.
const CLOSE_RANGE_LANE: f32 = 34.0;

/// What a lane's full height stands for, in percent, when its highest column is `peak`: a
/// quarter or a half where everything fits under that with a little room to spare, so that
/// a quiet device still shows what it does; else all of it.
fn range_for(peak: f32) -> f32 {
    if peak <= 22.0 {
        25.0
    } else if peak <= 45.0 {
        50.0
    } else {
        100.0
    }
}

/// Maps live 2-second samples onto `cols` LED columns (newest on the right).
fn live_bins(percent: &[u8], cols: usize) -> Vec<Option<f32>> {
    if percent.is_empty() || cols == 0 {
        return vec![None; cols];
    }
    let smooth = smoothed(percent);
    let first_sample = SAMPLES.saturating_sub(smooth.len());
    let mut bins = vec![None; cols];
    for (col, slot) in bins.iter_mut().enumerate() {
        let sample_pos = if cols > 1 {
            (col as f32 / (cols - 1) as f32) * (SAMPLES - 1) as f32
        } else {
            (SAMPLES - 1) as f32
        };
        if sample_pos + 0.5 < first_sample as f32 {
            continue;
        }
        let local = (sample_pos - first_sample as f32).clamp(0.0, (smooth.len() - 1) as f32);
        let lo = local.floor() as usize;
        let hi = (lo + 1).min(smooth.len() - 1);
        let frac = local - lo as f32;
        *slot = Some(smooth[lo] + (smooth[hi] - smooth[lo]) * frac);
    }
    bins
}

/// Draws stacked horizontal Pixel LED lanes: left colour bar + label, recessed `DEEP` track with
/// dotted 50% midline and pure single-colour Pixel LED bricks, and right-aligned `%` readout.
fn draw_lanes(frame: &mut Frame, lanes: &[Lane]) {
    if lanes.is_empty() {
        return;
    }
    let size = frame.size();
    let count = lanes.len();
    let pad_y = 2.0;
    let total_gaps = LANE_GAP * (count.saturating_sub(1)) as f32;
    let lane_h = ((size.height - 2.0 * pad_y - total_gaps) / count as f32)
        .floor()
        .max(16.0);
    let plot_left = LANE_LEFT;
    let plot_right = (size.width - LANE_RIGHT).max(plot_left + LED_COL_WIDTH + 4.0);
    let plot_w = plot_right - plot_left;

    for (idx, lane) in lanes.iter().enumerate() {
        let y0 = (pad_y + idx as f32 * (lane_h + LANE_GAP)).round();
        let mid_y = (y0 + lane_h * 0.5).round();

        // What the lane's full height stands for: all of it, or less for a quiet device.
        let full = if lane.close_range && lane_h >= CLOSE_RANGE_LANE {
            range_for(
                lane.bins
                    .iter()
                    .flatten()
                    .fold(0.0, |peak: f32, &value| peak.max(value)),
            )
        } else {
            100.0
        };

        // Left colour indicator bar + monospace device tag (`CPU`, `RAM`, `Card 0`, `Card 1`),
        // and under the tag the lane's range where that is not the whole: "to 25%".
        let bar_h = (lane_h - 10.0).clamp(8.0, 14.0).round();
        let bar_y = (mid_y - bar_h * 0.5).round();
        frame.fill_rectangle(Point::new(4.0, bar_y), Size::new(4.0, bar_h), lane.colour);
        let tag = |content: String, y: f32, color: Color| Text {
            content,
            position: Point::new(12.0, y),
            color,
            size: look::SMALL.into(),
            font: look::MONO,
            align_x: Horizontal::Left.into(),
            align_y: Vertical::Center,
            ..Text::default()
        };
        if full < 100.0 {
            frame.fill_text(tag(lane.label.clone(), mid_y - 8.0, look::ON_VIEW_SOFT));
            frame.fill_text(tag(format!("to {full:.0}%"), mid_y + 9.0, look::ON_VIEW));
        } else {
            frame.fill_text(tag(lane.label.clone(), mid_y, look::ON_VIEW_SOFT));
        }

        // Recessed dark LED strip track strictly inside `plot_left..plot_right`.
        frame.fill_rectangle(Point::new(plot_left, y0), Size::new(plot_w, lane_h), look::DEEP);

        // Dotted 50% midline and subtle vertical time ticks inside the lane track.
        let dot_h = look::GRID;
        let mut gx = plot_left + 2.0;
        while gx < plot_right - 2.0 {
            frame.fill_rectangle(Point::new(gx, mid_y), Size::new(2.0, 1.0), dot_h);
            gx += 6.0;
        }
        let dot_v = look::GRID.scale_alpha(0.45);
        for div in 1..4 {
            let vx = (plot_left + plot_w * div as f32 / 4.0).round();
            let mut vy = y0 + 2.0;
            while vy < y0 + lane_h - 2.0 {
                frame.fill_rectangle(Point::new(vx, vy), Size::new(1.0, 2.0), dot_v);
                vy += 5.0;
            }
        }

        // Stacked Pixel LED bricks for this device only — zero overlap with any other device.
        let inner_top = y0 + 2.0;
        let inner_bottom = (y0 + lane_h - 2.0).max(inner_top + LED_ROW_PITCH);
        let rows = (((inner_bottom - inner_top) / LED_ROW_PITCH).floor() as usize).max(1);
        let usable_w = (plot_w - 4.0).max(LED_COL_WIDTH);
        let pitch = if lane.bins.len() > 1 {
            ((usable_w - LED_COL_WIDTH) / (lane.bins.len() - 1) as f32).max(2.0)
        } else {
            LED_COL_PITCH
        };
        let brick_w = (pitch - 2.0).clamp(2.0, LED_COL_WIDTH).floor();
        let bright = look::lighter(lane.colour);
        let base_tick = lane.colour.scale_alpha(0.32);
        let last_present = lane.bins.iter().rposition(Option::is_some);

        for (col, value) in lane.bins.iter().enumerate() {
            let Some(pct) = *value else { continue };
            let pct = pct.clamp(0.0, 100.0);
            let x = (plot_left + 2.0 + col as f32 * pitch).round();
            if pct < 0.5 {
                // Dim 1 px baseline tick distinguishes live `0%` readings from offline dark gaps.
                frame.fill_rectangle(
                    Point::new(x, (inner_bottom - 1.0).round()),
                    Size::new(brick_w, 1.0),
                    base_tick,
                );
                continue;
            }
            let lit_rows = (((pct / full) * rows as f32).round().max(1.0) as usize).min(rows);
            let top_row = lit_rows - 1;
            for row in 0..lit_rows {
                let y = (inner_bottom - (row as f32 + 1.0) * LED_ROW_PITCH).round();
                if y < inner_top - 1.0 {
                    break;
                }
                let brick_colour = if row == top_row {
                    if lane.highlight_newest && Some(col) == last_present {
                        look::PAPER
                    } else {
                        bright
                    }
                } else {
                    let depth = (top_row - row) as f32 / lit_rows.max(1) as f32;
                    let alpha = (0.82 * (1.0 - depth * 0.55) + 0.16).clamp(0.20, 0.88);
                    lane.colour.scale_alpha(alpha)
                };
                frame.fill_rectangle(Point::new(x, y), Size::new(brick_w, LED_ROW_HEIGHT), brick_colour);
            }
        }

        // Right-aligned live `%` readout in full contrast paper ink.
        frame.fill_text(Text {
            content: lane.latest.clone().unwrap_or_else(|| "—".to_owned()),
            position: Point::new(size.width - 4.0, mid_y),
            color: look::ON_VIEW,
            size: look::SMALL.into(),
            font: look::MONO,
            align_x: Horizontal::Right.into(),
            align_y: Vertical::Center,
            ..Text::default()
        });
    }
}

/// `values` thinned to at most `points`, each the mean of the values of its stretch of
/// minutes, the stretches as long as each other give or take one. A stretch in which nothing
/// was recorded stays `None`: thinning never closes a gap.
pub fn thinned(values: &[Option<f32>], points: usize) -> Vec<Option<f32>> {
    let length = values.len();
    if length <= points {
        return values.to_vec();
    }
    (0..points)
        .map(|at| {
            let stretch = &values[at * length / points..(at + 1) * length / points];
            let (sum, count) = stretch
                .iter()
                .flatten()
                .fold((0.0, 0), |(sum, count), value| (sum + value, count + 1));
            (count > 0).then(|| sum / count as f32)
        })
        .collect()
}

/// The values evened out for drawing: each one the weighted mean of itself and the two samples
/// on either side (1, 4, 6, 4, 1), so that the columns breathe smoothly without jitter. The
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

/// A segmented LED dial: 20 radial LED blocks spanning 270° (open at the foot), filled in
/// `colour` for `share` of it (0 to 1), with a bright active tip segment and peak marker.
pub struct Ring {
    pub share: f32,
    pub colour: Color,
}

impl<Message> canvas::Program<Message> for Ring {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let center = frame.center();
        let outer = (bounds.width.min(bounds.height) / 2.0 - 2.5).max(8.0);
        let inner = (outer - RING).max(4.0);
        let share = self.share.clamp(0.0, 1.0);
        let lit = if share > 0.0 {
            ((share * DIAL_SEGMENTS as f32).round() as usize).clamp(1, DIAL_SEGMENTS)
        } else {
            0
        };
        let tick_width = (outer * 0.13).clamp(2.4, 3.6);
        let bright = look::lighter(self.colour);

        // Angles are clockwise from the right: 135° is the foot on the left, 405° on the right.
        for i in 0..DIAL_SEGMENTS {
            let deg = 135.0 + 270.0 * (i as f32 / (DIAL_SEGMENTS - 1) as f32);
            let rad = deg.to_radians();
            let (cos, sin) = (rad.cos(), rad.sin());
            let from = Point::new(center.x + inner * cos, center.y + inner * sin);
            let to = Point::new(center.x + outer * cos, center.y + outer * sin);
            let seg_colour = if i < lit {
                if i + 1 == lit { bright } else { self.colour }
            } else {
                look::WELL
            };
            frame.stroke(
                &Path::line(from, to),
                Stroke::default()
                    .with_color(seg_colour)
                    .with_width(tick_width)
                    .with_line_cap(LineCap::Butt),
            );
            if lit > 0 && i + 1 == lit {
                // Crisp white/paper outer peak cap on the active LED segment.
                let tip_from = Point::new(center.x + (outer - 1.8) * cos, center.y + (outer - 1.8) * sin);
                let tip_to = Point::new(center.x + (outer + 0.8) * cos, center.y + (outer + 0.8) * sin);
                frame.stroke(
                    &Path::line(tip_from, tip_to),
                    Stroke::default()
                        .with_color(look::PAPER)
                        .with_width(tick_width)
                        .with_line_cap(LineCap::Butt),
                );
            }
        }
        vec![frame.into_geometry()]
    }
}

/// Crisp 8 px CCTV corner reticle ticks overlaid on active (`AtWork`) and asking (`Asks`) cards,
/// echoing Heron Studio's live tracking boxes without adding clutter to quiet cards.
pub struct CctvCorners {
    pub of: Square,
}

impl<Message> canvas::Program<Message> for CctvCorners {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, theme: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        let inset = 4.0;
        let len = 8.0;
        let thick = 1.5;
        let colour = match self.of {
            Square::AtWork => look::lighter(look::MINT).scale_alpha(0.72),
            Square::Asks => look::card_ink(self.of, theme).scale_alpha(0.75),
            _ => return vec![frame.into_geometry()],
        };
        // Top-left
        frame.fill_rectangle(Point::new(inset, inset), Size::new(len, thick), colour);
        frame.fill_rectangle(Point::new(inset, inset), Size::new(thick, len), colour);
        // Top-right
        frame.fill_rectangle(Point::new(w - inset - len, inset), Size::new(len, thick), colour);
        frame.fill_rectangle(Point::new(w - inset - thick, inset), Size::new(thick, len), colour);
        // Bottom-left
        frame.fill_rectangle(Point::new(inset, h - inset - thick), Size::new(len, thick), colour);
        frame.fill_rectangle(Point::new(inset, h - inset - len), Size::new(thick, len), colour);
        // Bottom-right
        frame.fill_rectangle(
            Point::new(w - inset - len, h - inset - thick),
            Size::new(len, thick),
            colour,
        );
        frame.fill_rectangle(
            Point::new(w - inset - thick, h - inset - len),
            Size::new(thick, len),
            colour,
        );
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
            line_join: LineJoin::Miter,
            ..Stroke::default()
                .with_color(look::card_ink(self.of, theme))
                .with_width(2.0)
                .with_line_cap(LineCap::Butt)
        };
        frame.stroke(&mark, stroke);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothed_samples_stay_within_zero_to_hundred_on_spikes() {
        let percent = [0, 0, 100, 0, 0, 3, 97, 2, 60, 61, 0, 100, 100, 0];
        let smooth = smoothed(&percent);
        assert_eq!(smooth.len(), percent.len());
        assert!(smooth.iter().all(|value| (0.0..=100.0).contains(value)));
        assert!(smooth[2] > 30.0 && smooth[2] < 100.0);
    }

    #[test]
    fn live_bins_right_align_recent_samples_and_leave_earlier_slots_empty() {
        let bins = live_bins(&[20, 40, 60], 30);
        assert_eq!(bins.len(), 30);
        assert!(bins[0].is_none());
        assert!(bins[29].is_some());
        assert!(live_bins(&[], 10).iter().all(Option::is_none));
    }

    #[test]
    fn a_quiet_lane_is_drawn_closer_and_a_busy_one_in_full() {
        assert_eq!(range_for(0.0), 25.0);
        assert_eq!(range_for(22.0), 25.0);
        // Past a quarter less a little room, the next range: no column ever fills its lane
        // to the top and leaves one guessing whether it was cut off.
        assert_eq!(range_for(22.5), 50.0);
        assert_eq!(range_for(45.0), 50.0);
        assert_eq!(range_for(45.5), 100.0);
        assert_eq!(range_for(100.0), 100.0);
    }

    #[test]
    fn a_long_span_is_thinned_to_the_means_of_its_stretches_and_keeps_its_gaps() {
        // A day of minutes: busy for the first six hours, nothing recorded for the next six
        // (the PC was off), then half busy.
        let day: Vec<Option<f32>> = (0..1440)
            .map(|minute| match minute {
                0..360 => Some(100.0),
                360..720 => None,
                _ => Some(50.0),
            })
            .collect();
        let thin = thinned(&day, 8);
        assert_eq!(
            thin,
            [
                Some(100.0),
                Some(100.0),
                None,
                None,
                Some(50.0),
                Some(50.0),
                Some(50.0),
                Some(50.0)
            ]
        );
        // A stretch with a little recorded in it is the mean of what was.
        let mut sparse = vec![None; 60];
        sparse[7] = Some(30.0);
        sparse[9] = Some(10.0);
        assert_eq!(thinned(&sparse, 6)[0], Some(20.0));
        assert_eq!(thinned(&sparse, 6)[1..], [None; 5]);
        // What fits is drawn as it is.
        assert_eq!(thinned(&sparse, 60), sparse);
    }
}
