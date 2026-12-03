//! Where everything stands in the 320×180 studio room, in virtual pixels.
//!
//! The drawing (`scene`) and the walking (`sim`) both read the boxes here, so a sprite can
//! never be sent through something that is drawn somewhere else.

/// The room's size in virtual pixels.
pub const VW: f32 = 320.0;
pub const VH: f32 = 180.0;

/// A box in the room.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn right(self) -> f32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Whether the two share any area. Boxes that only touch along an edge do not.
    pub fn overlaps(self, other: Rect) -> bool {
        const HAIR: f32 = 0.01;
        self.right().min(other.right()) - self.x.max(other.x) > HAIR
            && self.bottom().min(other.bottom()) - self.y.max(other.y) > HAIR
    }

    /// Whether all of it lies inside `outer`.
    #[cfg(test)]
    pub fn within(self, outer: Rect) -> bool {
        const HAIR: f32 = 0.01;
        self.x >= outer.x - HAIR
            && self.y >= outer.y - HAIR
            && self.right() <= outer.right() + HAIR
            && self.bottom() <= outer.bottom() + HAIR
    }
}

/// The floor: everything below the baseboard. Sprites stay on it.
pub const FLOOR: Rect = Rect::new(0.0, 51.0, VW, VH - 51.0);

/// A sprite's box.
pub const SPRITE_W: f32 = 20.0;
pub const SPRITE_H: f32 = 16.0;

/// The box of a sprite whose top-left corner is at `(x, y)`.
pub const fn sprite_box(x: f32, y: f32) -> Rect {
    Rect::new(x, y, SPRITE_W, SPRITE_H)
}

/// Six fixed desk positions `(x, y, label)`: the top-left corner of the tabletop's box.
pub const DESKS: [(f32, f32, &str); 6] = [
    (42.0, 66.0, "DESK-01"),
    (108.0, 66.0, "DESK-02"),
    (174.0, 66.0, "DESK-03"),
    (42.0, 122.0, "DESK-04"),
    (108.0, 122.0, "DESK-05"),
    (174.0, 122.0, "DESK-06"),
];

/// Everything a desk is drawn in: from the top of its monitor to the foot of its legs.
pub const fn desk_box(desk: usize) -> Rect {
    let (dx, dy, _) = DESKS[desk % DESKS.len()];
    Rect::new(dx, dy - 6.0, 48.0, 32.0)
}

/// Where the agent of `desk` sits: on the chair in front of the tabletop.
pub const fn seat_pos(desk: usize) -> (f32, f32) {
    let (dx, dy, _) = DESKS[desk % DESKS.len()];
    (dx + 14.0, dy + 8.0)
}

/// The sandbox rack in the hardware corner.
pub const RACK: Rect = Rect::new(282.0, 58.0, 36.0, 28.0);
/// The local model's station: its bench, and the tower standing on it.
pub const STATION: Rect = Rect::new(272.0, 92.0, 46.0, 26.0);
/// The potted plant by the door.
pub const PLANT: Rect = Rect::new(10.0, 47.0, 12.0, 20.0);
/// The exit door in the left wall.
pub const DOOR: Rect = Rect::new(0.0, 83.0, 10.0, 32.0);
/// The water cooler against the back wall, with its cup holder.
pub const COOLER: Rect = Rect::new(245.0, 17.0, 17.0, 33.0);
/// The vending machine against the back wall.
pub const VENDING: Rect = Rect::new(266.0, 12.0, 26.0, 38.0);

/// Every solid thing in the room, with its name: what the tests hold every step of every
/// walk against.
#[cfg(test)]
pub const FURNITURE: [(&str, Rect); 12] = [
    ("desk 1", desk_box(0)),
    ("desk 2", desk_box(1)),
    ("desk 3", desk_box(2)),
    ("desk 4", desk_box(3)),
    ("desk 5", desk_box(4)),
    ("desk 6", desk_box(5)),
    ("the sandbox rack", RACK),
    ("the GPU station", STATION),
    ("the plant", PLANT),
    ("the door", DOOR),
    ("the water cooler", COOLER),
    ("the vending machine", VENDING),
];

/// What is wrong with a sprite of `desk`'s agent being at `(x, y)`: the first solid thing its
/// box is in, or that it has left the floor. Its own desk does not count while it is on its
/// own chair line: seated, or stepping straight out in front of the desk.
#[cfg(test)]
pub fn in_the_way(x: f32, y: f32, desk: usize) -> Option<&'static str> {
    let sprite = sprite_box(x, y);
    if !sprite.within(FLOOR) {
        return Some("off the floor");
    }
    let (seat_x, seat_y) = seat_pos(desk);
    let on_chair_line = (x - seat_x).abs() < 0.01 && y >= seat_y - 0.01;
    FURNITURE
        .iter()
        .enumerate()
        .find(|&(index, &(_, solid))| sprite.overlaps(solid) && !(index == desk && on_chair_line))
        .map(|(_, &(name, _))| name)
}

// ---- Where sprites walk -------------------------------------------------------------------
//
// Sprites only ever move along the walkways below. Each is placed by the boxes it runs
// between, so that a 20×16 sprite on it is clear of all of them, and moves with them:
//
//   y  51  along the machines ........................ (right corridor → vending spot)
//   y  96  the aisle between the two rows of desks ... (door → right corridor)
//   y 152  in front of the front row ................. (left corridor → right corridor)
//   x  16  the left corridor, past the door .......... (aisle → front)
//   x 242  the right corridor, past the hardware ..... (machines → front)
//   and a chair line straight out of each seat to the walkway in front of its desk.

/// The aisle: midway between the back row's legs and the front row's monitors.
pub const AISLE_Y: f32 = (desk_box(0).bottom() + desk_box(3).y - SPRITE_H) * 0.5;
/// The walkway in front of the front row, a step clear of its legs.
pub const FRONT_Y: f32 = desk_box(3).bottom() + 4.0;
/// The walkway along the machines, right under the baseboard.
pub const BREAK_Y: f32 = FLOOR.y;
/// The left corridor: midway between the door and the desks.
pub const LEFT_X: f32 = (DOOR.right() + desk_box(0).x - SPRITE_W) * 0.5;
/// The right corridor, between the desks and the hardware corner: straight down from under
/// the water cooler's tank.
pub const RIGHT_X: f32 = COOLER.x + 7.0 - SPRITE_W * 0.5;

/// Where an agent stands before it steps out of the door: beside it, on the aisle.
pub const DOOR_SPOT: (f32, f32) = (DOOR.right(), AISLE_Y);
/// Where an agent stands at the water cooler: at the top of the right corridor.
pub const COOLER_SPOT: (f32, f32) = (RIGHT_X, BREAK_Y);
/// Where an agent stands at the vending machine: between the cooler spot and the rack.
pub const VENDING_SPOT: (f32, f32) = (RACK.x - SPRITE_W, BREAK_Y);

/// The walkway in front of `desk`.
const fn front_of(desk: usize) -> f32 {
    if desk % DESKS.len() < 3 { AISLE_Y } else { FRONT_Y }
}

/// The line from a seat straight out to the walkway in front of its desk.
const fn chair_line(desk: usize) -> ((f32, f32), (f32, f32)) {
    let seat = seat_pos(desk);
    (seat, (seat.0, front_of(desk)))
}

/// How far to the side of a seated agent a visitor stands, on the walkway in front of its desk.
const BESIDE: f32 = 22.0;

/// Where a visitor stands to chat with someone at `(x, y)`, the agent of `desk`: in front of
/// the desk and a step to the side when that one is seated, at the other machine when it
/// stands at the cooler or the vending machine. `None` anywhere else.
pub fn chat_spot(x: f32, y: f32, desk: usize) -> Option<(f32, f32)> {
    let at = |spot: (f32, f32)| (x - spot.0).hypot(y - spot.1) < 0.5;
    let seat = seat_pos(desk);
    if at(seat) {
        let side = if seat.0 > VW * 0.5 { -BESIDE } else { BESIDE };
        Some((seat.0 + side, front_of(desk)))
    } else if at(COOLER_SPOT) {
        Some(VENDING_SPOT)
    } else if at(VENDING_SPOT) {
        Some(COOLER_SPOT)
    } else {
        None
    }
}

const WALKWAYS: [((f32, f32), (f32, f32)); 11] = [
    (DOOR_SPOT, (RIGHT_X, AISLE_Y)),
    ((LEFT_X, FRONT_Y), (RIGHT_X, FRONT_Y)),
    ((LEFT_X, AISLE_Y), (LEFT_X, FRONT_Y)),
    (COOLER_SPOT, (RIGHT_X, FRONT_Y)),
    (COOLER_SPOT, VENDING_SPOT),
    chair_line(0),
    chair_line(1),
    chair_line(2),
    chair_line(3),
    chair_line(4),
    chair_line(5),
];

/// The most places a route can turn at: both ends of every walkway, and the walk's own two.
const TURNS: usize = 2 * WALKWAYS.len() + 2;

fn same(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01
}

/// Whether `p` lies on the walkway from `a` to `b` (every walkway runs straight along x or y).
fn on(p: (f32, f32), (a, b): ((f32, f32), (f32, f32))) -> bool {
    let between = |v: f32, from: f32, to: f32| v >= from.min(to) - 0.01 && v <= from.max(to) + 0.01;
    if (a.0 - b.0).abs() < 0.01 {
        (p.0 - a.0).abs() < 0.01 && between(p.1, a.1, b.1)
    } else {
        (p.1 - a.1).abs() < 0.01 && between(p.0, a.0, b.0)
    }
}

/// The shortest way along the walkways from `from` to `to`, as the corners to walk to in turn,
/// `to` last. Both must lie on a walkway: seats, spots and every place on the way between
/// them do.
pub fn plan_route(from: (f32, f32), to: (f32, f32)) -> Vec<(f32, f32)> {
    if same(from, to) {
        return Vec::new();
    }
    // Every place the walk may turn at: its own two ends first, then the walkways' ends.
    let mut turns = [(0.0, 0.0); TURNS];
    let mut count = 0;
    for place in [from, to]
        .into_iter()
        .chain(WALKWAYS.into_iter().flat_map(|(a, b)| [a, b]))
    {
        if !turns[..count].iter().any(|&known| same(known, place)) {
            turns[count] = place;
            count += 1;
        }
    }
    // Two places are joined when they lie on one walkway.
    let joined = |a: usize, b: usize| WALKWAYS.iter().any(|&way| on(turns[a], way) && on(turns[b], way));
    let apart = |a: usize, b: usize| (turns[a].0 - turns[b].0).hypot(turns[a].1 - turns[b].1);

    // Dijkstra's shortest path over at most `TURNS` places, from `to` (1) back to `from` (0),
    // so that following `next` from 0 reads the route in walking order.
    let mut far = [f32::INFINITY; TURNS];
    let mut next = [usize::MAX; TURNS];
    let mut settled = [false; TURNS];
    far[1] = 0.0;
    while let Some(nearest) = (0..count)
        .filter(|&place| !settled[place] && far[place].is_finite())
        .min_by(|&a, &b| far[a].total_cmp(&far[b]))
    {
        settled[nearest] = true;
        for other in (0..count).filter(|&other| !settled[other] && joined(nearest, other)) {
            let through = far[nearest] + apart(nearest, other);
            if through < far[other] {
                far[other] = through;
                next[other] = nearest;
            }
        }
    }
    debug_assert!(far[0].is_finite(), "no walkway joins {from:?} and {to:?}");
    if !far[0].is_finite() {
        return vec![to];
    }

    // Only the corners: a place passed in a straight line is not a stop.
    let mut route = Vec::with_capacity(6);
    let (mut before, mut at) = (0, next[0]);
    while at != 1 {
        let after = next[at];
        let straight = ((turns[at].0 - turns[before].0) * (turns[after].1 - turns[at].1)
            - (turns[at].1 - turns[before].1) * (turns[after].0 - turns[at].0))
            .abs()
            < 0.01;
        if !straight {
            route.push(turns[at]);
            before = at;
        }
        at = after;
    }
    route.push(to);
    route
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_keeps_to_the_walkways_and_names_only_its_corners() {
        // Back row to the vending machine: out to the aisle, along it, up the right corridor.
        assert_eq!(
            plan_route(seat_pos(0), VENDING_SPOT),
            [(56.0, AISLE_Y), (RIGHT_X, AISLE_Y), COOLER_SPOT, VENDING_SPOT]
        );
        // Front row to the door: out in front of its own desk, round by the left corridor.
        assert_eq!(
            plan_route(seat_pos(3), DOOR_SPOT),
            [(56.0, FRONT_Y), (LEFT_X, FRONT_Y), (LEFT_X, AISLE_Y), DOOR_SPOT]
        );
        // From the middle of the aisle home to a front desk: the nearer corridor is taken.
        assert_eq!(
            plan_route((200.0, AISLE_Y), seat_pos(5)),
            [(RIGHT_X, AISLE_Y), (RIGHT_X, FRONT_Y), (188.0, FRONT_Y), seat_pos(5)]
        );
        assert!(plan_route(COOLER_SPOT, COOLER_SPOT).is_empty());
    }

    #[test]
    fn every_seat_spot_and_walkway_is_clear_of_the_furniture() {
        // Anybody may walk the five shared walkways; a chair line is its own desk's agent's.
        for (index, way) in WALKWAYS.iter().enumerate() {
            let walkers = if index < 5 {
                0..DESKS.len()
            } else {
                index - 5..index - 4
            };
            let ((ax, ay), (bx, by)) = *way;
            for desk in walkers {
                for step in 0..=200 {
                    let along = step as f32 / 200.0;
                    let (x, y) = (ax + (bx - ax) * along, ay + (by - ay) * along);
                    assert_eq!(in_the_way(x, y, desk), None, "at {x}, {y} on the walkway {way:?}");
                }
            }
        }
        for desk in 0..DESKS.len() {
            let (x, y) = seat_pos(desk);
            let spot = chat_spot(x, y, desk).expect("a place to chat with someone seated");
            assert_eq!(
                in_the_way(spot.0, spot.1, desk),
                None,
                "the visitor of desk {}",
                desk + 1
            );
            assert!(WALKWAYS.iter().any(|&way| on(spot, way)), "{spot:?} is on no walkway");
        }
    }
}
