mod floor_ripples;
mod rasterizer;
mod target_smash;

pub use floor_ripples::FloorRipplesGame;
pub use rasterizer::{
    rasterize_canvas, rasterize_canvas_onto, save_rgba_png, turbo_colormap, RgbaImage,
};
pub use target_smash::TargetSmashGame;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const BLACK: Self = Self(0, 0, 0, 255);
    pub const WHITE: Self = Self(255, 255, 255, 255);
    pub const CYAN: Self = Self(0, 235, 255, 255);
    pub const MAGENTA: Self = Self(255, 55, 195, 255);
    pub const GOLD: Self = Self(255, 215, 45, 255);
    pub const LIME: Self = Self(90, 255, 130, 255);
    pub const CORAL: Self = Self(255, 92, 88, 255);

    pub fn with_alpha(self, a: u8) -> Self {
        Self(self.0, self.1, self.2, a)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameModeHint {
    Wall,
    Floor,
}

/// Pure-domain normalized hit input mapped from the vision layer.
#[derive(Clone, Copy, Debug)]
pub struct ArcadeHit {
    pub pos_norm: [f32; 2],
    pub area_cm2: f32,
}

/// Pure-domain tracked player presence input mapped from the vision layer.
#[derive(Clone, Copy, Debug)]
pub struct ArcadePresence {
    pub id: u64,
    pub pos_norm: [f32; 2],
    pub velocity_norm_s: [f32; 2],
    pub dwell_ms: u64,
}

/// Per-frame immutable context supplied by the host renderer.
pub struct GameContext<'a> {
    /// Physical viewport width / height (e.g. `16.0 / 9.0`).
    pub aspect_ratio: f32,
    /// Delta time in seconds (clamped for stability).
    pub dt_secs: f32,
    /// Persistent Top-5 high scores (descending).
    pub high_scores: &'a [u32],
}

/// Hardware-independent 2D vector draw command in uniform logical coordinates `[0..aspect_ratio] x [0..1]`.
#[derive(Clone, Debug)]
pub enum DrawCmd {
    Clear(Rgba),
    ScreenShake {
        offset_x: f32,
        offset_y: f32,
    },
    RadialGlow {
        center: [f32; 2],
        radius: f32,
        inner: Rgba,
        outer: Rgba,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        fill: Rgba,
    },
    Ring {
        center: [f32; 2],
        radius: f32,
        stroke_width: f32,
        color: Rgba,
    },
    Line {
        a: [f32; 2],
        b: [f32; 2],
        width: f32,
        color: Rgba,
    },
    RoundedRect {
        /// `[x, y, width, height]` in logical canvas units.
        rect: [f32; 4],
        corner_radius: f32,
        fill: Rgba,
        stroke: Option<(f32, Rgba)>,
    },
    Polygon {
        points: Vec<[f32; 2]>,
        fill: Rgba,
        stroke: Option<(f32, Rgba)>,
    },
    Text {
        pos: [f32; 2],
        text: String,
        /// Height of text in logical canvas units (0..1).
        size: f32,
        color: Rgba,
        align: TextAlign,
    },
}

/// Ordered hardware-independent 2D canvas emitted by games, wizard screens, and overlays.
#[derive(Clone, Debug)]
pub struct GameCanvas {
    pub aspect_ratio: f32,
    pub commands: Vec<DrawCmd>,
}

impl GameCanvas {
    pub fn new(aspect_ratio: f32) -> Self {
        Self {
            aspect_ratio: aspect_ratio.max(0.5),
            commands: Vec::with_capacity(256),
        }
    }

    pub fn push(&mut self, cmd: DrawCmd) {
        self.commands.push(cmd);
    }

    #[inline]
    pub fn norm_to_canvas(&self, norm: [f32; 2]) -> [f32; 2] {
        [norm[0] * self.aspect_ratio, norm[1]]
    }
}

/// Pure-domain audio triggers synthesized procedurally by the host audio engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SynthCue {
    BalloonPop { combo: u32 },
    GoldenBonus,
    ArmorCrack,
    HazardBuzz,
    CountdownBeep { final_go: bool },
    RoundFanfare,
    WaterPlink { pitch_index: u8, intensity: f32 },
}

#[derive(Clone, Debug)]
pub struct GameHudSummary {
    pub score: u32,
    pub combo: u32,
    pub time_remaining_secs: f32,
    pub is_round_over: bool,
    pub active_entities: usize,
}

#[derive(Clone, Debug)]
pub struct GameFrameOutput {
    pub canvas: GameCanvas,
    pub audio_cues: Vec<SynthCue>,
    pub new_high_score: Option<u32>,
}

pub trait MiniGame: Send {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn recommended_mode(&self) -> GameModeHint;
    fn reset(&mut self);
    fn update(
        &mut self,
        ctx: &GameContext<'_>,
        hits: &[ArcadeHit],
        presences: &[ArcadePresence],
    ) -> GameFrameOutput;
    fn hud_summary(&self) -> GameHudSummary;
}

/// Helper: convert normalized `[0..1, 0..1]` input to uniform physical canvas coords `[0..aspect, 0..1]`.
#[inline]
pub fn norm_to_uniform(norm: [f32; 2], aspect_ratio: f32) -> [f32; 2] {
    [norm[0] * aspect_ratio, norm[1]]
}
