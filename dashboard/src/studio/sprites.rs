//! The 12 mascot- and element-inspired `20×16` pixel sprites rendered in Heron Studio:
//! - Google elements: Hydrogen (atom), Carbon (graphite-diamond), Neon (80s neon tube), Argon (violet plasma).
//! - Anthropic crabs (true relative scale, small to giant): Haiku, Sonnet, Fable, Opus, Mythos.
//! - DeepSeek (cobalt whale), Codex (OpenAI blossom + pulsing dots), Local Ollama (white llama).

use iced::{Color, Point, Size, color, widget::canvas::Frame};

pub const SPRITE_W: usize = 20;
pub const SPRITE_H: usize = 16;

/// Which pixel mascot represents a running agent or local model runtime.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SpriteKind {
    Hydrogen,
    Carbon,
    Neon,
    Argon,
    Haiku,
    Sonnet,
    Fable,
    Opus,
    Mythos,
    DeepSeek,
    Codex,
    Local,
}

/// Visual micro-pose drawn on and above a sprite.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pose {
    Working,
    Thinking,
    Asking,
    Walking,
    Phone,
    YouTube,
    Chat,
    Waiting,
}

impl Pose {
    /// Whether something floats over the sprite's head in this pose: a question mark, a
    /// speech or thought bubble, a music note. It reaches up to 11 rows above the sprite.
    pub fn overhead(self) -> bool {
        matches!(self, Self::Asking | Self::Chat | Self::Thinking | Self::YouTube)
    }
}

/// Tiny breakroom item held by a roaming idle sprite.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Carry {
    #[default]
    None,
    Can,
    Cup,
    Bento,
}

impl SpriteKind {
    #[cfg(test)]
    pub const ALL: [SpriteKind; 12] = [
        SpriteKind::Hydrogen,
        SpriteKind::Carbon,
        SpriteKind::Neon,
        SpriteKind::Argon,
        SpriteKind::Haiku,
        SpriteKind::Sonnet,
        SpriteKind::Fable,
        SpriteKind::Opus,
        SpriteKind::Mythos,
        SpriteKind::DeepSeek,
        SpriteKind::Codex,
        SpriteKind::Local,
    ];

    /// Picks the mascot that best matches the model name, falling back to the harness.
    /// Explicit local-runtime providers (`ollama/`, `lm-studio/`, `vllm/`, `llama-server/`, etc.)
    /// always resolve to `Local` regardless of model family, while cloud providers (`openrouter/`,
    /// etc.) do not falsely trigger `Local` for open-weight cloud models.
    pub fn for_agent(harness: &str, model: Option<&str>) -> Self {
        if let Some(model) = model {
            let m = model.to_ascii_lowercase();
            let (provider, rest) = match m.split_once('/') {
                Some((p, r)) => (Some(p), r),
                None => (None, m.as_str()),
            };
            if matches!(
                provider,
                Some(
                    "ollama"
                        | "lm-studio"
                        | "lmstudio"
                        | "llama-server"
                        | "llama-swap"
                        | "llama.cpp"
                        | "vllm"
                        | "local"
                )
            ) {
                return Self::Local;
            }
            let is_cloud_provider = matches!(
                provider,
                Some(
                    "openrouter"
                        | "openai"
                        | "anthropic"
                        | "google"
                        | "deepseek"
                        | "together"
                        | "groq"
                        | "fireworks"
                        | "bedrock"
                        | "vertex"
                        | "github-copilot"
                        | "xai"
                        | "mistral"
                )
            );
            if rest.contains("neon") {
                return Self::Neon;
            }
            if rest.contains("carbon") {
                return Self::Carbon;
            }
            if rest.contains("hydrogen") {
                return Self::Hydrogen;
            }
            if rest.contains("argon") || rest.contains("gemini") {
                return Self::Argon;
            }
            if rest.contains("mythos") {
                return Self::Mythos;
            }
            if rest.contains("opus") {
                return Self::Opus;
            }
            if rest.contains("fable") {
                return Self::Fable;
            }
            if rest.contains("sonnet") {
                return Self::Sonnet;
            }
            if rest.contains("haiku") {
                return Self::Haiku;
            }
            if rest.contains("deepseek") {
                return Self::DeepSeek;
            }
            if !is_cloud_provider
                && (rest.contains("ollama")
                    || rest.contains("llama")
                    || rest.contains("qwen")
                    || rest.contains("phi")
                    || rest.contains("gemma")
                    || rest.contains("mistral"))
            {
                return Self::Local;
            }
            if rest.contains("codex") || rest.contains("gpt") || rest.contains("openai") || rest.contains("astra") {
                return Self::Codex;
            }
        }
        match harness {
            "antigravity" | "agy" => Self::Neon,
            "claude" => Self::Opus,
            "codex" => Self::Codex,
            "omp" => Self::Sonnet,
            "opencode" => Self::Codex,
            _ => Self::Local,
        }
    }

    /// Short uppercase CCTV tracking tag.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Hydrogen => "GEMINI-4-H2",
            Self::Carbon => "GEMINI-4-CARBON",
            Self::Neon => "GEMINI-4-NEON",
            Self::Argon => "GEMINI-4-ARGON",
            Self::Haiku => "HAIKU",
            Self::Sonnet => "SONNET",
            Self::Fable => "FABLE",
            Self::Opus => "OPUS",
            Self::Mythos => "MYTHOS",
            Self::DeepSeek => "DEEPSEEK",
            Self::Codex => "CODEX",
            Self::Local => "OLLAMA // LOCAL",
        }
    }

    /// Human-readable display label for the RPG dialogue badge.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Hydrogen => "GEMINI 4 HYDROGEN",
            Self::Carbon => "GEMINI 4 CARBON",
            Self::Neon => "GEMINI 4 NEON",
            Self::Argon => "GEMINI 4 ARGON",
            Self::Haiku => "CLAUDE HAIKU",
            Self::Sonnet => "CLAUDE SONNET",
            Self::Fable => "CLAUDE FABLE",
            Self::Opus => "CLAUDE OPUS",
            Self::Mythos => "CLAUDE MYTHOS",
            Self::DeepSeek => "DEEPSEEK",
            Self::Codex => "CODEX",
            Self::Local => "LOCAL MODEL",
        }
    }

    /// Accent tint for model badges inside the navy dialogue box.
    pub fn accent(self) -> Color {
        match self {
            Self::Hydrogen => color!(0x74c7ff),
            Self::Carbon => color!(0x9ad4ff),
            Self::Neon => color!(0xff5ce1),
            Self::Argon => color!(0x9b80ff),
            Self::Haiku => color!(0xf4a992),
            Self::Sonnet => color!(0xe58260),
            Self::Fable => color!(0xdf704d),
            Self::Opus => color!(0xf49e7c),
            Self::Mythos => color!(0xf58c6c),
            Self::DeepSeek => color!(0x8aa3ff),
            Self::Codex => color!(0x7ef0d0),
            Self::Local => color!(0xf4efe2),
        }
    }

    pub fn frames(self) -> [&'static [&'static str; SPRITE_H]; 2] {
        match self {
            Self::Hydrogen => [&HYDROGEN_0, &HYDROGEN_1],
            Self::Carbon => [&CARBON_0, &CARBON_1],
            Self::Neon => [&NEON_0, &NEON_1],
            Self::Argon => [&ARGON_0, &ARGON_1],
            Self::Haiku => [&HAIKU_0, &HAIKU_1],
            Self::Sonnet => [&SONNET_0, &SONNET_1],
            Self::Fable => [&FABLE_0, &FABLE_1],
            Self::Opus => [&OPUS_0, &OPUS_1],
            Self::Mythos => [&MYTHOS_0, &MYTHOS_1],
            Self::DeepSeek => [&DEEPSEEK_0, &DEEPSEEK_1],
            Self::Codex => [&CODEX_0, &CODEX_1],
            Self::Local => [&LOCAL_0, &LOCAL_1],
        }
    }

    pub fn color(self, ch: char) -> Option<Color> {
        Some(match (self, ch) {
            (Self::Hydrogen, 'o' | 'e') => color!(0x102038),
            (Self::Hydrogen, 'w') => color!(0xffffff),
            (Self::Hydrogen, 'a') => color!(0xcfeeff),
            (Self::Hydrogen, 'b') => color!(0x74c7ff),
            (Self::Hydrogen, 'c') => color!(0x3b8ed6),
            (Self::Hydrogen, 't') => color!(0x9ae6ff),

            (Self::Carbon, 'o') => color!(0x0e121a),
            (Self::Carbon, 'e') => color!(0x7fd4ff),
            (Self::Carbon, 'w') => color!(0xffffff),
            (Self::Carbon, 'd') => color!(0xd4efff),
            (Self::Carbon, 's') => color!(0x7bbbe8),
            (Self::Carbon, 'a') => color!(0x5e687d),
            (Self::Carbon, 'b') => color!(0x383f4f),
            (Self::Carbon, 'c') => color!(0x212633),

            (Self::Neon, 'o' | 'e') => color!(0x140d21),
            (Self::Neon, 'w') => color!(0xffffff),
            (Self::Neon, 'p') => color!(0xff5ce1),
            (Self::Neon, 'm') => color!(0xff99ec),
            (Self::Neon, 'd') => color!(0xb8249d),
            (Self::Neon, 't') => color!(0x58f5e8),
            (Self::Neon, 'c') => color!(0x1fb8ad),
            (Self::Neon, 'g') => color!(0x3b4257),

            (Self::Argon, 'o' | 'e') => color!(0x110f26),
            (Self::Argon, 'w') => color!(0xffffff),
            (Self::Argon, 'a') => color!(0xcbbaff),
            (Self::Argon, 'b') => color!(0x8b6cff),
            (Self::Argon, 'c') => color!(0x5137b8),
            (Self::Argon, 's') => color!(0x7be3ff),

            (Self::Haiku, 'o' | 'e') => color!(0x1b1218),
            (Self::Haiku, 'a') => color!(0xffd1c2),
            (Self::Haiku, 'b') => color!(0xf4a992),
            (Self::Haiku, 'c') => color!(0xcc7d66),

            (Self::Sonnet, 'o' | 'e') => color!(0x1a1117),
            (Self::Sonnet, 'a') => color!(0xf7b094),
            (Self::Sonnet, 'b') => color!(0xe58260),
            (Self::Sonnet, 'c') => color!(0xb85c3e),

            (Self::Fable, 'o' | 'e') => color!(0x1a1117),
            (Self::Fable, 'a') => color!(0xf5a584),
            (Self::Fable, 'b') => color!(0xdf704d),
            (Self::Fable, 'c') => color!(0xad4d30),
            (Self::Fable, 's') => color!(0xe6ecf5),
            (Self::Fable, 'k') => color!(0x99a7bd),

            (Self::Opus, 'o' | 'e') => color!(0x170e15),
            (Self::Opus, 'w') => color!(0xfff3c4),
            (Self::Opus, 'g') => color!(0xf5b61a),
            (Self::Opus, 'd') => color!(0xc4880c),
            (Self::Opus, 'a') => color!(0xf49e7c),
            (Self::Opus, 'b') => color!(0xd96240),
            (Self::Opus, 'c') => color!(0xa64024),

            (Self::Mythos, 'o') => color!(0x140a10),
            (Self::Mythos, 'e' | 'g') => color!(0xf5b61a),
            (Self::Mythos, 'w') => color!(0xfff7cc),
            (Self::Mythos, 'd') => color!(0xb87a08),
            (Self::Mythos, 'm') => color!(0x58bfae),
            (Self::Mythos, 'a') => color!(0xf58c6c),
            (Self::Mythos, 'b') => color!(0xcf492d),
            (Self::Mythos, 'c') => color!(0x8f2818),

            (Self::DeepSeek, 'o' | 'e') => color!(0x101629),
            (Self::DeepSeek, 'w') => color!(0xe6eeff),
            (Self::DeepSeek, 'a') => color!(0x8aa3ff),
            (Self::DeepSeek, 'b') => color!(0x4d6bfe),
            (Self::DeepSeek, 'c') => color!(0x2e46b8),
            (Self::DeepSeek, 'p') => color!(0x9ad8ff),

            (Self::Codex, 'o' | 'e') => color!(0x0d1716),
            (Self::Codex, 'w') => color!(0xf5fffd),
            (Self::Codex, 'a') => color!(0x7ef0d0),
            (Self::Codex, 'b') => color!(0x10a37f),
            (Self::Codex, 'c') => color!(0x0c6e56),

            (Self::Local, 'o' | 'e') => color!(0x17181c),
            (Self::Local, 'w') => color!(0xffffff),
            (Self::Local, 'a') => color!(0xf5f4f0),
            (Self::Local, 'b') => color!(0xe2e0d8),
            (Self::Local, 'c') => color!(0xbdbab0),
            (Self::Local, 'g') => color!(0x38d97c),
            (Self::Local, 'n') => color!(0x474a54),
            _ => return None,
        })
    }
}

/// Helper to paint one snapped rectangle in virtual pixel coordinates onto `frame`.
#[inline]
#[expect(clippy::too_many_arguments, reason = "explicit virtual pixel rectangle coordinates")]
pub(super) fn px(frame: &mut Frame, origin: Point, x: f32, y: f32, w: f32, h: f32, scale: f32, colour: Color) {
    let x0 = (origin.x + x * scale).round();
    let y0 = (origin.y + y * scale).round();
    let x1 = (origin.x + (x + w) * scale).round();
    let y1 = (origin.y + (y + h) * scale).round();
    let rw = (x1 - x0).max(1.0);
    let rh = (y1 - y0).max(1.0);
    frame.fill_rectangle(Point::new(x0, y0), Size::new(rw, rh), colour);
}

/// Draws a `20×16` mascot sprite with horizontal run-length merging plus pose & breakroom badges.
/// `flip` mirrors it and what it holds (the sprites are drawn looking left); what floats over
/// its head is not mirrored, so that a question mark stays one. `tick` is the clock it moves
/// by: a walking sprite steps through four phases of it (down, up, other foot down, up), every
/// other pose through its two frames.
#[expect(clippy::too_many_arguments, reason = "explicit canvas draw coordinates")]
pub fn draw_sprite(
    frame: &mut Frame,
    kind: SpriteKind,
    origin: Point,
    vx: f32,
    vy: f32,
    tick: u64,
    scale: f32,
    pose: Pose,
    carry: Carry,
    flip: bool,
) {
    let (cel, lifted) = match pose {
        Pose::Walking => ((tick / 2) % 2, tick % 2 == 1),
        Pose::Thinking => (tick % 2, tick % 2 == 1),
        _ => (tick % 2, false),
    };
    let grid = kind.frames()[cel as usize];
    let bob_y = if lifted { -1.0 } else { 0.0 };
    // Where something `wide` that is drawn `x` from the sprite's left edge goes.
    let across = |x: f32, wide: f32| vx + if flip { SPRITE_W as f32 - x - wide } else { x };
    for (row_idx, row) in grid.iter().enumerate() {
        let bytes = row.as_bytes();
        let mut col = 0;
        while col < bytes.len() {
            let b = bytes[col];
            if b == b'.' {
                col += 1;
                continue;
            }
            let mut run = 1;
            while col + run < bytes.len() && bytes[col + run] == b {
                run += 1;
            }
            if let Some(colour) = kind.color(b as char) {
                px(
                    frame,
                    origin,
                    across(col as f32, run as f32),
                    vy + row_idx as f32 + bob_y,
                    run as f32,
                    1.0,
                    scale,
                    colour,
                );
            }
            col += run;
        }
    }
    draw_decor(frame, origin, vx, vy, tick, scale, pose, carry, flip, bob_y);
}

/// Draws handheld items (phone, soda can, cup, bento) and overhead status emblems (`?`, thought
/// dots, chat bubble, music note) at `(vx, vy)` — shared by both Pixel Retro and 3D Clay modes.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn draw_decor(
    frame: &mut Frame,
    origin: Point,
    vx: f32,
    vy: f32,
    tick: u64,
    scale: f32,
    pose: Pose,
    carry: Carry,
    flip: bool,
    bob_y: f32,
) {
    let across = |x: f32, wide: f32| vx + if flip { SPRITE_W as f32 - x - wide } else { x };
    // Holding glowing smartphone while scrolling on break
    if pose == Pose::Phone {
        px(
            frame,
            origin,
            across(13.0, 4.0),
            vy + 7.0 + bob_y,
            4.0,
            6.0,
            scale,
            color!(0x101512),
        );
        let scr = if tick.is_multiple_of(2) {
            color!(0x8ed3fa)
        } else {
            color!(0xd6f2ff)
        };
        px(frame, origin, across(14.0, 2.0), vy + 8.0 + bob_y, 2.0, 4.0, scale, scr);
        px(
            frame,
            origin,
            across(12.0, 1.0),
            vy + 9.0 + bob_y,
            1.0,
            2.0,
            scale,
            color!(0x8ed3fa).scale_alpha(0.5),
        );
    }

    // Carrying a breakroom item back to the desk (shift to left hand when scrolling phone)
    let carry_x = across(if pose == Pose::Phone { 1.0 } else { 15.0 }, 3.0);
    match carry {
        Carry::None => {}
        Carry::Can => {
            px(
                frame,
                origin,
                carry_x,
                vy + 9.0 + bob_y,
                3.0,
                4.0,
                scale,
                color!(0x223a70),
            );
            px(
                frame,
                origin,
                carry_x,
                vy + 10.0 + bob_y,
                3.0,
                1.0,
                scale,
                color!(0xf5b61a),
            );
        }
        Carry::Cup => {
            px(
                frame,
                origin,
                carry_x,
                vy + 9.0 + bob_y,
                3.0,
                4.0,
                scale,
                color!(0xfafbf8),
            );
            px(
                frame,
                origin,
                carry_x,
                vy + 9.0 + bob_y,
                3.0,
                1.0,
                scale,
                color!(0x74c7ff),
            );
        }
        Carry::Bento => {
            let from_left = if pose == Pose::Phone { 0.0 } else { 15.0 };
            let bx = across(from_left, 5.0);
            px(frame, origin, bx, vy + 9.0 + bob_y, 5.0, 4.0, scale, color!(0xe2452b));
            px(
                frame,
                origin,
                bx + 1.0,
                vy + 10.0 + bob_y,
                3.0,
                2.0,
                scale,
                color!(0xfafbf8),
            );
        }
    }
    draw_overhead(frame, origin, vx, vy, tick, scale, pose);
}

/// Draws ONLY overhead status emblems (`?`, thought dots, chat bubble, music note) without
/// flat 2D pixel held items — used by 3D Clay mode where handheld items are real Cycles clay props.
pub fn draw_overhead(frame: &mut Frame, origin: Point, vx: f32, vy: f32, tick: u64, scale: f32, pose: Pose) {
    match pose {
        Pose::Asking => {
            let lift = if tick.is_multiple_of(2) { 0.0 } else { -1.0 };
            px(
                frame,
                origin,
                vx + 6.0,
                vy - 11.0 + lift,
                9.0,
                9.0,
                scale,
                color!(0x101512),
            );
            px(
                frame,
                origin,
                vx + 7.0,
                vy - 10.0 + lift,
                7.0,
                7.0,
                scale,
                color!(0xf5b61a),
            );
            px(
                frame,
                origin,
                vx + 9.0,
                vy - 2.0 + lift,
                3.0,
                2.0,
                scale,
                color!(0xf5b61a),
            );
            px(
                frame,
                origin,
                vx + 9.0,
                vy - 9.0 + lift,
                3.0,
                1.0,
                scale,
                color!(0x1f2421),
            );
            px(
                frame,
                origin,
                vx + 11.0,
                vy - 8.0 + lift,
                1.0,
                2.0,
                scale,
                color!(0x1f2421),
            );
            px(
                frame,
                origin,
                vx + 10.0,
                vy - 6.0 + lift,
                1.0,
                1.0,
                scale,
                color!(0x1f2421),
            );
            px(
                frame,
                origin,
                vx + 10.0,
                vy - 4.0 + lift,
                1.0,
                1.0,
                scale,
                color!(0x1f2421),
            );
        }
        Pose::Thinking => {
            let phase = tick % 3;
            px(
                frame,
                origin,
                vx + 15.0,
                vy - 2.0 - if phase == 0 { 1.0 } else { 0.0 },
                1.0,
                1.0,
                scale,
                color!(0xb9c3dc),
            );
            px(
                frame,
                origin,
                vx + 17.0,
                vy - 5.0 - if phase == 1 { 1.0 } else { 0.0 },
                2.0,
                2.0,
                scale,
                color!(0xd7e2f8),
            );
            px(
                frame,
                origin,
                vx + 19.0,
                vy - 9.0 - if phase == 2 { 1.0 } else { 0.0 },
                2.0,
                2.0,
                scale,
                color!(0xffffff),
            );
        }
        Pose::Chat => {
            let lift = if tick.is_multiple_of(2) { 0.0 } else { -1.0 };
            px(
                frame,
                origin,
                vx + 6.0,
                vy - 9.0 + lift,
                9.0,
                7.0,
                scale,
                color!(0x101512),
            );
            px(
                frame,
                origin,
                vx + 7.0,
                vy - 8.0 + lift,
                7.0,
                5.0,
                scale,
                color!(0xfafbf8),
            );
            px(
                frame,
                origin,
                vx + 9.0,
                vy - 2.0 + lift,
                2.0,
                1.0,
                scale,
                color!(0xfafbf8),
            );
            if tick.is_multiple_of(2) {
                px(
                    frame,
                    origin,
                    vx + 8.0,
                    vy - 6.0 + lift,
                    1.0,
                    1.0,
                    scale,
                    color!(0x223a70),
                );
                px(
                    frame,
                    origin,
                    vx + 10.0,
                    vy - 6.0 + lift,
                    1.0,
                    1.0,
                    scale,
                    color!(0x223a70),
                );
                px(
                    frame,
                    origin,
                    vx + 12.0,
                    vy - 6.0 + lift,
                    1.0,
                    1.0,
                    scale,
                    color!(0x223a70),
                );
            } else {
                px(
                    frame,
                    origin,
                    vx + 9.0,
                    vy - 7.0 + lift,
                    2.0,
                    3.0,
                    scale,
                    color!(0xe07a58),
                );
                px(
                    frame,
                    origin,
                    vx + 11.0,
                    vy - 7.0 + lift,
                    2.0,
                    1.0,
                    scale,
                    color!(0xe07a58),
                );
            }
        }
        Pose::YouTube => {
            if tick % 3 != 2 {
                let lift = (tick % 2) as f32;
                px(
                    frame,
                    origin,
                    vx + 16.0,
                    vy - 6.0 - lift,
                    1.0,
                    4.0,
                    scale,
                    color!(0xf3a0b6),
                );
                px(
                    frame,
                    origin,
                    vx + 17.0,
                    vy - 6.0 - lift,
                    2.0,
                    1.0,
                    scale,
                    color!(0xf3a0b6),
                );
                px(
                    frame,
                    origin,
                    vx + 15.0,
                    vy - 3.0 - lift,
                    2.0,
                    2.0,
                    scale,
                    color!(0xf3a0b6),
                );
            }
        }
        Pose::Working | Pose::Walking | Pose::Phone | Pose::Waiting => {}
    }
}

// =============================================================================
// Exact 20x16 sprite pixel grids
// =============================================================================

const HYDROGEN_0: [&str; SPRITE_H] = [
    "....................",
    "....ww..............",
    "....wt..............",
    ".......t...oooo.....",
    ".........ooaaaaoo...",
    "........oawwaaaaao..",
    ".......oaabbbbbbaao.",
    ".......oabebbbebbao.",
    ".......oabebbbebbao.",
    ".......oabbbccbbbao.",
    "........oaccccccao..",
    ".........oooooooo...",
    ".............t......",
    "...............t....",
    "....................",
    "....................",
];

const HYDROGEN_1: [&str; SPRITE_H] = [
    "....................",
    "...............t....",
    "........oooo...ww...",
    "......ooaaaaoo.wt...",
    ".....oawwaaaaao.....",
    "....oaabbbbbbaao....",
    "....oabebbbebbao....",
    "....oabebbbebbao....",
    "....oabbbccbbbao....",
    ".....oaccccccao.....",
    "......oooooooo......",
    "....t...............",
    "...t................",
    "....................",
    "....................",
    "....................",
];

const CARBON_0: [&str; SPRITE_H] = [
    ".........oo.........",
    "........odwo........",
    ".......odddao.......",
    "......odsddbao......",
    ".....odssdbbbbo.....",
    "....odssdbbbbbbo....",
    "...odssbbbbbbbbbo...",
    "...ossbebbbbeabbo...",
    "...ossbebbbbeabbo...",
    "...osssbbcccccbbo...",
    "....osbbccccccbo....",
    ".....obccccccbo.....",
    "......oaccccao......",
    ".......oa..ao.......",
    ".......oo..oo.......",
    "....................",
];

const CARBON_1: [&str; SPRITE_H] = [
    ".........oo.........",
    "........owwo........",
    ".......owddao.......",
    "......odwddbao......",
    ".....odssdbbbbo.....",
    "....odwsdbbbbbbo....",
    "...odssbbbbbbbbbo...",
    "...osswbbbbbwabbo...",
    "...ossbebbbbeabbo...",
    "...osssbbcccccbbo...",
    "....osbbccccccbo....",
    ".....obccccccbo.....",
    "......oaccccao......",
    "........oaao........",
    ".......oo..oo.......",
    "....................",
];

const NEON_0: [&str; SPRITE_H] = [
    ".........oo.........",
    "........oppo........",
    ".......opwmpo.......",
    "......opmttmpo......",
    "....oopmttttmpoo....",
    "..oopmmttwwttmmpoo..",
    ".opmmtttetttetttmpo.",
    ".opmmtttetttetttmpo.",
    "..oopmttttttttmpoo..",
    "....oopdcttcdpoo....",
    "......opdccdpo......",
    ".......opddpo.......",
    "........oggo........",
    ".......og..go.......",
    ".......oo..oo.......",
    "....................",
];

const NEON_1: [&str; SPRITE_H] = [
    ".........oo.........",
    "...p....owwo....t...",
    ".......opmmpo.......",
    "......opmwwmpo......",
    "....oopmttttmpoo....",
    "..oopmmtwttwtmmpoo..",
    ".opmmtttetttetttmpo.",
    ".opmmtttetttetttmpo.",
    "..oopmttttttttmpoo..",
    "....oopdcttcdpoo....",
    "......opdccdpo......",
    ".......opddpo.......",
    "........oggo........",
    "........oggo........",
    ".......oo..oo.......",
    "....................",
];

const ARGON_0: [&str; SPRITE_H] = [
    ".........oo.........",
    "........oaao........",
    ".......oawbao.......",
    "......oabbbbao......",
    "....ooabbbbbbaoo....",
    "..ooaaabbbbbbaaaoo..",
    ".oaabbbebbbbebbbaao.",
    ".oaabbbebbbbebbbaao.",
    "..ooabbbbbbbbbbaoo..",
    "....ooabccccbaoo....",
    "......oabccbao......",
    ".......oaccao.......",
    "........occo........",
    ".......oc..co.......",
    ".......oo..oo.......",
    "....................",
];

const ARGON_1: [&str; SPRITE_H] = [
    ".........oo.........",
    "..s.....owwo.....s..",
    ".......oabbao.......",
    "......oabbbbao......",
    "....ooabbbbbbaoo....",
    "..ooaaabbbbbbaaaoo..",
    ".oaabbbebbbbebbbaao.",
    ".oaabbbebbbbebbbaao.",
    "..ooabbbbbbbbbbaoo..",
    "....ooabccccbaoo....",
    "......oabccbao......",
    ".......oaccao.......",
    "..s.....occo.....s..",
    "........occo........",
    ".......oo..oo.......",
    "....................",
];

const HAIKU_0: [&str; SPRITE_H] = [
    "....................",
    "....................",
    "....................",
    "....................",
    "....................",
    "....................",
    "....................",
    "......o......o......",
    ".....obo....obo.....",
    ".....ooaaaaaaao.....",
    "......oabbbbao......",
    ".....oabebbebao.....",
    ".....oabccccbao.....",
    "......oooooooo......",
    ".....oo.o..o.oo.....",
    "....................",
];

const HAIKU_1: [&str; SPRITE_H] = [
    "....................",
    "....................",
    "....................",
    "....................",
    "....................",
    "....................",
    ".....oo......oo.....",
    ".....obo....obo.....",
    "......o......o......",
    "......oaaaaaaao.....",
    "......oabbbbao......",
    ".....oabebbebao.....",
    ".....oabccccbao.....",
    "......oooooooo......",
    "......o.o..o.o......",
    "....................",
];

const SONNET_0: [&str; SPRITE_H] = [
    "....................",
    "....................",
    "....................",
    "....................",
    "...oo..........oo...",
    "..obbo........obbo..",
    "..ob.o.oooooo.o.bo..",
    "...oooaaaaaaaaaooo..",
    "....oabbbbbbbbbao...",
    "....oabbebbbebbao...",
    "....oabbbbbbbbbao...",
    "....oabcccccccbao...",
    ".....ooooooooooo....",
    "....oo.oo...oo.oo...",
    "...oo..o.....o..oo..",
    "....................",
];

const SONNET_1: [&str; SPRITE_H] = [
    "....................",
    "....................",
    "....................",
    "..ooo..........ooo..",
    "..obbo........obbo..",
    "...obo.oooooo.obo...",
    "...oooaaaaaaaaaooo..",
    "....oabbbbbbbbbao...",
    "....oabbebbbebbao...",
    "....oabbbbbbbbbao...",
    "....oabcccccccbao...",
    ".....ooooooooooo....",
    ".....o.oo...oo.o....",
    "....oo..o...o..oo...",
    "....................",
    "....................",
];

const FABLE_0: [&str; SPRITE_H] = [
    "....................",
    "....................",
    "........oooo........",
    "..oo...osssso...oo..",
    ".obbo...okko...obbo.",
    ".ob.o.oooooooo.o.bo.",
    "..ooooaaaaaaaaaoooo.",
    "...oabbbbbbbbbbbbo..",
    "...oabbebbbbbebbao..",
    "...oabbebbbbbebbao..",
    "...oabbbbbbbbbbbbo..",
    "...oabcccccccccbao..",
    "....ooooooooooooo...",
    "...oo..oo...oo..oo..",
    "..oo...o.....o...oo.",
    "....................",
];

const FABLE_1: [&str; SPRITE_H] = [
    "....................",
    "........oooo........",
    ".ooo...osssso...ooo.",
    ".obbo...okko...obbo.",
    "..obo.oooooooo.obo..",
    "..ooooaaaaaaaaaoooo.",
    "...oabbbbbbbbbbbbo..",
    "...oabbebbbbbebbao..",
    "...oabbebbbbbebbao..",
    "...oabbbbbbbbbbbbo..",
    "...oabcccccccccbao..",
    "....ooooooooooooo...",
    "....o..oo...oo..o...",
    "...oo..o.....o..oo..",
    "....................",
    "....................",
];

const OPUS_0: [&str; SPRITE_H] = [
    "......o..oo..o......",
    ".....ogooggoggo.....",
    ".ooo.ogwggggggo.ooo.",
    "obbbo.ooddddoo.obbbo",
    "ob.oo.oooooooo.oo.bo",
    ".ooooaaaaaaaaaaoooo.",
    "..oabbbbbbbbbbbbbao.",
    "..oabbbebbbbebbbbao.",
    "..oabbbebbbbebbbbao.",
    "..oabbbbbbbbbbbbbao.",
    "..oabbbbbbbbbbbbbao.",
    "..oabcccccccccccbao.",
    "...ooooooooooooooo..",
    "..oo..oo.....oo..oo.",
    ".oo...oo.....oo...oo",
    "....................",
];

const OPUS_1: [&str; SPRITE_H] = [
    "....................",
    "......o..oo..o......",
    "oooo.ogooggoggo.oooo",
    "obbboogwggggggoobbbo",
    ".oboo.oooooooo.oobo.",
    ".ooooaaaaaaaaaaoooo.",
    "..oabbbbbbbbbbbbbao.",
    "..oabbbebbbbebbbbao.",
    "..oabbbebbbbebbbbao.",
    "..oabbbbbbbbbbbbbao.",
    "..oabbbbbbbbbbbbbao.",
    "..oabcccccccccccbao.",
    "...ooooooooooooooo..",
    "...o..oo.....oo..o..",
    "..oo..oo.....oo..oo.",
    "....................",
];

const MYTHOS_0: [&str; SPRITE_H] = [
    "oo...o..oooo..o...oo",
    "obo.ogoogmmgoogo.obo",
    "obboogwggggggwgoobbo",
    "obbo.ooddddddoo.obbo",
    "ob.oooooooooooooo.bo",
    ".oooaaaaaaaaaaaaooo.",
    ".oabbbbbbbbbbbbbbbao",
    ".oabbbebbbbbbebbbbao",
    ".oabbwebbbbbwebbbbao",
    ".oabbbbbbbbbbbbbbbao",
    ".oabbbbccccccbbbbbao",
    ".oabcccccccccccccbao",
    "..ooooooooooooooooo.",
    ".oo.oo..oo..oo..oo.o",
    "oo..oo..oo..oo..oo..",
    "....................",
];

const MYTHOS_1: [&str; SPRITE_H] = [
    "ooo..o..oooo..o..ooo",
    "obboogoogmmgoogoobbo",
    "obboogwggggggwgoobbo",
    ".obooooooooooooooobo",
    ".oooaaaaaaaaaaaaooo.",
    ".oabbbbbbbbbbbbbbbao",
    ".oabbbebbbbbbebbbbao",
    ".oabbwebbbbbwebbbbao",
    ".oabbbbbbbbbbbbbbbao",
    ".oabbbbccccccbbbbbao",
    ".oabcccccccccccccbao",
    "..ooooooooooooooooo.",
    "..o.oo..oo..oo..oo..",
    ".oo.oo..oo..oo..oo.o",
    "....................",
    "....................",
];

const DEEPSEEK_0: [&str; SPRITE_H] = [
    "......p...p.........",
    ".......p.p..........",
    "........p...........",
    "......oooooo...oo...",
    "....ooaaaaaoo.obao..",
    "...oabbbbbbbboobao..",
    "..oabbebbbbbbbbao...",
    "..oabbbbbbbbbbbbo...",
    "..oabbbbbbbbbbbo....",
    "..obwwwwwwwwwbo.....",
    "...obwwwwwwwwbo.....",
    "....ooccccccoo......",
    "......oooooo........",
    "....................",
    "....................",
    "....................",
];

const DEEPSEEK_1: [&str; SPRITE_H] = [
    ".....p.....p........",
    "......p...p.........",
    ".......ppp..........",
    "........p...........",
    "......oooooo..ooo...",
    "....ooaaaaaooobbao..",
    "...oabbbbbbbbboao...",
    "..oabbebbbbbbbbao...",
    "..oabbbbbbbbbbbbo...",
    "..oabbbbbbbbbbbo....",
    "..obwwwwwwwwwbo.....",
    "...obwwwwwwwwbo.....",
    "....ooccccccoo......",
    "......oooooo........",
    "....................",
    "....................",
];

const CODEX_0: [&str; SPRITE_H] = [
    ".......oooooo.......",
    ".....ooaawwaaoo.....",
    "....oaaobbbboaa.....",
    "...oaobbo..obbao....",
    "..oaobo.oooo.oboo...",
    "..oabo.owwwwo.obo...",
    "..oabo.oweweo.obo...",
    "..oabo.owwwwo.obo...",
    "..oobo.oooooo.obo...",
    "...oabbo....obbao...",
    "....occobbbbocco....",
    ".....ooccccccoo.....",
    ".......oooooo.......",
    ".....oo......oo.....",
    ".....oo......oo.....",
    "....................",
];

const CODEX_1: [&str; SPRITE_H] = [
    ".....oo......oo.....",
    ".......oooooo.......",
    ".....ooaawwaaoo.....",
    "....oaaobbbboaa.....",
    "...oaobbo..obbao....",
    "..oaobo.oooo.oboo...",
    "..oabo.oaaaao.obo...",
    "..oabo.oaeaeo.obo...",
    "..oabo.oaaaao.obo...",
    "..oobo.oooooo.obo...",
    "...oabbo....obbao...",
    "....occobbbbocco....",
    ".....ooccccccoo.....",
    ".......oooooo.......",
    "....................",
    "....................",
];

const LOCAL_0: [&str; SPRITE_H] = [
    ".....oo..oo.........",
    ".....owoowo.........",
    ".....owwwwo.........",
    "....owwwwwwo........",
    "....owewwweo........",
    "....owwnnnwo........",
    ".....owwwwo.........",
    ".....oggggo.........",
    "....owaaaaoooo......",
    "...owaaaaaaaaao.....",
    "...owaaaaaaaabo.....",
    "...owbbbbbbbbbo.....",
    "...owbo....obbo.....",
    "...owbo....obbo.....",
    "...oooo....oooo.....",
    "....................",
];

const LOCAL_1: [&str; SPRITE_H] = [
    ".....oo..oo.........",
    ".....owoowo.........",
    ".....owwwwo.........",
    "....owwwwwwo........",
    "....owewwweo........",
    "....owwnnnwo........",
    ".....owwwwo.........",
    ".....ogwggo.........",
    "....owaaaaoooo......",
    "...owaaaaaaaaao.....",
    "...owaaaaaaaabo.....",
    "...owbbbbbbbbbo.....",
    "....owbo..obbo......",
    "...owbo....obbo.....",
    "...oooo....oooo.....",
    "....................",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sprite_grid_is_20x16_and_all_symbols_have_colours() {
        for kind in SpriteKind::ALL {
            for (fi, frame) in kind.frames().iter().enumerate() {
                assert_eq!(frame.len(), SPRITE_H, "{kind:?} frame {fi}");
                for (ri, row) in frame.iter().enumerate() {
                    assert_eq!(row.len(), SPRITE_W, "{kind:?} frame {fi} row {ri}: {row}");
                    for ch in row.chars() {
                        if ch != '.' {
                            assert!(
                                kind.color(ch).is_some(),
                                "{kind:?} frame {fi} row {ri} unknown colour key '{ch}'"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn resolves_google_elements_claude_crabs_deepseek_codex_and_local_models() {
        assert_eq!(
            SpriteKind::for_agent("antigravity", Some("gemini-4-neon-xhigh")),
            SpriteKind::Neon
        );
        assert_eq!(
            SpriteKind::for_agent("antigravity", Some("gemini-4-carbon-high")),
            SpriteKind::Carbon
        );
        assert_eq!(
            SpriteKind::for_agent("antigravity", Some("gemini-4-hydrogen-medium")),
            SpriteKind::Hydrogen
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("google/gemini-4-argon")),
            SpriteKind::Argon
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("anthropic/claude-mythos-5-2")),
            SpriteKind::Mythos
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("anthropic/claude-opus-5-5")),
            SpriteKind::Opus
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("anthropic/claude-fable-5-2")),
            SpriteKind::Fable
        );
        assert_eq!(
            SpriteKind::for_agent("claude", Some("claude-sonnet-5-5")),
            SpriteKind::Sonnet
        );
        assert_eq!(
            SpriteKind::for_agent("claude", Some("claude-haiku-4-5")),
            SpriteKind::Haiku
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("deepseek/deepseek-v4-pro")),
            SpriteKind::DeepSeek
        );
        assert_eq!(SpriteKind::for_agent("codex", None), SpriteKind::Codex);
        assert_eq!(SpriteKind::for_agent("codex", Some("qwen3:8b")), SpriteKind::Local);
    }

    #[test]
    fn provider_precedence_classifies_local_runtimes_and_cloud_open_models_accurately() {
        assert_eq!(
            SpriteKind::for_agent("omp", Some("ollama/deepseek-r1:14b")),
            SpriteKind::Local
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("llama-server/deepseek-r1")),
            SpriteKind::Local
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("lm-studio/gpt-oss-20b")),
            SpriteKind::Local
        );
        assert_eq!(
            SpriteKind::for_agent("omp", Some("vllm/nemotron-mini")),
            SpriteKind::Local
        );
        // Cloud OpenRouter Llama must NOT falsely classify as local Ollama GPU.
        assert_ne!(
            SpriteKind::for_agent("omp", Some("openrouter/meta-llama/llama-3.3-70b-instruct")),
            SpriteKind::Local
        );
    }
}
