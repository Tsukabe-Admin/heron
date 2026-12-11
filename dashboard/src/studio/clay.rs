//! Embedded 3D Blender Cycles polymer-clay assets for Heron Studio and mascot portraits.
//!
//! All PNGs are compiled into the binary (`dashboard/assets/studio/`) and decoded lazily on first
//! draw via `LazyLock`, so Heron's startup time and idle memory stay unchanged when Studio is
//! closed. Each mascot stores both normal and horizontally mirrored RGBA handles so left/right
//! walking flips cost zero per-frame allocations.

use std::sync::LazyLock;

use iced::{Radians, Rectangle, widget::image};

use crate::{
    look::Mode,
    settings::SkyPhase,
    studio::sprites::{Pose, SpriteKind},
};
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

/// Lazily decoded 3D Clay Studio room backgrounds and front-desk occlusion cutouts.
/// Kept separate from `ClaySprites` so opening the Monitor Wall (which only renders 22×18 mascot
/// portraits) never decodes 1280×720 room PNGs (~22 MB RGBA) until Heron Studio actually opens.
pub struct ClayRooms {
    pub room_day: image::Handle,
    pub room_sunset: image::Handle,
    pub room_night: image::Handle,
    pub desks_front_day: image::Handle,
    pub desks_front_sunset: image::Handle,
    pub desks_front_night: image::Handle,
}

/// Lazily decoded 12 Day + 12 Night 3D clay mascot sprites (used by Wall portraits and Studio).
pub struct ClaySprites {
    day_sprites: [ClaySprite; 12],
    night_sprites: [ClaySprite; 12],
}

static ROOMS: LazyLock<ClayRooms> = LazyLock::new(ClayRooms::decode_all);
static SPRITES: LazyLock<ClaySprites> = LazyLock::new(ClaySprites::decode_all);

/// Returns the lazily decoded 3D Clay Studio rooms & front-desk depth layers.
pub fn rooms() -> &'static ClayRooms {
    &ROOMS
}

/// Returns the lazily decoded 3D clay mascot sprite pack (does NOT decode Studio rooms).
pub fn sprites() -> &'static ClaySprites {
    &SPRITES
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

/// Computes the canvas destination rectangle for a 3D clay mascot whose logical feet sit at
/// `(foot_cx_vx, foot_y_vx)` in virtual room coordinates.
pub fn sprite_rect(
    kind: SpriteKind,
    mode: Mode,
    origin: iced::Point,
    scale: f32,
    foot_cx_vx: f32,
    foot_y_vx: f32,
    bob_vx: f32,
) -> Rectangle {
    let spr = sprites().sprite(kind, mode);
    let h_vx = height_vx(kind);
    let w_vx = h_vx * spr.aspect();
    let w = w_vx * scale;
    let h = h_vx * scale;
    let x = origin.x + (foot_cx_vx - w_vx * 0.5) * scale;
    let y = origin.y + (foot_y_vx + bob_vx - h_vx) * scale;
    Rectangle::new(iced::Point::new(x, y), iced::Size::new(w, h))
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
    }
}
