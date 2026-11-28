use calibration::{AutoCalibError, FlashAutoCalibrator, Homography, SurfacePlane, CALIB_CORNERS_NORM};
use depth_input::{DepthDriverRegistry, MockFlashPattern, MockSurfaceMode, StreamConfig};

#[test]
fn homography_rejects_concave_and_solves_perspective_quad() {
    let concave = [[100.0, 100.0], [500.0, 100.0], [200.0, 200.0], [100.0, 400.0]];
    assert!(Homography::from_quad(concave, CALIB_CORNERS_NORM).is_err());

    let src = [[120.0, 80.0], [720.0, 110.0], [680.0, 410.0], [150.0, 430.0]];
    let dst = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let h = Homography::from_quad(src, dst).expect("valid quad");

    for (p, expected) in src.iter().zip(dst.iter()) {
        let mapped = h.project(*p);
        assert!((mapped[0] - expected[0]).abs() < 1e-4);
        assert!((mapped[1] - expected[1]).abs() < 1e-4);

        let inv = h.inverse_project(*expected);
        assert!((inv[0] - p[0]).abs() < 1e-2);
        assert!((inv[1] - p[1]).abs() < 1e-2);
    }
}

#[test]
fn surface_plane_ransac_fits_angled_mock_wall_and_floor() {
    for mode in [MockSurfaceMode::Wall, MockSurfaceMode::Floor] {
        let (mut src, handle) = DepthDriverRegistry::open_mock_with_handle(mode);
        handle.set_paced(false);
        src.start(StreamConfig::default()).unwrap();
        let frame = src.try_next_depth_frame().unwrap();

        let mut pts = Vec::new();
        for y in (0..frame.height).step_by(4) {
            for x in (0..frame.width).step_by(4) {
                let z = frame.data_mm[(y * frame.width + x) as usize];
                if z > 0 {
                    pts.push(frame.intrinsics.unproject_mm(x as f32, y as f32, z as f32));
                }
            }
        }

        let plane = SurfacePlane::fit_ransac(&pts).expect("fit plane");
        let (gt_n, _gt_d) = handle.ground_truth_plane();
        let dot = plane.normal()[0] * gt_n[0]
            + plane.normal()[1] * gt_n[1]
            + plane.normal()[2] * gt_n[2];
        assert!(
            dot > 0.999,
            "normal mismatch for {mode:?}: fit={:?} gt={:?} dot={dot}",
            plane.normal(),
            gt_n
        );
        assert!(plane.tilt_angle_deg() > 15.0, "angled mount should have noticeable tilt");
        assert!(plane.inlier_ratio() > 0.95);

        // Verify signed height & orthogonal projection onto plane.
        let on_plane = pts[pts.len() / 2];
        let lifted = [
            on_plane[0] + plane.normal()[0] * 150.0,
            on_plane[1] + plane.normal()[1] * 150.0,
            on_plane[2] + plane.normal()[2] * 150.0,
        ];
        let h_on = plane.signed_height_mm(on_plane);
        let h_lifted = plane.signed_height_mm(lifted);
        assert!(
            (h_lifted - 150.0).abs() < 8.0,
            "mode={mode:?} h_on={h_on:.2} h_lifted={h_lifted:.2} normal={:?} d={:.2}",
            plane.normal(),
            plane.offset_mm()
        );
        let foot = plane.project_point_to_plane_mm(lifted);
        assert!(plane.signed_height_mm(foot).abs() < 1e-2);
    }
}

#[test]
fn flash_auto_calibrator_recovers_subpixel_homography_from_mock_d2c() {
    let (mut src, handle) = DepthDriverRegistry::open_mock_with_handle(MockSurfaceMode::Wall);
    handle.set_paced(false);
    src.start(StreamConfig::default()).unwrap();

    handle.set_flash_pattern(MockFlashPattern::Black);
    let _ = src.try_next_depth_frame().unwrap();
    let baseline = src.try_next_color_frame().unwrap();

    // Low contrast error if all flashes are blank.
    let blank_flashes = [
        baseline.clone(),
        baseline.clone(),
        baseline.clone(),
        baseline.clone(),
    ];
    let err = FlashAutoCalibrator::solve_from_frames(&baseline, &blank_flashes).unwrap_err();
    assert!(matches!(err, AutoCalibError::LowContrast { corner_index: 0 }));

    // Real sequential corner flashes.
    let mut flashes = Vec::with_capacity(4);
    for &corner in &CALIB_CORNERS_NORM {
        handle.set_flash_pattern(MockFlashPattern::Bullseye {
            pos_norm: corner,
            radius_norm: 0.03,
        });
        let _ = src.try_next_depth_frame().unwrap();
        flashes.push(src.try_next_color_frame().unwrap());
    }
    let flashes_arr: [_; 4] = flashes.try_into().unwrap();

    let result = FlashAutoCalibrator::solve_from_frames(&baseline, &flashes_arr)
        .expect("flash auto calibration should succeed");

    // Assert reprojection error across screen corners & center is < 1.0 px!
    let test_norms = [
        [0.0, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
        [0.5, 0.5],
        [0.25, 0.75],
    ];
    for norm in test_norms {
        let gt_px = handle.ground_truth_pixel(norm);
        let est_px = result.homography.inverse_project(norm);
        let err_px = ((gt_px[0] - est_px[0]).powi(2) + (gt_px[1] - est_px[1]).powi(2)).sqrt();
        assert!(
            err_px < 1.0,
            "homography error at {norm:?} too large: {err_px:.3}px (gt={gt_px:?}, est={est_px:?})"
        );
    }
}
