use depth_input::{
    ConnectionState, DepthDriverRegistry, DepthRecorder, DepthSource, MockFlashPattern,
    MockSurfaceMode, RecordedDepthDriver, StreamConfig,
};

#[test]
fn registry_discovers_and_streams_mock_angled_camera() {
    let reg = DepthDriverRegistry::with_builtin_drivers();
    let devices = reg.discover();
    assert!(devices.iter().any(|d| d.id == "mock-angled-wall"));
    assert!(devices.iter().any(|d| d.id == "mock-angled-floor"));

    let (mut src, handle) = DepthDriverRegistry::open_mock_with_handle(MockSurfaceMode::Wall);
    handle.set_paced(false);
    assert_eq!(src.connection_state(), ConnectionState::Disconnected);
    src.start(StreamConfig::default()).expect("start mock");
    assert_eq!(src.connection_state(), ConnectionState::Connected);

    let depth = src.try_next_depth_frame().expect("depth frame");
    let color = src.try_next_color_frame().expect("d2c color frame");
    assert_eq!(depth.width, 848);
    assert_eq!(depth.height, 480);
    assert_eq!(depth.data_mm.len(), 848 * 480);
    assert_eq!(color.rgb8.len(), 848 * 480 * 3);

    // Verify tilted wall spans a realistic depth gradient (~1.8m near to ~3.4m far).
    let mut min_z = u16::MAX;
    let mut max_z = 0u16;
    let mut zero_count = 0usize;
    for &z in &depth.data_mm {
        if z == 0 {
            zero_count += 1;
        } else {
            min_z = min_z.min(z);
            max_z = max_z.max(z);
        }
    }
    assert!(min_z < 2200, "near edge should be <2200mm, got {min_z}");
    assert!(max_z > 3000, "far edge should be >3000mm, got {max_z}");
    assert!(zero_count > 1000, "should include realistic ~2% zero-value pixels");

    // Color stream can be disabled mid-stream.
    src.set_color_enabled(false);
    let _ = src.try_next_depth_frame().expect("depth 2");
    assert!(src.try_next_color_frame().is_none());
    src.stop();
    assert_eq!(src.connection_state(), ConnectionState::Disconnected);
}

#[test]
fn recorder_and_replay_roundtrip_depthclip() {
    let (mut src, handle) = DepthDriverRegistry::open_mock_with_handle(MockSurfaceMode::Wall);
    handle.set_paced(false);
    handle.set_flash_pattern(MockFlashPattern::Black);
    src.start(StreamConfig::default()).unwrap();

    let clip_path = std::env::temp_dir().join("projector_arcade_test_roundtrip.depthclip");
    let first = src.try_next_depth_frame().unwrap();
    let rec = DepthRecorder::start(clip_path.clone(), first.intrinsics).unwrap();
    rec.push_frame(&first);
    let second = src.try_next_depth_frame().unwrap();
    rec.push_frame(&second);
    let written = rec.finish().unwrap();
    assert_eq!(written, 2);

    let mut player = RecordedDepthDriver::open(&clip_path).unwrap();
    player.set_paced(false);
    assert_eq!(player.frame_count(), 2);
    player.start(StreamConfig::default()).unwrap();

    let f0 = player.try_next_depth_frame().unwrap();
    let f1 = player.try_next_depth_frame().unwrap();
    let f2 = player.try_next_depth_frame().unwrap(); // loops back to frame 0
    assert_eq!(f0.data_mm, first.data_mm);
    assert_eq!(f1.data_mm, second.data_mm);
    assert_eq!(f2.data_mm, first.data_mm);

    let _ = std::fs::remove_file(&clip_path);
}
