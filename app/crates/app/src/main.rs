mod audio;
mod canvas_egui;
mod presets;
mod self_test;

use crate::audio::AudioEngine;
use crate::canvas_egui::{
    build_wizard_step1_canvas, build_wizard_step3_canvas, build_wizard_step4_canvas,
    build_wizard_step5_canvas, paint_game_canvas,
};
use crate::presets::{ArcadePreset, PresetStore};
use arcade_core::{
    rasterize_canvas, save_rgba_png, turbo_colormap, ArcadeHit, ArcadePresence, FloorRipplesGame,
    GameCanvas, GameContext, MiniGame, RgbaImage, TargetSmashGame,
};
use calibration::{FlashAutoCalibrator, Homography, CALIB_CORNERS_NORM};
use depth_input::{
    orbbec_loaded_sdk_dir, orbbec_runtime_status, set_orbbec_sdk_hint, CameraDescriptor,
    ColorFrame, ConnectionState, DepthDriverRegistry, DepthFrame, DepthRecorder, DepthSource,
    DriverKind, MockFlashPattern, MockFloorPlayer, MockSimHandle, MockSurfaceMode, StreamConfig,
};
use egui::{
    Color32, ColorImage, CornerRadius, FontId, Key, Margin, Pos2, Rect, RichText, Sense, Stroke,
    TextureHandle, TextureOptions, Vec2, ViewportBuilder, ViewportClass, ViewportCommand,
    ViewportId,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vision::{InteractionFrame, SurfaceProfile, VisionConfig, VisionPipeline};

#[derive(Default, Debug)]
struct CliArgs {
    self_test: bool,
    self_test_json: Option<PathBuf>,
    dump_screenshots: Option<PathBuf>,
    screenshot_png: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    sdk_lib: Option<PathBuf>,
    probe_camera: bool,
    start_wizard: bool,
    demo: bool,
    performance_diagnostics: bool,
}

fn parse_args() -> CliArgs {
    let mut args = std::env::args().skip(1).peekable();
    let mut out = CliArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--self-test" => {
                out.self_test = true;
                if let Some(next) = args.peek() {
                    if !next.starts_with('-') {
                        out.self_test_json = Some(PathBuf::from(args.next().unwrap_or_default()));
                    }
                }
            }
            "--dump-screenshots" => {
                if let Some(dir) = args.next() {
                    out.dump_screenshots = Some(PathBuf::from(dir));
                }
            }
            "--screenshot" => {
                if let Some(file) = args.next() {
                    out.screenshot_png = Some(PathBuf::from(file));
                }
            }
            "--config-dir" => {
                if let Some(dir) = args.next() {
                    out.config_dir = Some(PathBuf::from(dir));
                }
            }
            "--sdk-lib" => {
                if let Some(path) = args.next() {
                    out.sdk_lib = Some(PathBuf::from(path));
                }
            }
            "--demo" => {
                out.demo = true;
            }
            "--probe-camera" => {
                out.probe_camera = true;
            }
            "--start-wizard" => {
                out.start_wizard = true;
            }
            "--performance-diagnostics" => {
                out.performance_diagnostics = true;
            }
            _ => {}
        }
    }
    out
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cli = parse_args();
    if cli.performance_diagnostics {
        std::env::set_var("DEPTH_ARCADE_PERF_DIAGNOSTICS", "1");
    }

    // Register any explicit or staged OrbbecSDK runtime path before discovering cameras.
    if let Some(ref sdk) = cli.sdk_lib {
        set_orbbec_sdk_hint(sdk.clone());
    } else if let Some(ref cfg_dir) = cli.config_dir {
        let staged = cfg_dir.join("orbbec_sdk_runtime");
        if staged.is_dir() {
            set_orbbec_sdk_hint(staged);
        }
    }

    if cli.probe_camera {
        probe_connected_cameras();
        std::process::exit(0);
    }

    if cli.self_test {
        match self_test::run_self_test(
            cli.self_test_json.as_deref(),
            cli.dump_screenshots.as_deref(),
        ) {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("self-test failed: {e}");
                std::process::exit(1);
            }
        }
    }

    let headless_shot = cli.screenshot_png.is_some();
    let mut viewport = ViewportBuilder::default()
        .with_title("Depth-Camera Arcade Engine — Operator Console")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([960.0, 640.0]);

    if headless_shot {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }

    let mut native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    #[cfg(target_os = "macos")]
    if headless_shot {
        native_options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            builder.with_activate_ignoring_other_apps(false);
        }));
    }

    let run_res = eframe::run_native(
        "Depth-Camera Arcade Engine",
        native_options,
        Box::new(move |cc| Ok(Box::new(ArcadeApp::new(cc, cli)))),
    );
    if let Err(e) = run_res {
        eprintln!("Failed to launch GUI: {e}");
        std::process::exit(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMode {
    Wizard(WizardStep),
    Dashboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WizardStep {
    Step1ModeDisplay = 1,
    Step2CameraAim = 2,
    Step3BaselineCapture = 3,
    Step4CornerCalib = 4,
    Step5AlignmentSave = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewFeed {
    DepthHeatmap,
    ColorRgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalibMethod {
    AutoFlash,
    ClickRgb,
    PhysicalHold,
}

enum AutoFlashState {
    Idle,
    CapturingBaseline {
        started: Instant,
    },
    FlashingCorner {
        corner_idx: usize,
        started: Instant,
        baseline: ColorFrame,
        captured: Vec<ColorFrame>,
    },
}

#[derive(Clone, Debug)]
struct MonitorInfo {
    index: usize,
    label: String,
    origin: [f32; 2],
    size: [f32; 2],
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct CgPoint {
    x: f64,
    y: f64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct CgSize {
    width: f64,
    height: f64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct CgRect {
    origin: CgPoint,
    size: CgSize,
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayBounds(display: u32) -> CgRect;
    fn CGDisplayIsMain(display: u32) -> u32;
}

#[cfg(target_os = "macos")]
fn detect_monitors() -> Result<Vec<MonitorInfo>, String> {
    let mut display_count = 0;
    let status = unsafe {
        CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut display_count)
    };
    if status != 0 {
        return Err(format!("CGGetActiveDisplayList failed with code {status}"));
    }
    if display_count == 0 {
        return Err("macOS reported no active displays".into());
    }

    let mut display_ids = vec![0; display_count as usize];
    let status = unsafe {
        CGGetActiveDisplayList(display_count, display_ids.as_mut_ptr(), &mut display_count)
    };
    if status != 0 {
        return Err(format!("CGGetActiveDisplayList failed with code {status}"));
    }
    display_ids.truncate(display_count as usize);

    let mut displays: Vec<_> = display_ids
        .into_iter()
        .map(|display_id| {
            let bounds = unsafe { CGDisplayBounds(display_id) };
            let is_main = unsafe { CGDisplayIsMain(display_id) } != 0;
            (is_main, bounds)
        })
        .collect();
    displays.sort_by(|(a_main, a), (b_main, b)| {
        b_main
            .cmp(a_main)
            .then_with(|| a.origin.x.total_cmp(&b.origin.x))
            .then_with(|| a.origin.y.total_cmp(&b.origin.y))
    });

    let mut external_index = 0;
    let monitors: Vec<_> = displays
        .into_iter()
        .enumerate()
        .map(|(index, (is_main, bounds))| {
            let width = bounds.size.width as f32;
            let height = bounds.size.height as f32;
            if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
                return Err(format!("display {index} reported invalid bounds"));
            }

            let label = if is_main {
                format!("Primary Display ({width:.0}x{height:.0})")
            } else {
                external_index += 1;
                format!("External Display {external_index} ({width:.0}x{height:.0})")
            };
            Ok(MonitorInfo {
                index,
                label,
                origin: [bounds.origin.x as f32, bounds.origin.y as f32],
                size: [width, height],
            })
        })
        .collect::<Result<_, _>>()?;

    Ok(monitors)
}

#[cfg(not(target_os = "macos"))]
fn detect_monitors() -> Result<Vec<MonitorInfo>, String> {
    Ok(vec![
        MonitorInfo {
            index: 0,
            label: "Primary Display (Windowed 960x540)".into(),
            origin: [1300.0, 60.0],
            size: [960.0, 540.0],
        },
        MonitorInfo {
            index: 1,
            label: "Secondary Projector (1920x1080 Borderless)".into(),
            origin: [1920.0, 0.0],
            size: [1920.0, 1080.0],
        },
    ])
}

struct PerformanceDiagnostics {
    started_at: Instant,
    ui_updates: u32,
    depth_frames: u32,
    vision_time: Duration,
    preview_time: Duration,
    engine_time: Duration,
    top_bar_time: Duration,
    content_time: Duration,
    projector_schedule_time: Duration,
    update_time: Duration,
}

impl PerformanceDiagnostics {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            ui_updates: 0,
            depth_frames: 0,
            vision_time: Duration::ZERO,
            preview_time: Duration::ZERO,
            engine_time: Duration::ZERO,
            top_bar_time: Duration::ZERO,
            content_time: Duration::ZERO,
            projector_schedule_time: Duration::ZERO,
            update_time: Duration::ZERO,
        }
    }
}

struct ArcadeApp {
    cli: CliArgs,
    store: PresetStore,
    preset_names: Vec<String>,
    preset: ArcadePreset,
    registry: DepthDriverRegistry,
    cameras: Vec<CameraDescriptor>,
    camera: Box<dyn DepthSource>,
    mock_handle: Option<MockSimHandle>,
    vision: VisionPipeline,
    audio: AudioEngine,

    // Active game & loop state
    games: Vec<Box<dyn MiniGame>>,
    active_game_idx: usize,
    paused: bool,
    blank_projector: bool,
    projector_fullscreen: bool,
    monitors: Vec<MonitorInfo>,

    // Wizard state
    app_mode: AppMode,
    preview_feed: PreviewFeed,
    calib_method: CalibMethod,
    countdown_started: Option<Instant>,
    baseline_accum: Vec<DepthFrame>,
    baseline_done: bool,
    baseline_tilt_deg: f32,
    baseline_valid_pct: f32,
    auto_flash: AutoFlashState,
    manual_corners_px: Vec<[f32; 2]>,
    hold_started: Option<(Instant, [f32; 2])>,
    banner_message: Option<(String, bool)>,

    // Live telemetry & reusable textures
    last_depth: Option<DepthFrame>,
    last_color: Option<ColorFrame>,
    last_interaction: InteractionFrame,
    last_canvas: GameCanvas,
    preview_image: ColorImage,
    preview_texture: Option<TextureHandle>,
    last_tick: Instant,
    fps_counter: u32,
    fps_timer: Instant,
    measured_fps: f32,
    performance_diagnostics: Option<PerformanceDiagnostics>,
    projector_paint_nanos: Option<Arc<AtomicU64>>,
    projector_paint_count: Option<Arc<AtomicU64>>,

    // Background 10s .depthclip recorder
    recorder: Option<(DepthRecorder, Instant)>,

    // Pending macOS native administrator relaunch result (non-blocking).
    admin_relaunch_rx: Option<crossbeam_channel::Receiver<Result<(), String>>>,

    // Demo & --screenshot automation state
    frame_count: u64,
    demo_timer: f32,
    screenshot_requested: bool,
    screenshot_saved: bool,
}

impl ArcadeApp {
    fn new(cc: &eframe::CreationContext<'_>, cli: CliArgs) -> Self {
        apply_arcade_dark_theme(&cc.egui_ctx);

        let store = match cli.config_dir.clone() {
            Some(dir) => PresetStore::open_in_dir(dir),
            None => PresetStore::open_default(),
        };
        let mut registry = DepthDriverRegistry::with_builtin_drivers();
        for clip in store.list_clips() {
            registry.add_recorded_clip(clip);
        }
        // Skip hardware USB probing during deterministic automated --screenshot / --demo runs.
        let use_simulated_only = cli.demo || cli.screenshot_png.is_some();
        let cameras = if use_simulated_only {
            vec![
                CameraDescriptor {
                    id: "mock-angled-wall".into(),
                    name: "Simulated Angled Wall (Mock 848x480@60)".into(),
                    driver_kind: DriverKind::Mock,
                },
                CameraDescriptor {
                    id: "mock-angled-floor".into(),
                    name: "Simulated Angled Floor (Mock 848x480@60)".into(),
                    driver_kind: DriverKind::Mock,
                },
            ]
        } else {
            registry.discover()
        };
        let preset_names = store.list_presets();

        // Load existing preset if available, otherwise start fresh Wall preset.
        let (mut preset, has_saved_preset) = preset_names
            .first()
            .and_then(|name| store.load_preset(name).ok())
            .map(|p| (p, true))
            .unwrap_or_else(|| (ArcadePreset::default_wall(), false));

        // Automatically prefer a connected real Orbbec hardware camera on normal launch
        // unless the user already saved a non-mock preset for a specific clip/device.
        let mut initial_banner: Option<(String, bool)> = None;
        if !use_simulated_only {
            if let Some(hw_cam) = cameras.iter().find(|c| c.driver_kind == DriverKind::Orbbec) {
                if !has_saved_preset || preset.camera_id.starts_with("mock-") {
                    preset.camera_id = hw_cam.id.clone();
                    initial_banner = Some((
                        format!("Hardware camera detected and connected: {}", hw_cam.name),
                        false,
                    ));
                }
            }
        }

        let mock_mode = match preset.profile {
            SurfaceProfile::Wall => MockSurfaceMode::Wall,
            SurfaceProfile::Floor => MockSurfaceMode::Floor,
        };
        let (mut camera, mock_handle) = if use_simulated_only {
            let (src, handle) = DepthDriverRegistry::open_mock_with_handle(mock_mode);
            (src, Some(handle))
        } else {
            match open_camera(&registry, &preset.camera_id, mock_mode) {
                Ok(pair) => pair,
                Err(e) => {
                    initial_banner = Some((
                        format!("Could not open {}: {e}. Falling back to simulated camera.", preset.camera_id),
                        true,
                    ));
                    let (src, handle) = DepthDriverRegistry::open_mock_with_handle(mock_mode);
                    (src, Some(handle))
                }
            }
        };
        if let Err(e) = camera.start(StreamConfig::default()) {
            initial_banner = Some((format!("Camera start error: {e}"), true));
        }

        let mut vision = VisionPipeline::new(preset.vision_config.clone());
        vision.set_homography(preset.homography.clone());
        vision.set_surface_plane(preset.surface_plane);

        let games: Vec<Box<dyn MiniGame>> = vec![
            Box::new(TargetSmashGame::new()),
            Box::new(FloorRipplesGame::new()),
        ];
        let active_game_idx = match preset.profile {
            SurfaceProfile::Wall => 0,
            SurfaceProfile::Floor => 1,
        };

        let monitors = detect_monitors().unwrap_or_else(|error| {
            tracing::warn!(%error, "Could not detect displays; using fallback display geometry");
            vec![MonitorInfo {
                index: 0,
                label: "Primary Display (1280x720 fallback)".into(),
                origin: [0.0, 0.0],
                size: [1280.0, 720.0],
            }]
        });
        let projector_fullscreen = preset.projector_monitor_index > 0
            && preset.projector_monitor_index < monitors.len();
        tracing::info!(
            monitors = ?monitors,
            projector_monitor_index = preset.projector_monitor_index,
            projector_fullscreen,
            "Projector output display configuration"
        );

        let audio = AudioEngine::spawn(cli.screenshot_png.is_none());
        let performance_diagnostics = cli
            .performance_diagnostics
            .then(PerformanceDiagnostics::new);
        let projector_paint_nanos = cli
            .performance_diagnostics
            .then(|| Arc::new(AtomicU64::new(0)));
        let projector_paint_count = cli
            .performance_diagnostics
            .then(|| Arc::new(AtomicU64::new(0)));

        // Auto-open Wizard on first launch when no preset exists (except --demo or --screenshot).
        let start_in_dashboard =
            !cli.start_wizard && (has_saved_preset || cli.demo || cli.screenshot_png.is_some());

        let mut app = Self {
            cli,
            store,
            preset_names,
            preset,
            registry,
            cameras,
            camera,
            mock_handle,
            vision,
            audio,
            games,
            active_game_idx,
            paused: false,
            blank_projector: false,
            projector_fullscreen,
            monitors,
            app_mode: if start_in_dashboard {
                AppMode::Dashboard
            } else {
                AppMode::Wizard(WizardStep::Step1ModeDisplay)
            },
            preview_feed: PreviewFeed::DepthHeatmap,
            calib_method: CalibMethod::AutoFlash,
            countdown_started: None,
            baseline_accum: Vec::new(),
            baseline_done: false,
            baseline_tilt_deg: 0.0,
            baseline_valid_pct: 0.0,
            auto_flash: AutoFlashState::Idle,
            manual_corners_px: Vec::new(),
            hold_started: None,
            banner_message: initial_banner,
            last_depth: None,
            last_color: None,
            last_interaction: InteractionFrame::default(),
            last_canvas: GameCanvas::new(16.0 / 9.0),
            preview_image: ColorImage::filled([848, 480], Color32::BLACK),
            preview_texture: None,
            last_tick: Instant::now(),
            fps_counter: 0,
            fps_timer: Instant::now(),
            measured_fps: 60.0,
            performance_diagnostics,
            projector_paint_nanos,
            projector_paint_count,
            recorder: None,
            admin_relaunch_rx: None,
            frame_count: 0,
            demo_timer: 0.0,
            screenshot_requested: false,
            screenshot_saved: false,
        };

        // Ensure vision has an active baseline + homography in --demo / --screenshot / saved-preset mock mode.
        if start_in_dashboard && (!app.vision.has_baseline() || app.vision.homography().is_none()) {
            app.quick_calibrate_mock_for_live_play();
        }
        app
    }

    /// Runs instant baseline + homography calibration on the mock camera so `--demo` and `--screenshot`
    /// start immediately with live hits, ROI quad, and gameplay.
    fn quick_calibrate_mock_for_live_play(&mut self) {
        if let Some(handle) = self.mock_handle.clone() {
            handle.set_paced(false);
            handle.set_flash_pattern(MockFlashPattern::Black);
            let mut frames = Vec::with_capacity(12);
            for _ in 0..12 {
                if let Some(f) = self.camera.try_next_depth_frame() {
                    frames.push(f);
                }
            }
            if let Ok(rep) = self.vision.capture_background(&frames) {
                self.baseline_done = true;
                self.baseline_tilt_deg = rep.tilt_angle_deg;
                self.baseline_valid_pct = rep.valid_pixel_ratio * 100.0;
                self.preset.surface_plane = rep.plane;
            }
            let quad = handle.ground_truth_screen_quad_px();
            if let Ok(h) = Homography::from_quad(
                quad,
                [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            ) {
                self.vision.set_homography(Some(h.clone()));
                self.preset.homography = Some(h);
            }
            handle.set_paced(true);
        }
    }

    fn request_macos_admin_relaunch(&mut self) {
        if self.admin_relaunch_rx.is_some() {
            return;
        }
        let Ok(exe_path) = std::env::current_exe() else {
            self.banner_message = Some(("Could not locate executable path for relaunch.".into(), true));
            return;
        };
        self.camera.stop();
        let config_dir = self.store.base_dir().to_path_buf();
        let sdk_src_dir = orbbec_loaded_sdk_dir();
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.admin_relaunch_rx = Some(rx);
        self.banner_message = Some((
            "Preparing camera runtime and waiting for macOS administrator prompt (Touch ID / password)...".into(),
            false,
        ));
        let performance_diagnostics = self.cli.performance_diagnostics;

        let _ = std::thread::Builder::new()
            .name("macos-admin-relaunch".into())
            .spawn(move || {
                let res = launch_elevated_macos(
                    &exe_path,
                    &config_dir,
                    sdk_src_dir.as_deref(),
                    performance_diagnostics,
                );
                let _ = tx.send(res);
            });
    }

    fn refresh_cameras(&mut self) {
        self.cameras = self.registry.discover();
        let hw_count = self
            .cameras
            .iter()
            .filter(|c| c.driver_kind == DriverKind::Orbbec)
            .count();
        if hw_count > 0 {
            self.banner_message = Some((
                format!("Found {hw_count} Orbbec hardware camera(s)."),
                false,
            ));
        } else {
            let sdk_hint = match orbbec_runtime_status() {
                Ok(_) => "OrbbecSDK ready, but no Orbbec camera found on USB 3.0.".into(),
                Err(e) => format!("OrbbecSDK library not found ({e})."),
            };
            self.banner_message = Some((sdk_hint, true));
        }
    }

    fn switch_camera(&mut self, device_id: &str) {
        self.camera.stop();
        let mode = match self.preset.profile {
            SurfaceProfile::Wall => MockSurfaceMode::Wall,
            SurfaceProfile::Floor => MockSurfaceMode::Floor,
        };
        match open_camera(&self.registry, device_id, mode) {
            Ok((mut new_cam, new_handle)) => {
                if let Err(e) = new_cam.start(StreamConfig::default()) {
                    self.banner_message = Some((format!("Camera start error: {e}"), true));
                } else {
                    self.preset.camera_id = device_id.to_string();
                    self.banner_message = Some((
                        format!("Switched camera to {}", new_cam.descriptor().name),
                        false,
                    ));
                }
                self.camera = new_cam;
                self.mock_handle = new_handle;
                self.last_depth = None;
                self.last_color = None;
            }
            Err(e) => {
                self.banner_message = Some((format!("Failed to open {device_id}: {e}"), true));
                let _ = self.camera.start(StreamConfig::default());
            }
        }
    }

    fn switch_profile(&mut self, profile: SurfaceProfile) {
        self.preset.profile = profile;
        self.preset.vision_config = VisionConfig::for_profile(profile);
        self.vision.set_config(self.preset.vision_config.clone());
        self.active_game_idx = match profile {
            SurfaceProfile::Wall => 0,
            SurfaceProfile::Floor => 1,
        };
        if let Some(ref handle) = self.mock_handle {
            handle.set_mode(match profile {
                SurfaceProfile::Wall => MockSurfaceMode::Wall,
                SurfaceProfile::Floor => MockSurfaceMode::Floor,
            });
        }
        self.baseline_done = false;
    }

    fn tick_engine(&mut self, ctx: &egui::Context) {
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.ui_updates += 1;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;
        self.frame_count += 1;

        // Hotkeys: Space/B toggles projector blank; F11 toggles borderless fullscreen.
        ctx.input(|i| {
            if i.key_pressed(Key::Space) || i.key_pressed(Key::B) {
                self.blank_projector = !self.blank_projector;
            }
            if i.key_pressed(Key::F11) {
                self.projector_fullscreen = !self.projector_fullscreen;
            }
        });

        // Automated live action for --demo or --screenshot so the scene is vibrant and active!
        if (self.cli.demo || self.cli.screenshot_png.is_some())
            && self.app_mode == AppMode::Dashboard
            && !self.paused
        {
            self.demo_timer += dt;
            if let Some(ref handle) = self.mock_handle {
                match self.preset.profile {
                    SurfaceProfile::Wall => {
                        if self.demo_timer >= 0.45 {
                            self.demo_timer = 0.0;
                            let t = (self.frame_count as f32 * 0.37).sin() * 0.5 + 0.5;
                            let y = (self.frame_count as f32 * 0.53).cos() * 0.32 + 0.50;
                            handle.trigger_ball_bounce([0.16 + t * 0.68, y]);
                        }
                    }
                    SurfaceProfile::Floor => {
                        let a = self.frame_count as f32 * 0.035;
                        handle.upsert_floor_player(MockFloorPlayer {
                            id: 1,
                            pos_norm: [0.35 + a.cos() * 0.14, 0.48 + a.sin() * 0.16],
                            height_mm: 1100.0,
                            radius_mm: 180.0,
                        });
                        handle.upsert_floor_player(MockFloorPlayer {
                            id: 2,
                            pos_norm: [0.68 - a.cos() * 0.12, 0.54 - a.sin() * 0.15],
                            height_mm: 1100.0,
                            radius_mm: 180.0,
                        });
                    }
                }
            }
        }

        // Poll pending macOS admin relaunch result without blocking the UI.
        if let Some(ref rx) = self.admin_relaunch_rx {
            if let Ok(res) = rx.try_recv() {
                self.admin_relaunch_rx = None;
                match res {
                    Ok(()) => {
                        self.camera.stop();
                        std::process::exit(0);
                    }
                    Err(msg) => {
                        let _ = self.camera.start(StreamConfig::default());
                        self.banner_message = Some((msg, true));
                    }
                }
            }
        }

        // Poll latest non-blocking camera frames.
        if let Some(depth) = self.camera.try_next_depth_frame() {
            self.fps_counter += 1;
            if let Some(diagnostics) = &mut self.performance_diagnostics {
                diagnostics.depth_frames += 1;
            }
            if self.fps_timer.elapsed().as_secs_f32() >= 0.5 {
                self.measured_fps = self.fps_counter as f32 / self.fps_timer.elapsed().as_secs_f32();
                self.fps_counter = 0;
                self.fps_timer = Instant::now();
            }

            if let Some((ref rec, started)) = self.recorder {
                rec.push_frame(&depth);
                if started.elapsed().as_secs_f32() >= 10.0 {
                    if let Some((finished_rec, _)) = self.recorder.take() {
                        let clip_path = finished_rec.path().to_path_buf();
                        match finished_rec.finish() {
                            Ok(n) => {
                                self.registry.add_recorded_clip(clip_path.clone());
                                self.cameras = self.registry.discover();
                                self.banner_message = Some((
                                    format!("Saved {n} frames to {}", clip_path.display()),
                                    false,
                                ));
                            }
                            Err(e) => {
                                self.banner_message =
                                    Some((format!("Recording failed: {e}"), true));
                            }
                        }
                    }
                }
            }

            // Step 3 baseline capture accumulator.
            if let Some(started) = self.countdown_started {
                if started.elapsed().as_secs_f32() >= 3.0 {
                    self.baseline_accum.push(depth.clone());
                    if self.baseline_accum.len() >= 30 {
                        match self.vision.capture_background(&self.baseline_accum) {
                            Ok(rep) => {
                                self.baseline_done = true;
                                self.baseline_tilt_deg = rep.tilt_angle_deg;
                                self.baseline_valid_pct = rep.valid_pixel_ratio * 100.0;
                                self.preset.surface_plane = rep.plane;
                                self.audio.play(arcade_core::SynthCue::CountdownBeep {
                                    final_go: true,
                                });
                                self.banner_message = Some((
                                    format!(
                                        "3D plane fitted: {:.1}° tilt, {:.1}% valid pixels",
                                        rep.tilt_angle_deg,
                                        rep.valid_pixel_ratio * 100.0
                                    ),
                                    false,
                                ));
                            }
                            Err(e) => {
                                self.banner_message =
                                    Some((format!("Baseline capture failed: {e}"), true));
                            }
                        }
                        self.countdown_started = None;
                        self.baseline_accum.clear();
                    }
                }
            }

            let vision_started = Instant::now();
            self.last_interaction = self.vision.process_frame(&depth);
            if let Some(diagnostics) = &mut self.performance_diagnostics {
                diagnostics.vision_time += vision_started.elapsed();
            }
            self.last_depth = Some(depth);
        }

        if let Some(color) = self.camera.try_next_color_frame() {
            self.last_color = Some(color);
        }

        // Advance Step 4 Auto-Flash calibration state machine.
        self.tick_auto_flash();

        // Advance Step 4 Method C Physical Hold detection.
        if self.app_mode == AppMode::Wizard(WizardStep::Step4CornerCalib)
            && self.calib_method == CalibMethod::PhysicalHold
            && self.manual_corners_px.len() < 4
        {
            if let Some(first_blob) = self.last_interaction.presences.first() {
                let px = first_blob.raw_pos_px;
                match self.hold_started {
                    Some((since, anchor)) => {
                        let moved = ((px[0] - anchor[0]).powi(2) + (px[1] - anchor[1]).powi(2)).sqrt();
                        if moved > 25.0 {
                            self.hold_started = Some((Instant::now(), px));
                        } else if since.elapsed().as_secs_f32() >= 1.0 {
                            self.manual_corners_px.push(px);
                            self.hold_started = None;
                            self.audio.play(arcade_core::SynthCue::CountdownBeep {
                                final_go: self.manual_corners_px.len() == 4,
                            });
                            if self.manual_corners_px.len() == 4 {
                                self.try_lock_manual_homography();
                            }
                        }
                    }
                    None => {
                        self.hold_started = Some((Instant::now(), px));
                    }
                }
            } else {
                self.hold_started = None;
            }
        }

        // Refresh reusable in-place preview texture (zero per-frame texture recreation!).
        let preview_started = Instant::now();
        self.update_preview_texture(ctx);
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.preview_time += preview_started.elapsed();
        }

        // Update active game or build wizard projector canvas.
        let aspect = 16.0 / 9.0;
        self.last_canvas = match self.app_mode {
            AppMode::Wizard(step) => self.build_wizard_canvas(step, aspect),
            AppMode::Dashboard => {
                if self.paused {
                    self.last_canvas.clone()
                } else {
                    let hits: Vec<ArcadeHit> = self
                        .last_interaction
                        .hits
                        .iter()
                        .map(|h| ArcadeHit {
                            pos_norm: h.pos_norm,
                            area_cm2: h.area_cm2,
                        })
                        .collect();
                    let presences: Vec<ArcadePresence> = self
                        .last_interaction
                        .presences
                        .iter()
                        .map(|p| ArcadePresence {
                            id: p.id,
                            pos_norm: p.pos_norm,
                            velocity_norm_s: p.velocity_norm_s,
                            dwell_ms: p.dwell_ms,
                        })
                        .collect();

                    let game_id = self.games[self.active_game_idx].id();
                    let hs_slice = self.preset.high_scores_for(game_id).to_vec();
                    let gctx = GameContext {
                        aspect_ratio: aspect,
                        dt_secs: dt,
                        high_scores: &hs_slice,
                    };
                    let out = self.games[self.active_game_idx].update(&gctx, &hits, &presences);
                    for cue in out.audio_cues {
                        self.audio.play(cue);
                    }
                    if let Some(score) = out.new_high_score {
                        self.preset.record_high_score(game_id, score);
                        let _ = self.store.save_preset(&self.preset);
                    }
                    out.canvas
                }
            }
        };

        // Handle --screenshot <file.png> capture after ~120 frames without stealing focus!
            if let Some(shot_path) = self.cli.screenshot_png.clone() {
            ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Screenshot { image, .. } = ev {
                        if !self.screenshot_saved {
                            let rgba = RgbaImage {
                                width: image.size[0] as u32,
                                height: image.size[1] as u32,
                                data: image.as_raw().to_vec(),
                            };
                            if let Err(e) = save_rgba_png(&shot_path, &rgba) {
                                eprintln!("Failed to save screenshot PNG: {e}");
                                std::process::exit(1);
                            }
                            self.screenshot_saved = true;
                            std::process::exit(0);
                        }
                    }
                }
            });

            if self.frame_count >= 120 && !self.screenshot_requested {
                self.screenshot_requested = true;
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
            } else if self.frame_count >= 165 && !self.screenshot_saved {
                let img = rasterize_canvas(&self.last_canvas, 1280, 720);
                let _ = save_rgba_png(&shot_path, &img);
                self.screenshot_saved = true;
                std::process::exit(0);
            }
        }
    }

    fn report_performance_diagnostics(&mut self) {
        let Some(diagnostics) = &mut self.performance_diagnostics else {
            return;
        };
        let elapsed = diagnostics.started_at.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }

        let seconds = elapsed.as_secs_f64();
        let projector_paint_nanos = self
            .projector_paint_nanos
            .as_ref()
            .map(|time| time.swap(0, Ordering::Relaxed))
            .unwrap_or_default();
        let projector_paint_count = self
            .projector_paint_count
            .as_ref()
            .map(|count| count.swap(0, Ordering::Relaxed))
            .unwrap_or_default();
        tracing::info!(
            target: "performance",
            ui_updates_per_sec = diagnostics.ui_updates as f64 / seconds,
            projector_paints_per_sec = projector_paint_count as f64 / seconds,
            app_depth_frames_per_sec = diagnostics.depth_frames as f64 / seconds,
            vision_ms_total = diagnostics.vision_time.as_secs_f64() * 1000.0,
            preview_ms_total = diagnostics.preview_time.as_secs_f64() * 1000.0,
            engine_ms_total = diagnostics.engine_time.as_secs_f64() * 1000.0,
            top_bar_ms_total = diagnostics.top_bar_time.as_secs_f64() * 1000.0,
            content_ms_total = diagnostics.content_time.as_secs_f64() * 1000.0,
            projector_schedule_ms_total =
                diagnostics.projector_schedule_time.as_secs_f64() * 1000.0,
            projector_paint_ms_total = projector_paint_nanos as f64 / 1_000_000.0,
            update_ms_total = diagnostics.update_time.as_secs_f64() * 1000.0,
            "PERF-DIAG main loop"
        );
        diagnostics.started_at = Instant::now();
        diagnostics.ui_updates = 0;
        diagnostics.depth_frames = 0;
        diagnostics.vision_time = Duration::ZERO;
        diagnostics.preview_time = Duration::ZERO;
        diagnostics.engine_time = Duration::ZERO;
        diagnostics.top_bar_time = Duration::ZERO;
        diagnostics.content_time = Duration::ZERO;
        diagnostics.projector_schedule_time = Duration::ZERO;
        diagnostics.update_time = Duration::ZERO;
    }

    fn tick_auto_flash(&mut self) {
        let settle_ms = 210;
        let next_state = match &mut self.auto_flash {
            AutoFlashState::Idle => return,
            AutoFlashState::CapturingBaseline { started } => {
                if let Some(ref handle) = self.mock_handle {
                    handle.set_flash_pattern(MockFlashPattern::Black);
                }
                if started.elapsed().as_millis() >= settle_ms {
                    if let Some(base) = self.last_color.clone() {
                        if let Some(ref handle) = self.mock_handle {
                            handle.set_flash_pattern(MockFlashPattern::Bullseye {
                                pos_norm: CALIB_CORNERS_NORM[0],
                                radius_norm: 0.03,
                            });
                        }
                        Some(AutoFlashState::FlashingCorner {
                            corner_idx: 0,
                            started: Instant::now(),
                            baseline: base,
                            captured: Vec::with_capacity(4),
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            AutoFlashState::FlashingCorner {
                corner_idx,
                started,
                baseline,
                captured,
            } => {
                if started.elapsed().as_millis() >= settle_ms {
                    if let Some(frame) = self.last_color.clone() {
                        captured.push(frame);
                        *corner_idx += 1;
                        if *corner_idx < 4 {
                            if let Some(ref handle) = self.mock_handle {
                                handle.set_flash_pattern(MockFlashPattern::Bullseye {
                                    pos_norm: CALIB_CORNERS_NORM[*corner_idx],
                                    radius_norm: 0.03,
                                });
                            }
                            *started = Instant::now();
                            None
                        } else {
                            if let Some(ref handle) = self.mock_handle {
                                handle.set_flash_pattern(MockFlashPattern::Black);
                            }
                            if let Ok(arr) = captured.clone().try_into() {
                                match FlashAutoCalibrator::solve_from_frames(baseline, &arr) {
                                    Ok(res) => {
                                        self.manual_corners_px = res.detected_corners_px.to_vec();
                                        self.vision.set_homography(Some(res.homography.clone()));
                                        self.preset.homography = Some(res.homography);
                                        self.audio.play(arcade_core::SynthCue::CountdownBeep {
                                            final_go: true,
                                        });
                                        self.banner_message = Some((
                                            format!(
                                                "1-Click Auto-Calibrate locked all 4 corners! (min SNR {:.1})",
                                                res.corner_snrs
                                                    .iter()
                                                    .copied()
                                                    .fold(f32::MAX, f32::min)
                                            ),
                                            false,
                                        ));
                                    }
                                    Err(e) => {
                                        self.banner_message = Some((
                                            format!(
                                                "Auto-Calibrate could not lock corners ({e}). Try Method B (Click RGB) or Method C (Physical Hold)."
                                            ),
                                            true,
                                        ));
                                    }
                                }
                            }
                            Some(AutoFlashState::Idle)
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        };

        if let Some(ns) = next_state {
            self.auto_flash = ns;
        }
    }

    fn try_lock_manual_homography(&mut self) {
        if self.manual_corners_px.len() != 4 {
            return;
        }
        let pts = [
            self.manual_corners_px[0],
            self.manual_corners_px[1],
            self.manual_corners_px[2],
            self.manual_corners_px[3],
        ];
        match Homography::from_quad(pts, CALIB_CORNERS_NORM) {
            Ok(h) => {
                self.vision.set_homography(Some(h.clone()));
                self.preset.homography = Some(h);
                self.banner_message =
                    Some(("4-point homography locked and ROI configured!".into(), false));
            }
            Err(e) => {
                self.banner_message = Some((
                    format!("Invalid calibration quad ({e}) — click 4 corners clockwise TL -> TR -> BR -> BL."),
                    true,
                ));
                self.manual_corners_px.clear();
            }
        }
    }

    fn build_wizard_canvas(&self, step: WizardStep, aspect: f32) -> GameCanvas {
        match step {
            WizardStep::Step1ModeDisplay | WizardStep::Step2CameraAim => {
                let mon = self
                    .monitors
                    .get(self.preset.projector_monitor_index)
                    .unwrap_or(&self.monitors[0]);
                build_wizard_step1_canvas(
                    aspect,
                    &format!("{}  ({:.0}x{:.0})", mon.label, mon.size[0], mon.size[1]),
                )
            }
            WizardStep::Step3BaselineCapture => {
                let rem = self
                    .countdown_started
                    .map(|s| (3.0 - s.elapsed().as_secs_f32()).max(0.0))
                    .unwrap_or(3.0);
                build_wizard_step3_canvas(aspect, rem, self.baseline_done)
            }
            WizardStep::Step4CornerCalib => {
                let auto_phase = match &self.auto_flash {
                    AutoFlashState::Idle => None,
                    AutoFlashState::CapturingBaseline { .. } => Some(None),
                    AutoFlashState::FlashingCorner { corner_idx, .. } => Some(Some(*corner_idx)),
                };
                let hold_prog = self
                    .hold_started
                    .map(|(s, _)| (s.elapsed().as_secs_f32() / 1.0).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                build_wizard_step4_canvas(
                    aspect,
                    auto_phase,
                    self.manual_corners_px.len(),
                    self.manual_corners_px.len(),
                    hold_prog,
                )
            }
            WizardStep::Step5AlignmentSave => build_wizard_step5_canvas(
                aspect,
                &self.last_interaction.hits,
                &self.last_interaction.presences,
            ),
        }
    }

    fn update_preview_texture(&mut self, ctx: &egui::Context) {
        let mut updated = false;
        match self.preview_feed {
            PreviewFeed::DepthHeatmap => {
                if let Some(ref depth) = self.last_depth {
                    let w = depth.width as usize;
                    let h = depth.height as usize;
                    if self.preview_image.size != [w, h] {
                        self.preview_image = ColorImage::filled([w, h], Color32::BLACK);
                    }
                    for (dst, &z) in self.preview_image.pixels.iter_mut().zip(depth.data_mm.iter()) {
                        if z == 0 {
                            *dst = Color32::BLACK;
                        } else {
                            // Wide 0.3m .. 4.0m range so both desk-distance hands and angled wall/floor surfaces pop clearly.
                            let t = ((z as f32 - 300.0) / 3700.0).clamp(0.0, 1.0);
                            let [r, g, b] = turbo_colormap(1.0 - t);
                            *dst = Color32::from_rgb(r, g, b);
                        }
                    }
                    updated = true;
                }
            }
            PreviewFeed::ColorRgb => {
                if let Some(ref color) = self.last_color {
                    let w = color.width as usize;
                    let h = color.height as usize;
                    if self.preview_image.size != [w, h] {
                        self.preview_image = ColorImage::filled([w, h], Color32::BLACK);
                    }
                    for (dst, rgb) in self
                        .preview_image
                        .pixels
                        .iter_mut()
                        .zip(color.rgb8.chunks_exact(3))
                    {
                        *dst = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                    }
                    updated = true;
                }
            }
        }

        if updated {
            if let Some(ref mut tex) = self.preview_texture {
                tex.set(self.preview_image.clone(), TextureOptions::LINEAR);
            } else {
                self.preview_texture = Some(ctx.load_texture(
                    "camera_live_preview",
                    self.preview_image.clone(),
                    TextureOptions::LINEAR,
                ));
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        let bar_frame = egui::Frame::NONE
            .fill(UI_BG_TOPBAR)
            .inner_margin(Margin::symmetric(14, 9))
            .stroke(Stroke::new(1.0_f32, UI_BORDER_SUBTLE));

        egui::TopBottomPanel::top("top_control_bar")
            .frame(bar_frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Brand mark with glowing cyan accent pill.
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(4.0, 20.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(2), UI_ACCENT_CYAN);
                    ui.label(
                        RichText::new("DEPTH ARCADE")
                            .size(15.0)
                            .strong()
                            .color(UI_TEXT_PRIMARY),
                    );
                    ui.add_space(6.0);

                    // Active Mode + Preset Pill.
                    let (mode_label, mode_col, mode_bg) = match self.preset.profile {
                        SurfaceProfile::Wall => (
                            "WALL",
                            UI_ACCENT_CYAN,
                            Color32::from_rgb(10, 36, 52),
                        ),
                        SurfaceProfile::Floor => (
                            "FLOOR",
                            Color32::from_rgb(186, 162, 255),
                            Color32::from_rgb(32, 24, 58),
                        ),
                    };
                    pill_badge(
                        ui,
                        &format!("{mode_label} · {}", self.preset.name),
                        mode_col,
                        mode_bg,
                    );
                    ui.add_space(4.0);

                    // Live Camera Status Pill with painted status dot.
                    let (dot_col, state_word) = match self.camera.connection_state() {
                        ConnectionState::Connected => (UI_ACCENT_GREEN, "LIVE"),
                        ConnectionState::Reconnecting => (UI_ACCENT_AMBER, "CONNECTING"),
                        ConnectionState::Disconnected => (UI_ACCENT_RED, "OFFLINE"),
                    };
                    let kind_word = match self.camera.descriptor().driver_kind {
                        DriverKind::Orbbec => "HW",
                        DriverKind::Recorded => "CLIP",
                        DriverKind::Mock => "SIM",
                    };
                    let raw_cam_name = self.camera.descriptor().name.as_str();
                    let short_cam = if raw_cam_name.chars().count() > 28 {
                        let s: String = raw_cam_name.chars().take(27).collect();
                        format!("{s}…")
                    } else {
                        raw_cam_name.to_string()
                    };
                    egui::Frame::NONE
                        .fill(UI_BG_TILE)
                        .stroke(Stroke::new(1.0_f32, UI_BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (dot_r, _) =
                                    ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);
                                ui.label(
                                    RichText::new(format!("{state_word} · {kind_word}"))
                                        .size(11.5)
                                        .strong()
                                        .color(dot_col),
                                );
                                ui.label(
                                    RichText::new(short_cam).size(11.5).color(UI_TEXT_MUTED),
                                );
                            });
                        });

                    // Compact FPS & Vision Latency pill.
                    let ms = self.last_interaction.processing_time_us as f32 / 1000.0;
                    pill_badge(
                        ui,
                        &format!("{:.0} FPS  ·  {:.1} ms", self.measured_fps, ms),
                        UI_TEXT_SECONDARY,
                        UI_BG_TILE,
                    );

                    // Right-aligned Action Controls.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;

                        if ui
                            .add(primary_cta_button("Setup Wizard", UI_ACCENT_CYAN))
                            .clicked()
                        {
                            self.camera.set_color_enabled(true);
                            self.app_mode = AppMode::Wizard(WizardStep::Step1ModeDisplay);
                        }

                        let rec_active = self.recorder.is_some();
                        let rec_btn = if rec_active {
                            egui::Button::new(
                                RichText::new("Stop Clip").strong().color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(205, 48, 62))
                            .corner_radius(CornerRadius::same(7))
                        } else {
                            secondary_button("Rec 10s")
                        };
                        if ui.add(rec_btn).clicked() {
                            if let Some((rec, _)) = self.recorder.take() {
                                let path = rec.path().to_path_buf();
                                if let Ok(n) = rec.finish() {
                                    self.registry.add_recorded_clip(path.clone());
                                    self.cameras = self.registry.discover();
                                    self.banner_message = Some((
                                        format!("Recorded {n} frames to {}", path.display()),
                                        false,
                                    ));
                                }
                            } else if let Some(ref depth) = self.last_depth {
                                let ts = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                let path =
                                    self.store.clips_dir().join(format!("clip_{ts}.depthclip"));
                                match DepthRecorder::start(path, depth.intrinsics) {
                                    Ok(rec) => {
                                        self.recorder = Some((rec, Instant::now()));
                                        self.banner_message = Some((
                                            "Recording 10s .depthclip in background...".into(),
                                            false,
                                        ));
                                    }
                                    Err(e) => {
                                        self.banner_message = Some((
                                            format!("Could not start recording: {e}"),
                                            true,
                                        ));
                                    }
                                }
                            }
                        }

                        let blank_btn = if self.blank_projector {
                            egui::Button::new(
                                RichText::new("Unblank")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(190, 56, 72))
                            .corner_radius(CornerRadius::same(7))
                        } else {
                            secondary_button("Blank")
                        };
                        if ui
                            .add(blank_btn)
                            .on_hover_text("Black out projector immediately (Space / B)")
                            .clicked()
                        {
                            self.blank_projector = !self.blank_projector;
                        }

                        // Compact Audio Volume Slider + Mute Toggle.
                        let mut vol = self.audio.volume();
                        ui.scope(|ui| {
                            ui.style_mut().spacing.slider_width = 68.0;
                            if ui
                                .add(
                                    egui::Slider::new(&mut vol, 0.0..=1.0)
                                        .show_value(false),
                                )
                                .on_hover_text(format!("Audio Volume ({:.0}%)", vol * 100.0))
                                .changed()
                            {
                                self.audio.set_volume(vol);
                            }
                        });
                        let muted = self.audio.is_muted();
                        let mute_btn = if muted {
                            egui::Button::new(
                                RichText::new("Muted").color(UI_ACCENT_AMBER).size(12.0),
                            )
                            .fill(Color32::from_rgb(46, 36, 18))
                            .stroke(Stroke::new(1.0_f32, UI_ACCENT_AMBER))
                            .corner_radius(CornerRadius::same(7))
                        } else {
                            secondary_button("Audio")
                        };
                        if ui.add(mute_btn).clicked() {
                            self.audio.set_muted(!muted);
                        }
                    });
                });

                if let Some((ref msg, is_err)) = self.banner_message.clone() {
                    ui.add_space(6.0);
                    let (fill, stroke_col, text_col) = if is_err {
                        (
                            Color32::from_rgb(42, 18, 24),
                            Color32::from_rgb(185, 65, 75),
                            Color32::from_rgb(255, 165, 165),
                        )
                    } else {
                        (
                            Color32::from_rgb(14, 38, 32),
                            Color32::from_rgb(45, 155, 115),
                            Color32::from_rgb(145, 245, 195),
                        )
                    };
                    egui::Frame::NONE
                        .fill(fill)
                        .stroke(Stroke::new(1.0_f32, stroke_col))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.colored_label(text_col, msg);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Dismiss").clicked() {
                                            self.banner_message = None;
                                        }
                                    },
                                );
                            });
                        });
                }

                if let Some(cam_err) = self.camera.last_error() {
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(44, 32, 14))
                        .stroke(Stroke::new(1.0_f32, UI_ACCENT_AMBER))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(
                                    Color32::from_rgb(255, 214, 110),
                                    format!("Camera Notice: {cam_err}"),
                                );
                                if self.camera.needs_admin_usb_permission() {
                                    let waiting = self.admin_relaunch_rx.is_some();
                                    let label = if waiting {
                                        "Waiting for macOS Prompt..."
                                    } else {
                                        "Approve Camera Access (Admin Prompt)"
                                    };
                                    if ui
                                        .add_enabled(
                                            !waiting,
                                            primary_cta_button(label, UI_ACCENT_CYAN),
                                        )
                                        .clicked()
                                    {
                                        self.request_macos_admin_relaunch();
                                    }
                                }
                            });
                        });
                }
            });
    }

    fn render_camera_preview(&mut self, ui: &mut egui::Ui, click_for_calib: bool) {
        // Header strip: segmented feed selector + resolution chip + interactive hint.
        ui.horizontal(|ui| {
            let depth_active = self.preview_feed == PreviewFeed::DepthHeatmap;
            let seg_frame = egui::Frame::NONE
                .fill(UI_BG_TILE)
                .stroke(Stroke::new(1.0_f32, UI_BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(3));
            seg_frame.show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                if ui
                    .add(segment_tab("Depth Heatmap", depth_active))
                    .clicked()
                {
                    self.preview_feed = PreviewFeed::DepthHeatmap;
                }
                if ui
                    .add(segment_tab("D2C Aligned RGB", !depth_active))
                    .clicked()
                {
                    self.preview_feed = PreviewFeed::ColorRgb;
                }
            });

            let res_text = format!(
                "{}×{}",
                self.preview_image.size[0], self.preview_image.size[1]
            );
            pill_badge(ui, &res_text, UI_TEXT_MUTED, UI_BG_TILE);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.mock_handle.is_some() && !click_for_calib {
                    let tip = match self.preset.profile {
                        SurfaceProfile::Wall => "Click preview to throw simulated ball",
                        SurfaceProfile::Floor => "Click & drag preview to walk simulated player",
                    };
                    pill_badge(
                        ui,
                        tip,
                        Color32::from_rgb(145, 205, 255),
                        Color32::from_rgb(16, 30, 52),
                    );
                }
            });
        });

        ui.add_space(8.0);

        // Aspect-preserving monitor viewport with subtle rounded bezel.
        let avail = ui.available_size();
        let fw_aspect = self.preview_image.size[0].max(1) as f32;
        let fh_aspect = self.preview_image.size[1].max(1) as f32;
        // Leave room below the preview for the depth scale bar + telemetry strip.
        let reserve_bottom = if click_for_calib { 20.0 } else { 108.0 };
        let max_h = (avail.y - reserve_bottom).max(220.0);
        let max_w = avail.x.max(320.0);
        let mut w = max_w;
        let mut h = w * (fh_aspect / fw_aspect);
        if h > max_h {
            h = max_h;
            w = (h * (fw_aspect / fh_aspect)).min(max_w);
        }

        let (outer_rect, response) = ui.allocate_exact_size(Vec2::new(max_w, h), Sense::click_and_drag());
        let rect = Rect::from_center_size(outer_rect.center(), Vec2::new(w, h));
        let painter = ui.painter_at(outer_rect);

        // Dark studio letterbox backdrop behind the feed.
        painter.rect_filled(outer_rect, CornerRadius::same(8), Color32::from_rgb(6, 9, 16));

        if let Some(ref tex) = self.preview_texture {
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(10, 15, 26));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Waiting for camera frames…",
                FontId::proportional(15.0),
                UI_TEXT_MUTED,
            );
        }

        let fw = self.preview_image.size[0].max(1) as f32;
        let fh = self.preview_image.size[1].max(1) as f32;
        let px_to_screen = |px: [f32; 2]| -> Pos2 {
            Pos2::new(
                rect.min.x + (px[0] / fw) * rect.width(),
                rect.min.y + (px[1] / fh) * rect.height(),
            )
        };

        // Cyan calibrated ROI quad overlay with crisp vertex reticle dots.
        if let Some(hom) = self.vision.homography() {
            let q = hom.source_quad();
            for i in 0..4 {
                let a = px_to_screen(q[i]);
                let b = px_to_screen(q[(i + 1) % 4]);
                painter.line_segment(
                    [a, b],
                    Stroke::new(4.5_f32, Color32::from_rgba_unmultiplied(0, 212, 255, 55)),
                );
                painter.line_segment([a, b], Stroke::new(2.0_f32, UI_ACCENT_CYAN));
            }
            for &corner in &q {
                let p = px_to_screen(corner);
                painter.circle_filled(p, 4.0, UI_ACCENT_CYAN);
                painter.circle_stroke(p, 7.0, Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 170)));
            }
        }

        // Manual calibration corners being picked.
        for (i, &c) in self.manual_corners_px.iter().enumerate() {
            let p = px_to_screen(c);
            painter.circle_filled(p, 6.5, UI_ACCENT_AMBER);
            painter.circle_stroke(p, 11.0, Stroke::new(1.8_f32, Color32::WHITE));
            painter.text(
                p + Vec2::new(12.0, -10.0),
                egui::Align2::LEFT_TOP,
                format!("#{}", i + 1),
                FontId::proportional(14.0),
                Color32::WHITE,
            );
        }

        // Green TrackedPresence overlays + IDs.
        for pr in &self.last_interaction.presences {
            let p = px_to_screen(pr.raw_pos_px);
            painter.circle_stroke(
                p,
                18.0,
                Stroke::new(3.5_f32, Color32::from_rgba_unmultiplied(52, 211, 153, 80)),
            );
            painter.circle_stroke(p, 13.0, Stroke::new(2.2_f32, UI_ACCENT_GREEN));
            painter.circle_filled(p, 3.5, UI_ACCENT_GREEN);
            painter.text(
                p + Vec2::new(0.0, -24.0),
                egui::Align2::CENTER_CENTER,
                format!("P{} · {:.0} cm²", pr.id, pr.area_cm2),
                FontId::proportional(12.0),
                Color32::from_rgb(165, 255, 210),
            );
        }

        // Coral/Gold HitEvent bursts.
        for hit in &self.last_interaction.hits {
            let p = px_to_screen(hit.raw_pos_px);
            painter.circle_filled(
                p,
                16.0,
                Color32::from_rgba_unmultiplied(248, 113, 113, 75),
            );
            painter.circle_filled(p, 6.5, UI_ACCENT_RED);
            painter.circle_stroke(p, 19.0, Stroke::new(2.4_f32, UI_ACCENT_AMBER));
        }

        // Crisp bezel stroke on top of feed.
        painter.rect_stroke(
            outer_rect,
            CornerRadius::same(8),
            Stroke::new(1.2_f32, UI_BORDER_CARD),
            egui::StrokeKind::Inside,
        );

        // Turbo Depth Color Scale Legend bar underneath heatmap.
        if self.preview_feed == PreviewFeed::DepthHeatmap && !click_for_calib {
            ui.add_space(7.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("0.3m Near").size(11.0).color(UI_TEXT_MUTED));
                let bar_w = (ui.available_width() - 210.0).clamp(100.0, 280.0);
                let (bar_r, _) = ui.allocate_exact_size(Vec2::new(bar_w, 8.0), Sense::hover());
                let bp = ui.painter();
                let steps = 28;
                let seg_w = bar_r.width() / steps as f32;
                for i in 0..steps {
                    let t = i as f32 / (steps - 1) as f32;
                    let [r, g, b] = turbo_colormap(1.0 - t);
                    let sr = Rect::from_min_max(
                        Pos2::new(bar_r.min.x + i as f32 * seg_w, bar_r.min.y),
                        Pos2::new(bar_r.min.x + (i + 1) as f32 * seg_w + 0.5, bar_r.max.y),
                    );
                    bp.rect_filled(sr, CornerRadius::ZERO, Color32::from_rgb(r, g, b));
                }
                bp.rect_stroke(
                    bar_r,
                    CornerRadius::same(4),
                    Stroke::new(1.0_f32, UI_BORDER_SUBTLE),
                    egui::StrokeKind::Outside,
                );
                ui.label(RichText::new("4.0m Far").size(11.0).color(UI_TEXT_MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("Black = shadow / invalid")
                            .size(11.0)
                            .color(UI_TEXT_DIM),
                    );
                });
            });
        }

        // Interactive click handling: either Step 4 manual RGB corner pick OR mock 3D event injection!
        if click_for_calib {
            if response.clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if rect.contains(pos) {
                        let px = [
                            ((pos.x - rect.min.x) / rect.width()) * fw,
                            ((pos.y - rect.min.y) / rect.height()) * fh,
                        ];
                        if self.manual_corners_px.len() < 4 {
                            self.manual_corners_px.push(px);
                            if self.manual_corners_px.len() == 4 {
                                self.try_lock_manual_homography();
                            }
                        }
                    }
                }
            }
        } else if let Some(ref handle) = self.mock_handle {
            if let Some(pos) = response.interact_pointer_pos() {
                if rect.contains(pos) {
                    let px = [
                        ((pos.x - rect.min.x) / rect.width()) * fw,
                        ((pos.y - rect.min.y) / rect.height()) * fh,
                    ];
                    let norm = self
                        .vision
                        .homography()
                        .map(|h| h.project(px))
                        .unwrap_or([
                            (pos.x - rect.min.x) / rect.width(),
                            (pos.y - rect.min.y) / rect.height(),
                        ]);
                    let clamped = [norm[0].clamp(0.02, 0.98), norm[1].clamp(0.02, 0.98)];

                    match self.preset.profile {
                        SurfaceProfile::Wall => {
                            if response.clicked() {
                                handle.trigger_ball_bounce(clamped);
                            }
                        }
                        SurfaceProfile::Floor => {
                            if response.dragged() || response.clicked() {
                                handle.upsert_floor_player(MockFloorPlayer {
                                    id: 1,
                                    pos_norm: clamped,
                                    height_mm: 1100.0,
                                    radius_mm: 180.0,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn render_dashboard(&mut self, ctx: &egui::Context) {
        let side_frame = egui::Frame::NONE
            .fill(UI_BG_CANVAS)
            .inner_margin(Margin::symmetric(10, 10));

        // Left Panel: Arcade Games, Live Projector Monitor, Camera & Preset Controls.
        egui::SidePanel::left("left_games_panel")
            .resizable(false)
            .exact_width(304.0)
            .frame(side_frame)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show(ui, |ui| {
                        // Card 1: Arcade Games + Transport
                        card_container_compact(ui, |ui| {
                            section_eyebrow(ui, "ARCADE GAMES");
                            ui.add_space(5.0);

                            for i in 0..self.games.len() {
                                let selected = i == self.active_game_idx;
                                let (short_title, mode_tag, subtitle, tag_col) =
                                    match self.games[i].recommended_mode() {
                                        arcade_core::GameModeHint::Wall => (
                                            "Target Smash",
                                            "WALL",
                                            "Multi-ball party target popper",
                                            UI_ACCENT_CYAN,
                                        ),
                                        arcade_core::GameModeHint::Floor => (
                                            "Floor Ripples",
                                            "FLOOR",
                                            "Interactive neon koi & foot ripples",
                                            Color32::from_rgb(186, 162, 255),
                                        ),
                                    };
                                if game_picker_card(
                                    ui,
                                    short_title,
                                    subtitle,
                                    mode_tag,
                                    tag_col,
                                    selected,
                                ) {
                                    self.active_game_idx = i;
                                    let target_profile = match self.games[i].recommended_mode() {
                                        arcade_core::GameModeHint::Wall => SurfaceProfile::Wall,
                                        arcade_core::GameModeHint::Floor => SurfaceProfile::Floor,
                                    };
                                    if self.preset.profile != target_profile {
                                        self.switch_profile(target_profile);
                                        self.quick_calibrate_mock_for_live_play();
                                    }
                                }
                                ui.add_space(4.0);
                            }

                            ui.add_space(3.0);
                            let btn_w = (ui.available_width() - 8.0) * 0.5;
                            ui.horizontal(|ui| {
                                let pause_btn = if self.paused {
                                    primary_cta_button("Resume", UI_ACCENT_GREEN)
                                } else {
                                    secondary_button("Pause")
                                };
                                if ui.add_sized([btn_w, 28.0], pause_btn).clicked() {
                                    self.paused = !self.paused;
                                }
                                if ui
                                    .add_sized([btn_w, 28.0], secondary_button("Reset Round"))
                                    .clicked()
                                {
                                    self.games[self.active_game_idx].reset();
                                }
                            });
                        });

                        ui.add_space(8.0);

                        // Card 2: Live Projector Monitor & Output
                        card_container_compact(ui, |ui| {
                            ui.horizontal(|ui| {
                                section_eyebrow(ui, "LIVE PROJECTOR");
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if self.blank_projector {
                                            pill_badge(
                                                ui,
                                                "BLANKED",
                                                UI_ACCENT_RED,
                                                Color32::from_rgb(52, 18, 24),
                                            );
                                        } else if self.paused {
                                            pill_badge(
                                                ui,
                                                "PAUSED",
                                                UI_ACCENT_AMBER,
                                                Color32::from_rgb(48, 36, 16),
                                            );
                                        } else {
                                            pill_badge(
                                                ui,
                                                "60 FPS",
                                                UI_ACCENT_GREEN,
                                                Color32::from_rgb(14, 42, 34),
                                            );
                                        }
                                    },
                                );
                            });
                            ui.add_space(5.0);

                            let pw = ui.available_width().max(220.0);
                            let ph = (pw * (9.0 / 16.0)).min(138.0);
                            let (prect, _) =
                                ui.allocate_exact_size(Vec2::new(pw, ph), Sense::hover());
                            let ppainter = ui.painter_at(prect);
                            if self.blank_projector {
                                ppainter.rect_filled(prect, CornerRadius::same(6), Color32::BLACK);
                                ppainter.text(
                                    prect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "PROJECTOR BLANKED",
                                    FontId::proportional(13.0),
                                    UI_TEXT_MUTED,
                                );
                            } else {
                                paint_game_canvas(&ppainter, prect, &self.last_canvas);
                            }
                            ppainter.rect_stroke(
                                prect,
                                CornerRadius::same(6),
                                Stroke::new(
                                    1.2_f32,
                                    Color32::from_rgba_unmultiplied(0, 212, 255, 95),
                                ),
                                egui::StrokeKind::Inside,
                            );

                            ui.add_space(6.0);
                            let hud = self.games[self.active_game_idx].hud_summary();
                            ui.columns(3, |cols| {
                                mini_stat_tile(
                                    &mut cols[0],
                                    "SCORE",
                                    &hud.score.to_string(),
                                    UI_ACCENT_CYAN,
                                );
                                mini_stat_tile(
                                    &mut cols[1],
                                    "COMBO",
                                    &format!("x{}", hud.combo.max(1)),
                                    UI_ACCENT_AMBER,
                                );
                                mini_stat_tile(
                                    &mut cols[2],
                                    "ENTITIES",
                                    &hud.active_entities.to_string(),
                                    UI_ACCENT_GREEN,
                                );
                            });

                            ui.add_space(6.0);
                            let mon_label = self
                                .monitors
                                .get(self.preset.projector_monitor_index)
                                .map(|m| truncate_label(&m.label, 30))
                                .unwrap_or_else(|| "Primary".into());
                            egui::ComboBox::from_id_salt("monitor_combo")
                                .selected_text(mon_label)
                                .width(ui.available_width())
                                .show_ui(ui, |ui| {
                                    for m in &self.monitors {
                                        ui.selectable_value(
                                            &mut self.preset.projector_monitor_index,
                                            m.index,
                                            &m.label,
                                        );
                                    }
                                });
                            ui.add_space(3.0);
                            ui.checkbox(
                                &mut self.projector_fullscreen,
                                "Borderless Fullscreen (F11)",
                            );
                        });

                        ui.add_space(8.0);

                        // Card 3: Depth Camera & Profile Preset
                        card_container_compact(ui, |ui| {
                            section_eyebrow(ui, "CAMERA & PRESET");
                            ui.add_space(5.0);

                            let dash_cams = self.cameras.clone();
                            let dash_cam_id = self.preset.camera_id.clone();
                            let cam_sel = truncate_label(self.camera.descriptor().name.as_str(), 28);
                            egui::ComboBox::from_id_salt("dash_cam_combo")
                                .selected_text(cam_sel)
                                .width(ui.available_width())
                                .show_ui(ui, |ui| {
                                    for c in &dash_cams {
                                        let tag = match c.driver_kind {
                                            DriverKind::Orbbec => "[HW] ",
                                            DriverKind::Recorded => "[CLIP] ",
                                            DriverKind::Mock => "[SIM] ",
                                        };
                                        if ui
                                            .selectable_label(
                                                c.id == dash_cam_id,
                                                format!("{tag}{}", c.name),
                                            )
                                            .clicked()
                                        {
                                            self.switch_camera(&c.id);
                                        }
                                    }
                                });
                            ui.add_space(4.0);
                            if ui
                                .add_sized(
                                    [ui.available_width(), 26.0],
                                    secondary_button("Refresh USB Cameras"),
                                )
                                .clicked()
                            {
                                self.refresh_cameras();
                            }

                            if self.camera.needs_admin_usb_permission() {
                                ui.add_space(4.0);
                                let waiting = self.admin_relaunch_rx.is_some();
                                let label = if waiting {
                                    "Waiting for macOS Prompt..."
                                } else {
                                    "Approve Camera Access (Admin)"
                                };
                                if ui
                                    .add_enabled(
                                        !waiting,
                                        primary_cta_button(label, UI_ACCENT_CYAN)
                                            .min_size(Vec2::new(ui.available_width(), 28.0)),
                                    )
                                    .clicked()
                                {
                                    self.request_macos_admin_relaunch();
                                }
                            }

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Preset").size(11.5).color(UI_TEXT_MUTED),
                                );
                                let preset_sel = truncate_label(&self.preset.name, 22);
                                egui::ComboBox::from_id_salt("preset_combo")
                                    .selected_text(preset_sel)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        let names = self.preset_names.clone();
                                        for name in names {
                                            if ui
                                                .selectable_label(self.preset.name == name, &name)
                                                .clicked()
                                            {
                                                if let Ok(loaded) = self.store.load_preset(&name) {
                                                    self.vision
                                                        .set_config(loaded.vision_config.clone());
                                                    self.vision
                                                        .set_homography(loaded.homography.clone());
                                                    self.vision
                                                        .set_surface_plane(loaded.surface_plane);
                                                    self.preset = loaded;
                                                }
                                            }
                                        }
                                    });
                            });
                        });
                    });
            });

        // Right Panel: 3D Vision Tuning, Top 5 High Scores, Shortcuts.
        egui::SidePanel::right("right_vision_panel")
            .resizable(false)
            .exact_width(282.0)
            .frame(side_frame)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Card 1: 3D Vision Tuning
                        card_container(ui, |ui| {
                            section_eyebrow(ui, "3D VISION TUNING");
                            ui.add_space(8.0);

                            let mut cfg = self.vision.config().clone();
                            let mut changed = false;

                            changed |= labeled_slider_f32(
                                ui,
                                "Min Surface Height",
                                &mut cfg.min_height_mm,
                                15.0..=200.0,
                                "mm",
                            );
                            ui.add_space(6.0);
                            changed |= labeled_slider_f32(
                                ui,
                                "Max Surface Height",
                                &mut cfg.max_height_mm,
                                180.0..=2000.0,
                                "mm",
                            );
                            ui.add_space(6.0);
                            changed |= labeled_slider_f32(
                                ui,
                                "Min Object Area",
                                &mut cfg.min_blob_area_cm2,
                                10.0..=300.0,
                                "cm²",
                            );
                            ui.add_space(6.0);
                            changed |= labeled_slider_u64(
                                ui,
                                "Hit Debounce",
                                &mut cfg.debounce_ms,
                                40..=500,
                                "ms",
                            );

                            if changed {
                                self.vision.set_config(cfg.clone());
                                self.preset.vision_config = cfg;
                            }

                            ui.add_space(10.0);
                            if ui
                                .add_sized(
                                    [ui.available_width(), 30.0],
                                    tinted_action_button(
                                        "Recapture 3D Background",
                                        UI_ACCENT_CYAN,
                                    ),
                                )
                                .clicked()
                            {
                                self.countdown_started = Some(Instant::now());
                                self.baseline_accum.clear();
                                self.baseline_done = false;
                            }
                            ui.add_space(5.0);
                            if ui
                                .add_sized(
                                    [ui.available_width(), 30.0],
                                    tinted_action_button("Save Preset", UI_ACCENT_GREEN),
                                )
                                .clicked()
                            {
                                match self.store.save_preset(&self.preset) {
                                    Ok(p) => {
                                        self.preset_names = self.store.list_presets();
                                        self.banner_message = Some((
                                            format!("Saved preset atomically to {}", p.display()),
                                            false,
                                        ));
                                    }
                                    Err(e) => {
                                        self.banner_message =
                                            Some((format!("Save failed: {e}"), true));
                                    }
                                }
                            }
                        });

                        ui.add_space(10.0);

                        // Card 2: Top 5 High Scores
                        card_container(ui, |ui| {
                            section_eyebrow(ui, "TOP 5 HIGH SCORES");
                            ui.add_space(6.0);
                            let gid = self.games[self.active_game_idx].id();
                            let scores = self.preset.high_scores_for(gid);
                            if scores.is_empty() {
                                egui::Frame::NONE
                                    .fill(UI_BG_TILE)
                                    .corner_radius(CornerRadius::same(7))
                                    .inner_margin(Margin::symmetric(10, 10))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("No completed rounds yet — pop targets to set a record!")
                                                .size(12.0)
                                                .color(UI_TEXT_MUTED),
                                        );
                                    });
                            } else {
                                for (i, &s) in scores.iter().enumerate() {
                                    let rank_col = match i {
                                        0 => Color32::from_rgb(255, 215, 70),
                                        1 => Color32::from_rgb(203, 213, 225),
                                        2 => Color32::from_rgb(217, 138, 76),
                                        _ => UI_TEXT_MUTED,
                                    };
                                    egui::Frame::NONE
                                        .fill(UI_BG_TILE)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(9, 5))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!("#{}", i + 1))
                                                        .strong()
                                                        .color(rank_col),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(format!("{s} pts"))
                                                                .strong()
                                                                .color(UI_TEXT_PRIMARY),
                                                        );
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                        });

                        ui.add_space(10.0);

                        // Card 3: Quick Controls
                        card_container(ui, |ui| {
                            section_eyebrow(ui, "SHORTCUTS");
                            ui.add_space(6.0);
                            shortcut_row(ui, "Space / B", "Blank Projector");
                            ui.add_space(4.0);
                            shortcut_row(ui, "F11", "Toggle Fullscreen");
                        });
                    });
            });

        // Center Panel: Studio Live Depth Monitor + Bottom Telemetry Strip.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(UI_BG_CANVAS)
                    .inner_margin(Margin::symmetric(4, 10)),
            )
            .show(ctx, |ui| {
                card_container(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Live Depth & 3D Interaction Monitor")
                                .size(15.5)
                                .strong()
                                .color(UI_TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.vision.homography().is_some() {
                                pill_badge(
                                    ui,
                                    "ROI CALIBRATED",
                                    UI_ACCENT_CYAN,
                                    Color32::from_rgb(10, 38, 52),
                                );
                            } else {
                                pill_badge(
                                    ui,
                                    "UNCALIBRATED",
                                    UI_ACCENT_AMBER,
                                    Color32::from_rgb(48, 36, 16),
                                );
                            }
                        });
                    });
                    ui.add_space(8.0);

                    self.render_camera_preview(ui, false);

                    ui.add_space(10.0);
                    // Live 4-tile Pipeline Telemetry Strip right below the monitor!
                    let valid_pct = self.last_interaction.valid_pixel_ratio * 100.0;
                    let valid_col = if valid_pct >= 85.0 {
                        UI_ACCENT_GREEN
                    } else if valid_pct >= 60.0 {
                        UI_ACCENT_AMBER
                    } else {
                        UI_ACCENT_RED
                    };
                    let (tilt_str, inlier_str) = if let Some(plane) = self.vision.surface_plane() {
                        (
                            format!("{:.1}°", plane.tilt_angle_deg()),
                            format!("{:.1}%", plane.inlier_ratio() * 100.0),
                        )
                    } else {
                        ("—".into(), "—".into())
                    };
                    let activity_str = format!(
                        "{} tracked  ·  {} hits",
                        self.last_interaction.presences.len(),
                        self.last_interaction.hits.len()
                    );

                    ui.columns(4, |cols| {
                        mini_stat_tile(
                            &mut cols[0],
                            "VALID ROI PIXELS",
                            &format!("{valid_pct:.1}%"),
                            valid_col,
                        );
                        mini_stat_tile(
                            &mut cols[1],
                            "3D SURFACE TILT",
                            &tilt_str,
                            UI_ACCENT_CYAN,
                        );
                        mini_stat_tile(
                            &mut cols[2],
                            "PLANE INLIERS",
                            &inlier_str,
                            UI_ACCENT_GREEN,
                        );
                        mini_stat_tile(
                            &mut cols[3],
                            "LIVE INTERACTIONS",
                            &activity_str,
                            UI_TEXT_PRIMARY,
                        );
                    });
                });
            });
    }

    fn render_wizard(&mut self, ctx: &egui::Context, step: WizardStep) {
        // Always pin the Back / Next navigation bar cleanly at the bottom of the window so
        // it can never be pushed off-screen horizontally or vertically on any step.
        let nav_frame = egui::Frame::NONE
            .fill(UI_BG_TOPBAR)
            .inner_margin(Margin::symmetric(20, 11))
            .stroke(Stroke::new(1.0_f32, UI_BORDER_SUBTLE));

        egui::TopBottomPanel::bottom("wizard_nav_footer")
            .frame(nav_frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if step != WizardStep::Step1ModeDisplay
                        && ui
                            .add_sized([110.0, 34.0], secondary_button("< Back"))
                            .clicked()
                    {
                        self.app_mode = AppMode::Wizard(match step {
                            WizardStep::Step2CameraAim => WizardStep::Step1ModeDisplay,
                            WizardStep::Step3BaselineCapture => WizardStep::Step2CameraAim,
                            WizardStep::Step4CornerCalib => WizardStep::Step3BaselineCapture,
                            WizardStep::Step5AlignmentSave => WizardStep::Step4CornerCalib,
                            WizardStep::Step1ModeDisplay => WizardStep::Step1ModeDisplay,
                        });
                    } else if step == WizardStep::Step1ModeDisplay {
                        ui.label(
                            RichText::new("Step 1 of 5 · Choose wall or floor mode, then continue")
                                .size(12.0)
                                .color(UI_TEXT_MUTED),
                        );
                    }

                    let can_next = match step {
                        WizardStep::Step4CornerCalib => self.vision.homography().is_some(),
                        _ => true,
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if step == WizardStep::Step5AlignmentSave {
                            if ui
                                .add_sized(
                                    [200.0, 34.0],
                                    primary_cta_button("Save & Launch Games >", UI_ACCENT_GREEN),
                                )
                                .clicked()
                            {
                                if let Some(ref handle) = self.mock_handle {
                                    handle.set_flash_pattern(MockFlashPattern::Black);
                                }
                                match self.store.save_preset(&self.preset) {
                                    Ok(_) => {
                                        self.preset_names = self.store.list_presets();
                                        self.app_mode = AppMode::Dashboard;
                                        self.banner_message =
                                            Some(("Calibration preset saved!".into(), false));
                                    }
                                    Err(e) => {
                                        self.banner_message =
                                            Some((format!("Preset save error: {e}"), true));
                                    }
                                }
                            }
                        } else {
                            if ui
                                .add_enabled(
                                    can_next,
                                    primary_cta_button("Next >", UI_ACCENT_CYAN)
                                        .min_size(Vec2::new(130.0, 34.0)),
                                )
                                .clicked()
                            {
                                self.app_mode = AppMode::Wizard(match step {
                                    WizardStep::Step1ModeDisplay => WizardStep::Step2CameraAim,
                                    WizardStep::Step2CameraAim => WizardStep::Step3BaselineCapture,
                                    WizardStep::Step3BaselineCapture => WizardStep::Step4CornerCalib,
                                    WizardStep::Step4CornerCalib => WizardStep::Step5AlignmentSave,
                                    WizardStep::Step5AlignmentSave => {
                                        WizardStep::Step5AlignmentSave
                                    }
                                });
                            }
                            if !can_next {
                                ui.label(
                                    RichText::new("Lock all 4 corners to continue")
                                        .size(12.0)
                                        .color(UI_ACCENT_AMBER),
                                );
                            }
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(UI_BG_CANVAS)
                    .inner_margin(Margin::symmetric(20, 14)),
            )
            .show(ctx, |ui| {
                // Header + Visual 5-Step Progress Stepper
                card_container(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Guided Setup Wizard")
                                .size(17.0)
                                .strong()
                                .color(UI_TEXT_PRIMARY),
                        );
                        pill_badge(
                            ui,
                            &format!("STEP {} OF 5", step as u8),
                            UI_ACCENT_CYAN,
                            Color32::from_rgb(10, 38, 52),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.preset_names.is_empty()
                                && ui.add(secondary_button("Skip with Saved Preset")).clicked()
                            {
                                self.app_mode = AppMode::Dashboard;
                            }
                        });
                    });
                    ui.add_space(10.0);
                    if let Some(clicked_step) = render_wizard_stepper(ui, step as usize) {
                        let target = match clicked_step {
                            1 => Some(WizardStep::Step1ModeDisplay),
                            2 => Some(WizardStep::Step2CameraAim),
                            3 => Some(WizardStep::Step3BaselineCapture),
                            4 => Some(WizardStep::Step4CornerCalib),
                            5 if self.vision.homography().is_some() => {
                                Some(WizardStep::Step5AlignmentSave)
                            }
                            _ => None,
                        };
                        if let Some(t) = target {
                            self.app_mode = AppMode::Wizard(t);
                        }
                    }
                });

                ui.add_space(12.0);

                // Main Step Card
                card_container(ui, |ui| match step {
                    WizardStep::Step1ModeDisplay => {
                        section_eyebrow(ui, "STEP 1 · MODE & PROJECTOR DISPLAY");
                        ui.add_space(10.0);
                        let is_wall = self.preset.profile == SurfaceProfile::Wall;
                        ui.columns(2, |cols| {
                            if game_picker_card(
                                &mut cols[0],
                                "Wall Mode",
                                "Fast-paced foam ball throws & hand slaps",
                                "WALL",
                                UI_ACCENT_CYAN,
                                is_wall,
                            ) {
                                self.switch_profile(SurfaceProfile::Wall);
                            }
                            if game_picker_card(
                                &mut cols[1],
                                "Floor Mode",
                                "Multi-player walking, stomping & jumping",
                                "FLOOR",
                                Color32::from_rgb(186, 162, 255),
                                !is_wall,
                            ) {
                                self.switch_profile(SurfaceProfile::Floor);
                            }
                        });
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Preset Name:").color(UI_TEXT_SECONDARY));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.preset.name)
                                    .desired_width(240.0),
                            );
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Target Projector Display:")
                                    .color(UI_TEXT_SECONDARY),
                            );
                            egui::ComboBox::from_id_salt("wiz_monitor")
                                .selected_text(
                                    self.monitors
                                        .get(self.preset.projector_monitor_index)
                                        .map(|m| m.label.as_str())
                                        .unwrap_or("Primary"),
                                )
                                .show_ui(ui, |ui| {
                                    for m in &self.monitors {
                                        ui.selectable_value(
                                            &mut self.preset.projector_monitor_index,
                                            m.index,
                                            &m.label,
                                        );
                                    }
                                });
                        });
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("Confirm the bright cyan border frame fills your projection surface on the Projector Window.")
                                .color(UI_TEXT_MUTED),
                        );
                    }
                    WizardStep::Step2CameraAim => {
                        section_eyebrow(ui, "STEP 2 · CAMERA SELECTION & AIMING");
                        ui.add_space(8.0);
                        let cams = self.cameras.clone();
                        let current_id = self.preset.camera_id.clone();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Depth Camera:").color(UI_TEXT_SECONDARY));
                            egui::ComboBox::from_id_salt("wiz_cam")
                                .selected_text(self.camera.descriptor().name.as_str())
                                .show_ui(ui, |ui| {
                                    for c in &cams {
                                        let tag = match c.driver_kind {
                                            DriverKind::Orbbec => "[HW] ",
                                            DriverKind::Recorded => "[CLIP] ",
                                            DriverKind::Mock => "[SIM] ",
                                        };
                                        if ui
                                            .selectable_label(
                                                c.id == current_id,
                                                format!("{tag}{}", c.name),
                                            )
                                            .clicked()
                                        {
                                            self.switch_camera(&c.id);
                                        }
                                    }
                                });
                            if ui.add(secondary_button("Refresh")).clicked() {
                                self.refresh_cameras();
                            }
                            pill_badge(
                                ui,
                                &format!(
                                    "Valid {:.1}%  ·  {:.0} FPS",
                                    self.last_interaction.valid_pixel_ratio * 100.0,
                                    self.measured_fps
                                ),
                                UI_ACCENT_GREEN,
                                UI_BG_TILE,
                            );
                        });
                        if self.camera.needs_admin_usb_permission() {
                            ui.add_space(8.0);
                            egui::Frame::NONE
                                .fill(Color32::from_rgb(44, 32, 14))
                                .stroke(Stroke::new(1.2_f32, UI_ACCENT_AMBER))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("macOS USB Depth Camera Access Needed")
                                            .strong()
                                            .color(Color32::from_rgb(255, 215, 100)),
                                    );
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new("macOS's built-in camera service locks raw USB depth streams, so this permission never appears in System Settings -> Privacy & Security -> Camera. Click below to approve via macOS Touch ID / password:")
                                            .color(UI_TEXT_SECONDARY),
                                    );
                                    ui.add_space(6.0);
                                    let waiting = self.admin_relaunch_rx.is_some();
                                    let label = if waiting {
                                        "Waiting for macOS Prompt..."
                                    } else {
                                        "Approve Camera Access (Admin Prompt)"
                                    };
                                    if ui
                                        .add_enabled(
                                            !waiting,
                                            primary_cta_button(label, UI_ACCENT_CYAN),
                                        )
                                        .clicked()
                                    {
                                        self.request_macos_admin_relaunch();
                                    }
                                });
                        }
                        ui.add_space(8.0);
                        self.render_camera_preview(ui, false);
                    }
                    WizardStep::Step3BaselineCapture => {
                        section_eyebrow(ui, "STEP 3 · CLEAR SURFACE & 3D BASELINE CAPTURE");
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Step completely clear of the projection surface, then start the 3-second countdown to average 30 depth frames and fit the 3D surface plane.")
                                .color(UI_TEXT_SECONDARY),
                        );
                        ui.add_space(12.0);
                        if ui
                            .add(primary_cta_button(
                                "Start 3-Second 3D Baseline Capture",
                                UI_ACCENT_CYAN,
                            ))
                            .clicked()
                        {
                            self.countdown_started = Some(Instant::now());
                            self.baseline_accum.clear();
                            self.baseline_done = false;
                            self.audio
                                .play(arcade_core::SynthCue::CountdownBeep { final_go: false });
                        }
                        ui.add_space(10.0);
                        if let Some(started) = self.countdown_started {
                            let elapsed = started.elapsed().as_secs_f32();
                            if elapsed < 3.0 {
                                pill_badge(
                                    ui,
                                    &format!("Step clear… capturing in {:.1}s", 3.0 - elapsed),
                                    UI_ACCENT_AMBER,
                                    Color32::from_rgb(48, 36, 16),
                                );
                            } else {
                                pill_badge(
                                    ui,
                                    &format!(
                                        "Averaging 3D frames ({}/30)…",
                                        self.baseline_accum.len()
                                    ),
                                    UI_ACCENT_CYAN,
                                    Color32::from_rgb(10, 38, 52),
                                );
                            }
                        } else if self.baseline_done {
                            pill_badge(
                                ui,
                                &format!(
                                    "Baseline captured! Tilt: {:.1}°  ·  Valid coverage: {:.1}%",
                                    self.baseline_tilt_deg, self.baseline_valid_pct
                                ),
                                UI_ACCENT_GREEN,
                                Color32::from_rgb(14, 42, 34),
                            );
                        }
                    }
                    WizardStep::Step4CornerCalib => {
                        section_eyebrow(ui, "STEP 4 · 4-POINT SURFACE CALIBRATION");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(segment_tab(
                                    "Method A: 1-Click Auto-Flash",
                                    self.calib_method == CalibMethod::AutoFlash,
                                ))
                                .clicked()
                            {
                                self.calib_method = CalibMethod::AutoFlash;
                            }
                            if ui
                                .add(segment_tab(
                                    "Method B: Click 4 Crosshairs on RGB",
                                    self.calib_method == CalibMethod::ClickRgb,
                                ))
                                .clicked()
                            {
                                self.calib_method = CalibMethod::ClickRgb;
                                self.preview_feed = PreviewFeed::ColorRgb;
                                if let Some(ref handle) = self.mock_handle {
                                    handle.set_flash_pattern(MockFlashPattern::FourCorners);
                                }
                            }
                            if ui
                                .add(segment_tab(
                                    "Method C: Physical Hand/Ball Hold (1.0s)",
                                    self.calib_method == CalibMethod::PhysicalHold,
                                ))
                                .clicked()
                            {
                                self.calib_method = CalibMethod::PhysicalHold;
                            }
                        });
                        ui.add_space(8.0);
                        match self.calib_method {
                            CalibMethod::AutoFlash => {
                                if ui
                                    .add(primary_cta_button(
                                        "Run 1-Click Auto-Calibrate (~1.2s)",
                                        UI_ACCENT_CYAN,
                                    ))
                                    .clicked()
                                {
                                    self.camera.set_color_enabled(true);
                                    self.manual_corners_px.clear();
                                    self.auto_flash = AutoFlashState::CapturingBaseline {
                                        started: Instant::now(),
                                    };
                                }
                            }
                            CalibMethod::ClickRgb => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Click the 4 projected crosshairs (#1 TL -> #2 TR -> #3 BR -> #4 BL) on the RGB feed below.")
                                            .color(UI_TEXT_SECONDARY),
                                    );
                                    if ui.add(secondary_button("Clear Corners")).clicked() {
                                        self.manual_corners_px.clear();
                                    }
                                });
                            }
                            CalibMethod::PhysicalHold => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Hold a hand or foam ball over each pulsing projected crosshair for 1.0s to auto-lock corners 1 -> 4.")
                                            .color(UI_TEXT_SECONDARY),
                                    );
                                    if ui.add(secondary_button("Reset Hold")).clicked() {
                                        self.manual_corners_px.clear();
                                        self.hold_started = None;
                                    }
                                });
                            }
                        }
                        ui.add_space(8.0);
                        self.render_camera_preview(ui, self.calib_method == CalibMethod::ClickRgb);
                    }
                    WizardStep::Step5AlignmentSave => {
                        section_eyebrow(ui, "STEP 5 · LIVE ALIGNMENT TEST & SAVE");
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Throw a foam ball or walk onto the projected alignment grid to verify pinpoint mapping, then save your preset.")
                                .color(UI_TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        self.render_camera_preview(ui, false);
                    }
                });
            });
    }

    fn render_projector_viewport(&mut self, ctx: &egui::Context) {
        // Skip spawning secondary OS window during single-window --screenshot capture so the check stays clean and non-intrusive.
        if self.cli.screenshot_png.is_some() {
            return;
        }

        let mon = self
            .monitors
            .get(self.preset.projector_monitor_index)
            .cloned()
            .unwrap_or_else(|| self.monitors[0].clone());

        let mut builder = ViewportBuilder::default()
            .with_title("Depth Arcade — Projector Output")
            .with_inner_size(if self.projector_fullscreen {
                mon.size
            } else {
                [960.0, 540.0]
            });

        // macOS-safe multi-monitor borderless positioning (never native exclusive-Space fullscreen).
        if self.projector_fullscreen {
            builder = builder
                .with_decorations(false)
                .with_position(mon.origin);
        }

        let blank = self.blank_projector;
        let canvas = self.last_canvas.clone();
        let projector_paint_nanos = self.projector_paint_nanos.clone();
        let projector_paint_count = self.projector_paint_count.clone();
        let root_ctx = ctx.clone();

        ctx.show_viewport_deferred(
            ViewportId::from_hash_of("projector_output_viewport"),
            builder,
            move |pctx, class| {
                if matches!(class, ViewportClass::Embedded) {
                    return;
                }
                let paint_started = Instant::now();
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(pctx, |ui| {
                        let rect = ui.max_rect();
                        let painter = ui.painter_at(rect);
                        if blank {
                            painter.rect_filled(rect, 0.0, Color32::BLACK);
                        } else {
                            paint_game_canvas(&painter, rect, &canvas);
                        }
                    });
                if let Some(total_nanos) = &projector_paint_nanos {
                        total_nanos
                            .fetch_add(paint_started.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                if let Some(count) = &projector_paint_count {
                    count.fetch_add(1, Ordering::Relaxed);
                }
                root_ctx.request_repaint();
                pctx.request_repaint_after(Duration::from_millis(16));
            },
        );
    }
}

impl eframe::App for ArcadeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let update_started = Instant::now();
        let phase_started = Instant::now();
        self.tick_engine(ctx);
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.engine_time += phase_started.elapsed();
        }

        let phase_started = Instant::now();
        self.render_top_bar(ctx);
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.top_bar_time += phase_started.elapsed();
        }

        let phase_started = Instant::now();
        match self.app_mode {
            AppMode::Wizard(step) => self.render_wizard(ctx, step),
            AppMode::Dashboard => self.render_dashboard(ctx),
        }
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.content_time += phase_started.elapsed();
        }

        let phase_started = Instant::now();
        self.render_projector_viewport(ctx);
        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.projector_schedule_time += phase_started.elapsed();
        }

        // Keep rendering continuously at 60 FPS even while unfocused (required for --screenshot & live camera!).
        ctx.request_repaint();

        if let Some(diagnostics) = &mut self.performance_diagnostics {
            diagnostics.update_time += update_started.elapsed();
        }
        self.report_performance_diagnostics();
    }
}

fn open_camera(
    registry: &DepthDriverRegistry,
    device_id: &str,
    mock_mode: MockSurfaceMode,
) -> Result<(Box<dyn DepthSource>, Option<MockSimHandle>), String> {
    if device_id.starts_with("mock-") {
        let mode = if device_id.contains("floor") {
            MockSurfaceMode::Floor
        } else {
            mock_mode
        };
        let (src, handle) = DepthDriverRegistry::open_mock_with_handle(mode);
        return Ok((src, Some(handle)));
    }
    registry
        .open(device_id)
        .map(|src| (src, None))
        .map_err(|e| e.to_string())
}

fn probe_connected_cameras() {
    println!("=== Orbbec Runtime Status ===");
    match orbbec_runtime_status() {
        Ok(msg) => println!("OK: {msg}"),
        Err(e) => println!("NOT LOADED: {e}"),
    }

    let reg = DepthDriverRegistry::with_builtin_drivers();
    let cams = reg.discover();
    println!("=== Discovered Cameras ({}) ===", cams.len());
    for c in &cams {
        println!("  - [{:?}] id={}  name={}", c.driver_kind, c.id, c.name);
    }

    if let Some(hw) = cams.iter().find(|c| c.driver_kind == DriverKind::Orbbec) {
        println!("=== Streaming Probe: {} ===", hw.name);
        match reg.open(&hw.id) {
            Ok(mut cam) => {
                if let Err(e) = cam.start(StreamConfig::default()) {
                    println!("Start failed: {e}");
                    return;
                }
                let start = Instant::now();
                let mut depth_count = 0u32;
                let mut color_count = 0u32;
                let mut printed_depth = false;
                let mut printed_color = false;
                while start.elapsed().as_secs_f32() < 3.0 {
                    if let Some(df) = cam.try_next_depth_frame() {
                        depth_count += 1;
                        if !printed_depth {
                            let valid = df.data_mm.iter().filter(|&&v| v > 0).count();
                            let min_mm = df.data_mm.iter().copied().filter(|&v| v > 0).min().unwrap_or(0);
                            let max_mm = df.data_mm.iter().copied().max().unwrap_or(0);
                            println!(
                                "  First DepthFrame: {}x{}, valid={}/{} ({:.1}%), range={}..{}mm, intrinsics=fx:{:.1} fy:{:.1} cx:{:.1} cy:{:.1}",
                                df.width,
                                df.height,
                                valid,
                                df.data_mm.len(),
                                valid as f32 * 100.0 / df.data_mm.len().max(1) as f32,
                                min_mm,
                                max_mm,
                                df.intrinsics.fx,
                                df.intrinsics.fy,
                                df.intrinsics.cx,
                                df.intrinsics.cy
                            );
                            printed_depth = true;
                        }
                    }
                    if let Some(cf) = cam.try_next_color_frame() {
                        color_count += 1;
                        if !printed_color {
                            println!(
                                "  First ColorFrame: {}x{}, rgb8_bytes={}",
                                cf.width,
                                cf.height,
                                cf.rgb8.len()
                            );
                            printed_color = true;
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let state = cam.connection_state();
                let last_err = cam.last_error();
                cam.stop();
                println!(
                    "  Probe summary (3.0s): state={state:?}, depth_frames={depth_count}, color_frames={color_count}"
                );
                if let Some(err) = last_err {
                    println!("  Camera Notice: {err}");
                }
            }
            Err(e) => println!("Open failed: {e}"),
        }
    }
}

// =============================================================================
// Studio Dark Design System Helpers
// =============================================================================
const UI_BG_CANVAS: Color32 = Color32::from_rgb(8, 12, 21);
const UI_BG_TOPBAR: Color32 = Color32::from_rgb(13, 19, 33);
const UI_BG_CARD: Color32 = Color32::from_rgb(17, 25, 42);
const UI_BG_TILE: Color32 = Color32::from_rgb(11, 17, 30);
const UI_BORDER_SUBTLE: Color32 = Color32::from_rgb(28, 42, 68);
const UI_BORDER_CARD: Color32 = Color32::from_rgb(38, 56, 88);
const UI_ACCENT_CYAN: Color32 = Color32::from_rgb(0, 212, 255);
const UI_ACCENT_GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const UI_ACCENT_AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const UI_ACCENT_RED: Color32 = Color32::from_rgb(248, 113, 113);
const UI_TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const UI_TEXT_SECONDARY: Color32 = Color32::from_rgb(196, 210, 232);
const UI_TEXT_MUTED: Color32 = Color32::from_rgb(132, 152, 186);
const UI_TEXT_DIM: Color32 = Color32::from_rgb(94, 112, 144);

fn card_container(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(UI_BG_CARD)
        .stroke(Stroke::new(1.0_f32, UI_BORDER_CARD))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn card_container_compact(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(UI_BG_CARD)
        .stroke(Stroke::new(1.0_f32, UI_BORDER_CARD))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn section_eyebrow(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(10.5)
            .strong()
            .color(UI_TEXT_MUTED),
    );
}

fn pill_badge(ui: &mut egui::Ui, text: &str, text_col: Color32, fill: Color32) {
    egui::Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(text_col.r(), text_col.g(), text_col.b(), 65),
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(text_col));
        });
}

fn primary_cta_button(label: &str, accent: Color32) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(label)
            .size(12.5)
            .strong()
            .color(Color32::from_rgb(7, 14, 24)),
    )
    .fill(accent)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(7))
}

fn secondary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(12.0).color(UI_TEXT_PRIMARY))
        .fill(Color32::from_rgb(24, 35, 58))
        .stroke(Stroke::new(1.0_f32, UI_BORDER_CARD))
        .corner_radius(CornerRadius::same(7))
}

fn tinted_action_button(label: &str, accent: Color32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(12.5).strong().color(accent))
        .fill(Color32::from_rgba_unmultiplied(
            accent.r(),
            accent.g(),
            accent.b(),
            26,
        ))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110),
        ))
        .corner_radius(CornerRadius::same(7))
}

fn segment_tab(label: &str, active: bool) -> egui::Button<'_> {
    if active {
        egui::Button::new(
            RichText::new(label)
                .size(12.0)
                .strong()
                .color(Color32::from_rgb(7, 14, 24)),
        )
        .fill(UI_ACCENT_CYAN)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
    } else {
        egui::Button::new(RichText::new(label).size(12.0).color(UI_TEXT_MUTED))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(6))
    }
}

fn game_picker_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    mode_tag: &str,
    tag_col: Color32,
    selected: bool,
) -> bool {
    let fill = if selected {
        Color32::from_rgb(16, 36, 58)
    } else {
        UI_BG_TILE
    };
    let border = if selected {
        Stroke::new(1.4_f32, tag_col)
    } else {
        Stroke::new(1.0_f32, UI_BORDER_SUBTLE)
    };
    let resp = egui::Frame::NONE
        .fill(fill)
        .stroke(border)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .size(13.0)
                        .strong()
                        .color(if selected {
                            UI_TEXT_PRIMARY
                        } else {
                            UI_TEXT_SECONDARY
                        }),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let pill_bg = Color32::from_rgb(
                        (tag_col.r() as u16 / 7) as u8,
                        (tag_col.g() as u16 / 6 + 6) as u8,
                        (tag_col.b() as u16 / 5 + 10) as u8,
                    );
                    pill_badge(ui, mode_tag, tag_col, pill_bg);
                });
            });
            ui.label(RichText::new(subtitle).size(11.0).color(UI_TEXT_MUTED));
        })
        .response;
    resp.interact(Sense::click()).clicked()
}

fn mini_stat_tile(ui: &mut egui::Ui, label: &str, value: &str, val_col: Color32) {
    egui::Frame::NONE
        .fill(UI_BG_TILE)
        .stroke(Stroke::new(1.0_f32, UI_BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(label).size(9.5).strong().color(UI_TEXT_DIM));
            ui.label(RichText::new(value).size(14.5).strong().color(val_col));
        });
}

fn labeled_slider_f32(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: &str,
) -> bool {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(UI_TEXT_SECONDARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{:.0} {unit}", *value))
                    .size(12.0)
                    .strong()
                    .color(UI_ACCENT_CYAN),
            );
        });
    });
    let mut changed = false;
    ui.scope(|ui| {
        ui.style_mut().spacing.slider_width = (ui.available_width() - 6.0).max(120.0);
        changed = ui
            .add(egui::Slider::new(value, range).show_value(false))
            .changed();
    });
    changed
}

fn labeled_slider_u64(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut u64,
    range: std::ops::RangeInclusive<u64>,
    unit: &str,
) -> bool {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(UI_TEXT_SECONDARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{} {unit}", *value))
                    .size(12.0)
                    .strong()
                    .color(UI_ACCENT_CYAN),
            );
        });
    });
    let mut changed = false;
    ui.scope(|ui| {
        ui.style_mut().spacing.slider_width = (ui.available_width() - 6.0).max(120.0);
        changed = ui
            .add(egui::Slider::new(value, range).show_value(false))
            .changed();
    });
    changed
}

fn shortcut_row(ui: &mut egui::Ui, key: &str, desc: &str) {
    ui.horizontal(|ui| {
        egui::Frame::NONE
            .fill(UI_BG_TILE)
            .stroke(Stroke::new(1.0_f32, UI_BORDER_CARD))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(Margin::symmetric(7, 2))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(key)
                        .size(11.0)
                        .strong()
                        .color(UI_TEXT_PRIMARY),
                );
            });
        ui.label(RichText::new(desc).size(12.0).color(UI_TEXT_MUTED));
    });
}

fn render_wizard_stepper(ui: &mut egui::Ui, active_step: usize) -> Option<usize> {
    let labels = ["Mode & Display", "Camera & Aim", "3D Baseline", "4-Point Calib", "Test & Save"];
    let mut clicked = None;
    ui.columns(5, |cols| {
        for (i, name) in labels.iter().enumerate() {
            let num = i + 1;
            let done = num < active_step;
            let active = num == active_step;
            let col = if done {
                UI_ACCENT_GREEN
            } else if active {
                UI_ACCENT_CYAN
            } else {
                UI_TEXT_DIM
            };
            let resp = egui::Frame::NONE
                .fill(if active {
                    Color32::from_rgb(12, 36, 54)
                } else {
                    UI_BG_TILE
                })
                .stroke(Stroke::new(
                    if active { 1.4_f32 } else { 1.0_f32 },
                    if active || done { col } else { UI_BORDER_SUBTLE },
                ))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 6))
                .show(&mut cols[i], |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let badge = if done {
                            format!("{num} (Done)")
                        } else {
                            num.to_string()
                        };
                        ui.label(RichText::new(badge).size(12.0).strong().color(col));
                        ui.label(
                            RichText::new(*name)
                                .size(11.5)
                                .strong()
                                .color(if active || done {
                                    UI_TEXT_PRIMARY
                                } else {
                                    UI_TEXT_MUTED
                                }),
                        );
                    });
                })
                .response;
            if resp.interact(Sense::click()).clicked() {
                clicked = Some(num);
            }
        }
    });
    clicked
}

fn apply_arcade_dark_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.slider_rail_height = 6.0;
    style.spacing.scroll = egui::style::ScrollStyle::floating();

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = UI_BG_CANVAS;
    visuals.window_fill = UI_BG_CARD;
    visuals.extreme_bg_color = UI_BG_TILE;
    visuals.faint_bg_color = Color32::from_rgb(15, 22, 38);
    visuals.override_text_color = Some(UI_TEXT_PRIMARY);

    visuals.widgets.noninteractive.bg_fill = UI_BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = UI_BG_TILE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER_SUBTLE);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(7);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(22, 33, 55);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(20, 30, 50);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER_CARD);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, UI_TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(30, 48, 82);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(28, 44, 74);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, UI_ACCENT_CYAN);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);

    visuals.widgets.active.bg_fill = UI_ACCENT_CYAN;
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0, 175, 220);
    visuals.widgets.active.bg_stroke = Stroke::new(1.4_f32, UI_ACCENT_CYAN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::from_rgb(7, 14, 24));
    visuals.widgets.active.corner_radius = CornerRadius::same(7);

    visuals.selection.bg_fill = Color32::from_rgb(0, 165, 215);
    visuals.selection.stroke = Stroke::new(1.2_f32, UI_ACCENT_CYAN);

    style.visuals = visuals;
    ctx.set_style(style);
}

#[cfg(target_os = "macos")]
fn stage_runtime_for_elevation(
    exe_path: &std::path::Path,
    config_dir: &std::path::Path,
    sdk_src_dir: Option<&std::path::Path>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    // Stage both the executable and OrbbecSDK runtime inside `~/Library/Application Support/...`
    // (which is NOT macOS TCC Documents-protected!) so the elevated process launched via osascript
    // never hits EPERM trying to load `libOrbbecSDK.dylib` from `~/Documents`.
    let stage_dir = config_dir.join("orbbec_sdk_runtime");
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Failed to create runtime staging directory: {e}"))?;

    let staged_exe = stage_dir.join("depth_arcade_elevated");
    let _ = std::fs::remove_file(&staged_exe);
    std::fs::copy(exe_path, &staged_exe)
        .map_err(|e| format!("Failed to stage executable for admin launch: {e}"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged_exe, std::fs::Permissions::from_mode(0o755));
    }

    let mut staged_sdk_lib = None;
    if let Some(src_dir) = sdk_src_dir {
        copy_dir_preserving_symlinks(src_dir, &stage_dir)
            .map_err(|e| format!("Failed to stage OrbbecSDK runtime libraries: {e}"))?;
        let dylib = stage_dir.join("libOrbbecSDK.dylib");
        if dylib.exists() {
            staged_sdk_lib = Some(dylib);
        }
    }

    Ok((staged_exe, staged_sdk_lib))
}

#[cfg(target_os = "macos")]
fn copy_dir_preserving_symlinks(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&src_path)?;
            let _ = std::fs::remove_file(&dst_path);
            std::os::unix::fs::symlink(target, &dst_path)?;
        } else if meta.is_dir() {
            copy_dir_preserving_symlinks(&src_path, &dst_path)?;
        } else if meta.is_file() {
            // Skip copying unchanged large dylibs if size matches to keep relaunch snappy.
            let same_size = std::fs::metadata(&dst_path)
                .map(|m| m.is_file() && m.len() == meta.len())
                .unwrap_or(false);
            if !same_size {
                let _ = std::fs::remove_file(&dst_path);
                std::fs::copy(&src_path, &dst_path)?;
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn launch_elevated_macos(
    exe_path: &std::path::Path,
    config_dir: &std::path::Path,
    sdk_src_dir: Option<&std::path::Path>,
    performance_diagnostics: bool,
) -> Result<(), String> {
    let (launch_exe, staged_sdk) = stage_runtime_for_elevation(exe_path, config_dir, sdk_src_dir)?;

    let shell_quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let applescript_escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");

    let exe_str = launch_exe.to_string_lossy();
    let cfg_str = config_dir.to_string_lossy();
    let sdk_flag = staged_sdk
        .as_ref()
        .map(|p| format!(" --sdk-lib {}", shell_quote(&p.to_string_lossy())))
        .unwrap_or_default();
    let shell_cmd = if performance_diagnostics {
        let log_path = config_dir.join("performance-diagnostics.log");
        format!(
            "RUST_LOG=info {} --config-dir {}{} --performance-diagnostics </dev/null >>{} 2>&1 &",
            shell_quote(&exe_str),
            shell_quote(&cfg_str),
            sdk_flag,
            shell_quote(&log_path.to_string_lossy())
        )
    } else {
        format!(
            "{} --config-dir {}{} </dev/null >/dev/null 2>&1 &",
            shell_quote(&exe_str),
            shell_quote(&cfg_str),
            sdk_flag
        )
    };
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        applescript_escape(&shell_cmd)
    );

    let output = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|e| format!("Failed to invoke macOS authorization prompt: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("User canceled") || stderr.contains("-128") {
            Err("macOS administrator prompt canceled. You can click Approve Camera Access again anytime or switch to the Simulated Camera.".into())
        } else if stderr.is_empty() {
            Err("macOS administrator authorization did not complete.".into())
        } else {
            Err(format!("macOS authorization failed: {stderr}"))
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn launch_elevated_macos(
    _exe_path: &std::path::Path,
    _config_dir: &std::path::Path,
    _sdk_src_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    Err("Admin relaunch prompt is only used on macOS.".into())
}
