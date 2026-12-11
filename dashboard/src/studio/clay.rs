//! Embedded 3D Blender Cycles polymer-clay assets for Heron Studio and mascot portraits.
//!
//! All PNGs are compiled into the binary (`dashboard/assets/studio/`) and decoded lazily on first
//! draw via `LazyLock`, so Heron's startup time and idle memory stay unchanged when Studio is
//! closed. Each mascot stores both normal and horizontally mirrored RGBA handles so left/right
//! walking flips cost zero per-frame allocations.

use std::sync::LazyLock;

use iced::{Radians, widget::image};

use crate::{
    look::Mode,
    settings::SkyPhase,
    studio::{
        sim::Facing,
        sprites::{Carry, Pose, SpriteKind},
    },
};

/// Exact virtual room rects `(vx, vy, vw, vh)` for cropped Cycles interactive prop overlays
/// (projected directly from `studio_room_16x9.blend` via `vertical_slice_layout.json`).
pub const DOOR_OPEN_RECT: (f32, f32, f32, f32) = (0.0, 60.0, 56.0, 74.0);
pub const VENDING_ACTIVE_RECT: (f32, f32, f32, f32) = (258.0, 7.0, 40.0, 51.0);
pub const COOLER_ACTIVE_RECT: (f32, f32, f32, f32) = (240.0, 11.0, 28.0, 45.0);

/// Number of poses per horizontal multi-facing claymation strip (`front_idle`, `front_walk_a`,
/// `front_walk_b`, `back_idle`, `back_work`, `side_idle`, `side_walk_a`, `side_walk_b`).
pub const ANIM_FRAMES: usize = 8;
/// Exact CRT screen glass rectangles `(vx, vy, vw, vh)` in the 320×180 virtual room, projected
/// from `studio_room_16x9.blend` (`room_16x9_layout.json`).
pub const CRT_SCREENS: [(f32, f32, f32, f32); 6] = [
    (60.24, 63.14, 11.52, 5.54),
    (126.24, 63.14, 11.52, 5.54),
    (192.24, 63.14, 11.52, 5.54),
    (60.24, 119.14, 11.52, 5.54),
    (126.24, 119.14, 11.52, 5.54),
    (192.24, 119.14, 11.52, 5.54),
];

/// Exact 3D server rack LED positions `(vx, vy)` for live blinking in `ClayBackFx`.
pub const RACK_LEDS: [(f32, f32); 9] = [
    (307.2, 64.23),
    (309.1, 64.23),
    (311.0, 64.23),
    (307.2, 71.50),
    (309.1, 71.50),
    (311.0, 71.50),
    (307.2, 78.78),
    (309.1, 78.78),
    (311.0, 78.78),
];

/// Exact wooden bench foot spot `(vx, vy)` for the Local Ollama 3D clay llama.
pub const LLAMA_FOOT: (f32, f32) = (286.2, 102.8);

/// Virtual-Y feet cutoff separating sprites drawn behind vs. in front of `desks_front_{day,night}.png`.
/// Back-row seated sprites (`feet ≈ 90`) and middle-aisle walkers (`AISLE_Y = 96`, `feet = 112`)
/// pass behind the front-row desks and GPU bench; front-row seats (`feet ≈ 146`) and front-walkway
/// sprites (`feet = 168`) stand in front.
pub const FRONT_DEPTH_CUTOFF: f32 = 116.0;

/// One decoded 3D clay sprite with its intrinsic pixel dimensions and pre-mirrored handle.
pub struct ClaySprite {
    pub width: u32,
    pub height: u32,
    pub normal: image::Handle,
    pub flipped: image::Handle,
}

impl ClaySprite {
    pub fn aspect(&self) -> f32 {
        self.width as f32 / self.height.max(1) as f32
    }

    pub fn handle(&self, flip: bool) -> image::Handle {
        if flip {
            self.flipped.clone()
        } else {
            self.normal.clone()
        }
    }
}

/// One 8-frame multi-facing 3D claymation strip sliced once into normal and mirrored GPU handles.
pub struct AnimatedSheet {
    frames: Vec<ClaySprite>,
}

impl AnimatedSheet {
    fn from_strip(bytes: &[u8]) -> Self {
        let img = ::image::load_from_memory(bytes)
            .expect("bundled 3D claymation strip PNG is valid")
            .to_rgba8();
        let (w, h) = img.dimensions();
        assert_eq!(
            w % ANIM_FRAMES as u32,
            0,
            "strip width {w} not divisible by {ANIM_FRAMES}"
        );
        let fw = w / ANIM_FRAMES as u32;
        let mut frames = Vec::with_capacity(ANIM_FRAMES);
        for idx in 0..ANIM_FRAMES as u32 {
            let x0 = idx * fw;
            let mut normal_raw = Vec::with_capacity((fw * h * 4) as usize);
            let mut flipped_raw = Vec::with_capacity((fw * h * 4) as usize);
            for y in 0..h {
                for x in 0..fw {
                    normal_raw.extend_from_slice(&img.get_pixel(x0 + x, y).0);
                    flipped_raw.extend_from_slice(&img.get_pixel(x0 + (fw - 1 - x), y).0);
                }
            }
            frames.push(ClaySprite {
                width: fw,
                height: h,
                normal: image::Handle::from_rgba(fw, h, normal_raw),
                flipped: image::Handle::from_rgba(fw, h, flipped_raw),
            });
        }
        Self { frames }
    }

    pub fn frame(&self, idx: usize) -> &ClaySprite {
        &self.frames[idx % self.frames.len()]
    }
}

/// Sculpted 3D Blender Cycles held props replacing flat 2D pixel boxes in 3D Clay mode.
pub struct HeldProps {
    pub can: image::Handle,
    pub cup: image::Handle,
    pub phone: image::Handle,
    pub bento: image::Handle,
}

/// Cropped Cycles interactive room prop overlays (Day, Sunset, Night) decoded lazily with rooms.
pub struct InteractiveProps {
    door_open: [image::Handle; 3],
    vending_active: [image::Handle; 3],
    cooler_active: [image::Handle; 3],
}

impl InteractiveProps {
    fn phase_idx(phase: SkyPhase) -> usize {
        match phase {
            SkyPhase::Day => 0,
            SkyPhase::Sunset => 1,
            SkyPhase::Night => 2,
        }
    }

    pub fn door_open(&self, phase: SkyPhase) -> image::Handle {
        self.door_open[Self::phase_idx(phase)].clone()
    }

    pub fn vending_active(&self, phase: SkyPhase) -> image::Handle {
        self.vending_active[Self::phase_idx(phase)].clone()
    }

    pub fn cooler_active(&self, phase: SkyPhase) -> image::Handle {
        self.cooler_active[Self::phase_idx(phase)].clone()
    }
}

/// Lazily decoded 3D Clay Studio room backgrounds, front-desk occlusion cutouts, and interactive
/// cropped prop overlays. Kept separate from `ClaySprites` so opening the Monitor Wall never
/// decodes Studio room PNGs until Heron Studio actually opens.
pub struct ClayRooms {
    pub room_day: image::Handle,
    pub room_sunset: image::Handle,
    pub room_night: image::Handle,
    pub desks_front_day: image::Handle,
    pub desks_front_sunset: image::Handle,
    pub desks_front_night: image::Handle,
    pub props: InteractiveProps,
}

/// Lazily decoded 12 Day + 12 Night single-frame mascot portraits (used by Monitor Wall cards,
/// History, and the Studio dialogue portrait). Kept separate from `ClayAnimSheets` and `ClayRooms`
/// so opening the Monitor Wall decodes ONLY the 24 tiny portrait PNGs (~2.6 MB RGBA) and never
/// decodes the 24 multi-pose Studio claymation strips or six 1280×720 rooms until Studio opens!
pub struct ClaySprites {
    day_sprites: [ClaySprite; 12],
    night_sprites: [ClaySprite; 12],
}

/// Lazily decoded 12 Day + 12 Night 8-pose multi-facing claymation strips and 4 sculpted 3D clay
/// held props (decoded ONLY once Heron Studio opens).
pub struct ClayAnimSheets {
    day_sheets: [AnimatedSheet; 12],
    night_sheets: [AnimatedSheet; 12],
    pub held: HeldProps,
}

static ROOMS: LazyLock<ClayRooms> = LazyLock::new(ClayRooms::decode_all);
static SPRITES: LazyLock<ClaySprites> = LazyLock::new(ClaySprites::decode_all);
static ANIM_SHEETS: LazyLock<ClayAnimSheets> = LazyLock::new(ClayAnimSheets::decode_all);

/// Returns the lazily decoded 3D Clay Studio rooms, front-desk depth layers, and prop overlays.
pub fn rooms() -> &'static ClayRooms {
    &ROOMS
}

/// Returns the lazily decoded 3D clay mascot portrait pack (does NOT decode rooms or anim sheets).
pub fn sprites() -> &'static ClaySprites {
    &SPRITES
}

/// Returns the lazily decoded 12-mascot 8-pose claymation strips and 3D held props (Studio only).
pub fn anim_sheets() -> &'static ClayAnimSheets {
    &ANIM_SHEETS
}
impl ClayRooms {
    pub fn room(&self, phase: SkyPhase) -> image::Handle {
        match phase {
            SkyPhase::Day => self.room_day.clone(),
            SkyPhase::Sunset => self.room_sunset.clone(),
            SkyPhase::Night => self.room_night.clone(),
        }
    }

    pub fn desks_front(&self, phase: SkyPhase) -> image::Handle {
        match phase {
            SkyPhase::Day => self.desks_front_day.clone(),
            SkyPhase::Sunset => self.desks_front_sunset.clone(),
            SkyPhase::Night => self.desks_front_night.clone(),
        }
    }

    fn decode_all() -> Self {
        Self {
            room_day: decode_handle(include_bytes!("../../assets/studio/room_day.png")),
            room_sunset: decode_handle(include_bytes!("../../assets/studio/room_sunset.png")),
            room_night: decode_handle(include_bytes!("../../assets/studio/room_night.png")),
            desks_front_day: decode_handle(include_bytes!("../../assets/studio/desks_front_day.png")),
            desks_front_sunset: decode_handle(include_bytes!("../../assets/studio/desks_front_sunset.png")),
            desks_front_night: decode_handle(include_bytes!("../../assets/studio/desks_front_night.png")),
            props: InteractiveProps {
                door_open: [
                    decode_handle(include_bytes!("../../assets/studio/props/door_open_day.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/door_open_sunset.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/door_open_night.png")),
                ],
                vending_active: [
                    decode_handle(include_bytes!("../../assets/studio/props/vending_active_day.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/vending_active_sunset.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/vending_active_night.png")),
                ],
                cooler_active: [
                    decode_handle(include_bytes!("../../assets/studio/props/cooler_active_day.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/cooler_active_sunset.png")),
                    decode_handle(include_bytes!("../../assets/studio/props/cooler_active_night.png")),
                ],
            },
        }
    }
}

impl ClaySprites {
    pub fn sprite(&self, kind: SpriteKind, mode: Mode) -> &ClaySprite {
        let idx = sprite_index(kind);
        match mode {
            Mode::LightGrey => &self.day_sprites[idx],
            Mode::Dark => &self.night_sprites[idx],
        }
    }

    fn decode_all() -> Self {
        Self {
            day_sprites: [
                decode_sprite(include_bytes!("../../assets/studio/sprites/hydrogen_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/carbon_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/neon_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/argon_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/haiku_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/sonnet_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/fable_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/opus_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/mythos_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/deepseek_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/codex_day.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/local_day.png")),
            ],
            night_sprites: [
                decode_sprite(include_bytes!("../../assets/studio/sprites/hydrogen_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/carbon_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/neon_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/argon_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/haiku_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/sonnet_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/fable_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/opus_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/mythos_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/deepseek_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/codex_night.png")),
                decode_sprite(include_bytes!("../../assets/studio/sprites/local_night.png")),
            ],
        }
    }
}

impl ClayAnimSheets {
    /// Returns the 8-pose multi-facing claymation sheet for any of the 12 mascots.
    pub fn sheet(&self, kind: SpriteKind, mode: Mode) -> &AnimatedSheet {
        let idx = sprite_index(kind);
        match mode {
            Mode::LightGrey => &self.day_sheets[idx],
            Mode::Dark => &self.night_sheets[idx],
        }
    }

    /// Resolves the 3D clay held prop image for `(carry, pose)`, if any.
    pub fn held_prop(&self, carry: Carry, pose: Pose) -> Option<image::Handle> {
        if pose == Pose::Phone {
            return Some(self.held.phone.clone());
        }
        match carry {
            Carry::Can => Some(self.held.can.clone()),
            Carry::Cup => Some(self.held.cup.clone()),
            Carry::Bento => Some(self.held.bento.clone()),
            Carry::None => None,
        }
    }

    fn decode_all() -> Self {
        Self {
            day_sheets: [
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/hydrogen_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/carbon_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/neon_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/argon_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/haiku_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/sonnet_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/fable_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/opus_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/mythos_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/deepseek_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/codex_sheet_day.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/local_sheet_day.png")),
            ],
            night_sheets: [
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/hydrogen_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/carbon_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/neon_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/argon_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/haiku_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/sonnet_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/fable_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/opus_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/mythos_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/deepseek_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/codex_sheet_night.png")),
                AnimatedSheet::from_strip(include_bytes!("../../assets/studio/anim/local_sheet_night.png")),
            ],
            held: HeldProps {
                can: decode_handle(include_bytes!("../../assets/studio/props/prop_can.png")),
                cup: decode_handle(include_bytes!("../../assets/studio/props/prop_cup.png")),
                phone: decode_handle(include_bytes!("../../assets/studio/props/prop_phone.png")),
                bento: decode_handle(include_bytes!("../../assets/studio/props/prop_bento.png")),
            },
        }
    }
}

/// Returns true for the 5 Anthropic crab mascots (`Haiku`, `Sonnet`, `Fable`, `Opus`, `Mythos`),
/// which walk with a snappy lateral crab scuttle instead of a slow biped stride.
pub fn is_crab(kind: SpriteKind) -> bool {
    matches!(
        kind,
        SpriteKind::Haiku | SpriteKind::Sonnet | SpriteKind::Fable | SpriteKind::Opus | SpriteKind::Mythos
    )
}

/// Selects the `(frame_idx 0..8, flip_horizontal)` from an 8-pose claymation strip for a given
/// `(kind, facing, pose, stride_phase, tick)`.
pub fn anim_frame(kind: SpriteKind, facing: Facing, pose: Pose, stride_phase: f32, tick: u64) -> (usize, bool) {
    // Crabs scuttle twice as fast with a crisp skittering leg cadence!
    let beats = if is_crab(kind) { 4.0 } else { 2.0 };
    let walk_beat = usize::from(!((stride_phase * beats) as usize).is_multiple_of(2));
    match facing {
        Facing::Front => match pose {
            Pose::Walking => (1 + walk_beat, false),
            _ => (0, false),
        },
        Facing::Back => match pose {
            Pose::Working | Pose::Thinking => (if tick.is_multiple_of(2) { 4 } else { 3 }, false),
            Pose::Walking if is_crab(kind) => (1 + walk_beat, true),
            Pose::Walking => (3 + walk_beat, false),
            _ => (3, false),
        },
        Facing::Left => match pose {
            Pose::Walking => (6 + walk_beat, false),
            _ => (5, false),
        },
        Facing::Right => match pose {
            Pose::Walking => (6 + walk_beat, true),
            _ => (5, true),
        },
    }
}

/// Subtle continuous vertical bounce in virtual px for animated claymation frames.
/// Crabs perform a snappy double-time sideways skitter; other mascots use a smooth walk bounce.
pub fn anim_bob(kind: SpriteKind, pose: Pose, stride_phase: f32, tick: u64) -> f32 {
    match pose {
        Pose::Walking if is_crab(kind) => -(stride_phase * std::f32::consts::TAU * 2.0).sin().abs() * 0.7,
        Pose::Walking => -(stride_phase * std::f32::consts::TAU).sin().abs() * 0.9,
        Pose::Asking if tick.is_multiple_of(2) => -0.9,
        _ => 0.0,
    }
}

fn sprite_index(kind: SpriteKind) -> usize {
    match kind {
        SpriteKind::Hydrogen => 0,
        SpriteKind::Carbon => 1,
        SpriteKind::Neon => 2,
        SpriteKind::Argon => 3,
        SpriteKind::Haiku => 4,
        SpriteKind::Sonnet => 5,
        SpriteKind::Fable => 6,
        SpriteKind::Opus => 7,
        SpriteKind::Mythos => 8,
        SpriteKind::DeepSeek => 9,
        SpriteKind::Codex => 10,
        SpriteKind::Local => 11,
    }
}

fn decode_handle(bytes: &[u8]) -> image::Handle {
    let img = ::image::load_from_memory(bytes)
        .expect("bundled Heron Studio PNG is valid")
        .to_rgba8();
    let (w, h) = img.dimensions();
    image::Handle::from_rgba(w, h, img.into_raw())
}

fn decode_sprite(bytes: &[u8]) -> ClaySprite {
    let img = ::image::load_from_memory(bytes)
        .expect("bundled Heron Studio clay mascot PNG is valid")
        .to_rgba8();
    let (w, h) = img.dimensions();
    let normal_raw = img.into_raw();
    let mut flipped_raw = vec![0u8; normal_raw.len()];
    let row_bytes = w as usize * 4;
    for y in 0..h as usize {
        let src_row = &normal_raw[y * row_bytes..(y + 1) * row_bytes];
        let dst_row = &mut flipped_raw[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w as usize {
            let sx = (w as usize - 1 - x) * 4;
            let dx = x * 4;
            dst_row[dx..dx + 4].copy_from_slice(&src_row[sx..sx + 4]);
        }
    }
    ClaySprite {
        width: w,
        height: h,
        normal: image::Handle::from_rgba(w, h, normal_raw),
        flipped: image::Handle::from_rgba(w, h, flipped_raw),
    }
}

/// True relative sculpted height in virtual pixels (preserving Haiku < Sonnet < Fable < Opus < Mythos).
pub fn height_vx(kind: SpriteKind) -> f32 {
    match kind {
        SpriteKind::Haiku => 15.0,
        SpriteKind::Sonnet => 16.5,
        SpriteKind::DeepSeek => 17.0,
        SpriteKind::Fable => 18.0,
        SpriteKind::Hydrogen => 18.5,
        SpriteKind::Opus => 19.0,
        SpriteKind::Carbon | SpriteKind::Neon | SpriteKind::Codex | SpriteKind::Local => 19.5,
        SpriteKind::Argon => 20.0,
        SpriteKind::Mythos => 21.5,
    }
}

/// Stop-motion claymation vertical bounce (virtual px) and gentle tilt angle for `(pose, tick)`.
pub fn motion(pose: Pose, tick: u64) -> (f32, Radians) {
    match pose {
        Pose::Walking => {
            let hop = if tick % 2 == 1 { -1.35 } else { 0.0 };
            let tilt = match tick % 4 {
                1 => 0.055,
                3 => -0.055,
                _ => 0.0,
            };
            (hop, Radians(tilt))
        }
        Pose::Working => {
            let bob = if tick % 2 == 1 { -0.55 } else { 0.0 };
            let tilt = if tick % 2 == 1 { 0.025 } else { -0.02 };
            (bob, Radians(tilt))
        }
        Pose::Thinking => {
            let bob = if tick % 2 == 1 { -0.85 } else { 0.0 };
            let tilt = if (tick / 2).is_multiple_of(2) { -0.03 } else { 0.03 };
            (bob, Radians(tilt))
        }
        Pose::Asking => {
            let bob = if tick % 2 == 1 { -1.15 } else { 0.0 };
            let tilt = if tick % 2 == 1 { -0.04 } else { 0.04 };
            (bob, Radians(tilt))
        }
        Pose::Waiting | Pose::Phone | Pose::YouTube | Pose::Chat => {
            let bob = if (tick / 2) % 2 == 1 { -0.3 } else { 0.0 };
            (bob, Radians(0.0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_bundled_3d_clay_rooms_and_24_mascots_decode_cleanly() {
        let room_pack = rooms();
        for phase in SkyPhase::ALL {
            let _ = room_pack.room(phase);
            let _ = room_pack.desks_front(phase);
        }
        let spr_pack = sprites();
        for kind in SpriteKind::ALL {
            for mode in [Mode::LightGrey, Mode::Dark] {
                let s = spr_pack.sprite(kind, mode);
                assert!(s.width >= 64 && s.height >= 64, "{kind:?} {mode:?}");
                assert!(s.aspect() > 0.5 && s.aspect() < 2.2, "{kind:?} aspect");
            }
        }
        // Preserve true Anthropic crab size ladder: Haiku < Sonnet < Fable < Opus < Mythos.
        assert!(height_vx(SpriteKind::Haiku) < height_vx(SpriteKind::Sonnet));
        assert!(height_vx(SpriteKind::Sonnet) < height_vx(SpriteKind::Fable));
        assert!(height_vx(SpriteKind::Fable) < height_vx(SpriteKind::Opus));
        assert!(height_vx(SpriteKind::Opus) < height_vx(SpriteKind::Mythos));
        let anim_pack = anim_sheets();
        for kind in SpriteKind::ALL {
            for mode in [Mode::LightGrey, Mode::Dark] {
                let sheet = anim_pack.sheet(kind, mode);
                for f in 0..ANIM_FRAMES {
                    let frame = sheet.frame(f);
                    assert_eq!(frame.height, 160, "{kind:?} {mode:?} frame {f}");
                    assert!(
                        frame.width >= 80 && frame.aspect() > 0.5 && frame.aspect() < 2.2,
                        "{kind:?} {mode:?} frame {f} dims {}x{}",
                        frame.width,
                        frame.height
                    );
                }
            }
        }
        for phase in SkyPhase::ALL {
            let _ = room_pack.props.door_open(phase);
            let _ = room_pack.props.vending_active(phase);
            let _ = room_pack.props.cooler_active(phase);
        }
    }

    #[test]
    fn crabs_scuttle_sideways_at_double_cadence() {
        // Walking right: Opus alternates frames 6 & 7 every 0.25 stride (4 beats/cycle) vs 0.5 for Neon.
        assert_eq!(
            anim_frame(SpriteKind::Opus, Facing::Right, Pose::Walking, 0.10, 0),
            (6, true)
        );
        assert_eq!(
            anim_frame(SpriteKind::Opus, Facing::Right, Pose::Walking, 0.30, 0),
            (7, true)
        );
        assert_eq!(
            anim_frame(SpriteKind::Opus, Facing::Right, Pose::Walking, 0.60, 0),
            (6, true)
        );
        assert_eq!(
            anim_frame(SpriteKind::Neon, Facing::Right, Pose::Walking, 0.30, 0),
            (6, true)
        );
        assert_eq!(
            anim_frame(SpriteKind::Neon, Facing::Right, Pose::Walking, 0.60, 0),
            (7, true)
        );
        // Walking up toward back wall: crabs scuttle sideways rather than marching head-first.
        assert_eq!(
            anim_frame(SpriteKind::Opus, Facing::Back, Pose::Walking, 0.10, 0),
            (1, true)
        );
        assert_eq!(
            anim_frame(SpriteKind::Neon, Facing::Back, Pose::Walking, 0.10, 0),
            (3, false)
        );
    }
}
