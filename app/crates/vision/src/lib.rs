use calibration::{CalibrationError, Homography, SurfacePlane};
use depth_input::DepthFrame;
use serde::{Deserialize, Serialize};
use std::time::Instant;
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceProfile {
    Wall,
    Floor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VisionConfig {
    pub profile: SurfaceProfile,
    /// Minimum perpendicular distance off the wall/floor plane (mm).
    pub min_height_mm: f32,
    /// Maximum perpendicular distance off the wall/floor plane (mm).
    pub max_height_mm: f32,
    /// Minimum physical blob area in cm² (distance-invariant across angled mounts).
    pub min_blob_area_cm2: f32,
    /// Maximum physical blob area in cm².
    pub max_blob_area_cm2: f32,
    /// Local per-impact temporal cooldown (ms) suppressing ball rebounds.
    pub debounce_ms: u64,
    /// Spatial radius (normalized projector coords) for local impact cooldown.
    pub debounce_radius_norm: f32,
    /// Margin (pixels) expanding the calibrated ROI polygon outward.
    pub roi_margin_px: f32,
}

impl VisionConfig {
    pub fn wall_default() -> Self {
        Self {
            profile: SurfaceProfile::Wall,
            min_height_mm: 35.0,
            max_height_mm: 320.0,
            min_blob_area_cm2: 25.0,
            max_blob_area_cm2: 1800.0,
            debounce_ms: 180,
            debounce_radius_norm: 0.06,
            roi_margin_px: 14.0,
        }
    }

    pub fn floor_default() -> Self {
        Self {
            profile: SurfaceProfile::Floor,
            min_height_mm: 70.0,
            max_height_mm: 1600.0,
            min_blob_area_cm2: 25.0,
            max_blob_area_cm2: 8500.0,
            debounce_ms: 180,
            debounce_radius_norm: 0.06,
            roi_margin_px: 14.0,
        }
    }

    pub fn for_profile(profile: SurfaceProfile) -> Self {
        match profile {
            SurfaceProfile::Wall => Self::wall_default(),
            SurfaceProfile::Floor => Self::floor_default(),
        }
    }
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self::wall_default()
    }
}

#[derive(Clone, Debug)]
pub struct HitEvent {
    pub pos_norm: [f32; 2],
    pub raw_pos_px: [f32; 2],
    pub area_cm2: f32,
    pub min_surface_dist_mm: f32,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug)]
pub struct TrackedPresence {
    pub id: u64,
    pub pos_norm: [f32; 2],
    pub raw_pos_px: [f32; 2],
    pub velocity_norm_s: [f32; 2],
    pub area_cm2: f32,
    pub dwell_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct InteractionFrame {
    pub hits: Vec<HitEvent>,
    pub presences: Vec<TrackedPresence>,
    pub valid_pixel_ratio: f32,
    pub processing_time_us: u64,
}

#[derive(Clone, Debug)]
pub struct BaselineReport {
    pub valid_pixel_ratio: f32,
    pub plane: Option<SurfacePlane>,
    pub tilt_angle_deg: f32,
    pub frame_count: usize,
}

#[derive(Debug, Error)]
pub enum VisionError {
    #[error("cannot capture background from zero frames")]
    NoFrames,
    #[error("background frames have inconsistent dimensions")]
    DimensionMismatch,
    #[error("failed to fit 3D surface plane: {0}")]
    PlaneFit(#[from] CalibrationError),
}

#[derive(Clone, Copy, Debug)]
struct TrackInternal {
    id: u64,
    pos_norm: [f32; 2],
    raw_pos_px: [f32; 2],
    velocity_norm_s: [f32; 2],
    area_cm2: f32,
    first_seen_ms: u64,
    last_seen_ms: u64,
}

#[derive(Clone, Copy, Debug)]
struct DetectedBlob {
    pos_norm: [f32; 2],
    raw_pos_px: [f32; 2],
    area_cm2: f32,
    min_surface_dist_mm: f32,
}

/// Parallax-free 3D depth vision pipeline with pre-allocated reusable frame buffers.
pub struct VisionPipeline {
    config: VisionConfig,
    homography: Option<Homography>,
    plane: Option<SurfacePlane>,

    width: usize,
    height: usize,
    baseline_mm: Vec<u16>,
    roi_mask: Vec<u8>,
    roi_bounds: (usize, usize, usize, usize), // (min_x, max_x, min_y, max_y)

    // Pre-allocated hot-loop scratch buffers (zero per-frame heap allocations).
    active_mask: Vec<u8>,
    morph_scratch: Vec<u8>,
    cc_labels: Vec<u32>,
    bfs_queue: Vec<u32>,
    blob_pts_3d: Vec<([f32; 3], f32)>,
    detected_blobs: Vec<DetectedBlob>,

    // Tracking & spatial-temporal debounce state.
    next_track_id: u64,
    tracks: Vec<TrackInternal>,
    recent_hits: Vec<([f32; 2], u64)>,
}

impl VisionPipeline {
    pub fn new(config: VisionConfig) -> Self {
        Self {
            config,
            homography: None,
            plane: None,
            width: 0,
            height: 0,
            baseline_mm: Vec::new(),
            roi_mask: Vec::new(),
            roi_bounds: (0, 0, 0, 0),
            active_mask: Vec::new(),
            morph_scratch: Vec::new(),
            cc_labels: Vec::new(),
            bfs_queue: Vec::new(),
            blob_pts_3d: Vec::with_capacity(2048),
            detected_blobs: Vec::with_capacity(32),
            next_track_id: 1,
            tracks: Vec::with_capacity(32),
            recent_hits: Vec::with_capacity(64),
        }
    }

    pub fn config(&self) -> &VisionConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: VisionConfig) {
        let margin_changed = (self.config.roi_margin_px - config.roi_margin_px).abs() > 1e-3;
        self.config = config;
        if margin_changed && self.width > 0 && self.height > 0 {
            self.rebuild_roi_mask();
        }
    }

    pub fn set_homography(&mut self, homography: Option<Homography>) {
        self.homography = homography;
        if self.width > 0 && self.height > 0 {
            self.rebuild_roi_mask();
        }
    }

    pub fn homography(&self) -> Option<&Homography> {
        self.homography.as_ref()
    }

    pub fn surface_plane(&self) -> Option<&SurfacePlane> {
        self.plane.as_ref()
    }

    pub fn set_surface_plane(&mut self, plane: Option<SurfacePlane>) {
        self.plane = plane;
    }

    pub fn has_baseline(&self) -> bool {
        !self.baseline_mm.is_empty()
    }

    pub fn reset_tracking(&mut self) {
        self.tracks.clear();
        self.recent_hits.clear();
    }

    /// Average clean background depth frames (excluding `0` invalid pixels) and fit a 3D `SurfacePlane`.
    pub fn capture_background(
        &mut self,
        frames: &[DepthFrame],
    ) -> Result<BaselineReport, VisionError> {
        let first = frames.first().ok_or(VisionError::NoFrames)?;
        let w = first.width as usize;
        let h = first.height as usize;
        let n = w * h;
        if n == 0 || first.data_mm.len() != n {
            return Err(VisionError::DimensionMismatch);
        }
        for f in frames {
            if f.width as usize != w || f.height as usize != h || f.data_mm.len() != n {
                return Err(VisionError::DimensionMismatch);
            }
        }

        self.ensure_buffers(w, h);

        let mut sums = vec![0u64; n];
        let mut counts = vec![0u32; n];
        for f in frames {
            for (i, &z) in f.data_mm.iter().enumerate() {
                if z > 0 {
                    sums[i] += z as u64;
                    counts[i] += 1;
                }
            }
        }

        let mut valid_count = 0usize;
        let mut total_roi = 0usize;
        let mut plane_pts = Vec::with_capacity(4096);
        let intr = first.intrinsics;

        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                if counts[idx] > 0 {
                    let mean_z = (sums[idx] / counts[idx] as u64) as u16;
                    self.baseline_mm[idx] = mean_z;
                } else {
                    self.baseline_mm[idx] = 0;
                }

                if self.roi_mask[idx] != 0 {
                    total_roi += 1;
                    let z = self.baseline_mm[idx];
                    if z > 0 {
                        valid_count += 1;
                        if (x % 4 == 0) && (y % 4 == 0) {
                            plane_pts.push(intr.unproject_mm(x as f32, y as f32, z as f32));
                        }
                    }
                }
            }
        }

        let valid_pixel_ratio = if total_roi > 0 {
            valid_count as f32 / total_roi as f32
        } else {
            0.0
        };

        let plane = SurfacePlane::fit_ransac(&plane_pts)?;
        let tilt_angle_deg = plane.tilt_angle_deg();
        self.plane = Some(plane);
        self.reset_tracking();

        Ok(BaselineReport {
            valid_pixel_ratio,
            plane: Some(plane),
            tilt_angle_deg,
            frame_count: frames.len(),
        })
    }

    /// Process a single depth frame into parallax-corrected `HitEvent`s and `TrackedPresence`s.
    pub fn process_frame(&mut self, frame: &DepthFrame) -> InteractionFrame {
        let start = Instant::now();
        let w = frame.width as usize;
        let h = frame.height as usize;
        let n = w * h;
        if n == 0 || frame.data_mm.len() != n {
            return InteractionFrame::default();
        }
        self.ensure_buffers(w, h);

        let has_baseline = !self.baseline_mm.is_empty() && self.baseline_mm.len() == n;
        let (min_x, max_x, min_y, max_y) = self.roi_bounds;
        let mut valid_pixels = 0usize;
        let mut roi_pixels = 0usize;

        // Clear active mask only inside ROI bounds.
        for y in min_y..=max_y {
            let row = y * w;
            self.active_mask[row + min_x..=row + max_x].fill(0);
            self.morph_scratch[row + min_x..=row + max_x].fill(0);
            self.cc_labels[row + min_x..=row + max_x].fill(0);
        }

        let intr = frame.intrinsics;
        let min_h = self.config.min_height_mm;
        let max_h = self.config.max_height_mm;
        let plane = self.plane;

        for y in min_y..=max_y {
            let row = y * w;
            for x in min_x..=max_x {
                let idx = row + x;
                if self.roi_mask[idx] == 0 {
                    continue;
                }
                roi_pixels += 1;
                let cur_z = frame.data_mm[idx];
                if cur_z == 0 {
                    // Strict 0-pixel immunity: shadows & IR dropouts never trigger hits.
                    continue;
                }
                valid_pixels += 1;

                if !has_baseline {
                    continue;
                }
                let base_z = self.baseline_mm[idx];
                if base_z == 0 || base_z <= cur_z.saturating_add(20) {
                    continue;
                }

                let h_mm = if let Some(pl) = plane {
                    let p3 = intr.unproject_mm(x as f32, y as f32, cur_z as f32);
                    pl.signed_height_mm(p3)
                } else {
                    (base_z - cur_z) as f32
                };

                if h_mm >= min_h && h_mm <= max_h {
                    self.active_mask[idx] = 1;
                }
            }
        }

        // 3x3 binary morphological opening (erosion -> dilation) for IR speckle rejection.
        let inner_min_x = min_x.max(1);
        let inner_max_x = max_x.min(w.saturating_sub(2));
        let inner_min_y = min_y.max(1);
        let inner_max_y = max_y.min(h.saturating_sub(2));

        if inner_min_x <= inner_max_x && inner_min_y <= inner_max_y {
            // Erosion: active_mask -> morph_scratch
            for y in inner_min_y..=inner_max_y {
                let row = y * w;
                let up = row - w;
                let dn = row + w;
                for x in inner_min_x..=inner_max_x {
                    if self.active_mask[row + x] == 0 {
                        continue;
                    }
                    let all_set = self.active_mask[up + x - 1]
                        & self.active_mask[up + x]
                        & self.active_mask[up + x + 1]
                        & self.active_mask[row + x - 1]
                        & self.active_mask[row + x + 1]
                        & self.active_mask[dn + x - 1]
                        & self.active_mask[dn + x]
                        & self.active_mask[dn + x + 1];
                    self.morph_scratch[row + x] = all_set;
                }
            }

            // Clear active_mask inside ROI before dilation.
            for y in min_y..=max_y {
                let row = y * w;
                self.active_mask[row + min_x..=row + max_x].fill(0);
            }

            // Dilation: morph_scratch -> active_mask
            for y in inner_min_y..=inner_max_y {
                let row = y * w;
                let up = row - w;
                let dn = row + w;
                for x in inner_min_x..=inner_max_x {
                    if self.morph_scratch[row + x] != 0 {
                        self.active_mask[up + x - 1] = 1;
                        self.active_mask[up + x] = 1;
                        self.active_mask[up + x + 1] = 1;
                        self.active_mask[row + x - 1] = 1;
                        self.active_mask[row + x] = 1;
                        self.active_mask[row + x + 1] = 1;
                        self.active_mask[dn + x - 1] = 1;
                        self.active_mask[dn + x] = 1;
                        self.active_mask[dn + x + 1] = 1;
                    }
                }
            }
        }

        // 8-connected components with distance-invariant physical area (cm²).
        self.detected_blobs.clear();
        let inv_100_fx_fy = 1.0_f64 / (100.0 * (intr.fx as f64) * (intr.fy as f64));
        let mut next_label = 1u32;

        for y in min_y..=max_y {
            let row = y * w;
            for x in min_x..=max_x {
                let start_idx = row + x;
                if self.active_mask[start_idx] == 0 || self.cc_labels[start_idx] != 0 {
                    continue;
                }
                let label = next_label;
                next_label = next_label.wrapping_add(1).max(1);

                self.bfs_queue.clear();
                self.blob_pts_3d.clear();
                self.cc_labels[start_idx] = label;
                self.bfs_queue.push(start_idx as u32);

                let mut head = 0usize;
                let mut px_count = 0usize;
                let mut sum_u = 0.0_f64;
                let mut sum_v = 0.0_f64;
                let mut area_cm2 = 0.0_f64;
                let mut min_surf_dist = f32::MAX;

                while head < self.bfs_queue.len() {
                    let cur = self.bfs_queue[head] as usize;
                    head += 1;
                    let cx = cur % w;
                    let cy = cur / w;
                    let z = frame.data_mm[cur] as f32;
                    if z <= 0.0 {
                        continue;
                    }

                    px_count += 1;
                    sum_u += cx as f64;
                    sum_v += cy as f64;
                    area_cm2 += (z as f64) * (z as f64) * inv_100_fx_fy;

                    let p3 = intr.unproject_mm(cx as f32, cy as f32, z);
                    let h_mm = if let Some(pl) = plane {
                        pl.signed_height_mm(p3)
                    } else {
                        (self.baseline_mm[cur].saturating_sub(frame.data_mm[cur])) as f32
                    };
                    if h_mm < min_surf_dist {
                        min_surf_dist = h_mm;
                    }
                    self.blob_pts_3d.push((p3, h_mm));

                    // Explore 8-connected neighbors within ROI bounds.
                    let ny0 = cy.saturating_sub(1).max(min_y);
                    let ny1 = (cy + 1).min(max_y);
                    let nx0 = cx.saturating_sub(1).max(min_x);
                    let nx1 = (cx + 1).min(max_x);
                    for ny in ny0..=ny1 {
                        let nrow = ny * w;
                        for nx in nx0..=nx1 {
                            let nidx = nrow + nx;
                            if self.active_mask[nidx] != 0 && self.cc_labels[nidx] == 0 {
                                self.cc_labels[nidx] = label;
                                self.bfs_queue.push(nidx as u32);
                            }
                        }
                    }
                }

                let area_cm2_f32 = area_cm2 as f32;
                if px_count < 12
                    || area_cm2_f32 < self.config.min_blob_area_cm2
                    || area_cm2_f32 > self.config.max_blob_area_cm2
                {
                    continue;
                }

                let raw_pos_px = [(sum_u / px_count as f64) as f32, (sum_v / px_count as f64) as f32];

                // Compute parallax-corrected surface contact pixel.
                let surface_px = if let Some(pl) = plane {
                    match self.config.profile {
                        SurfaceProfile::Wall => {
                            let mut sx = 0.0_f64;
                            let mut sy = 0.0_f64;
                            let mut sz = 0.0_f64;
                            for (p, _) in &self.blob_pts_3d {
                                sx += p[0] as f64;
                                sy += p[1] as f64;
                                sz += p[2] as f64;
                            }
                            let inv = 1.0 / self.blob_pts_3d.len() as f64;
                            let mean_p = [(sx * inv) as f32, (sy * inv) as f32, (sz * inv) as f32];
                            pl.project_point_to_plane_px(mean_p, &intr)
                        }
                        SurfaceProfile::Floor => {
                            // Weight toward the lowest 25% perpendicular height percentile (feet/ankles)
                            // so arm swings and torso height do not introduce perspective parallax jitter.
                            self.blob_pts_3d
                                .sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
                            let take_n = (self.blob_pts_3d.len() / 4).max(12).min(self.blob_pts_3d.len());
                            let slice = &self.blob_pts_3d[..take_n];

                            let mut sx = 0.0_f64;
                            let mut sy = 0.0_f64;
                            let mut sz = 0.0_f64;
                            for (p, _) in slice {
                                sx += p[0] as f64;
                                sy += p[1] as f64;
                                sz += p[2] as f64;
                            }
                            let inv = 1.0 / slice.len() as f64;
                            let mean_feet = [(sx * inv) as f32, (sy * inv) as f32, (sz * inv) as f32];
                            let mut foot_mm = pl.project_point_to_plane_mm(mean_feet);

                            // Compensate front-surface depth bias of a solid 3D leg/body cylinder:
                            // a single depth camera sees the front arc facing it, shifted by ~(2/pi)*R
                            // toward the camera along the floor plane. Measure transverse width on the
                            // floor plane to estimate body radius R cleanly from 3D geometry.
                            let n_vec = pl.normal();
                            let horiz = sub3(foot_mm, scale3(n_vec, dot3(foot_mm, n_vec)));
                            let horiz_len = dot3(horiz, horiz).sqrt();
                            if horiz_len > 10.0 {
                                let dir_away = scale3(horiz, 1.0 / horiz_len);
                                let dir_side = normalize3(cross3(n_vec, dir_away));
                                let mut min_s = f32::MAX;
                                let mut max_s = f32::MIN;
                                for (p, _) in slice {
                                    let fp = pl.project_point_to_plane_mm(*p);
                                    let s = dot3(sub3(fp, foot_mm), dir_side);
                                    min_s = min_s.min(s);
                                    max_s = max_s.max(s);
                                }
                                let est_radius = ((max_s - min_s) * 0.5).clamp(0.0, 220.0);
                                let bias_mm = est_radius * (2.0 / std::f32::consts::PI);
                                foot_mm = add3(foot_mm, scale3(dir_away, bias_mm));
                            }

                            intr.project_mm(foot_mm).unwrap_or(raw_pos_px)
                        }
                    }
                } else {
                    raw_pos_px
                };

                let pos_norm = if let Some(ref hom) = self.homography {
                    hom.project(surface_px)
                } else {
                    [surface_px[0] / w as f32, surface_px[1] / h as f32]
                };

                // Keep detections cleanly within (or right on the border of) the projected display.
                if self.homography.is_some()
                    && (pos_norm[0] < -0.04
                        || pos_norm[0] > 1.04
                        || pos_norm[1] < -0.04
                        || pos_norm[1] > 1.04)
                {
                    continue;
                }

                let clamped_norm = [pos_norm[0].clamp(0.0, 1.0), pos_norm[1].clamp(0.0, 1.0)];
                self.detected_blobs.push(DetectedBlob {
                    pos_norm: clamped_norm,
                    raw_pos_px,
                    area_cm2: area_cm2_f32,
                    min_surface_dist_mm: min_surf_dist,
                });
            }
        }

        // Update multi-frame nearest-neighbor tracker & emit local-debounced HitEvents.
        let ts = frame.timestamp_ms;
        let debounce_ms = self.config.debounce_ms;
        let debounce_r2 = self.config.debounce_radius_norm * self.config.debounce_radius_norm;
        self.recent_hits
            .retain(|&(_, hit_ts)| ts.saturating_sub(hit_ts) < debounce_ms);

        let mut hits = Vec::new();
        let mut next_tracks = Vec::with_capacity(self.detected_blobs.len());
        let mut used_prev = vec![false; self.tracks.len()];
        let max_match_r2 = 0.14_f32 * 0.14_f32;

        for blob in &self.detected_blobs {
            let mut best_idx = None;
            let mut best_d2 = max_match_r2;
            for (i, prev) in self.tracks.iter().enumerate() {
                if used_prev[i] {
                    continue;
                }
                let dx = blob.pos_norm[0] - prev.pos_norm[0];
                let dy = blob.pos_norm[1] - prev.pos_norm[1];
                let d2 = dx * dx + dy * dy;
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_idx = Some(i);
                }
            }

            let (id, first_seen_ms, velocity_norm_s, is_new) = if let Some(i) = best_idx {
                used_prev[i] = true;
                let prev = self.tracks[i];
                let dt_s = (ts.saturating_sub(prev.last_seen_ms) as f32 / 1000.0).max(1.0 / 120.0);
                let vx = (blob.pos_norm[0] - prev.pos_norm[0]) / dt_s;
                let vy = (blob.pos_norm[1] - prev.pos_norm[1]) / dt_s;
                // Exponential smoothing on velocity to suppress 1-frame centroid jitter.
                let smooth_v = [
                    prev.velocity_norm_s[0] * 0.55 + vx * 0.45,
                    prev.velocity_norm_s[1] * 0.55 + vy * 0.45,
                ];
                (prev.id, prev.first_seen_ms, smooth_v, false)
            } else {
                let id = self.next_track_id;
                self.next_track_id += 1;
                (id, ts, [0.0, 0.0], true)
            };

            next_tracks.push(TrackInternal {
                id,
                pos_norm: blob.pos_norm,
                raw_pos_px: blob.raw_pos_px,
                velocity_norm_s,
                area_cm2: blob.area_cm2,
                first_seen_ms,
                last_seen_ms: ts,
            });

            // Wall Mode: fire immediately on first valid impact frame, gated by local spatial-temporal cooldown.
            // Floor Mode: fire HitEvent on fresh stomp/entry, gated by local spatial-temporal cooldown.
            let should_try_hit = match self.config.profile {
                SurfaceProfile::Wall => true,
                SurfaceProfile::Floor => is_new,
            };
            if should_try_hit {
                let blocked = self.recent_hits.iter().any(|&(hp, _)| {
                    let dx = blob.pos_norm[0] - hp[0];
                    let dy = blob.pos_norm[1] - hp[1];
                    dx * dx + dy * dy <= debounce_r2
                });
                if !blocked {
                    self.recent_hits.push((blob.pos_norm, ts));
                    hits.push(HitEvent {
                        pos_norm: blob.pos_norm,
                        raw_pos_px: blob.raw_pos_px,
                        area_cm2: blob.area_cm2,
                        min_surface_dist_mm: blob.min_surface_dist_mm,
                        timestamp_ms: ts,
                    });
                }
            }
        }

        self.tracks = next_tracks;
        let presences = self
            .tracks
            .iter()
            .map(|t| TrackedPresence {
                id: t.id,
                pos_norm: t.pos_norm,
                raw_pos_px: t.raw_pos_px,
                velocity_norm_s: t.velocity_norm_s,
                area_cm2: t.area_cm2,
                dwell_ms: t.last_seen_ms.saturating_sub(t.first_seen_ms),
            })
            .collect();

        let valid_pixel_ratio = if roi_pixels > 0 {
            valid_pixels as f32 / roi_pixels as f32
        } else {
            0.0
        };

        InteractionFrame {
            hits,
            presences,
            valid_pixel_ratio,
            processing_time_us: start.elapsed().as_micros() as u64,
        }
    }

    fn ensure_buffers(&mut self, w: usize, h: usize) {
        if self.width == w && self.height == h {
            return;
        }
        self.width = w;
        self.height = h;
        let n = w * h;
        self.baseline_mm.resize(n, 0);
        self.roi_mask.resize(n, 1);
        self.active_mask.resize(n, 0);
        self.morph_scratch.resize(n, 0);
        self.cc_labels.resize(n, 0);
        self.bfs_queue.reserve(n / 8);
        self.rebuild_roi_mask();
    }

    fn rebuild_roi_mask(&mut self) {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 {
            return;
        }
        if let Some(ref hom) = self.homography {
            let quad = expand_convex_quad(hom.source_quad(), self.config.roi_margin_px);
            let mut min_x = w - 1;
            let mut max_x = 0usize;
            let mut min_y = h - 1;
            let mut max_y = 0usize;

            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    let inside = point_in_convex_quad([x as f32 + 0.5, y as f32 + 0.5], &quad);
                    self.roi_mask[row + x] = u8::from(inside);
                    if inside {
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
            }
            if min_x <= max_x && min_y <= max_y {
                self.roi_bounds = (min_x, max_x, min_y, max_y);
            } else {
                self.roi_bounds = (0, w - 1, 0, h - 1);
            }
        } else {
            self.roi_mask.fill(1);
            self.roi_bounds = (0, w - 1, 0, h - 1);
        }
    }
}

fn expand_convex_quad(quad: [[f32; 2]; 4], margin: f32) -> [[f32; 2]; 4] {
    let cx = (quad[0][0] + quad[1][0] + quad[2][0] + quad[3][0]) * 0.25;
    let cy = (quad[0][1] + quad[1][1] + quad[2][1] + quad[3][1]) * 0.25;
    let mut out = quad;
    for p in &mut out {
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        let len = (dx * dx + dy * dy).sqrt().max(1e-3);
        p[0] += dx / len * margin * 1.414;
        p[1] += dy / len * margin * 1.414;
    }
    out
}

#[inline]
fn point_in_convex_quad(p: [f32; 2], q: &[[f32; 2]; 4]) -> bool {
    let mut pos = false;
    let mut neg = false;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        if cross > 0.0 {
            pos = true;
        } else if cross < 0.0 {
            neg = true;
        }
        if pos && neg {
            return false;
        }
    }
    true
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3(a: [f32; 3]) -> [f32; 3] {
    let len = dot3(a, a).sqrt().max(1e-6);
    scale3(a, 1.0 / len)
}
