use crate::{
    norm_to_uniform, ArcadeHit, ArcadePresence, DrawCmd, GameCanvas, GameContext, GameFrameOutput,
    GameHudSummary, GameModeHint, MiniGame, Rgba, SynthCue, TextAlign,
};
use std::f32::consts::TAU;

const ROUND_DURATION_SECS: f32 = 60.0;
const COMBO_WINDOW_SECS: f32 = 2.6;
const REPLAY_GRACE_SECS: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Standard,
    FastMini,
    Armored,
    GoldenStar,
}

impl TargetKind {
    fn base_points(self) -> u32 {
        match self {
            Self::Standard => 100,
            Self::FastMini => 250,
            Self::Armored => 300,
            Self::GoldenStar => 500,
        }
    }

    fn radius(self) -> f32 {
        match self {
            Self::Standard => 0.068,
            Self::FastMini => 0.046,
            Self::Armored => 0.074,
            Self::GoldenStar => 0.062,
        }
    }
}

#[derive(Clone, Debug)]
struct Target {
    pos: [f32; 2],
    vel: [f32; 2],
    radius: f32,
    kind: TargetKind,
    hp: u8,
    color: Rgba,
    phase: f32,
    hit_flash: f32,
}

#[derive(Clone, Debug)]
struct Particle {
    pos: [f32; 2],
    vel: [f32; 2],
    radius: f32,
    color: Rgba,
    life: f32,
    max_life: f32,
}

#[derive(Clone, Debug)]
struct Shockwave {
    center: [f32; 2],
    radius: f32,
    max_radius: f32,
    color: Rgba,
    life: f32,
    max_life: f32,
}

#[derive(Clone, Debug)]
struct ScorePopup {
    pos: [f32; 2],
    text: String,
    color: Rgba,
    life: f32,
    max_life: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoundPhase {
    Playing,
    RoundOver,
}

/// Fast-paced multi-ball Wall Mode arcade game with varied targets, combos, particles, and wall replay button.
pub struct TargetSmashGame {
    targets: Vec<Target>,
    particles: Vec<Particle>,
    shockwaves: Vec<Shockwave>,
    popups: Vec<ScorePopup>,
    score: u32,
    combo: u32,
    best_combo: u32,
    combo_timer: f32,
    time_left: f32,
    last_countdown_sec: i32,
    phase: RoundPhase,
    round_over_elapsed: f32,
    score_submitted: bool,
    shake_intensity: f32,
    elapsed: f32,
    spawn_timer: f32,
    rng: u64,
    total_pops: u32,
}

impl Default for TargetSmashGame {
    fn default() -> Self {
        Self::new()
    }
}

impl TargetSmashGame {
    pub fn new() -> Self {
        let mut g = Self {
            targets: Vec::with_capacity(20),
            particles: Vec::with_capacity(256),
            shockwaves: Vec::with_capacity(32),
            popups: Vec::with_capacity(32),
            score: 0,
            combo: 0,
            best_combo: 0,
            combo_timer: 0.0,
            time_left: ROUND_DURATION_SECS,
            last_countdown_sec: 4,
            phase: RoundPhase::Playing,
            round_over_elapsed: 0.0,
            score_submitted: false,
            shake_intensity: 0.0,
            elapsed: 0.0,
            spawn_timer: 0.0,
            rng: 0xA24B_AED4_963E_E407,
            total_pops: 0,
        };
        g.seed_initial_wave(16.0 / 9.0);
        g
    }

    /// Replace active targets with deterministic targets at exact normalized coordinates (for tests / self-test).
    pub fn place_targets_at_norm(&mut self, positions_norm: &[[f32; 2]], aspect_ratio: f32) {
        self.targets.clear();
        let palette = [
            Rgba::CORAL,
            Rgba::CYAN,
            Rgba::LIME,
            Rgba::MAGENTA,
            Rgba::GOLD,
        ];
        for (i, &norm) in positions_norm.iter().enumerate() {
            let kind = match i % 4 {
                0 => TargetKind::Standard,
                1 => TargetKind::GoldenStar,
                2 => TargetKind::FastMini,
                _ => TargetKind::Armored,
            };
            let pos = norm_to_uniform(norm, aspect_ratio);
            self.targets.push(Target {
                pos,
                vel: [0.0, -0.02],
                radius: kind.radius(),
                kind,
                hp: if kind == TargetKind::Armored { 2 } else { 1 },
                color: if kind == TargetKind::GoldenStar {
                    Rgba::GOLD
                } else {
                    palette[i % palette.len()]
                },
                phase: i as f32 * 1.1,
                hit_flash: 0.0,
            });
        }
    }

    pub fn total_pops(&self) -> u32 {
        self.total_pops
    }

    /// Jump timer near end of round (useful for verifying round-over flow in unit tests).
    pub fn set_time_remaining(&mut self, secs: f32) {
        self.time_left = secs.max(0.0);
    }

    fn seed_initial_wave(&mut self, aspect: f32) {
        self.targets.clear();
        for _ in 0..8 {
            self.spawn_target(aspect, true);
        }
    }

    fn spawn_target(&mut self, aspect: f32, anywhere_y: bool) {
        let roll = self.rand_f32();
        let kind = if roll < 0.14 {
            TargetKind::GoldenStar
        } else if roll < 0.34 {
            TargetKind::Armored
        } else if roll < 0.56 {
            TargetKind::FastMini
        } else {
            TargetKind::Standard
        };

        let radius = kind.radius();
        let x = radius + 0.06 + self.rand_f32() * (aspect - 2.0 * radius - 0.12).max(0.2);
        let y = if anywhere_y {
            0.22 + self.rand_f32() * 0.68
        } else {
            1.0 + radius + self.rand_f32() * 0.08
        };

        let (vx, vy) = match kind {
            TargetKind::Standard => (
                (self.rand_f32() - 0.5) * 0.14,
                -(0.14 + self.rand_f32() * 0.11),
            ),
            TargetKind::FastMini => (
                (self.rand_f32() - 0.5) * 0.36,
                -(0.24 + self.rand_f32() * 0.14),
            ),
            TargetKind::Armored => (
                (self.rand_f32() - 0.5) * 0.10,
                -(0.11 + self.rand_f32() * 0.07),
            ),
            TargetKind::GoldenStar => (
                (self.rand_f32() - 0.5) * 0.28,
                -(0.20 + self.rand_f32() * 0.10),
            ),
        };

        let colors = [
            Rgba(255, 82, 108, 255),
            Rgba(0, 224, 255, 255),
            Rgba(92, 255, 138, 255),
            Rgba(255, 118, 232, 255),
            Rgba(255, 168, 52, 255),
        ];
        let color = match kind {
            TargetKind::GoldenStar => Rgba::GOLD,
            TargetKind::Armored => Rgba(95, 185, 255, 255),
            TargetKind::FastMini => Rgba(195, 105, 255, 255),
            TargetKind::Standard => colors[(self.next_u32() as usize) % colors.len()],
        };

        let phase = self.rand_f32() * TAU;
        self.targets.push(Target {
            pos: [x, y],
            vel: [vx, vy],
            radius,
            kind,
            hp: if kind == TargetKind::Armored { 2 } else { 1 },
            color,
            phase,
            hit_flash: 0.0,
        });
    }

    fn spawn_burst(&mut self, center: [f32; 2], color: Rgba, count: usize, speed_scale: f32) {
        let confetti = [color, Rgba::WHITE, Rgba::GOLD, Rgba::CYAN, Rgba::MAGENTA];
        for i in 0..count {
            let angle = (i as f32 / count as f32) * TAU + (self.rand_f32() - 0.5) * 0.35;
            let speed = (0.18 + self.rand_f32() * 0.55) * speed_scale;
            let radius = 0.007 + self.rand_f32() * 0.011;
            let life = 0.55 + self.rand_f32() * 0.35;
            let c = confetti[i % confetti.len()];
            self.particles.push(Particle {
                pos: center,
                vel: [angle.cos() * speed, angle.sin() * speed - 0.08],
                radius,
                color: c,
                life,
                max_life: 0.90,
            });
        }
        self.shockwaves.push(Shockwave {
            center,
            radius: 0.02,
            max_radius: 0.15 * speed_scale.min(1.4),
            color,
            life: 0.34,
            max_life: 0.34,
        });
    }

    #[inline]
    fn next_u32(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        (x >> 32) as u32
    }

    #[inline]
    fn rand_f32(&mut self) -> f32 {
        (self.next_u32() & 0x00FF_FFFF) as f32 / 16_777_216.0
    }

    fn resolve_hits(&mut self, aspect: f32, hits: &[ArcadeHit], audio_cues: &mut Vec<SynthCue>) {
        let mut popped_indices = Vec::new();
        for hit in hits {
            let hp = norm_to_uniform(hit.pos_norm, aspect);
            self.shockwaves.push(Shockwave {
                center: hp,
                radius: 0.012,
                max_radius: 0.085,
                color: Rgba::WHITE.with_alpha(200),
                life: 0.22,
                max_life: 0.22,
            });

            let mut best_target: Option<(usize, f32)> = None;
            for (idx, t) in self.targets.iter().enumerate() {
                if popped_indices.contains(&idx) {
                    continue;
                }
                let dx = hp[0] - t.pos[0];
                let dy = hp[1] - t.pos[1];
                let dist = (dx * dx + dy * dy).sqrt();
                let hit_radius = t.radius + 0.048;
                if dist <= hit_radius && best_target.map_or(true, |(_, bd)| dist < bd) {
                    best_target = Some((idx, dist));
                }
            }

            if let Some((idx, _)) = best_target {
                let t = &mut self.targets[idx];
                if t.hp > 1 {
                    t.hp -= 1;
                    t.hit_flash = 1.0;
                    t.color = Rgba(255, 145, 50, 255);
                    let pos = t.pos;
                    audio_cues.push(SynthCue::ArmorCrack);
                    self.spawn_burst(pos, Rgba(180, 235, 255, 255), 14, 0.75);
                    self.popups.push(ScorePopup {
                        pos: [pos[0], pos[1] - 0.04],
                        text: "CRACK!".into(),
                        color: Rgba::CYAN,
                        life: 0.7,
                        max_life: 0.7,
                    });
                } else {
                    popped_indices.push(idx);
                    let pos = t.pos;
                    let kind = t.kind;
                    let color = t.color;

                    self.combo += 1;
                    self.best_combo = self.best_combo.max(self.combo);
                    self.combo_timer = COMBO_WINDOW_SECS;
                    self.total_pops += 1;

                    let mult = self.combo.min(8);
                    let pts = kind.base_points() * mult;
                    self.score += pts;

                    if self.combo >= 5 {
                        self.shake_intensity =
                            (0.012 + 0.002 * (self.combo.min(10) as f32)).min(0.025);
                    }

                    match kind {
                        TargetKind::GoldenStar => {
                            audio_cues.push(SynthCue::GoldenBonus);
                            self.spawn_burst(pos, Rgba::GOLD, 32, 1.35);
                        }
                        _ => {
                            audio_cues.push(SynthCue::BalloonPop { combo: self.combo });
                            self.spawn_burst(pos, color, 20, 1.0);
                        }
                    }

                    let label = if mult > 1 {
                        format!("+{pts} x{mult}!")
                    } else {
                        format!("+{pts}")
                    };
                    self.popups.push(ScorePopup {
                        pos: [pos[0], pos[1] - 0.03],
                        text: label,
                        color: if kind == TargetKind::GoldenStar {
                            Rgba::GOLD
                        } else {
                            Rgba::WHITE
                        },
                        life: 0.95,
                        max_life: 0.95,
                    });
                }
            }
        }

        popped_indices.sort_unstable();
        for idx in popped_indices.into_iter().rev() {
            self.targets.remove(idx);
        }
    }

    fn update_round_over_phase(
        &mut self,
        dt: f32,
        aspect: f32,
        hits: &[ArcadeHit],
        audio_cues: &mut Vec<SynthCue>,
    ) {
        self.round_over_elapsed += dt;
        if self.round_over_elapsed >= REPLAY_GRACE_SECS {
            let btn_center = [aspect * 0.5, 0.78];
            let btn_radius = 0.145;
            for hit in hits {
                let hit_pos = norm_to_uniform(hit.pos_norm, aspect);
                let dx = hit_pos[0] - btn_center[0];
                let dy = hit_pos[1] - btn_center[1];
                if dx * dx + dy * dy <= btn_radius * btn_radius {
                    audio_cues.push(SynthCue::CountdownBeep { final_go: true });
                    self.reset();
                    break;
                }
            }
        }
    }

    fn update_playing_phase(
        &mut self,
        dt: f32,
        aspect: f32,
        hits: &[ArcadeHit],
        audio_cues: &mut Vec<SynthCue>,
    ) -> Option<u32> {
        self.time_left = (self.time_left - dt).max(0.0);
        if self.time_left <= 3.0 && self.time_left > 0.0 {
            let sec = self.time_left.ceil() as i32;
            if sec < self.last_countdown_sec {
                self.last_countdown_sec = sec;
                audio_cues.push(SynthCue::CountdownBeep { final_go: false });
            }
        }
        let new_high_score = if self.time_left <= 0.0 {
            self.phase = RoundPhase::RoundOver;
            self.round_over_elapsed = 0.0;
            let submitted_score = if !self.score_submitted {
                self.score_submitted = true;
                Some(self.score)
            } else {
                None
            };
            audio_cues.push(SynthCue::RoundFanfare);
            submitted_score
        } else {
            None
        };

        if self.combo > 0 {
            self.combo_timer -= dt;
            if self.combo_timer <= 0.0 {
                self.combo = 0;
            }
        }

        for target in &mut self.targets {
            target.phase += dt * 3.0;
            target.hit_flash = (target.hit_flash - dt * 4.0).max(0.0);
            target.pos[0] += (target.vel[0] + target.phase.sin() * 0.04) * dt;
            target.pos[1] += target.vel[1] * dt;
            if target.pos[0] < target.radius + 0.03 {
                target.pos[0] = target.radius + 0.03;
                target.vel[0] = target.vel[0].abs();
            } else if target.pos[0] > aspect - target.radius - 0.03 {
                target.pos[0] = aspect - target.radius - 0.03;
                target.vel[0] = -target.vel[0].abs();
            }
        }
        self.targets
            .retain(|target| target.pos[1] > 0.06 - target.radius);

        self.spawn_timer -= dt;
        if self.targets.len() < 9 && self.spawn_timer <= 0.0 {
            self.spawn_target(aspect, false);
            self.spawn_timer = 0.35;
        }

        self.resolve_hits(aspect, hits, audio_cues);
        new_high_score
    }

    fn update_round_phase(
        &mut self,
        dt: f32,
        aspect: f32,
        hits: &[ArcadeHit],
        audio_cues: &mut Vec<SynthCue>,
    ) -> Option<u32> {
        match self.phase {
            RoundPhase::Playing => self.update_playing_phase(dt, aspect, hits, audio_cues),
            RoundPhase::RoundOver => {
                self.update_round_over_phase(dt, aspect, hits, audio_cues);
                None
            }
        }
    }

    fn update_effect_lifetimes(&mut self, dt: f32) {
        for particle in &mut self.particles {
            particle.life -= dt;
            particle.vel[1] += 0.55 * dt;
            particle.pos[0] += particle.vel[0] * dt;
            particle.pos[1] += particle.vel[1] * dt;
        }
        self.particles.retain(|particle| particle.life > 0.0);

        for shockwave in &mut self.shockwaves {
            shockwave.life -= dt;
            let progress =
                1.0 - (shockwave.life / shockwave.max_life).clamp(0.0, 1.0);
            shockwave.radius = 0.015 + progress * shockwave.max_radius;
        }
        self.shockwaves
            .retain(|shockwave| shockwave.life > 0.0);

        for popup in &mut self.popups {
            popup.life -= dt;
            popup.pos[1] -= 0.11 * dt;
        }
        self.popups.retain(|popup| popup.life > 0.0);
    }

    fn build_canvas(&self, aspect: f32, high_scores: &[u32]) -> GameCanvas {
        let mut canvas = GameCanvas::new(aspect);
        canvas.push(DrawCmd::Clear(Rgba(12, 16, 36, 255)));

        if self.shake_intensity > 0.0005 {
            let offset_x = (self.elapsed * 95.0).sin() * self.shake_intensity;
            let offset_y = (self.elapsed * 123.0).cos() * self.shake_intensity;
            canvas.push(DrawCmd::ScreenShake {
                offset_x,
                offset_y,
            });
        }

        canvas.push(DrawCmd::RadialGlow {
            center: [aspect * 0.25, 0.25],
            radius: 0.65,
            inner: Rgba(45, 25, 115, 120),
            outer: Rgba(12, 16, 36, 0),
        });
        canvas.push(DrawCmd::RadialGlow {
            center: [aspect * 0.78, 0.72],
            radius: 0.72,
            inner: Rgba(15, 85, 130, 110),
            outer: Rgba(12, 16, 36, 0),
        });
        for i in 1..6 {
            let y = 0.16 * i as f32 + 0.10;
            canvas.push(DrawCmd::Line {
                a: [0.0, y],
                b: [aspect, y],
                width: 0.002,
                color: Rgba(45, 70, 135, 55),
            });
        }
        for i in 1..10 {
            let x = (aspect / 10.0) * i as f32;
            canvas.push(DrawCmd::Line {
                a: [x, 0.12],
                b: [x, 1.0],
                width: 0.002,
                color: Rgba(45, 70, 135, 45),
            });
        }

        for target in &self.targets {
            draw_target(&mut canvas, target, self.elapsed);
        }

        for shockwave in &self.shockwaves {
            let alpha =
                ((shockwave.life / shockwave.max_life).clamp(0.0, 1.0) * 230.0)
                    as u8;
            canvas.push(DrawCmd::Ring {
                center: shockwave.center,
                radius: shockwave.radius,
                stroke_width: 0.007,
                color: shockwave.color.with_alpha(alpha),
            });
        }
        for particle in &self.particles {
            let alpha =
                ((particle.life / particle.max_life).clamp(0.0, 1.0) * 255.0)
                    as u8;
            canvas.push(DrawCmd::Circle {
                center: particle.pos,
                radius: particle.radius,
                fill: particle.color.with_alpha(alpha),
            });
        }
        for popup in &self.popups {
            let alpha = ((popup.life / popup.max_life).clamp(0.0, 1.0) * 255.0) as u8;
            canvas.push(DrawCmd::Text {
                pos: popup.pos,
                text: popup.text.clone(),
                size: 0.044,
                color: popup.color.with_alpha(alpha),
                align: TextAlign::Center,
            });
        }

        draw_top_hud(
            &mut canvas,
            aspect,
            self.score,
            self.combo,
            self.time_left,
            high_scores,
        );

        if self.phase == RoundPhase::RoundOver {
            draw_round_over_overlay(
                &mut canvas,
                aspect,
                self.score,
                self.best_combo,
                high_scores,
                self.round_over_elapsed,
            );
        }

        canvas
    }
}

impl MiniGame for TargetSmashGame {
    fn id(&self) -> &'static str {
        "target_smash"
    }

    fn display_name(&self) -> &'static str {
        "Target Smash (Wall Party)"
    }

    fn recommended_mode(&self) -> GameModeHint {
        GameModeHint::Wall
    }

    fn reset(&mut self) {
        self.score = 0;
        self.combo = 0;
        self.best_combo = 0;
        self.combo_timer = 0.0;
        self.time_left = ROUND_DURATION_SECS;
        self.last_countdown_sec = 4;
        self.phase = RoundPhase::Playing;
        self.round_over_elapsed = 0.0;
        self.score_submitted = false;
        self.shake_intensity = 0.0;
        self.particles.clear();
        self.shockwaves.clear();
        self.popups.clear();
        self.total_pops = 0;
        self.seed_initial_wave(16.0 / 9.0);
    }

    fn update(
        &mut self,
        ctx: &GameContext<'_>,
        hits: &[ArcadeHit],
        _presences: &[ArcadePresence],
    ) -> GameFrameOutput {
        let dt = ctx.dt_secs.clamp(0.0, 0.05);
        let aspect = ctx.aspect_ratio.max(1.0);
        self.elapsed += dt;

        let mut audio_cues = Vec::new();

        self.shake_intensity = (self.shake_intensity - dt * 0.055).max(0.0);
        let new_high_score = self.update_round_phase(dt, aspect, hits, &mut audio_cues);

        self.update_effect_lifetimes(dt);

        let canvas = self.build_canvas(aspect, ctx.high_scores);

        GameFrameOutput {
            canvas,
            audio_cues,
            new_high_score,
        }
    }

    fn hud_summary(&self) -> GameHudSummary {
        GameHudSummary {
            score: self.score,
            combo: self.combo,
            time_remaining_secs: self.time_left,
            is_round_over: self.phase == RoundPhase::RoundOver,
            active_entities: self.targets.len(),
        }
    }
}

fn draw_target(canvas: &mut GameCanvas, t: &Target, elapsed: f32) {
    let pulse = 1.0 + (elapsed * 5.0 + t.phase).sin() * 0.04;
    let r = t.radius * pulse;

    // Soft neon aura behind target.
    canvas.push(DrawCmd::RadialGlow {
        center: t.pos,
        radius: r * 1.75,
        inner: t.color.with_alpha(95),
        outer: t.color.with_alpha(0),
    });

    match t.kind {
        TargetKind::Standard | TargetKind::FastMini => {
            // Swaying balloon string.
            let sway = (elapsed * 4.0 + t.phase).sin() * 0.015;
            canvas.push(DrawCmd::Line {
                a: [t.pos[0], t.pos[1] + r],
                b: [t.pos[0] + sway, t.pos[1] + r + 0.065],
                width: 0.004,
                color: Rgba(220, 235, 255, 160),
            });
            canvas.push(DrawCmd::Circle {
                center: t.pos,
                radius: r,
                fill: t.color,
            });
            canvas.push(DrawCmd::Ring {
                center: t.pos,
                radius: r,
                stroke_width: 0.005,
                color: Rgba::WHITE.with_alpha(180),
            });
            // Specular glossy highlight.
            canvas.push(DrawCmd::Circle {
                center: [t.pos[0] - r * 0.30, t.pos[1] - r * 0.30],
                radius: r * 0.24,
                fill: Rgba(255, 255, 255, 155),
            });
            let pts_txt = if t.kind == TargetKind::FastMini {
                "250"
            } else {
                "100"
            };
            canvas.push(DrawCmd::Text {
                pos: [t.pos[0], t.pos[1] - 0.014],
                text: pts_txt.into(),
                size: 0.028,
                color: Rgba(15, 20, 40, 235),
                align: TextAlign::Center,
            });
        }
        TargetKind::Armored => {
            // Hexagonal armored shield target.
            let hex = regular_polygon(t.pos, r, 6, elapsed * 0.5 + t.phase);
            canvas.push(DrawCmd::Polygon {
                points: hex,
                fill: t.color,
                stroke: Some((
                    0.008,
                    if t.hp > 1 {
                        Rgba(210, 240, 255, 255)
                    } else {
                        Rgba::CORAL
                    },
                )),
            });
            if t.hp > 1 {
                canvas.push(DrawCmd::Ring {
                    center: t.pos,
                    radius: r * 1.12,
                    stroke_width: 0.009,
                    color: Rgba(165, 225, 255, 235),
                });
            }
            canvas.push(DrawCmd::Text {
                pos: [t.pos[0], t.pos[1] - 0.015],
                text: if t.hp > 1 { "ARMOR" } else { "300" }.into(),
                size: 0.026,
                color: Rgba::WHITE,
                align: TextAlign::Center,
            });
        }
        TargetKind::GoldenStar => {
            let star = star_polygon(t.pos, r * 1.15, r * 0.52, 5, elapsed * 1.4 + t.phase);
            canvas.push(DrawCmd::Polygon {
                points: star,
                fill: Rgba::GOLD,
                stroke: Some((0.006, Rgba::WHITE)),
            });
            canvas.push(DrawCmd::Text {
                pos: [t.pos[0], t.pos[1] - 0.014],
                text: "500".into(),
                size: 0.028,
                color: Rgba(45, 25, 0, 255),
                align: TextAlign::Center,
            });
        }
    }
}

fn draw_top_hud(
    canvas: &mut GameCanvas,
    aspect: f32,
    score: u32,
    combo: u32,
    time_left: f32,
    high_scores: &[u32],
) {
    canvas.push(DrawCmd::RoundedRect {
        rect: [0.02, 0.018, aspect - 0.04, 0.088],
        corner_radius: 0.02,
        fill: Rgba(14, 20, 48, 225),
        stroke: Some((0.004, Rgba(60, 140, 255, 190))),
    });

    canvas.push(DrawCmd::Text {
        pos: [0.055, 0.036],
        text: format!("SCORE {score}"),
        size: 0.048,
        color: Rgba::WHITE,
        align: TextAlign::Left,
    });

    if combo >= 2 {
        let combo_color = if combo >= 5 { Rgba::GOLD } else { Rgba::CYAN };
        canvas.push(DrawCmd::Text {
            pos: [aspect * 0.45, 0.036],
            text: format!("COMBO x{combo}!"),
            size: 0.048,
            color: combo_color,
            align: TextAlign::Center,
        });
    } else if let Some(&best) = high_scores.first() {
        canvas.push(DrawCmd::Text {
            pos: [aspect * 0.45, 0.042],
            text: format!("BEST {best}"),
            size: 0.036,
            color: Rgba(170, 195, 240, 220),
            align: TextAlign::Center,
        });
    }

    let time_color = if time_left <= 10.0 {
        Rgba::CORAL
    } else {
        Rgba::LIME
    };
    canvas.push(DrawCmd::Text {
        pos: [aspect - 0.055, 0.036],
        text: format!("TIME {:02}S", time_left.ceil() as u32),
        size: 0.048,
        color: time_color,
        align: TextAlign::Right,
    });
}

fn draw_round_over_overlay(
    canvas: &mut GameCanvas,
    aspect: f32,
    score: u32,
    best_combo: u32,
    high_scores: &[u32],
    elapsed: f32,
) {
    canvas.push(DrawCmd::RoundedRect {
        rect: [aspect * 0.16, 0.13, aspect * 0.68, 0.50],
        corner_radius: 0.03,
        fill: Rgba(16, 22, 54, 242),
        stroke: Some((0.008, Rgba::GOLD)),
    });
    canvas.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.16],
        text: "TIME UP! GREAT GAME!".into(),
        size: 0.056,
        color: Rgba::GOLD,
        align: TextAlign::Center,
    });
    canvas.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.24],
        text: format!("FINAL SCORE: {score}   MAX COMBO: x{}", best_combo.max(1)),
        size: 0.038,
        color: Rgba::WHITE,
        align: TextAlign::Center,
    });
    canvas.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.31],
        text: "TOP 5 HIGH SCORES".into(),
        size: 0.032,
        color: Rgba::CYAN,
        align: TextAlign::Center,
    });
    for i in 0..5 {
        let hs = high_scores.get(i).copied().unwrap_or(0);
        canvas.push(DrawCmd::Text {
            pos: [aspect * 0.5, 0.365 + i as f32 * 0.045],
            text: format!("#{}   {:>6} PTS", i + 1, hs),
            size: 0.030,
            color: if i == 0 {
                Rgba::GOLD
            } else {
                Rgba(210, 225, 255, 235)
            },
            align: TextAlign::Center,
        });
    }

    // Large pulsing on-wall replay target.
    let armed = elapsed >= REPLAY_GRACE_SECS;
    let pulse = 1.0 + (elapsed * 6.0).sin() * 0.06;
    let btn_center = [aspect * 0.5, 0.79];
    let btn_r = 0.13 * if armed { pulse } else { 0.92 };
    let btn_color = if armed {
        Rgba(35, 225, 130, 240)
    } else {
        Rgba(90, 105, 135, 190)
    };
    canvas.push(DrawCmd::RadialGlow {
        center: btn_center,
        radius: btn_r * 1.5,
        inner: btn_color.with_alpha(120),
        outer: btn_color.with_alpha(0),
    });
    canvas.push(DrawCmd::Circle {
        center: btn_center,
        radius: btn_r,
        fill: btn_color,
    });
    canvas.push(DrawCmd::Ring {
        center: btn_center,
        radius: btn_r,
        stroke_width: 0.009,
        color: Rgba::WHITE,
    });
    canvas.push(DrawCmd::Text {
        pos: [btn_center[0], btn_center[1] - 0.035],
        text: if armed { "HIT HERE TO" } else { "GET READY..." }.into(),
        size: 0.030,
        color: Rgba(10, 22, 30, 255),
        align: TextAlign::Center,
    });
    if armed {
        canvas.push(DrawCmd::Text {
            pos: [btn_center[0], btn_center[1] + 0.008],
            text: "PLAY AGAIN!".into(),
            size: 0.034,
            color: Rgba(10, 22, 30, 255),
            align: TextAlign::Center,
        });
    }
}

fn regular_polygon(center: [f32; 2], radius: f32, sides: usize, rot: f32) -> Vec<[f32; 2]> {
    (0..sides)
        .map(|i| {
            let a = rot + (i as f32 / sides as f32) * TAU;
            [center[0] + a.cos() * radius, center[1] + a.sin() * radius]
        })
        .collect()
}

fn star_polygon(
    center: [f32; 2],
    outer_r: f32,
    inner_r: f32,
    points: usize,
    rot: f32,
) -> Vec<[f32; 2]> {
    (0..(points * 2))
        .map(|i| {
            let a = rot + (i as f32 / (points * 2) as f32) * TAU;
            let r = if i % 2 == 0 { outer_r } else { inner_r };
            [center[0] + a.cos() * r, center[1] + a.sin() * r]
        })
        .collect()
}
