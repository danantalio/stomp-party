use crate::{
    norm_to_uniform, ArcadeHit, ArcadePresence, DrawCmd, GameCanvas, GameContext, GameFrameOutput,
    GameHudSummary, GameModeHint, MiniGame, Rgba, SynthCue, TextAlign,
};
use std::collections::HashMap;
use std::f32::consts::TAU;

const PARTICLE_COUNT: usize = 260;

#[derive(Clone, Debug)]
struct PondOrb {
    pos: [f32; 2],
    vel: [f32; 2],
    prev_pos: [f32; 2],
    radius: f32,
    color: Rgba,
    drift_phase: f32,
}

#[derive(Clone, Debug)]
struct RippleRing {
    center: [f32; 2],
    radius: f32,
    max_radius: f32,
    speed: f32,
    color: Rgba,
    life: f32,
    max_life: f32,
}

#[derive(Clone, Debug)]
struct NeonKoi {
    pos: [f32; 2],
    heading: f32,
    speed: f32,
    color: Rgba,
    tail_phase: f32,
}

/// Floor Mode neon Zen koi/particle playground reactive to simultaneous tracked players.
pub struct FloorRipplesGame {
    orbs: Vec<PondOrb>,
    ripples: Vec<RippleRing>,
    koi: Vec<NeonKoi>,
    player_ripple_cooldown: HashMap<u64, f32>,
    player_chime_cooldown: HashMap<u64, f32>,
    elapsed: f32,
    active_players: usize,
    total_ripples_spawned: u32,
    rng: u64,
    initialized_aspect: f32,
}

impl Default for FloorRipplesGame {
    fn default() -> Self {
        Self::new()
    }
}

impl FloorRipplesGame {
    pub fn new() -> Self {
        let mut g = Self {
            orbs: Vec::with_capacity(PARTICLE_COUNT),
            ripples: Vec::with_capacity(96),
            koi: Vec::with_capacity(8),
            player_ripple_cooldown: HashMap::new(),
            player_chime_cooldown: HashMap::new(),
            elapsed: 0.0,
            active_players: 0,
            total_ripples_spawned: 0,
            rng: 0xC13F_A9A9_02A6_328F,
            initialized_aspect: 0.0,
        };
        g.populate(16.0 / 9.0);
        g
    }

    pub fn total_ripples_spawned(&self) -> u32 {
        self.total_ripples_spawned
    }

    fn populate(&mut self, aspect: f32) {
        self.initialized_aspect = aspect;
        self.orbs.clear();
        self.koi.clear();

        let orb_palette = [
            Rgba(0, 235, 255, 220),
            Rgba(65, 255, 195, 220),
            Rgba(125, 165, 255, 220),
            Rgba(255, 105, 215, 210),
            Rgba(185, 255, 120, 210),
        ];
        for i in 0..PARTICLE_COUNT {
            let x = self.rand_f32() * aspect;
            let y = self.rand_f32();
            let vx = (self.rand_f32() - 0.5) * 0.04;
            let vy = (self.rand_f32() - 0.5) * 0.04;
            let radius = 0.0055 + self.rand_f32() * 0.008;
            let drift_phase = self.rand_f32() * TAU;
            self.orbs.push(PondOrb {
                pos: [x, y],
                prev_pos: [x, y],
                vel: [vx, vy],
                radius,
                color: orb_palette[i % orb_palette.len()],
                drift_phase,
            });
        }

        let koi_colors = [
            Rgba(255, 115, 65, 240),
            Rgba(255, 215, 85, 240),
            Rgba(80, 245, 255, 240),
            Rgba(255, 95, 185, 240),
            Rgba(120, 255, 175, 240),
            Rgba(175, 145, 255, 240),
        ];
        for (i, &c) in koi_colors.iter().enumerate() {
            let ky = 0.2 + self.rand_f32() * 0.6;
            let heading = self.rand_f32() * TAU;
            let speed = 0.14 + self.rand_f32() * 0.08;
            self.koi.push(NeonKoi {
                pos: [0.2 + (i as f32 / 6.0) * (aspect - 0.4), ky],
                heading,
                speed,
                color: c,
                tail_phase: i as f32 * 1.2,
            });
        }
    }

    fn spawn_multi_ripple(&mut self, center: [f32; 2], scale: f32, base_color: Rgba) {
        let rings = if scale > 1.15 { 3 } else { 2 };
        for i in 0..rings {
            self.ripples.push(RippleRing {
                center,
                radius: 0.015 + i as f32 * 0.022,
                max_radius: (0.20 + i as f32 * 0.07) * scale.clamp(0.7, 1.6),
                speed: (0.24 + i as f32 * 0.05) * scale.clamp(0.8, 1.5),
                color: if i % 2 == 0 { base_color } else { Rgba::WHITE },
                life: 0.85 + i as f32 * 0.18,
                max_life: 0.85 + i as f32 * 0.18,
            });
        }
        self.total_ripples_spawned += 1;
    }

    #[inline]
    fn rand_f32(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        ((x >> 32) as u32 & 0x00FF_FFFF) as f32 / 16_777_216.0
    }

    fn process_player_input(
        &mut self,
        aspect: f32,
        hits: &[ArcadeHit],
        presences: &[ArcadePresence],
        audio_cues: &mut Vec<SynthCue>,
    ) -> Vec<([f32; 2], f32, Rgba, u64)> {
        let player_colors = [
            Rgba(0, 240, 255, 255),
            Rgba(255, 90, 205, 255),
            Rgba(100, 255, 145, 255),
            Rgba(255, 210, 65, 255),
        ];

        for (i, hit) in hits.iter().enumerate() {
            let pos = norm_to_uniform(hit.pos_norm, aspect);
            let color = player_colors[i % player_colors.len()];
            self.spawn_multi_ripple(pos, 1.35, color);
            let pitch_index = ((hit.pos_norm[0] * 7.0) as u8).min(7);
            audio_cues.push(SynthCue::WaterPlink {
                pitch_index,
                intensity: 0.9,
            });
        }

        let mut player_positions = Vec::with_capacity(presences.len());
        for presence in presences {
            let pos = norm_to_uniform(presence.pos_norm, aspect);
            let vx = presence.velocity_norm_s[0] * aspect;
            let vy = presence.velocity_norm_s[1];
            let speed = (vx * vx + vy * vy).sqrt();
            let color = player_colors[(presence.id as usize) % player_colors.len()];
            player_positions.push((pos, speed, color, presence.id));

            let cooldown = self
                .player_ripple_cooldown
                .entry(presence.id)
                .or_insert(0.0);
            let spawn_interval = if speed > 0.35 { 0.14 } else { 0.42 };
            if *cooldown <= 0.0 {
                *cooldown = spawn_interval;
                let scale = (0.85 + speed * 0.85).clamp(0.8, 1.55);
                self.spawn_multi_ripple(pos, scale, color);

                let chime_cooldown = self.player_chime_cooldown.entry(presence.id).or_insert(0.0);
                if speed > 0.25 && *chime_cooldown <= 0.0 {
                    *chime_cooldown = 0.28;
                    let pitch_index = ((presence.pos_norm[0] * 7.99) as u8).min(7);
                    audio_cues.push(SynthCue::WaterPlink {
                        pitch_index,
                        intensity: (speed * 0.8).clamp(0.35, 1.0),
                    });
                }
            }
        }

        player_positions
    }

    fn update_cooldowns(&mut self, dt: f32) {
        for cooldown in self.player_ripple_cooldown.values_mut() {
            *cooldown = (*cooldown - dt).max(0.0);
        }
        for cooldown in self.player_chime_cooldown.values_mut() {
            *cooldown = (*cooldown - dt).max(0.0);
        }
    }

    fn update_orbs(
        &mut self,
        dt: f32,
        aspect: f32,
        player_positions: &[([f32; 2], f32, Rgba, u64)],
    ) {
        for orb in &mut self.orbs {
            orb.prev_pos = orb.pos;
            orb.drift_phase += dt * 1.4;
            orb.vel[0] += (orb.drift_phase.cos() * 0.03) * dt;
            orb.vel[1] += (orb.drift_phase.sin() * 0.03) * dt;

            for &(player_pos, player_speed, _, _) in player_positions {
                let dx = orb.pos[0] - player_pos[0];
                let dy = orb.pos[1] - player_pos[1];
                let d2 = dx * dx + dy * dy;
                let influence_r = 0.26;
                if d2 > 1e-5 && d2 < influence_r * influence_r {
                    let d = d2.sqrt();
                    let strength = (1.0 - d / influence_r) * (1.2 + player_speed * 1.8);
                    let nx = dx / d;
                    let ny = dy / d;
                    orb.vel[0] += (nx * 1.15 - ny * 0.45) * strength * dt * 2.2;
                    orb.vel[1] += (ny * 1.15 + nx * 0.45) * strength * dt * 2.2;
                }
            }

            let drag = (1.0 - 2.2 * dt).clamp(0.5, 1.0);
            orb.vel[0] *= drag;
            orb.vel[1] *= drag;
            orb.pos[0] += orb.vel[0] * dt;
            orb.pos[1] += orb.vel[1] * dt;

            if orb.pos[0] < 0.0 {
                orb.pos[0] += aspect;
                orb.prev_pos = orb.pos;
            } else if orb.pos[0] > aspect {
                orb.pos[0] -= aspect;
                orb.prev_pos = orb.pos;
            }
            if orb.pos[1] < 0.0 {
                orb.pos[1] += 1.0;
                orb.prev_pos = orb.pos;
            } else if orb.pos[1] > 1.0 {
                orb.pos[1] -= 1.0;
                orb.prev_pos = orb.pos;
            }
        }
    }

    fn update_koi(
        &mut self,
        dt: f32,
        aspect: f32,
        player_positions: &[([f32; 2], f32, Rgba, u64)],
    ) {
        for koi in &mut self.koi {
            koi.tail_phase += dt * 7.5;
            let mut turn = (self.elapsed * 0.9 + koi.tail_phase * 0.15).sin() * 0.6;
            for &(player_pos, _, _, _) in player_positions {
                let dx = koi.pos[0] - player_pos[0];
                let dy = koi.pos[1] - player_pos[1];
                let d = (dx * dx + dy * dy).sqrt();
                if d < 0.24 && d > 1e-3 {
                    let away_angle = dy.atan2(dx);
                    let diff = (away_angle - koi.heading + std::f32::consts::PI).rem_euclid(TAU)
                        - std::f32::consts::PI;
                    turn += diff * 4.5;
                }
            }
            if koi.pos[0] < 0.12
                || koi.pos[0] > aspect - 0.12
                || koi.pos[1] < 0.12
                || koi.pos[1] > 0.88
            {
                let to_center =
                    (0.5 - koi.pos[1]).atan2(aspect * 0.5 - koi.pos[0]);
                let diff = (to_center - koi.heading + std::f32::consts::PI).rem_euclid(TAU)
                    - std::f32::consts::PI;
                turn += diff * 2.5;
            }
            koi.heading += turn * dt;
            koi.pos[0] += koi.heading.cos() * koi.speed * dt;
            koi.pos[1] += koi.heading.sin() * koi.speed * dt;
        }
    }

    fn update_ripples(&mut self, dt: f32) {
        for ripple in &mut self.ripples {
            ripple.life -= dt;
            ripple.radius =
                (ripple.radius + ripple.speed * dt).min(ripple.max_radius);
        }
        self.ripples.retain(|ripple| ripple.life > 0.0);
    }

    fn build_canvas(
        &self,
        aspect: f32,
        player_positions: &[([f32; 2], f32, Rgba, u64)],
    ) -> GameCanvas {
        let mut canvas = GameCanvas::new(aspect);
        canvas.push(DrawCmd::Clear(Rgba(4, 12, 26, 255)));

        canvas.push(DrawCmd::RadialGlow {
            center: [aspect * 0.30, 0.38],
            radius: 0.70,
            inner: Rgba(8, 52, 84, 115),
            outer: Rgba(4, 12, 26, 0),
        });
        canvas.push(DrawCmd::RadialGlow {
            center: [aspect * 0.72, 0.65],
            radius: 0.75,
            inner: Rgba(22, 34, 96, 110),
            outer: Rgba(4, 12, 26, 0),
        });

        for orb in &self.orbs {
            let speed2 = orb.vel[0] * orb.vel[0] + orb.vel[1] * orb.vel[1];
            if speed2 > 0.004 {
                canvas.push(DrawCmd::Line {
                    a: orb.prev_pos,
                    b: orb.pos,
                    width: orb.radius * 1.1,
                    color: orb.color.with_alpha(120),
                });
            }
            canvas.push(DrawCmd::Circle {
                center: orb.pos,
                radius: orb.radius,
                fill: orb.color,
            });
        }

        for koi in &self.koi {
            draw_koi(&mut canvas, koi);
        }

        for ripple in &self.ripples {
            let alpha =
                ((ripple.life / ripple.max_life).clamp(0.0, 1.0).powf(1.2) * 235.0)
                    as u8;
            canvas.push(DrawCmd::Ring {
                center: ripple.center,
                radius: ripple.radius,
                stroke_width: 0.006,
                color: ripple.color.with_alpha(alpha),
            });
        }

        for &(player_pos, speed, color, id) in player_positions {
            let aura_r = 0.065 + (speed * 0.04).min(0.05);
            canvas.push(DrawCmd::RadialGlow {
                center: player_pos,
                radius: aura_r * 2.2,
                inner: color.with_alpha(140),
                outer: color.with_alpha(0),
            });
            canvas.push(DrawCmd::Ring {
                center: player_pos,
                radius: aura_r,
                stroke_width: 0.008,
                color,
            });
            canvas.push(DrawCmd::Text {
                pos: [player_pos[0], player_pos[1] - 0.015],
                text: format!("P{id}"),
                size: 0.026,
                color: Rgba::WHITE,
                align: TextAlign::Center,
            });
        }

        canvas.push(DrawCmd::RoundedRect {
            rect: [0.025, 0.022, 0.86, 0.062],
            corner_radius: 0.018,
            fill: Rgba(8, 22, 46, 210),
            stroke: Some((0.003, Rgba(0, 220, 255, 165))),
        });
        canvas.push(DrawCmd::Text {
            pos: [0.052, 0.040],
            text: format!(
                "FLOOR RIPPLES   PLAYERS: {}   WAVES: {}",
                self.active_players, self.total_ripples_spawned
            ),
            size: 0.024,
            color: Rgba(185, 245, 255, 245),
            align: TextAlign::Left,
        });

        canvas
    }
}

impl MiniGame for FloorRipplesGame {
    fn id(&self) -> &'static str {
        "floor_ripples"
    }

    fn display_name(&self) -> &'static str {
        "Floor Ripples (Neon Koi Pond)"
    }

    fn recommended_mode(&self) -> GameModeHint {
        GameModeHint::Floor
    }

    fn reset(&mut self) {
        self.ripples.clear();
        self.player_ripple_cooldown.clear();
        self.player_chime_cooldown.clear();
        self.total_ripples_spawned = 0;
        let aspect = if self.initialized_aspect > 0.5 {
            self.initialized_aspect
        } else {
            16.0 / 9.0
        };
        self.populate(aspect);
    }

    fn update(
        &mut self,
        ctx: &GameContext<'_>,
        hits: &[ArcadeHit],
        presences: &[ArcadePresence],
    ) -> GameFrameOutput {
        let dt = ctx.dt_secs.clamp(0.0, 0.05);
        let aspect = ctx.aspect_ratio.max(1.0);
        if (self.initialized_aspect - aspect).abs() > 0.15 {
            self.populate(aspect);
        }
        self.elapsed += dt;
        self.active_players = presences.len();

        let mut audio_cues = Vec::new();

        self.update_cooldowns(dt);

        let player_positions = self.process_player_input(aspect, hits, presences, &mut audio_cues);

        self.update_orbs(dt, aspect, &player_positions);

        self.update_koi(dt, aspect, &player_positions);

        self.update_ripples(dt);

        let canvas = self.build_canvas(aspect, &player_positions);

        GameFrameOutput {
            canvas,
            audio_cues,
            new_high_score: None,
        }
    }

    fn hud_summary(&self) -> GameHudSummary {
        GameHudSummary {
            score: self.total_ripples_spawned,
            combo: self.active_players as u32,
            time_remaining_secs: 0.0,
            is_round_over: false,
            active_entities: self.orbs.len() + self.koi.len(),
        }
    }
}

fn draw_koi(canvas: &mut GameCanvas, koi: &NeonKoi) {
    let fwd = [koi.heading.cos(), koi.heading.sin()];
    let side = [-fwd[1], fwd[0]];
    let wag = koi.tail_phase.sin() * 0.014;

    canvas.push(DrawCmd::RadialGlow {
        center: koi.pos,
        radius: 0.055,
        inner: koi.color.with_alpha(95),
        outer: koi.color.with_alpha(0),
    });

    // Sleek diamond body + swaying tail triangle.
    let nose = [koi.pos[0] + fwd[0] * 0.032, koi.pos[1] + fwd[1] * 0.032];
    let left = [koi.pos[0] + side[0] * 0.012, koi.pos[1] + side[1] * 0.012];
    let right = [koi.pos[0] - side[0] * 0.012, koi.pos[1] - side[1] * 0.012];
    let tail_base = [koi.pos[0] - fwd[0] * 0.030, koi.pos[1] - fwd[1] * 0.030];
    let tail_tip_l = [
        koi.pos[0] - fwd[0] * 0.054 + side[0] * (0.014 + wag),
        koi.pos[1] - fwd[1] * 0.054 + side[1] * (0.014 + wag),
    ];
    let tail_tip_r = [
        koi.pos[0] - fwd[0] * 0.054 + side[0] * (-0.014 + wag),
        koi.pos[1] - fwd[1] * 0.054 + side[1] * (-0.014 + wag),
    ];

    canvas.push(DrawCmd::Polygon {
        points: vec![nose, left, tail_base, right],
        fill: koi.color,
        stroke: Some((0.003, Rgba::WHITE.with_alpha(180))),
    });
    canvas.push(DrawCmd::Polygon {
        points: vec![tail_base, tail_tip_l, tail_tip_r],
        fill: koi.color.with_alpha(180),
        stroke: None,
    });
}
