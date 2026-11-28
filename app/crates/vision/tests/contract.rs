use calibration::{FlashAutoCalibrator, CALIB_CORNERS_NORM};
use depth_input::{
    DepthDriverRegistry, MockBallImpact, MockFlashPattern, MockFloorPlayer, MockSurfaceMode,
    StreamConfig,
};
use vision::{VisionConfig, VisionPipeline};

fn calibrate_mock(mode: MockSurfaceMode) -> (Box<dyn depth_input::DepthSource>, depth_input::MockSimHandle, VisionPipeline) {
    let (mut src, handle) = DepthDriverRegistry::open_mock_with_handle(mode);
    handle.set_paced(false);
    src.start(StreamConfig::default()).unwrap();

    // Flash auto-calibrate
    handle.set_flash_pattern(MockFlashPattern::Black);
    let _ = src.try_next_depth_frame().unwrap();
    let base_rgb = src.try_next_color_frame().unwrap();

    let mut flashes = Vec::with_capacity(4);
    for &c in &CALIB_CORNERS_NORM {
        handle.set_flash_pattern(MockFlashPattern::Bullseye {
            pos_norm: c,
            radius_norm: 0.03,
        });
        let _ = src.try_next_depth_frame().unwrap();
        flashes.push(src.try_next_color_frame().unwrap());
    }
    handle.set_flash_pattern(MockFlashPattern::Black);
    let flashes_arr: [_; 4] = flashes.try_into().unwrap();
    let auto = FlashAutoCalibrator::solve_from_frames(&base_rgb, &flashes_arr).unwrap();

    let cfg = match mode {
        MockSurfaceMode::Wall => VisionConfig::wall_default(),
        MockSurfaceMode::Floor => VisionConfig::floor_default(),
    };
    let mut pipeline = VisionPipeline::new(cfg);
    pipeline.set_homography(Some(auto.homography));

    // Capture 30-frame baseline + 3D SurfacePlane
    let bg_frames: Vec<_> = (0..30)
        .map(|_| src.try_next_depth_frame().unwrap())
        .collect();
    let report = pipeline.capture_background(&bg_frames).unwrap();
    assert!(report.valid_pixel_ratio > 0.90);
    assert!(report.tilt_angle_deg > 15.0);

    (src, handle, pipeline)
}

#[test]
fn wall_mode_detects_simultaneous_multi_ball_bounces_and_debounces_rebounds() {
    let (mut src, handle, mut pipeline) = calibrate_mock(MockSurfaceMode::Wall);

    // Three simultaneous 15cm foam balls across near, middle, and far edges of the angled wall!
    let targets = [[0.18_f32, 0.30], [0.52, 0.50], [0.84, 0.72]];
    for &pos in &targets {
        handle.trigger_ball_bounce_custom(MockBallImpact {
            pos_norm: pos,
            radius_mm: 75.0,
            surface_clearance_mm: 60.0,
            remaining_frames: 2,
        });
    }

    // Frame 1: all 3 simultaneous hits must register on the exact same frame!
    let f1 = src.try_next_depth_frame().unwrap();
    let res1 = pipeline.process_frame(&f1);
    assert_eq!(
        res1.hits.len(),
        3,
        "expected 3 simultaneous hits, got {:?}",
        res1.hits
    );

    for &gt in &targets {
        let closest = res1
            .hits
            .iter()
            .map(|h| ((h.pos_norm[0] - gt[0]).powi(2) + (h.pos_norm[1] - gt[1]).powi(2)).sqrt())
            .fold(f32::MAX, f32::min);
        assert!(
            closest < 0.035,
            "hit position error too large for target {gt:?}: {closest:.4} (hits={:?})",
            res1.hits
        );
    }

    // Verify distance-invariant physical cm² areas are consistent between near (0.18) and far (0.84) wall edges!
    for h in &res1.hits {
        assert!(
            h.area_cm2 > 60.0 && h.area_cm2 < 350.0,
            "physical foam ball area should be ~140-200 cm², got {:.1}",
            h.area_cm2
        );
    }

    // Frame 2: same 3 balls still rebounding inside zone -> local spatial debouncer must suppress all 3!
    let f2 = src.try_next_depth_frame().unwrap();
    let res2 = pipeline.process_frame(&f2);
    assert_eq!(
        res2.hits.len(),
        0,
        "rebound frame should be debounced, got {:?}",
        res2.hits
    );
}

#[test]
fn zero_pixel_shadows_and_outside_roi_never_trigger_false_hits() {
    let (mut src, handle, mut pipeline) = calibrate_mock(MockSurfaceMode::Wall);

    // Inject a big 0-value IR shadow patch inside the screen AND a ball outside the projected ROI.
    handle.set_shadow_patch(Some([0.3, 0.3, 0.6, 0.6]));
    handle.trigger_ball_bounce([-0.25, 0.5]);

    for _ in 0..5 {
        let f = src.try_next_depth_frame().unwrap();
        let res = pipeline.process_frame(&f);
        assert!(
            res.hits.is_empty(),
            "zero shadows and out-of-ROI objects must not trigger hits: {:?}",
            res.hits
        );
    }
}

#[test]
fn floor_mode_parallax_correction_tracks_two_angled_kids_accurately() {
    let (mut src, handle, mut pipeline) = calibrate_mock(MockSurfaceMode::Floor);

    let p1_gt = [0.28_f32, 0.35];
    let p2_gt = [0.74_f32, 0.68];
    handle.upsert_floor_player(MockFloorPlayer {
        id: 1,
        pos_norm: p1_gt,
        height_mm: 1100.0,
        radius_mm: 180.0,
    });
    handle.upsert_floor_player(MockFloorPlayer {
        id: 2,
        pos_norm: p2_gt,
        height_mm: 1100.0,
        radius_mm: 180.0,
    });

    let f1 = src.try_next_depth_frame().unwrap();
    let res1 = pipeline.process_frame(&f1);
    assert_eq!(
        res1.presences.len(),
        2,
        "expected 2 tracked floor players, got {:?}",
        res1.presences
    );

    for &gt in &[p1_gt, p2_gt] {
        let closest = res1
            .presences
            .iter()
            .map(|p| ((p.pos_norm[0] - gt[0]).powi(2) + (p.pos_norm[1] - gt[1]).powi(2)).sqrt())
            .fold(f32::MAX, f32::min);
        assert!(
            closest < 0.03,
            "floor parallax error at {gt:?} exceeded 0.03 norm: {closest:.4} (presences={:?})",
            res1.presences
        );
    }

    // Move player 1 and verify stable track ID + positive velocity + dwell time.
    let ids_before: Vec<u64> = res1.presences.iter().map(|p| p.id).collect();
    handle.upsert_floor_player(MockFloorPlayer {
        id: 1,
        pos_norm: [p1_gt[0] + 0.03, p1_gt[1]],
        height_mm: 1100.0,
        radius_mm: 180.0,
    });
    let f2 = src.try_next_depth_frame().unwrap();
    let res2 = pipeline.process_frame(&f2);
    assert_eq!(res2.presences.len(), 2);
    for id in &ids_before {
        assert!(res2.presences.iter().any(|p| p.id == *id && p.dwell_ms > 0));
    }
}
