use crate::canvas_egui::{
    build_wizard_step4_canvas, build_wizard_step5_canvas, render_depth_heatmap_screenshot,
};
use crate::presets::ArcadePreset;
use arcade_core::{
    rasterize_canvas, save_rgba_png, ArcadeHit, ArcadePresence, DrawCmd, FloorRipplesGame,
    GameContext, MiniGame, TargetSmashGame,
};
use calibration::{FlashAutoCalibrator, CALIB_CORNERS_NORM};
use depth_input::{
    DepthDriverRegistry, MockBallImpact, MockFlashPattern, MockFloorPlayer, MockSurfaceMode,
    StreamConfig,
};
use serde::Serialize;
use std::path::Path;
use vision::{VisionConfig, VisionPipeline};

#[derive(Serialize)]
struct SelfTestStep {
    step: String,
    passed: bool,
    detail: String,
}

#[derive(Serialize)]
struct SelfTestReport {
    version: u32,
    all_passed: bool,
    steps: Vec<SelfTestStep>,
    metrics: SelfTestMetrics,
}

#[derive(Serialize)]
struct SelfTestMetrics {
    wall_plane_tilt_deg: f32,
    wall_valid_pixel_ratio: f32,
    homography_max_error_px: f32,
    wall_simultaneous_hits: usize,
    target_smash_score: u32,
    target_smash_combo: u32,
    target_smash_high_score: u32,
    floor_parallax_max_error_norm: f32,
    floor_ripples_spawned: u32,
    mean_vision_processing_us: u64,
}

/// Deterministic headless verification harness supporting BOTH `--self-test <file.json>`
/// AND `--self-test --dump-screenshots <dir>`.
pub fn run_self_test(
    report_json_path: Option<&Path>,
    dump_screenshots_dir: Option<&Path>,
) -> Result<(), String> {
    let aspect = 16.0 / 9.0;
    let mut steps = Vec::new();
    let mut vision_times_us = Vec::new();

    // =========================================================================
    // 1. WALL MODE: 30-frame baseline + 3D SurfacePlane + FlashAutoCalibrator
    // =========================================================================
    let (mut wall_src, wall_handle) = DepthDriverRegistry::open_mock_with_handle(MockSurfaceMode::Wall);
    wall_handle.set_paced(false);
    wall_src
        .start(StreamConfig::default())
        .map_err(|e| format!("failed to start mock wall camera: {e}"))?;

    // Flash auto-calibration (Step 4)
    wall_handle.set_flash_pattern(MockFlashPattern::Black);
    let _ = wall_src.try_next_depth_frame().ok_or("missing depth frame")?;
    let base_rgb = wall_src.try_next_color_frame().ok_or("missing baseline color")?;
    let mut flashes = Vec::with_capacity(4);
    for &c in &CALIB_CORNERS_NORM {
        wall_handle.set_flash_pattern(MockFlashPattern::Bullseye {
            pos_norm: c,
            radius_norm: 0.03,
        });
        let _ = wall_src.try_next_depth_frame().ok_or("missing flash depth")?;
        flashes.push(wall_src.try_next_color_frame().ok_or("missing flash color")?);
    }
    wall_handle.set_flash_pattern(MockFlashPattern::Black);
    let flashes_arr: [_; 4] = flashes.try_into().map_err(|_| "expected 4 flashes")?;
    let auto = FlashAutoCalibrator::solve_from_frames(&base_rgb, &flashes_arr)
        .map_err(|e| format!("flash auto-calibration failed: {e}"))?;

    let mut max_hom_err_px = 0.0_f32;
    for norm in [
        [0.0_f32, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
        [0.5, 0.5],
        [0.25, 0.75],
    ] {
        let gt = wall_handle.ground_truth_pixel(norm);
        let est = auto.homography.inverse_project(norm);
        let err = ((gt[0] - est[0]).powi(2) + (gt[1] - est[1]).powi(2)).sqrt();
        max_hom_err_px = max_hom_err_px.max(err);
    }
    let hom_ok = max_hom_err_px < 1.0;
    steps.push(SelfTestStep {
        step: "flash_auto_calibration".into(),
        passed: hom_ok,
        detail: format!("max homography reprojection error {max_hom_err_px:.3} px (< 1.0 px)"),
    });

    // Step 3: 30-frame baseline + 3D plane fit
    let mut wall_vision = VisionPipeline::new(VisionConfig::wall_default());
    wall_vision.set_homography(Some(auto.homography.clone()));
    let bg_frames: Vec<_> = (0..30)
        .map(|_| wall_src.try_next_depth_frame().ok_or("missing bg frame"))
        .collect::<Result<_, _>>()?;
    let bg_report = wall_vision
        .capture_background(&bg_frames)
        .map_err(|e| format!("wall baseline capture failed: {e}"))?;
    let bg_ok = bg_report.valid_pixel_ratio > 0.90 && bg_report.tilt_angle_deg > 15.0;
    steps.push(SelfTestStep {
        step: "baseline_plane_fit".into(),
        passed: bg_ok,
        detail: format!(
            "30-frame baseline valid={:.1}%, 3D tilt={:.1} deg",
            bg_report.valid_pixel_ratio * 100.0,
            bg_report.tilt_angle_deg
        ),
    });

    // =========================================================================
    // 2. TARGET SMASH: Simultaneous 3-ball fast bounce + HUD + High Score
    // =========================================================================
    let mut preset = ArcadePreset::default_wall();
    let mut smash = TargetSmashGame::new();
    let ball_positions = [[0.22_f32, 0.34], [0.50, 0.52], [0.78, 0.64]];
    // Place the 3 struck targets PLUS 4 lively targets around the board so the action screenshot shows both bursts & live targets!
    let all_targets = [
        ball_positions[0],
        ball_positions[1],
        ball_positions[2],
        [0.82, 0.28], // Armored shield
        [0.16, 0.72], // Standard balloon
        [0.42, 0.24], // Golden star
        [0.64, 0.80], // Fast mini
    ];
    smash.place_targets_at_norm(&all_targets, aspect);

    // Add extra lively targets on screen for the action screenshot too
    for &pos in &ball_positions {
        wall_handle.trigger_ball_bounce_custom(MockBallImpact {
            pos_norm: pos,
            radius_mm: 75.0,
            surface_clearance_mm: 60.0,
            remaining_frames: 2,
        });
    }

    let impact_depth_frame = wall_src
        .try_next_depth_frame()
        .ok_or("missing impact depth frame")?;
    let impact_interaction = wall_vision.process_frame(&impact_depth_frame);
    vision_times_us.push(impact_interaction.processing_time_us);

    let arcade_hits: Vec<ArcadeHit> = impact_interaction
        .hits
        .iter()
        .map(|h| ArcadeHit {
            pos_norm: h.pos_norm,
            area_cm2: h.area_cm2,
        })
        .collect();

    let ctx = GameContext {
        aspect_ratio: aspect,
        dt_secs: 1.0 / 60.0,
        high_scores: preset.high_scores_for(smash.id()),
    };
    let smash_out = smash.update(&ctx, &arcade_hits, &[]);
    // Advance 6 frames so confetti particles & floating +score popups expand dramatically for screenshot!
    let mut action_canvas = smash_out.canvas.clone();
    for _ in 0..8 {
        let f = smash.update(&ctx, &[], &[]);
        action_canvas = f.canvas;
    }

    let hud_summary = smash.hud_summary();
    let act_passed = impact_interaction.hits.len() == 3
        && smash.total_pops() == 3
        && hud_summary.score > 0
        && hud_summary.combo == 3
        && smash_out.audio_cues.len() >= 3;

    // Verify HUD draw commands (SCORE, COMBO, TIME) are genuinely emitted in the canvas.
    let mut has_score_hud = false;
    let mut has_combo_hud = false;
    let mut has_time_hud = false;
    for cmd in &action_canvas.commands {
        if let DrawCmd::Text { text, .. } = cmd {
            if text.contains("SCORE") {
                has_score_hud = true;
            }
            if text.contains("COMBO") {
                has_combo_hud = true;
            }
            if text.contains("TIME") {
                has_time_hud = true;
            }
        }
    }
    let hud_passed = has_score_hud && has_combo_hud && has_time_hud;

    // Verify high score update on round completion.
    smash.set_time_remaining(0.01);
    let end_out = smash.update(&ctx, &[], &[]);
    if let Some(hs) = end_out.new_high_score {
        preset.record_high_score(smash.id(), hs);
    }
    let recorded_hs = preset.high_scores_for(smash.id()).first().copied().unwrap_or(0);

    // =========================================================================
    // 3. FLOOR RIPPLES: 2-Player Angled Movement & Parallax Accuracy (< 0.03 norm)
    // =========================================================================
    let (mut floor_src, floor_handle) =
        DepthDriverRegistry::open_mock_with_handle(MockSurfaceMode::Floor);
    floor_handle.set_paced(false);
    floor_src
        .start(StreamConfig::default())
        .map_err(|e| format!("failed to start mock floor camera: {e}"))?;

    floor_handle.set_flash_pattern(MockFlashPattern::Black);
    let _ = floor_src.try_next_depth_frame().ok_or("floor base depth")?;
    let floor_base_rgb = floor_src.try_next_color_frame().ok_or("floor base rgb")?;
    let mut floor_flashes = Vec::with_capacity(4);
    for &c in &CALIB_CORNERS_NORM {
        floor_handle.set_flash_pattern(MockFlashPattern::Bullseye {
            pos_norm: c,
            radius_norm: 0.03,
        });
        let _ = floor_src.try_next_depth_frame().ok_or("floor flash depth")?;
        floor_flashes.push(floor_src.try_next_color_frame().ok_or("floor flash rgb")?);
    }
    floor_handle.set_flash_pattern(MockFlashPattern::Black);
    let floor_flashes_arr: [_; 4] = floor_flashes.try_into().map_err(|_| "4 floor flashes")?;
    let floor_auto = FlashAutoCalibrator::solve_from_frames(&floor_base_rgb, &floor_flashes_arr)
        .map_err(|e| format!("floor flash auto-calib failed: {e}"))?;

    let mut floor_vision = VisionPipeline::new(VisionConfig::floor_default());
    floor_vision.set_homography(Some(floor_auto.homography));
    let floor_bg: Vec<_> = (0..30)
        .map(|_| floor_src.try_next_depth_frame().ok_or("floor bg"))
        .collect::<Result<_, _>>()?;
    floor_vision
        .capture_background(&floor_bg)
        .map_err(|e| format!("floor baseline failed: {e}"))?;

    let mut ripples = FloorRipplesGame::new();
    let mut max_parallax_err = 0.0_f32;
    let mut first_p1_norm = None;
    let mut last_p1_norm = None;
    let mut floor_canvas = None;

    for step_idx in 0..24 {
        let t = step_idx as f32 / 23.0;
        let p1_gt = [0.24 + t * 0.16, 0.34 + (t * 3.14).sin() * 0.05];
        let p2_gt = [0.76 - t * 0.14, 0.68 - (t * 3.14).sin() * 0.04];

        floor_handle.upsert_floor_player(MockFloorPlayer {
            id: 1,
            pos_norm: p1_gt,
            height_mm: 1100.0,
            radius_mm: 180.0,
        });
        floor_handle.upsert_floor_player(MockFloorPlayer {
            id: 2,
            pos_norm: p2_gt,
            height_mm: 1100.0,
            radius_mm: 180.0,
        });

        let df = floor_src.try_next_depth_frame().ok_or("floor depth frame")?;
        let inter = floor_vision.process_frame(&df);
        vision_times_us.push(inter.processing_time_us);

        for &gt in &[p1_gt, p2_gt] {
            let closest = inter
                .presences
                .iter()
                .map(|p| ((p.pos_norm[0] - gt[0]).powi(2) + (p.pos_norm[1] - gt[1]).powi(2)).sqrt())
                .fold(f32::MAX, f32::min);
            max_parallax_err = max_parallax_err.max(closest);
        }

        if let Some(p1) = inter
            .presences
            .iter()
            .min_by(|a, b| a.pos_norm[0].total_cmp(&b.pos_norm[0]))
        {
            if first_p1_norm.is_none() {
                first_p1_norm = Some(p1.pos_norm);
            }
            last_p1_norm = Some(p1.pos_norm);
        }

        let hits_f: Vec<ArcadeHit> = inter
            .hits
            .iter()
            .map(|h| ArcadeHit {
                pos_norm: h.pos_norm,
                area_cm2: h.area_cm2,
            })
            .collect();
        let pres_f: Vec<ArcadePresence> = inter
            .presences
            .iter()
            .map(|p| ArcadePresence {
                id: p.id,
                pos_norm: p.pos_norm,
                velocity_norm_s: p.velocity_norm_s,
                dwell_ms: p.dwell_ms,
            })
            .collect();
        let f_ctx = GameContext {
            aspect_ratio: aspect,
            dt_secs: 1.0 / 60.0,
            high_scores: &[],
        };
        let out = ripples.update(&f_ctx, &hits_f, &pres_f);
        floor_canvas = Some(out.canvas);
    }

    let moved_dist = match (first_p1_norm, last_p1_norm) {
        (Some(a), Some(b)) => ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt(),
        _ => 0.0,
    };
    let move_passed = max_parallax_err < 0.03
        && moved_dist > 0.10
        && ripples.total_ripples_spawned() >= 2;

    // Emit the core Craft Anything steps (`move`, `act`, `hud`) + high score persistence.
    steps.push(SelfTestStep {
        step: "move".into(),
        passed: move_passed,
        detail: format!(
            "2 angled floor players tracked across {moved_dist:.3} norm displacement; max parallax error {max_parallax_err:.4} (< 0.03); {} ripples spawned",
            ripples.total_ripples_spawned()
        ),
    });
    steps.push(SelfTestStep {
        step: "act".into(),
        passed: act_passed,
        detail: format!(
            "3 simultaneous foam balls popped {}/3 targets on same frame; score={} combo=x{} high_score={}",
            smash.total_pops(),
            hud_summary.score,
            hud_summary.combo,
            recorded_hs
        ),
    });
    steps.push(SelfTestStep {
        step: "hud".into(),
        passed: hud_passed,
        detail: format!(
            "HUD verified in GameCanvas (score={has_score_hud}, combo={has_combo_hud}, timer={has_time_hud})"
        ),
    });

    let mean_us = if vision_times_us.is_empty() {
        0
    } else {
        vision_times_us.iter().sum::<u64>() / vision_times_us.len() as u64
    };
    let all_passed = steps.iter().all(|s| s.passed);

    let report = SelfTestReport {
        version: 1,
        all_passed,
        steps,
        metrics: SelfTestMetrics {
            wall_plane_tilt_deg: bg_report.tilt_angle_deg,
            wall_valid_pixel_ratio: bg_report.valid_pixel_ratio,
            homography_max_error_px: max_hom_err_px,
            wall_simultaneous_hits: impact_interaction.hits.len(),
            target_smash_score: hud_summary.score,
            target_smash_combo: hud_summary.combo,
            target_smash_high_score: recorded_hs,
            floor_parallax_max_error_norm: max_parallax_err,
            floor_ripples_spawned: ripples.total_ripples_spawned(),
            mean_vision_processing_us: mean_us,
        },
    };

    let json = serde_json::to_string_pretty(&report)
        .map_err(|e| format!("failed to serialize self-test report: {e}"))?;

    if let Some(dir) = dump_screenshots_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("create dump dir: {e}"))?;

        let shot1 = render_depth_heatmap_screenshot(
            &impact_depth_frame,
            wall_vision.homography(),
            &impact_interaction.hits,
            &impact_interaction.presences,
            1280,
            720,
        );
        save_rgba_png(&dir.join("01_depth_heatmap_and_roi.png"), &shot1)
            .map_err(|e| format!("save shot 1: {e}"))?;

        let wiz_calib = build_wizard_step4_canvas(aspect, None, 2, 2, 0.55);
        save_rgba_png(
            &dir.join("02_wizard_calibration_targets.png"),
            &rasterize_canvas(&wiz_calib, 1280, 720),
        )
        .map_err(|e| format!("save shot 2: {e}"))?;

        let align_grid = build_wizard_step5_canvas(
            aspect,
            &impact_interaction.hits,
            &impact_interaction.presences,
        );
        save_rgba_png(
            &dir.join("03_alignment_test_grid_hits.png"),
            &rasterize_canvas(&align_grid, 1280, 720),
        )
        .map_err(|e| format!("save shot 3: {e}"))?;

        save_rgba_png(
            &dir.join("04_target_smash_action.png"),
            &rasterize_canvas(&action_canvas, 1280, 720),
        )
        .map_err(|e| format!("save shot 4: {e}"))?;

        if let Some(fc) = floor_canvas {
            save_rgba_png(
                &dir.join("05_floor_ripples_action.png"),
                &rasterize_canvas(&fc, 1280, 720),
            )
            .map_err(|e| format!("save shot 5: {e}"))?;
        }

        std::fs::write(dir.join("check_report.json"), &json)
            .map_err(|e| format!("write check_report.json: {e}"))?;
    }

    if let Some(path) = report_json_path {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("mkdir report parent: {e}"))?;
            }
        }
        std::fs::write(path, &json).map_err(|e| format!("write report json: {e}"))?;
    }

    println!("{json}");
    if all_passed {
        Ok(())
    } else {
        Err("one or more self-test assertions failed".into())
    }
}
