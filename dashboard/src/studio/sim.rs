//! Living office simulation, tracking modes, and RPG typewriter state for Heron Studio.
//!
//! Each running agent occupies one of six stable desks in the 320×180 virtual studio. While an
//! agent works or asks a question it sits at its desk; while waiting for the user it cycles
//! organically through breakroom routines (YouTube on its CRT, scrolling its phone, walking to
//! the vending machine or water cooler, chatting with a coworker, or stepping out the left EXIT
//! door on break and returning). The moment a waiting agent wakes up it hurries back. All
//! walking keeps to the walkways of `room`, which are clear of the furniture drawn there.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{
    folds, look,
    model::{Ask, Detail, Item},
    studio::{
        room::{COOLER_SPOT, DESKS, DOOR_SPOT, VENDING_SPOT, chat_spot, plan_route, seat_pos},
        sprites::{Carry, Pose},
    },
};

/// How many frames a step is cut into: a frame every 60 ms where a step is 300 ms.
pub const FRAMES_PER_STEP: u32 = 5;

/// For how many frames a question that came onto the readout by itself takes no click (1.2
/// seconds): a hand already on its way there meant what stood in its place before.
pub const SETTLE_FRAMES: u64 = 4 * FRAMES_PER_STEP as u64;
/// How far a strolling sprite gets in one step, and one hurrying back to work, in the room's
/// pixels.
const STROLL: f32 = 4.5;
const HURRY: f32 = 11.0;

/// Which CCTV tracking overlays are drawn on the studio canvas.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum TrackingMode {
    /// Only track agents currently working, thinking, or asking for input.
    #[default]
    ActiveOnly,
    /// Track every agent, hardware rack, and optional YOLO prop Easter eggs.
    All,
    /// Pure cozy pixel studio with zero CCTV bounding boxes or HUD chrome.
    Off,
}

impl TrackingMode {
    pub const ALL: [Self; 3] = [Self::ActiveOnly, Self::All, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveOnly => "Active only",
            Self::All => "All",
            Self::Off => "Off",
        }
    }

    pub fn hud_tag(self) -> &'static str {
        match self {
            Self::ActiveOnly => "ACTIVE",
            Self::All => "ALL",
            Self::Off => "OFF",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::ActiveOnly => "active",
            Self::All => "all",
            Self::Off => "off",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key.trim() {
            "active" => Some(Self::ActiveOnly),
            "all" => Some(Self::All),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Visual style of Heron Studio and mascot portraits.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum StudioStyle {
    /// Sculpted 3D matte polymer-clay diorama & 12 clay mascots rendered in Blender Cycles.
    #[default]
    Clay3d,
    /// Classic 320×180 hand-crafted pixel-art office and pixel sprites.
    Pixel,
}

impl StudioStyle {
    pub const ALL: [Self; 2] = [Self::Clay3d, Self::Pixel];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clay3d => "3D Clay",
            Self::Pixel => "Pixel",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Clay3d => "clay",
            Self::Pixel => "pixel",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key.trim() {
            "clay" => Some(Self::Clay3d),
            "pixel" => Some(Self::Pixel),
            _ => None,
        }
    }
}

/// What a real agent on the wall is doing right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Activity {
    Working,
    Thinking,
    Asking,
    Waiting,
}

impl Activity {
    pub fn of(item: &Item) -> Self {
        let Detail::Agent { asks, last_deed, .. } = &item.detail else {
            return Self::Waiting;
        };
        if !asks.is_empty() {
            Self::Asking
        } else if item.active {
            let reading = last_deed
                .as_deref()
                .is_none_or(|deed| deed.starts_with("read ") || deed.starts_with("web "));
            if reading { Self::Thinking } else { Self::Working }
        } else {
            Self::Waiting
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, Self::Waiting)
    }
}

/// Idle routine a waiting mascot performs around the 1980s studio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Routine {
    Desk,
    YouTube,
    Phone,
    Vending,
    Cooler,
    Chat,
    Away,
}

/// Four-way world facing used by 3D claymation multi-facing sprites and interactive props.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Facing {
    /// Facing toward the camera (`+Y` on the 320×180 studio floor).
    #[default]
    Front,
    /// Facing away from the camera toward desks / vending / cooler (`-Y`).
    Back,
    /// Facing left toward the EXIT door (`-X`).
    Left,
    /// Facing right toward the hardware corner (`+X`).
    Right,
}

impl Facing {
    /// Picks the dominant cardinal facing from a non-zero movement or look vector `(dx, dy)`.
    pub fn from_delta(dx: f32, dy: f32) -> Self {
        if dx.abs() >= dy.abs() {
            if dx >= 0.0 { Self::Right } else { Self::Left }
        } else if dy >= 0.0 {
            Self::Front
        } else {
            Self::Back
        }
    }
}

/// Runtime animation state for one running agent on the studio floor.
#[derive(Clone, Debug)]
pub struct Actor {
    pub item_id: String,
    pub desk: usize,
    pub x: f32,
    pub y: f32,
    pub waypoints: Vec<(f32, f32)>,
    pub routine: Routine,
    pub routine_timer: u32,
    pub chat_partner: Option<String>,
    pub carrying: Carry,
    pub away_label: &'static str,
    /// Mirrored: it last walked to the right. The sprites are drawn looking left.
    pub faces_right: bool,
    /// Four-way world facing for 3D claymation locomotion and desk/prop interactions.
    pub facing: Facing,
    /// Continuous normalized stride phase (`0.0..1.0`) while walking (`0.0` at rest).
    pub stride_phase: f32,
}

impl Actor {
    /// Called back to work: drops what it was doing and heads for its seat along the walkways.
    fn wake(&mut self) {
        let home = seat_pos(self.desk);
        self.routine = Routine::Desk;
        self.carrying = Carry::None;
        if (self.x - home.0).hypot(self.y - home.1) <= 2.0 {
            (self.x, self.y) = home;
            self.waypoints.clear();
            // Seated at work, faces its desk CRT (`Back` in 3D clay; `faces_right = false` in pixel mode).
            self.faces_right = false;
            self.facing = Facing::Back;
            self.stride_phase = 0.0;
        } else if self.waypoints.last() != Some(&home) {
            self.waypoints = plan_route((self.x, self.y), home);
        }
    }

    fn new(item_id: String, desk: usize, seed: u64) -> Self {
        let (x, y) = seat_pos(desk);
        let initial_routine = match seed % 3 {
            0 => Routine::YouTube,
            1 => Routine::Phone,
            _ => Routine::Desk,
        };
        let facing = match initial_routine {
            Routine::Phone => Facing::Front,
            _ => Facing::Back,
        };
        Self {
            item_id,
            desk,
            x,
            y,
            waypoints: Vec::new(),
            routine: initial_routine,
            routine_timer: 10 + (seed % 16) as u32,
            chat_partner: None,
            carrying: Carry::None,
            away_label: "ON BREAK",
            faces_right: false,
            facing,
            stride_phase: 0.0,
        }
    }
    pub fn is_at_desk(&self) -> bool {
        let (hx, hy) = seat_pos(self.desk);
        self.waypoints.is_empty() && (self.x - hx).hypot(self.y - hy) < 3.0
    }

    pub fn is_stepped_out(&self, activity: Activity) -> bool {
        !activity.is_active()
            && self.routine == Routine::Away
            && self.waypoints.is_empty()
            && (self.x - DOOR_SPOT.0).hypot(self.y - DOOR_SPOT.1) < 4.0
    }

    pub fn pose(&self, activity: Activity) -> Pose {
        let walking = !self.waypoints.is_empty();
        match activity {
            Activity::Asking => Pose::Asking,
            // Hurrying back to its desk, it walks like anybody else.
            Activity::Thinking | Activity::Working if walking => Pose::Walking,
            Activity::Thinking => Pose::Thinking,
            Activity::Working => Pose::Working,
            Activity::Waiting => {
                if walking {
                    Pose::Walking
                } else if self.chat_partner.is_some() {
                    Pose::Chat
                } else if self.routine == Routine::Phone && self.is_at_desk() {
                    Pose::Phone
                } else if self.routine == Routine::YouTube && self.is_at_desk() {
                    Pose::YouTube
                } else {
                    Pose::Waiting
                }
            }
        }
    }

    pub fn status_tag(&self, activity: Activity) -> &'static str {
        match activity {
            Activity::Asking => "INPUT REQUIRED",
            Activity::Working => "WORKING",
            Activity::Thinking => "THINKING",
            Activity::Waiting => {
                if self.is_stepped_out(activity) {
                    self.away_label
                } else if !self.waypoints.is_empty() {
                    "WALKING"
                } else {
                    match self.routine {
                        Routine::YouTube => "WATCHING YOUTUBE",
                        Routine::Phone => "ON PHONE",
                        Routine::Vending => "AT VENDING",
                        Routine::Cooler => "AT WATER COOLER",
                        Routine::Chat => {
                            if self.chat_partner.is_some() {
                                "CHATTING"
                            } else {
                                "WAITING"
                            }
                        }
                        Routine::Away => self.away_label,
                        Routine::Desk => "WAITING",
                    }
                }
            }
        }
    }
}

/// Complete Studio state held on `App`.
pub struct State {
    pub actors: Vec<Actor>,
    /// User-pinned subject (`item.id`), or `None` for automatic focus tracking.
    pub locked: Option<String>,
    pub tracking: TrackingMode,
    pub style: StudioStyle,
    pub yolo_props: bool,
    pub scanlines: bool,
    /// Whether `View` is open: the camera's switches and the row of who sits where. Closed
    /// whenever the window starts, so that the picture has it all.
    pub expanded: bool,
    pub tick: u64,
    /// Frames since the start: `FRAMES_PER_STEP` of them make one step (`tick`).
    frame: u64,
    /// The question on the readout, and the `item_id` of who asks it.
    asked: Option<(String, Ask)>,
    /// The frame from which the question on the readout takes a click.
    answers_from: u64,
    rng: u64,
    /// Smoothly animated interactive room prop intensities (`0.0` idle .. `1.0` active).
    pub door_open: f32,
    pub vending_active: f32,
    pub cooler_active: f32,
    /// RPG typewriter dialogue buffer.
    dialogue_source: String,
    dialogue_full: String,
    dialogue_chars: usize,
    /// Optional persistence file (`~/.config/heron/studio`); `None` in tests.
    config_file: Option<PathBuf>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            actors: Vec::new(),
            locked: None,
            tracking: TrackingMode::ActiveOnly,
            style: StudioStyle::Clay3d,
            yolo_props: true,
            scanlines: true,
            expanded: false,
            tick: 0,
            frame: 0,
            asked: None,
            answers_from: 0,
            rng: 0x9e37_79b9_7f4a_7c15,
            door_open: 0.0,
            vending_active: 0.0,
            cooler_active: 0.0,
            dialogue_source: String::new(),
            dialogue_full: String::new(),
            dialogue_chars: 0,
            config_file: None,
        }
    }
}

impl State {
    /// Loads saved Studio toggles from `~/.config/heron/studio`, defaulting cleanly if absent.
    pub fn load() -> Self {
        let mut state = Self::default();
        if let Some(dir) = look::config_dir() {
            let file = dir.join("studio");
            state.apply_config(&fs::read_to_string(&file).unwrap_or_default());
            state.config_file = Some(file);
        }
        state
    }

    #[cfg(test)]
    pub(crate) fn at(file: PathBuf) -> Self {
        let mut state = Self::default();
        state.apply_config(&fs::read_to_string(&file).unwrap_or_default());
        state.config_file = Some(file);
        state
    }

    fn apply_config(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "tracking" => {
                    if let Some(mode) = TrackingMode::from_key(value) {
                        self.tracking = mode;
                    }
                }
                "style" => {
                    if let Some(style) = StudioStyle::from_key(value) {
                        self.style = style;
                    }
                }
                "yolo_props" => {
                    if let Some(on) = match value.trim() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    } {
                        self.yolo_props = on;
                    }
                }
                "scanlines" => {
                    if let Some(on) = match value.trim() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    } {
                        self.scanlines = on;
                    }
                }
                _ => {}
            }
        }
    }

    fn save(&self) {
        let Some(file) = &self.config_file else {
            return;
        };
        let body = format!(
            "tracking={}\nstyle={}\nyolo_props={}\nscanlines={}\n",
            self.tracking.key(),
            self.style.key(),
            self.yolo_props,
            self.scanlines
        );
        let _ = folds::write_whole(file, &body);
    }

    pub fn set_tracking(&mut self, mode: TrackingMode) {
        self.tracking = mode;
        self.save();
    }

    pub fn set_style(&mut self, style: StudioStyle) {
        self.style = style;
        self.save();
    }

    pub fn toggle_yolo_props(&mut self) {
        self.yolo_props = !self.yolo_props;
        self.save();
    }

    pub fn toggle_scanlines(&mut self) {
        self.scanlines = !self.scanlines;
        self.save();
    }

    fn activity_rank(activity: Activity) -> u8 {
        match activity {
            Activity::Asking => 0,
            Activity::Working | Activity::Thinking => 1,
            Activity::Waiting => 2,
        }
    }

    /// Clears `chat_partner` on both sides of any pairing involving `actor_id`, and resets any
    /// interrupted `Routine::Chat` initiator so it does not stand stranded beside an empty desk.
    fn unlink_chat_partner(&mut self, actor_id: &str) {
        let mut partner_id = None;
        for actor in &mut self.actors {
            if actor.item_id == actor_id {
                partner_id = actor.chat_partner.take();
            } else if actor.chat_partner.as_deref() == Some(actor_id) {
                actor.chat_partner = None;
                if actor.routine == Routine::Chat {
                    actor.routine = Routine::Desk;
                    actor.routine_timer = 0;
                    actor.waypoints.clear();
                }
            }
        }
        if let Some(partner) = partner_id {
            for actor in &mut self.actors {
                if actor.item_id == partner && actor.chat_partner.as_deref() == Some(actor_id) {
                    actor.chat_partner = None;
                    if actor.routine == Routine::Chat {
                        actor.routine = Routine::Desk;
                        actor.routine_timer = 0;
                        actor.waypoints.clear();
                    }
                }
            }
        }
    }

    /// Synchronizes desk actors with the currently running agents on Heron's wall.
    /// Active and asking agents always take priority over idle buddies when more than 6 run.
    pub fn sync(&mut self, items: &[Item]) {
        let mut live_agents: Vec<&Item> = items
            .iter()
            .filter(|item| item.running && matches!(item.detail, Detail::Agent { .. }))
            .collect();
        live_agents.sort_by_key(|item| Self::activity_rank(Activity::of(item)));
        let live_ids: HashSet<&str> = live_agents.iter().map(|item| item.id.as_str()).collect();

        self.actors.retain(|actor| live_ids.contains(actor.item_id.as_str()));
        for actor in &mut self.actors {
            if actor
                .chat_partner
                .as_deref()
                .is_some_and(|partner| !live_ids.contains(partner))
            {
                actor.chat_partner = None;
                if actor.routine == Routine::Chat {
                    actor.routine = Routine::Desk;
                    actor.routine_timer = 0;
                    actor.waypoints.clear();
                }
            }
        }

        // Immediately pull waking seated actors out of breakroom/Away states on sync so the
        // very first rendered frame never shows a hidden/SEAT VACANT active agent or stale chat.
        let waking_ids: Vec<String> = self
            .actors
            .iter()
            .filter(|actor| {
                items
                    .iter()
                    .find(|item| item.id == actor.item_id)
                    .is_some_and(|item| Activity::of(item).is_active())
            })
            .map(|actor| actor.item_id.clone())
            .collect();
        for id in &waking_ids {
            self.unlink_chat_partner(id);
        }
        for actor in &mut self.actors {
            if waking_ids.iter().any(|id| id == &actor.item_id) {
                actor.wake();
            }
        }

        for item in live_agents {
            if self.actors.iter().any(|actor| actor.item_id == item.id) {
                continue;
            }
            let incoming_rank = Self::activity_rank(Activity::of(item));
            if self.actors.len() >= DESKS.len() {
                if incoming_rank >= 2 {
                    // Do not churn desks between idle buddies.
                    continue;
                }
                // Evict the lowest-priority seated actor (preferring unlocked Waiting buddies).
                let evict_idx = self
                    .actors
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, actor)| {
                        let rank = items
                            .iter()
                            .find(|it| it.id == actor.item_id)
                            .map_or(2, |it| Self::activity_rank(Activity::of(it)));
                        if rank <= incoming_rank {
                            return None;
                        }
                        let is_locked = self.locked.as_deref() == Some(actor.item_id.as_str());
                        Some((is_locked, std::cmp::Reverse(rank), std::cmp::Reverse(actor.desk), idx))
                    })
                    .min()
                    .map(|(_, _, _, idx)| idx);
                let Some(evict_idx) = evict_idx else {
                    break;
                };
                let evicted_id = self.actors[evict_idx].item_id.clone();
                self.unlink_chat_partner(&evicted_id);
                self.actors.remove(evict_idx);
            }
            let used: HashSet<usize> = self.actors.iter().map(|actor| actor.desk).collect();
            let preferred = (stable_hash(&item.id) as usize) % DESKS.len();
            let desk = (0..DESKS.len())
                .map(|offset| (preferred + offset) % DESKS.len())
                .find(|slot| !used.contains(slot));
            if let Some(desk) = desk {
                let seed = self.next_rand() ^ stable_hash(&item.id);
                self.actors.push(Actor::new(item.id.clone(), desk, seed));
            }
        }

        if self
            .locked
            .as_deref()
            .is_some_and(|id| !self.actors.iter().any(|actor| actor.item_id == id))
        {
            self.locked = None;
        }
        if self.actors.is_empty() {
            self.clear_dialogue();
        }

        // The question on the readout stays there while it waits: one that comes later must
        // not take its place under the user's pointer.
        let staying = self.asked.as_ref().map(|(id, _)| id.clone());
        let next = staying
            .and_then(|id| self.question_of(&id, items))
            .or_else(|| self.question_of(self.locked.as_deref()?, items))
            .or_else(|| {
                let mut seated: Vec<&Actor> = self.actors.iter().collect();
                seated.sort_by_key(|actor| actor.desk);
                seated
                    .into_iter()
                    .find_map(|actor| self.question_of(&actor.item_id, items))
            });
        if self.asked != next {
            self.answers_from = self.frame.saturating_add(SETTLE_FRAMES);
        }
        self.asked = next;
    }

    /// What the seated agent `id` asks, when it waits on an answer.
    fn question_of(&self, id: &str, items: &[Item]) -> Option<(String, Ask)> {
        self.actors.iter().find(|actor| actor.item_id == id)?;
        let item = items.iter().find(|item| item.id == id)?;
        match &item.detail {
            Detail::Agent { asks, .. } if Activity::of(item) == Activity::Asking => {
                Some((id.to_owned(), asks.first()?.clone()))
            }
            _ => None,
        }
    }

    /// Who asks the question on the readout.
    pub fn asker(&self) -> Option<&str> {
        self.asked.as_ref().map(|(id, _)| id.as_str())
    }

    /// Whether the question on the readout has just come there, and takes no click yet.
    pub fn settling(&self) -> bool {
        self.frame < self.answers_from
    }

    /// Studio has just been opened: nothing stood where its question is, so it takes a click
    /// at once.
    pub fn opened(&mut self) {
        self.answers_from = self.frame;
    }

    /// Keeps the camera on `id`, or on nobody. What the user picked asks at once: its question
    /// takes the readout, and a click, without a wait.
    pub fn keep_on(&mut self, id: Option<String>, items: &[Item]) {
        self.locked = id;
        if let Some(question) = self.locked.as_deref().and_then(|id| self.question_of(id, items)) {
            self.asked = Some(question);
            self.answers_from = self.frame;
        }
    }

    /// The currently focused actor's `item_id`: pinned user choice, else who asks on the
    /// readout, else asking > active > first.
    pub fn primary_id(&self, items: &[Item]) -> Option<String> {
        if let Some(locked) = &self.locked
            && self.actors.iter().any(|actor| &actor.item_id == locked)
        {
            return Some(locked.clone());
        }
        if let Some((id, _)) = self.asked.as_ref().and_then(|(id, _)| self.question_of(id, items)) {
            return Some(id);
        }
        let mut best: Option<(u8, usize, &str)> = None;
        for actor in &self.actors {
            let Some(item) = items.iter().find(|item| item.id == actor.item_id) else {
                continue;
            };
            let rank = Self::activity_rank(Activity::of(item));
            if best.is_none_or(|(b_rank, b_desk, _)| (rank, actor.desk) < (b_rank, b_desk)) {
                best = Some((rank, actor.desk, actor.item_id.as_str()));
            }
        }
        best.map(|(_, _, id)| id.to_owned())
    }

    /// Locks focus onto the next desk actor in order.
    pub fn cycle_focus(&mut self, items: &[Item]) {
        if self.actors.is_empty() {
            return;
        }
        let mut order: Vec<usize> = (0..self.actors.len()).collect();
        order.sort_by_key(|&idx| self.actors[idx].desk);
        let current = self.primary_id(items);
        let pos = current
            .as_deref()
            .and_then(|id| order.iter().position(|&idx| self.actors[idx].item_id == id))
            .map_or(0, |at| (at + 1) % order.len());
        self.keep_on(Some(self.actors[order[pos]].item_id.clone()), items);
    }

    /// Advances the living studio by one ~300 ms step: all of its frames at once.
    pub fn step(&mut self, items: &[Item]) {
        for _ in 0..FRAMES_PER_STEP {
            self.frame(items);
        }
    }

    /// Whether any sprite is on its way somewhere: only then is there anything to draw
    /// between two steps.
    pub fn anyone_walking(&self) -> bool {
        self.actors.iter().any(|actor| !actor.waypoints.is_empty())
    }

    /// The clock a walking sprite's legs go by: it ticks every other frame.
    pub fn stride(&self) -> u64 {
        self.frame / 2
    }

    /// Advances the living studio by one frame, a fifth of a step: walkers move a fifth of a
    /// step's way. Everything else (timers, new routines, the blinking of lights) happens on
    /// the first frame of a step. Gives whether this was such a frame.
    pub fn frame(&mut self, items: &[Item]) -> bool {
        let beat = self.frame.is_multiple_of(u64::from(FRAMES_PER_STEP));
        self.frame = self.frame.wrapping_add(1);
        if beat {
            self.tick = self.tick.wrapping_add(1);
            self.sync(items);
        }

        let activities: Vec<Activity> = self
            .actors
            .iter()
            .map(|actor| {
                items
                    .iter()
                    .find(|item| item.id == actor.item_id)
                    .map_or(Activity::Waiting, Activity::of)
            })
            .collect();

        // First move all actors, and send waking ones back to their desks along the walkways.
        let mut needs_next_routine = Vec::new();
        let mut arrived_chat = Vec::new();
        for (idx, actor) in self.actors.iter_mut().enumerate() {
            let activity = activities[idx];
            if activity.is_active() {
                actor.wake();
            }

            if let Some(&(wx, wy)) = actor.waypoints.first() {
                let dx = wx - actor.x;
                let dy = wy - actor.y;
                let dist = dx.hypot(dy);
                let speed = if activity.is_active() { HURRY } else { STROLL } / FRAMES_PER_STEP as f32;
                if dx.abs() > 0.01 {
                    actor.faces_right = dx > 0.0;
                }
                if dist > 0.01 {
                    actor.facing = Facing::from_delta(dx, dy);
                    actor.stride_phase = (actor.stride_phase + speed / 7.5).fract();
                }
                if dist <= speed {
                    actor.x = wx;
                    actor.y = wy;
                    actor.waypoints.remove(0);
                    if actor.waypoints.is_empty() {
                        actor.stride_phase = 0.0;
                    }
                    if actor.waypoints.is_empty() && (wx, wy) == seat_pos(actor.desk) {
                        actor.faces_right = false;
                        actor.facing = match activity {
                            Activity::Asking => Facing::Front,
                            Activity::Working | Activity::Thinking => Facing::Back,
                            Activity::Waiting => match actor.routine {
                                Routine::Phone => Facing::Front,
                                _ => Facing::Back,
                            },
                        };
                    }
                    if actor.waypoints.is_empty() && !activity.is_active() {
                        match actor.routine {
                            Routine::Vending => {
                                actor.carrying = Carry::Can;
                                actor.facing = Facing::Back;
                            }
                            Routine::Cooler => {
                                actor.carrying = Carry::Cup;
                                actor.facing = Facing::Back;
                            }
                            Routine::Away => {
                                actor.facing = Facing::Left;
                            }
                            Routine::Chat => arrived_chat.push(idx),
                            _ => {}
                        }
                    }
                } else {
                    actor.x += (dx / dist) * speed;
                    actor.y += (dy / dist) * speed;
                }
            } else {
                actor.stride_phase = 0.0;
                if actor.is_at_desk() {
                    actor.facing = match activity {
                        Activity::Asking => Facing::Front,
                        Activity::Working | Activity::Thinking => Facing::Back,
                        Activity::Waiting => match actor.routine {
                            Routine::Phone => Facing::Front,
                            Routine::Chat if actor.chat_partner.is_some() => actor.facing,
                            _ => Facing::Back,
                        },
                    };
                }
                if beat && !activity.is_active() {
                    if actor.routine_timer > 0 {
                        actor.routine_timer -= 1;
                    } else {
                        needs_next_routine.push(idx);
                    }
                }
            }
        }

        // Complete chat pairings only once the visitor arrives beside a stationary, free partner,
        // turning both buddies to face each other!
        for idx in arrived_chat {
            let my_id = self.actors[idx].item_id.clone();
            let Some(partner_id) = self.actors[idx].chat_partner.clone() else {
                self.actors[idx].routine = Routine::Desk;
                self.actors[idx].routine_timer = 0;
                continue;
            };
            let (ax, ay) = (self.actors[idx].x, self.actors[idx].y);
            let partner_ok = self.actors.iter().position(|a| a.item_id == partner_id).filter(|&p| {
                activities.get(p) == Some(&Activity::Waiting)
                    && self.actors[p].routine != Routine::Away
                    && self.actors[p].waypoints.is_empty()
                    && (self.actors[p].chat_partner.is_none()
                        || self.actors[p].chat_partner.as_deref() == Some(my_id.as_str()))
                    && (self.actors[p].x - ax).hypot(self.actors[p].y - ay) < 32.0
            });
            if let Some(p_idx) = partner_ok {
                let (px, py) = (self.actors[p_idx].x, self.actors[p_idx].y);
                self.actors[idx].facing = Facing::from_delta(px - ax, py - ay);
                self.actors[p_idx].facing = Facing::from_delta(ax - px, ay - py);
                self.actors[p_idx].chat_partner = Some(my_id);
                self.actors[p_idx].routine_timer = self.actors[p_idx].routine_timer.max(12);
            } else {
                self.actors[idx].chat_partner = None;
                self.actors[idx].routine = Routine::Desk;
                self.actors[idx].routine_timer = 0;
            }
        }

        // Update interactive room props (EXIT door opens when an actor approaches/enters/exits;
        // vending & cooler glow/dispense while a buddy is actively using them).
        let want_door = self.actors.iter().enumerate().any(|(i, a)| {
            let dist_door = (a.x - DOOR_SPOT.0).hypot(a.y - DOOR_SPOT.1);
            let activity = activities.get(i).copied().unwrap_or(Activity::Waiting);
            let approaching_or_leaving = dist_door < 36.0 && !a.waypoints.is_empty();
            let doorway_transition = a.is_stepped_out(activity) && (a.routine_timer <= 2 || a.routine_timer >= 16);
            approaching_or_leaving || doorway_transition
        });
        let want_vending = self.actors.iter().enumerate().any(|(i, a)| {
            activities.get(i) == Some(&Activity::Waiting)
                && a.routine == Routine::Vending
                && a.waypoints.is_empty()
                && (a.x - VENDING_SPOT.0).hypot(a.y - VENDING_SPOT.1) < 6.0
        });
        let want_cooler = self.actors.iter().enumerate().any(|(i, a)| {
            activities.get(i) == Some(&Activity::Waiting)
                && a.routine == Routine::Cooler
                && a.waypoints.is_empty()
                && (a.x - COOLER_SPOT.0).hypot(a.y - COOLER_SPOT.1) < 6.0
        });
        let ramp = |cur: &mut f32, on: bool| {
            let step = 0.25;
            *cur = if on {
                (*cur + step).min(1.0)
            } else {
                (*cur - step).max(0.0)
            };
        };
        ramp(&mut self.door_open, want_door);
        ramp(&mut self.vending_active, want_vending);
        ramp(&mut self.cooler_active, want_cooler);
        let expiring: HashSet<usize> = needs_next_routine.iter().copied().collect();
        for idx in needs_next_routine {
            let current = self.actors[idx].routine;
            let carry = if current == Routine::Away {
                Carry::Bento
            } else {
                self.actors[idx].carrying
            };
            let next = if matches!(
                current,
                Routine::Away | Routine::Vending | Routine::Cooler | Routine::Chat
            ) {
                if self.next_rand().is_multiple_of(2) {
                    Routine::YouTube
                } else {
                    Routine::Phone
                }
            } else {
                match self.next_rand() % 6 {
                    0 => Routine::YouTube,
                    1 => Routine::Phone,
                    2 => Routine::Vending,
                    3 => Routine::Cooler,
                    4 => Routine::Chat,
                    _ => Routine::Away,
                }
            };
            self.assign_routine(idx, next, &activities, &expiring);
            if matches!(next, Routine::YouTube | Routine::Phone) && carry != Carry::None {
                self.actors[idx].carrying = carry;
            }
        }
        beat
    }

    fn assign_routine(&mut self, idx: usize, kind: Routine, activities: &[Activity], expiring: &HashSet<usize>) {
        // Clear any existing chat pairing reciprocally.
        let my_id = self.actors[idx].item_id.clone();
        self.unlink_chat_partner(&my_id);
        self.actors[idx].carrying = Carry::None;
        let at = (self.actors[idx].x, self.actors[idx].y);
        let home = seat_pos(self.actors[idx].desk);
        let jitter = (self.next_rand() % 14) as u32;

        match kind {
            Routine::Desk | Routine::YouTube | Routine::Phone => {
                self.actors[idx].routine = kind;
                self.actors[idx].routine_timer = 18 + jitter;
                self.actors[idx].waypoints = plan_route(at, home);
            }
            Routine::Vending => {
                self.actors[idx].routine = Routine::Vending;
                self.actors[idx].routine_timer = 14;
                self.actors[idx].waypoints = plan_route(at, VENDING_SPOT);
            }
            Routine::Cooler => {
                self.actors[idx].routine = Routine::Cooler;
                self.actors[idx].routine_timer = 14;
                self.actors[idx].waypoints = plan_route(at, COOLER_SPOT);
            }
            Routine::Away => {
                self.actors[idx].routine = Routine::Away;
                self.actors[idx].routine_timer = 18 + (jitter / 2);
                self.actors[idx].away_label = if self.next_rand().is_multiple_of(2) {
                    "LUNCH BREAK"
                } else {
                    "RESTROOM"
                };
                self.actors[idx].waypoints = plan_route(at, DOOR_SPOT);
            }
            Routine::Chat => {
                // Someone free who stands where a visitor has room beside them, and that room.
                let candidates: Vec<(usize, (f32, f32))> = (0..self.actors.len())
                    .filter(|&other| {
                        other != idx
                            && !expiring.contains(&other)
                            && activities.get(other) == Some(&Activity::Waiting)
                            && self.actors[other].routine != Routine::Away
                            && self.actors[other].chat_partner.is_none()
                            && self.actors[other].waypoints.is_empty()
                            && self.actors[other].routine_timer > 4
                    })
                    .filter_map(|other| {
                        let partner = &self.actors[other];
                        Some((other, chat_spot(partner.x, partner.y, partner.desk)?))
                    })
                    .collect();
                if candidates.is_empty() {
                    self.assign_routine(idx, Routine::Cooler, activities, expiring);
                    return;
                }
                let (partner_idx, spot) = candidates[(self.next_rand() as usize) % candidates.len()];
                let partner_id = self.actors[partner_idx].item_id.clone();
                self.actors[idx].routine = Routine::Chat;
                self.actors[idx].routine_timer = 16;
                self.actors[idx].chat_partner = Some(partner_id);
                let route = plan_route(at, spot);
                if route.is_empty() {
                    self.actors[partner_idx].chat_partner = Some(my_id);
                    self.actors[partner_idx].routine_timer = self.actors[partner_idx].routine_timer.max(12);
                }
                self.actors[idx].waypoints = route;
            }
        }
    }

    /// Sends the actor at `idx` off on `kind` right now, the way `step` does when its timer
    /// runs out. Tests and staged pictures use it to get a routine on cue.
    #[cfg(test)]
    pub(crate) fn send(&mut self, idx: usize, kind: Routine, items: &[Item]) {
        let activities: Vec<Activity> = self
            .actors
            .iter()
            .map(|actor| {
                items
                    .iter()
                    .find(|item| item.id == actor.item_id)
                    .map_or(Activity::Waiting, Activity::of)
            })
            .collect();
        self.assign_routine(idx, kind, &activities, &HashSet::new());
    }

    /// Updates the RPG typewriter target whenever the focused agent or its message changes.
    /// Seeds the first 3 characters immediately so Frame 0 starts typing cleanly without flashing
    /// the entire unrevealed text.
    pub fn set_dialogue(&mut self, source_key: &str, text: &str) {
        if self.dialogue_source != source_key || self.dialogue_full != text {
            self.dialogue_source = source_key.to_owned();
            self.dialogue_full = text.to_owned();
            let total = self.dialogue_full.chars().count();
            self.dialogue_chars = 3.min(total);
        }
    }

    /// Clears all RPG typewriter state (e.g. when Studio enters Standby with no live agents).
    pub fn clear_dialogue(&mut self) {
        self.dialogue_source.clear();
        self.dialogue_full.clear();
        self.dialogue_chars = 0;
    }

    /// Whether a synced non-empty dialogue buffer is loaded.
    pub fn has_dialogue(&self) -> bool {
        !self.dialogue_full.is_empty()
    }

    /// Reveals the next slice of characters; returns `true` if more characters remain.
    pub fn step_typewriter(&mut self) -> bool {
        let total = self.dialogue_full.chars().count();
        if self.dialogue_chars < total {
            self.dialogue_chars = (self.dialogue_chars + 3).min(total);
        }
        self.dialogue_chars < total
    }

    pub fn is_typing(&self) -> bool {
        self.dialogue_chars < self.dialogue_full.chars().count()
    }

    /// Currently revealed prefix of the RPG dialogue text.
    pub fn visible_dialogue(&self) -> &str {
        if self.dialogue_chars == 0 {
            return "";
        }
        match self.dialogue_full.char_indices().nth(self.dialogue_chars) {
            Some((byte_end, _)) => &self.dialogue_full[..byte_end],
            None => &self.dialogue_full,
        }
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }
}

fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in text.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Short readable label of a config directory file when testing.
pub fn short_id(item: &Item) -> String {
    let prefix = match &item.detail {
        Detail::Agent { harness, .. } => match harness.as_str() {
            "antigravity" | "agy" => "AGY",
            "omp" => "OMP",
            "claude" => "CLD",
            "codex" => "CDX",
            "opencode" => "OPC",
            _ => "AGT",
        },
        _ => "SYS",
    };
    let tail: String = item
        .id
        .rsplit_once(':')
        .map_or(item.id.as_str(), |(_, rest)| rest)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .collect::<String>()
        .to_ascii_uppercase();
    if tail.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}-{tail}")
    }
}

/// Clean directory suffix for the dialogue header (`~/Projects/heron`).
pub fn display_folder(folder: &str) -> String {
    look::short_path(Path::new(folder).to_str().unwrap_or(folder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Isolation, Kind, Source, Uses};

    fn agent_item(id: &str, active: bool) -> Item {
        Item {
            id: id.to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: id.to_owned(),
            running: true,
            started_by: "Antigravity".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: if active { "working" } else { "waiting for you" }.to_owned(),
            active,
            since: Some(100),
            detail: Detail::Agent {
                state_file: None,
                harness: "antigravity".to_owned(),
                pid: 0,
                folder: Some("/home/u/heron".to_owned()),
                pane: None,
                session_file: None,
                last_deed: Some("bash cargo test".to_owned()),
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: None,
            },
            ending: None,
        }
    }

    #[test]
    fn waking_agent_hurries_back_to_its_desk_from_breakroom() {
        let mut state = State::default();
        let waiting = vec![agent_item("antigravity:a1", false)];
        state.sync(&waiting);
        state.actors[0].x = VENDING_SPOT.0;
        state.actors[0].y = VENDING_SPOT.1;
        state.actors[0].routine = Routine::Vending;

        let working = vec![agent_item("antigravity:a1", true)];
        for _ in 0..40 {
            state.step(&working);
        }
        assert!(state.actors[0].is_at_desk());
        assert_eq!(state.actors[0].routine, Routine::Desk);
    }

    #[test]
    fn typewriter_reveals_text_gradually_and_stops_when_complete() {
        let mut state = State::default();
        state.set_dialogue("a1", "Hello Heron!");
        assert!(state.is_typing());
        assert_eq!(state.visible_dialogue(), "Hel");
        while state.step_typewriter() {}
        assert!(!state.is_typing());
        assert_eq!(state.visible_dialogue(), "Hello Heron!");
    }

    #[test]
    fn studio_preferences_round_trip_to_config_file() {
        let dir = heron_core::test_tmp().join(format!("heron-studio-cfg-{}", std::process::id()));
        let file = dir.join("studio");
        let _ = fs::remove_dir_all(&dir);
        let mut state = State::at(file.clone());
        assert_eq!(state.style, StudioStyle::Clay3d);
        state.set_tracking(TrackingMode::All);
        state.set_style(StudioStyle::Pixel);
        state.toggle_yolo_props();
        state.toggle_scanlines();

        let reloaded = State::at(file);
        assert_eq!(reloaded.tracking, TrackingMode::All);
        assert_eq!(reloaded.style, StudioStyle::Pixel);
        assert!(!reloaded.yolo_props);
        assert!(!reloaded.scanlines);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_prioritizes_active_and_asking_agents_beyond_six_desks() {
        let mut state = State::default();
        let mut items: Vec<Item> = (1..=6)
            .map(|n| agent_item(&format!("antigravity:idle-{n}"), false))
            .collect();
        state.sync(&items);
        assert_eq!(state.actors.len(), DESKS.len());

        // 7th agent wakes up and must evict an idle buddy so it takes a desk and becomes primary.
        items.push(agent_item("antigravity:z-active-7", true));
        state.sync(&items);
        assert_eq!(state.actors.len(), DESKS.len());
        assert!(state.actors.iter().any(|a| a.item_id == "antigravity:z-active-7"));
        assert_eq!(state.primary_id(&items).as_deref(), Some("antigravity:z-active-7"));
    }

    #[test]
    fn waking_within_2px_clears_breakroom_waypoints_and_unhides_away_immediately() {
        let mut state = State::default();
        let waiting = vec![agent_item("antigravity:a1", false)];
        state.sync(&waiting);
        let (hx, hy) = seat_pos(state.actors[0].desk);
        // Simulate actor right at its desk with breakroom waypoints just queued.
        state.actors[0].x = hx;
        state.actors[0].y = hy;
        state.actors[0].routine = Routine::Vending;
        state.actors[0].waypoints = vec![(hx, crate::studio::room::AISLE_Y), VENDING_SPOT];

        let working = vec![agent_item("antigravity:a1", true)];
        state.step(&working);
        assert!(state.actors[0].waypoints.is_empty());
        assert!(state.actors[0].is_at_desk());

        // Simulate stepped-out actor waking up on sync() alone (before next step()).
        state.actors[0].x = DOOR_SPOT.0;
        state.actors[0].y = DOOR_SPOT.1;
        state.actors[0].routine = Routine::Away;
        state.actors[0].waypoints.clear();
        assert!(state.actors[0].is_stepped_out(Activity::Waiting));
        state.sync(&working);
        assert!(!state.actors[0].is_stepped_out(Activity::Working));
        assert_eq!(state.actors[0].routine, Routine::Desk);
    }

    /// Six waiting agents seated at desks 1 to 6 in order, staying put until sent somewhere.
    fn six_seated() -> (State, Vec<Item>) {
        let items: Vec<Item> = (0..6)
            .map(|desk| agent_item(&format!("antigravity:d{desk}"), false))
            .collect();
        let mut state = State::default();
        state.sync(&items);
        for (desk, actor) in state.actors.iter_mut().enumerate() {
            assert_eq!(actor.item_id, items[desk].id);
            actor.desk = desk;
            (actor.x, actor.y) = seat_pos(desk);
            actor.routine = Routine::Desk;
            actor.routine_timer = 100_000;
            actor.waypoints.clear();
        }
        (state, items)
    }

    /// One kind of trouble: the desks whose sprites got into it, for how many steps, and
    /// where first.
    #[derive(Default)]
    struct Trouble {
        desks: std::collections::BTreeSet<usize>,
        steps: usize,
        first: (f32, f32),
    }

    /// Where sprites were found somewhere they must not be, by what they were doing and what
    /// they were in.
    #[derive(Default)]
    struct Wrong(std::collections::BTreeMap<(String, &'static str), Trouble>);

    impl Wrong {
        /// Looks at every sprite in the room once.
        fn look(&mut self, state: &State, doing: &str) {
            for actor in &state.actors {
                if let Some(what) = crate::studio::room::in_the_way(actor.x, actor.y, actor.desk) {
                    let trouble = self.0.entry((doing.to_owned(), what)).or_insert_with(|| Trouble {
                        first: (actor.x, actor.y),
                        ..Trouble::default()
                    });
                    trouble.desks.insert(actor.desk + 1);
                    trouble.steps += 1;
                }
            }
        }

        fn report(&self) -> String {
            self.0
                .iter()
                .map(|((doing, what), trouble)| {
                    format!(
                        "  {doing}: {what} ({} steps, sprites of desks {:?}, first at {:.1}, {:.1})",
                        trouble.steps, trouble.desks, trouble.first.0, trouble.first.1
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    /// The agent of `desk` sent on `routine` (a chat: with the agent of `partner`, everybody
    /// else being at work so that nobody else can be picked).
    fn sent(desk: usize, routine: Routine, partner: usize) -> (State, Vec<Item>) {
        let (mut state, mut items) = six_seated();
        if routine == Routine::Chat {
            for other in (0..6).filter(|&other| other != desk && other != partner) {
                items[other].active = true;
            }
        }
        state.send(desk, routine, &items);
        (state, items)
    }

    /// Steps until `done`, looking at every sprite after each step. Gives the number of steps.
    fn walk(state: &mut State, items: &[Item], wrong: &mut Wrong, doing: &str, done: impl Fn(&State) -> bool) -> usize {
        for steps in 0..600 {
            if done(state) {
                return steps;
            }
            state.step(items);
            wrong.look(state, doing);
        }
        panic!("{doing}: never got there");
    }

    /// Every routine from all six desks, the way back, and a wake-up at every step of the way
    /// out: no sprite's 20×16 box may ever enter a furniture box or leave the floor. Its own
    /// desk does not count while it is on its own chair line (seated, or stepping straight out
    /// in front of it).
    #[test]
    fn no_sprite_ever_walks_through_furniture_or_off_the_floor() {
        let mut wrong = Wrong::default();
        for desk in 0..6 {
            let trips = [(Routine::Vending, desk), (Routine::Cooler, desk), (Routine::Away, desk)]
                .into_iter()
                .chain(
                    (0..6)
                        .filter(|&partner| partner != desk)
                        .map(|partner| (Routine::Chat, partner)),
                );
            for (routine, partner) in trips {
                let place = match routine {
                    Routine::Vending => "the vending machine",
                    Routine::Cooler => "the water cooler",
                    Routine::Away => "the door",
                    _ => "a chat",
                };
                let arrived = |state: &State| state.actors[desk].waypoints.is_empty();
                let home = |state: &State| state.actors[desk].is_at_desk();

                // There…
                let (mut state, items) = sent(desk, routine, partner);
                wrong.look(&state, &format!("setting off to {place}"));
                let steps_out = walk(&mut state, &items, &mut wrong, &format!("walking to {place}"), arrived);
                match routine {
                    Routine::Vending => assert_eq!(state.actors[desk].carrying, Carry::Can),
                    Routine::Cooler => assert_eq!(state.actors[desk].carrying, Carry::Cup),
                    Routine::Away => assert!(state.actors[desk].is_stepped_out(Activity::Waiting)),
                    _ => assert!(
                        state.actors[desk].chat_partner.is_some() && state.actors[partner].chat_partner.is_some(),
                        "desk {}'s agent did not get to chat with desk {}'s",
                        desk + 1,
                        partner + 1
                    ),
                }

                // …and back again, once it has had enough.
                state.actors[desk].routine_timer = 0;
                state.step(&items);
                wrong.look(&state, &format!("walking back from {place}"));
                assert!(
                    matches!(state.actors[desk].routine, Routine::YouTube | Routine::Phone),
                    "after a break an agent goes back to its desk"
                );
                walk(
                    &mut state,
                    &items,
                    &mut wrong,
                    &format!("walking back from {place}"),
                    home,
                );
                assert!(
                    !state.actors[desk].faces_right,
                    "seated, a sprite looks the way it was drawn"
                );

                // Woken at every step of the way out, and while standing there.
                for woken_after in 0..=steps_out + 1 {
                    let (mut state, mut items) = sent(desk, routine, partner);
                    for _ in 0..woken_after {
                        state.step(&items);
                    }
                    items[desk].active = true;
                    walk(
                        &mut state,
                        &items,
                        &mut wrong,
                        &format!("hurrying back from {place} on waking"),
                        home,
                    );
                    assert!(
                        !state.actors[desk].faces_right,
                        "seated, a sprite looks the way it was drawn"
                    );
                }
            }
        }

        // And a long day of whatever the agents feel like, some of them waking now and then.
        let (mut state, mut items) = six_seated();
        for actor in &mut state.actors {
            actor.routine_timer = 3;
        }
        let mut dice: u64 = 0x2545_f491_4f6c_dd1d;
        for step in 0..40_000 {
            if step % 37 == 0 {
                dice = dice
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let who = (dice >> 33) as usize % 6;
                items[who].active = !items[who].active;
            }
            state.step(&items);
            wrong.look(&state, "a long day of free roaming");
        }

        assert!(
            wrong.0.is_empty(),
            "sprites were inside furniture or off the floor:\n{}",
            wrong.report()
        );
    }

    #[test]
    fn chat_partner_unlinks_reciprocally_on_wakeup_and_standby_clears_typewriter() {
        let mut state = State::default();
        let waiting = vec![agent_item("antigravity:a1", false), agent_item("antigravity:a2", false)];
        state.sync(&waiting);
        state.actors[0].chat_partner = Some("antigravity:a2".to_owned());
        state.actors[1].chat_partner = Some("antigravity:a1".to_owned());

        // Waking a1 must clear a2's chat_partner reciprocally.
        let one_active = vec![agent_item("antigravity:a1", true), agent_item("antigravity:a2", false)];
        state.sync(&one_active);
        assert_eq!(state.actors[0].chat_partner, None);
        assert_eq!(state.actors[1].chat_partner, None);

        // Clearing all agents stops typing on Standby.
        state.set_dialogue("a1:thought", "Thinking about something long enough to still be typing.");
        assert!(state.is_typing());
        state.sync(&[]);
        assert!(!state.is_typing());
        assert!(!state.has_dialogue());
    }

    #[test]
    fn four_way_facing_stride_and_interactive_props_track_world_interactions() {
        let mut state = State::default();
        let items = vec![agent_item("antigravity:a1", false), agent_item("claude:a2", false)];
        state.sync(&items);

        state.actors[0].routine = Routine::Away;
        state.actors[0].routine_timer = 18;
        state.actors[0].waypoints = plan_route((state.actors[0].x, state.actors[0].y), DOOR_SPOT);
        let mut saw_stride = false;
        let mut saw_door_open = false;
        for _ in 0..600 {
            state.frame(&items);
            if state.actors[0].stride_phase > 0.0 {
                saw_stride = true;
            }
            if state.door_open > 0.5 {
                saw_door_open = true;
            }
            if state.actors[0].is_stepped_out(Activity::Waiting) {
                break;
            }
        }
        assert!(saw_stride, "walking actor never advanced continuous stride_phase");
        assert!(saw_door_open, "EXIT door never opened when actor approached DOOR_SPOT");
        assert_eq!(state.actors[0].facing, Facing::Left);

        state.actors[1].routine = Routine::Vending;
        state.actors[1].routine_timer = 14;
        state.actors[1].waypoints = plan_route((state.actors[1].x, state.actors[1].y), VENDING_SPOT);
        for _ in 0..600 {
            state.frame(&items);
            if state.actors[1].waypoints.is_empty() && state.vending_active >= 1.0 {
                break;
            }
        }
        assert_eq!(state.actors[1].facing, Facing::Back);
        assert_eq!(state.actors[1].carrying, Carry::Can);
        assert!(state.vending_active >= 1.0);
    }
}
