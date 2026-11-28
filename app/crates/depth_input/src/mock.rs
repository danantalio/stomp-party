use crate::{
    CameraDescriptor, CameraIntrinsics, ColorFrame, ConnectionState, DepthError, DepthFrame,
    DepthSource, DriverKind, StreamConfig,
};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Physical orientation simulated by `MockDepthDriver`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MockSurfaceMode {
    Wall,
    Floor,
}

/// Fast-moving foam ball impact in Wall Mode.
#[derive(Clone, Copy, Debug)]
pub struct MockBallImpact {
    /// True projected surface coordinates in `[0.0..1.0, 0.0..1.0]`.
    pub pos_norm: [f32; 2],
    /// Physical sphere radius in mm (default ~75 mm for a 15 cm foam ball).
    pub radius_mm: f32,
    /// Perpendicular clearance of sphere front face off the wall plane (default ~60 mm).
    pub surface_clearance_mm: f32,
    /// Number of 60 FPS frames the ball remains in the impact zone (typically 1..=2).
    pub remaining_frames: u32,
}

/// Standing player cylinder/capsule in Floor Mode.
#[derive(Clone, Copy, Debug)]
pub struct MockFloorPlayer {
    pub id: u64,
    /// True ground foot contact position in normalized projector coordinates `[0.0..1.0]`.
    pub pos_norm: [f32; 2],
    /// Body height perpendicular to the floor plane (default 1100 mm).
    pub height_mm: f32,
    /// Horizontal torso/leg radius (default 180 mm).
    pub radius_mm: f32,
}

/// Synthetic projector output visible in the D2C `ColorFrame`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MockFlashPattern {
    /// Ambient room illumination only (projector blank/black).
    Black,
    /// High-contrast white calibration bullseye at a normalized projector position.
    Bullseye {
        pos_norm: [f32; 2],
        radius_norm: f32,
    },
    /// Four numbered calibration crosshairs visible for manual RGB corner picking.
    FourCorners,
}

#[derive(Clone, Debug)]
struct MockSimState {
    mode: MockSurfaceMode,
    balls: Vec<MockBallImpact>,
    players: Vec<MockFloorPlayer>,
    flash: MockFlashPattern,
    noise_enabled: bool,
    paced_60fps: bool,
    /// Optional artificial dark shadow rectangle in normalized coords (forces 0-value depth).
    shadow_patch: Option<[f32; 4]>,
}

/// Thread-safe handle allowing UI clicks or test harnesses to inject 3D events into `MockDepthDriver`.
#[derive(Clone, Debug)]
pub struct MockSimHandle {
    state: Arc<Mutex<MockSimState>>,
    geometry: SurfaceGeometry,
}

impl MockSimHandle {
    pub fn set_mode(&self, mode: MockSurfaceMode) {
        if let Ok(mut s) = self.state.lock() {
            s.mode = mode;
            s.balls.clear();
            s.players.clear();
        }
    }

    pub fn mode(&self) -> MockSurfaceMode {
        self.state
            .lock()
            .map(|s| s.mode)
            .unwrap_or(MockSurfaceMode::Wall)
    }

    pub fn set_paced(&self, paced: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.paced_60fps = paced;
        }
    }

    pub fn set_noise_enabled(&self, enabled: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.noise_enabled = enabled;
        }
    }

    pub fn set_flash_pattern(&self, flash: MockFlashPattern) {
        if let Ok(mut s) = self.state.lock() {
            s.flash = flash;
        }
    }

    pub fn set_shadow_patch(&self, rect_norm: Option<[f32; 4]>) {
        if let Ok(mut s) = self.state.lock() {
            s.shadow_patch = rect_norm;
        }
    }

    /// Inject a fast foam ball bounce (default 15 cm diameter, 60 mm off surface, 2 frames).
    pub fn trigger_ball_bounce(&self, pos_norm: [f32; 2]) {
        self.trigger_ball_bounce_custom(MockBallImpact {
            pos_norm,
            radius_mm: 75.0,
            surface_clearance_mm: 60.0,
            remaining_frames: 2,
        });
    }

    pub fn trigger_ball_bounce_custom(&self, impact: MockBallImpact) {
        if let Ok(mut s) = self.state.lock() {
            s.balls.push(impact);
        }
    }

    /// Set or update a standing player in Floor Mode.
    pub fn upsert_floor_player(&self, player: MockFloorPlayer) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(existing) = s.players.iter_mut().find(|p| p.id == player.id) {
                *existing = player;
            } else {
                s.players.push(player);
            }
        }
    }

    pub fn clear_floor_players(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.players.clear();
        }
    }

    /// Exact ground-truth camera pixel for any normalized projector coordinate `[0..1, 0..1]`.
    pub fn ground_truth_pixel(&self, norm: [f32; 2]) -> [f32; 2] {
        let geom = SurfaceGeometry::for_mode(self.mode());
        let p = geom.surface_point_mm(norm[0], norm[1]);
        CameraIntrinsics::gemini_335_default()
            .project_mm(p)
            .unwrap_or([0.0, 0.0])
    }

    /// Exact ground-truth 3D surface plane normal (oriented toward camera) and offset.
    pub fn ground_truth_plane(&self) -> ([f32; 3], f32) {
        let geom = SurfaceGeometry::for_mode(self.mode());
        (geom.normal, geom.offset_mm)
    }

    /// Exact ground-truth 4 projected screen corners in camera pixel coordinates (TL, TR, BR, BL).
    pub fn ground_truth_screen_quad_px(&self) -> [[f32; 2]; 4] {
        let _ = self.geometry;
        [
            self.ground_truth_pixel([0.0, 0.0]),
            self.ground_truth_pixel([1.0, 0.0]),
            self.ground_truth_pixel([1.0, 1.0]),
            self.ground_truth_pixel([0.0, 1.0]),
        ]
    }
}

/// 3D geometric description of an angled portable mount looking at a flat wall or floor.
#[derive(Clone, Copy, Debug)]
struct SurfaceGeometry {
    /// Center of the 16:9 projected rectangle in camera coordinates (mm).
    center_mm: [f32; 3],
    /// Unit vector along projector +X (left -> right across surface).
    axis_u: [f32; 3],
    /// Unit vector along projector +Y (top -> bottom across surface).
    axis_v: [f32; 3],
    /// Unit plane normal pointing toward the camera (`dot(normal, -center) > 0`).
    normal: [f32; 3],
    /// Plane equation `dot(normal, P) + offset_mm = 0`.
    offset_mm: f32,
    /// Physical width & height of the projected area in mm.
    proj_width_mm: f32,
    proj_height_mm: f32,
}

impl SurfaceGeometry {
    fn for_mode(mode: MockSurfaceMode) -> Self {
        match mode {
            MockSurfaceMode::Wall => {
                // Camera on a portable tripod angled ~28° horizontally & ~14° vertically
                // toward a 2400mm x 1350mm wall projection (~1850mm near edge to ~3350mm far edge).
                let center = [0.0_f32, 30.0, 2600.0];
                let axis_u = normalize([0.88, 0.02, 0.474]); // tilted in depth left->right
                let raw_v = [0.0, 0.96, -0.28];
                let axis_v = normalize(sub(raw_v, scale(axis_u, dot(raw_v, axis_u))));
                let mut normal = normalize(cross(axis_u, axis_v));
                if dot(normal, center) > 0.0 {
                    normal = scale(normal, -1.0);
                }
                let offset_mm = -dot(normal, center);
                Self {
                    center_mm: center,
                    axis_u,
                    axis_v,
                    normal,
                    offset_mm,
                    proj_width_mm: 2400.0,
                    proj_height_mm: 1350.0,
                }
            }
            MockSurfaceMode::Floor => {
                // High wall/tripod mount angled ~38° down at a 2600mm x 1460mm interactive floor
                // (~1800mm near bottom edge to ~3350mm far top edge).
                let center = [0.0_f32, 80.0, 2580.0];
                let axis_u = normalize([0.996, 0.0, 0.088]);
                let raw_v = [0.0, 0.78, -0.625]; // moving down in image moves closer to camera!
                let axis_v = normalize(sub(raw_v, scale(axis_u, dot(raw_v, axis_u))));
                let mut normal = normalize(cross(axis_u, axis_v));
                if dot(normal, center) > 0.0 {
                    normal = scale(normal, -1.0);
                }
                let offset_mm = -dot(normal, center);
                Self {
                    center_mm: center,
                    axis_u,
                    axis_v,
                    normal,
                    offset_mm,
                    proj_width_mm: 2500.0,
                    proj_height_mm: 1406.0,
                }
            }
        }
    }

    /// 3D point on the tilted surface corresponding to normalized projector coords `(nx, ny)`.
    #[inline]
    fn surface_point_mm(&self, nx: f32, ny: f32) -> [f32; 3] {
        let dx = (nx - 0.5) * self.proj_width_mm;
        let dy = (ny - 0.5) * self.proj_height_mm;
        [
            self.center_mm[0] + self.axis_u[0] * dx + self.axis_v[0] * dy,
            self.center_mm[1] + self.axis_u[1] * dx + self.axis_v[1] * dy,
            self.center_mm[2] + self.axis_u[2] * dx + self.axis_v[2] * dy,
        ]
    }

    /// Intersect camera ray `t * d` (through `(u, v)`) with the tilted surface plane.
    #[inline]
    fn intersect_ray(&self, ray_dir: [f32; 3]) -> Option<[f32; 3]> {
        let denom = dot(self.normal, ray_dir);
        if denom.abs() < 1e-5 {
            return None;
        }
        let t = -self.offset_mm / denom;
        if t <= 200.0 || t > 8000.0 {
            return None;
        }
        Some(scale(ray_dir, t))
    }

    /// Convert a 3D point on the plane back to normalized projector coords `(nx, ny)`.
    #[inline]
    fn point_to_norm(&self, p: [f32; 3]) -> [f32; 2] {
        let rel = sub(p, self.center_mm);
        let nx = dot(rel, self.axis_u) / self.proj_width_mm + 0.5;
        let ny = dot(rel, self.axis_v) / self.proj_height_mm + 0.5;
        [nx, ny]
    }
}

pub struct MockDepthDriver {
    descriptor: CameraDescriptor,
    config: StreamConfig,
    running: bool,
    state: Arc<Mutex<MockSimState>>,
    frame_index: u64,
    last_emit: Instant,
    cached_mode: MockSurfaceMode,
    cached_dims: (u32, u32),
    base_depth_mm: Vec<u16>,
    base_norm_xy: Vec<[f32; 2]>,
    base_ambient_rgb: Vec<u8>,
    last_color: Option<ColorFrame>,
}

impl MockDepthDriver {
    pub fn new(mode: MockSurfaceMode) -> (Self, MockSimHandle) {
        let geom = SurfaceGeometry::for_mode(mode);
        let state = Arc::new(Mutex::new(MockSimState {
            mode,
            balls: Vec::new(),
            players: Vec::new(),
            flash: MockFlashPattern::Black,
            noise_enabled: true,
            paced_60fps: true,
            shadow_patch: None,
        }));
        let handle = MockSimHandle {
            state: Arc::clone(&state),
            geometry: geom,
        };
        let driver = Self {
            descriptor: CameraDescriptor {
                id: match mode {
                    MockSurfaceMode::Wall => "mock-angled-wall".to_string(),
                    MockSurfaceMode::Floor => "mock-angled-floor".to_string(),
                },
                name: match mode {
                    MockSurfaceMode::Wall => "Simulated Angled Camera (Wall 848x480 @ 60Hz)".into(),
                    MockSurfaceMode::Floor => {
                        "Simulated Angled Camera (Floor 848x480 @ 60Hz)".into()
                    }
                },
                driver_kind: DriverKind::Mock,
            },
            config: StreamConfig::default(),
            running: false,
            state,
            frame_index: 0,
            last_emit: Instant::now(),
            cached_mode: mode,
            cached_dims: (0, 0),
            base_depth_mm: Vec::new(),
            base_norm_xy: Vec::new(),
            base_ambient_rgb: Vec::new(),
            last_color: None,
        };
        (driver, handle)
    }

    fn intrinsics(&self) -> CameraIntrinsics {
        let mut intr = CameraIntrinsics::gemini_335_default();
        let sx = self.config.width as f32 / intr.width as f32;
        let sy = self.config.height as f32 / intr.height as f32;
        intr.fx *= sx;
        intr.fy *= sy;
        intr.cx *= sx;
        intr.cy *= sy;
        intr.width = self.config.width;
        intr.height = self.config.height;
        intr
    }

    fn ensure_static_cache(&mut self, mode: MockSurfaceMode) {
        let dims = (self.config.width, self.config.height);
        if self.cached_dims == dims && self.cached_mode == mode && !self.base_depth_mm.is_empty() {
            return;
        }
        self.cached_dims = dims;
        self.cached_mode = mode;

        let w = self.config.width as usize;
        let h = self.config.height as usize;
        let intr = self.intrinsics();
        let geom = SurfaceGeometry::for_mode(mode);

        self.base_depth_mm.resize(w * h, 0);
        self.base_norm_xy.resize(w * h, [-10.0, -10.0]);
        self.base_ambient_rgb.resize(w * h * 3, 0);

        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                let ray = [
                    (x as f32 - intr.cx) / intr.fx,
                    (y as f32 - intr.cy) / intr.fy,
                    1.0_f32,
                ];
                if let Some(hit) = geom.intersect_ray(ray) {
                    let norm = geom.point_to_norm(hit);
                    // Slight realistic wall texture/imperfection (+/- 2mm wave)
                    let warp = ((norm[0] * 9.0).sin() * (norm[1] * 7.0).cos()) * 1.5;
                    let z = (hit[2] + warp).clamp(300.0, 9000.0);
                    self.base_depth_mm[idx] = z.round() as u16;
                    self.base_norm_xy[idx] = norm;

                    // Realistic dim ambient room texture (posters/furniture/grid outside screen)
                    let in_screen =
                        norm[0] >= 0.0 && norm[0] <= 1.0 && norm[1] >= 0.0 && norm[1] <= 1.0;
                    let checker = (((x / 32) + (y / 32)) % 2) as u8;
                    let (r, g, b) = if in_screen {
                        let base = 36 + checker * 4;
                        (base, base + 2, base + 5)
                    } else {
                        // Cluttered room wall outside projection screen
                        let stripe = if (x / 20) % 3 == 0 { 18 } else { 0 };
                        (48 + stripe, 42 + checker * 10, 38 + stripe / 2)
                    };
                    self.base_ambient_rgb[idx * 3] = r;
                    self.base_ambient_rgb[idx * 3 + 1] = g;
                    self.base_ambient_rgb[idx * 3 + 2] = b;
                } else {
                    self.base_depth_mm[idx] = 0;
                    self.base_norm_xy[idx] = [-10.0, -10.0];
                    self.base_ambient_rgb[idx * 3] = 20;
                    self.base_ambient_rgb[idx * 3 + 1] = 20;
                    self.base_ambient_rgb[idx * 3 + 2] = 24;
                }
            }
        }
    }

    fn synthesize_frames(&mut self) -> (DepthFrame, Option<ColorFrame>) {
        let snapshot = {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let snap = guard.clone();
            // Decrement fast ball lifetimes after capturing snapshot for this frame.
            for ball in &mut guard.balls {
                ball.remaining_frames = ball.remaining_frames.saturating_sub(1);
            }
            guard.balls.retain(|b| b.remaining_frames > 0);
            snap
        };

        self.ensure_static_cache(snapshot.mode);

        let w = self.config.width as usize;
        let h = self.config.height as usize;
        let intr = self.intrinsics();
        let geom = SurfaceGeometry::for_mode(snapshot.mode);
        let timestamp_ms = self.frame_index.saturating_mul(1000 / self.config.fps.max(1) as u64);
        self.frame_index = self.frame_index.wrapping_add(1);

        let mut depth = self.base_depth_mm.clone();
        let mut rng = Xorshift64(0x9E37_79B9_7F4A_7C15 ^ (self.frame_index.wrapping_mul(0xBF58_476D_1CE4_E5B9)));

        // Inject realistic +/-3mm sensor noise and ~2% invalid 0-value shadow pixels.
        if snapshot.noise_enabled {
            for (idx, px) in depth.iter_mut().enumerate() {
                if *px == 0 {
                    continue;
                }
                let r = rng.next_u32();
                if r % 50 == 0 {
                    *px = 0; // ~2% stereo IR invalid/dropout
                } else {
                    let jitter = ((r >> 8) % 7) as i32 - 3; // [-3..+3] mm
                    let val = (*px as i32 + jitter).clamp(200, 9500);
                    *px = val as u16;
                }
                if let Some(rect) = snapshot.shadow_patch {
                    let n = self.base_norm_xy[idx];
                    if n[0] >= rect[0] && n[0] <= rect[2] && n[1] >= rect[1] && n[1] <= rect[3] {
                        *px = 0;
                    }
                }
            }
        } else if let Some(rect) = snapshot.shadow_patch {
            for (idx, px) in depth.iter_mut().enumerate() {
                let n = self.base_norm_xy[idx];
                if n[0] >= rect[0] && n[0] <= rect[2] && n[1] >= rect[1] && n[1] <= rect[3] {
                    *px = 0;
                }
            }
        }

        // Rasterize 3D foam ball spheres for Wall Mode impacts.
        for ball in &snapshot.balls {
            let p_surf = geom.surface_point_mm(ball.pos_norm[0], ball.pos_norm[1]);
            // Sphere center sits `clearance + radius` off the tilted plane along the surface normal.
            let center = add(
                p_surf,
                scale(geom.normal, ball.surface_clearance_mm + ball.radius_mm),
            );
            if let Some([cu, cv]) = intr.project_mm(center) {
                let approx_rad_px = (ball.radius_mm * intr.fx / center[2].max(200.0)).ceil() as i32 + 4;
                let x0 = (cu as i32 - approx_rad_px).max(0) as usize;
                let x1 = (cu as i32 + approx_rad_px).min(w as i32 - 1).max(0) as usize;
                let y0 = (cv as i32 - approx_rad_px).max(0) as usize;
                let y1 = (cv as i32 + approx_rad_px).min(h as i32 - 1).max(0) as usize;

                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let ray = normalize([
                            (x as f32 - intr.cx) / intr.fx,
                            (y as f32 - intr.cy) / intr.fy,
                            1.0,
                        ]);
                        if let Some(t) = intersect_ray_sphere(ray, center, ball.radius_mm) {
                            let hit_p = scale(ray, t);
                            let z_mm = hit_p[2].clamp(200.0, 9500.0) as u16;
                            let idx = y * w + x;
                            if depth[idx] == 0 || z_mm < depth[idx] {
                                depth[idx] = z_mm;
                            }
                        }
                    }
                }
            }
        }

        // Rasterize 3D vertical cylindrical/capsule kid bodies perpendicular to the tilted floor plane.
        for player in &snapshot.players {
            let foot = geom.surface_point_mm(player.pos_norm[0], player.pos_norm[1]);
            let head = add(foot, scale(geom.normal, player.height_mm));
            if let (Some([fu, fv]), Some([hu, hv])) = (intr.project_mm(foot), intr.project_mm(head)) {
                let min_z = foot[2].min(head[2]).max(300.0);
                let pad = (player.radius_mm * intr.fx / min_z).ceil() as i32 + 6;
                let x0 = (fu.min(hu) as i32 - pad).max(0) as usize;
                let x1 = (fu.max(hu) as i32 + pad).min(w as i32 - 1).max(0) as usize;
                let y0 = (fv.min(hv) as i32 - pad).max(0) as usize;
                let y1 = (fv.max(hv) as i32 + pad).min(h as i32 - 1).max(0) as usize;

                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let ray = normalize([
                            (x as f32 - intr.cx) / intr.fx,
                            (y as f32 - intr.cy) / intr.fy,
                            1.0,
                        ]);
                        if let Some(t) = intersect_ray_capsule(
                            ray,
                            foot,
                            geom.normal,
                            player.height_mm,
                            player.radius_mm,
                        ) {
                            let hit_p = scale(ray, t);
                            let z_mm = hit_p[2].clamp(200.0, 9500.0) as u16;
                            let idx = y * w + x;
                            if depth[idx] == 0 || z_mm < depth[idx] {
                                depth[idx] = z_mm;
                            }
                        }
                    }
                }
            }
        }

        let depth_frame = DepthFrame {
            width: self.config.width,
            height: self.config.height,
            data_mm: depth,
            timestamp_ms,
            intrinsics: intr,
        };

        let color_frame = if self.config.enable_color {
            let mut rgb = self.base_ambient_rgb.clone();
            match snapshot.flash {
                MockFlashPattern::Black => {}
                MockFlashPattern::Bullseye {
                    pos_norm,
                    radius_norm,
                } => {
                    let r2 = radius_norm * radius_norm;
                    for idx in 0..(w * h) {
                        let n = self.base_norm_xy[idx];
                        let dx = n[0] - pos_norm[0];
                        let dy = (n[1] - pos_norm[1]) * (9.0 / 16.0);
                        let d2 = dx * dx + dy * dy;
                        if d2 <= r2 {
                            // Smooth high-contrast Gaussian-ish bullseye intensity.
                            let falloff = (1.0 - (d2 / r2).sqrt()).clamp(0.0, 1.0);
                            let boost = (210.0 * (0.35 + 0.65 * falloff)) as u8;
                            rgb[idx * 3] = rgb[idx * 3].saturating_add(boost);
                            rgb[idx * 3 + 1] = rgb[idx * 3 + 1].saturating_add(boost);
                            rgb[idx * 3 + 2] = rgb[idx * 3 + 2].saturating_add(boost);
                        }
                    }
                }
                MockFlashPattern::FourCorners => {
                    let corners = [[0.06_f32, 0.06], [0.94, 0.06], [0.94, 0.94], [0.06, 0.94]];
                    for idx in 0..(w * h) {
                        let n = self.base_norm_xy[idx];
                        for c in &corners {
                            let dx = (n[0] - c[0]).abs();
                            let dy = (n[1] - c[1]).abs() * (9.0 / 16.0);
                            let on_cross = (dx < 0.004 && dy < 0.025) || (dy < 0.004 && dx < 0.025);
                            let on_ring = {
                                let d = (dx * dx + dy * dy).sqrt();
                                (d - 0.018).abs() < 0.003
                            };
                            if on_cross || on_ring {
                                rgb[idx * 3] = 250;
                                rgb[idx * 3 + 1] = 240;
                                rgb[idx * 3 + 2] = 90;
                            }
                        }
                    }
                }
            }
            Some(ColorFrame {
                width: self.config.width,
                height: self.config.height,
                rgb8: rgb,
                timestamp_ms,
            })
        } else {
            None
        };

        (depth_frame, color_frame)
    }
}

impl DepthSource for MockDepthDriver {
    fn descriptor(&self) -> &CameraDescriptor {
        &self.descriptor
    }

    fn connection_state(&self) -> ConnectionState {
        if self.running {
            ConnectionState::Connected
        } else {
            ConnectionState::Disconnected
        }
    }

    fn start(&mut self, config: StreamConfig) -> Result<(), DepthError> {
        if config.width == 0 || config.height == 0 || config.fps == 0 {
            return Err(DepthError::InvalidConfig(
                "width, height, and fps must be > 0".into(),
            ));
        }
        self.config = config;
        self.running = true;
        self.last_emit = Instant::now();
        Ok(())
    }

    fn set_color_enabled(&mut self, enabled: bool) {
        self.config.enable_color = enabled;
    }

    fn try_next_depth_frame(&mut self) -> Option<DepthFrame> {
        if !self.running {
            return None;
        }
        let paced = self
            .state
            .lock()
            .map(|s| s.paced_60fps)
            .unwrap_or(true);
        if paced {
            let interval_us = 1_000_000_u128 / (self.config.fps.max(1) as u128);
            if self.last_emit.elapsed().as_micros() < interval_us && self.frame_index > 0 {
                return None;
            }
            self.last_emit = Instant::now();
        }
        let (depth, color) = self.synthesize_frames();
        self.last_color = color;
        Some(depth)
    }

    fn try_next_color_frame(&mut self) -> Option<ColorFrame> {
        self.last_color.take()
    }

    fn stop(&mut self) {
        self.running = false;
    }
}

/// Ray-sphere intersection from origin along unit `ray_dir`. Returns nearest positive `t`.
#[inline]
fn intersect_ray_sphere(ray_dir: [f32; 3], center: [f32; 3], radius: f32) -> Option<f32> {
    let b = dot(ray_dir, center);
    let c = dot(center, center) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = b - disc.sqrt();
    if t > 200.0 {
        Some(t)
    } else {
        None
    }
}

/// Ray vs finite cylinder along `(base, axis, height, radius)` from camera origin.
#[inline]
fn intersect_ray_capsule(
    ray_dir: [f32; 3],
    base: [f32; 3],
    axis: [f32; 3],
    height: f32,
    radius: f32,
) -> Option<f32> {
    // Project ray and base onto plane orthogonal to cylinder axis.
    let d_dot_a = dot(ray_dir, axis);
    let d_perp = sub(ray_dir, scale(axis, d_dot_a));
    let m = scale(base, -1.0); // origin - base
    let m_dot_a = dot(m, axis);
    let m_perp = sub(m, scale(axis, m_dot_a));

    let a = dot(d_perp, d_perp);
    if a < 1e-6 {
        return None;
    }
    let b = dot(d_perp, m_perp);
    let c = dot(m_perp, m_perp) - radius * radius;
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let sqrt_d = disc.sqrt();
    let t = (-b - sqrt_d) / a;
    if t <= 200.0 {
        return None;
    }
    let hit = scale(ray_dir, t);
    let h_along = dot(sub(hit, base), axis);
    if h_along >= 0.0 && h_along <= height {
        Some(t)
    } else {
        None
    }
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize(a: [f32; 3]) -> [f32; 3] {
    let len = dot(a, a).sqrt().max(1e-6);
    scale(a, 1.0 / len)
}

struct Xorshift64(u64);

impl Xorshift64 {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }
}
