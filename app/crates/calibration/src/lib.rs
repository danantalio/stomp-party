use depth_input::{CameraIntrinsics, ColorFrame};
use nalgebra::{DMatrix, Matrix3, SymmetricEigen, Vector3};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default inset normalized calibration target positions `[TL, TR, BR, BL]`.
pub const CALIB_CORNERS_NORM: [[f32; 2]; 4] = [
    [0.06, 0.06],
    [0.94, 0.06],
    [0.94, 0.94],
    [0.06, 0.94],
];

#[derive(Debug, Error)]
pub enum CalibrationError {
    #[error("calibration quad is degenerate or non-convex: {0}")]
    DegenerateQuad(String),
    #[error("homography matrix is singular")]
    SingularHomography,
    #[error("insufficient 3D points to fit surface plane (need >= 3, got {0})")]
    InsufficientPoints(usize),
    #[error("could not find a reliable planar surface in the depth data")]
    PlaneFitFailed,
}

#[derive(Debug, Error)]
pub enum AutoCalibError {
    #[error("low contrast detecting calibration flash at corner {corner_index} (ambient light too bright or camera obstructed)")]
    LowContrast { corner_index: usize },
    #[error("detected flash blob at corner {corner_index} was not compact enough")]
    CompactnessFailed { corner_index: usize },
    #[error("color frame resolution mismatch during flash calibration")]
    FrameSizeMismatch,
    #[error("homography solve failed: {0}")]
    Homography(#[from] CalibrationError),
}

/// 8-DOF planar projective homography mapping camera pixels `<->` normalized projector coords `[0..1]^2`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Homography {
    h: [[f64; 3]; 3],
    h_inv: [[f64; 3]; 3],
    src_px: [[f32; 2]; 4],
    dst_norm: [[f32; 2]; 4],
}

impl Homography {
    /// Solve an 8-DOF Direct Linear Transform (DLT) homography from 4 pixel corners to 4 normalized corners.
    pub fn from_quad(
        src_px: [[f32; 2]; 4],
        dst_norm: [[f32; 2]; 4],
    ) -> Result<Self, CalibrationError> {
        validate_convex_quad(&src_px, 100.0)?;
        validate_convex_quad(&dst_norm, 0.01)?;

        let (src_n, t_src) = normalize_points(&src_px);
        let (dst_n, t_dst) = normalize_points(&dst_norm);

        // 9x9 matrix (9th row = 0) ensures nalgebra's thin SVD produces a full 9x9 V^T
        // whose last row is the exact unit right-nullspace vector.
        let mut a = DMatrix::<f64>::zeros(9, 9);
        for i in 0..4 {
            let (x, y) = (src_n[i][0], src_n[i][1]);
            let (u, v) = (dst_n[i][0], dst_n[i][1]);
            let r0 = i * 2;
            let r1 = i * 2 + 1;
            a[(r0, 0)] = -x;
            a[(r0, 1)] = -y;
            a[(r0, 2)] = -1.0;
            a[(r0, 6)] = u * x;
            a[(r0, 7)] = u * y;
            a[(r0, 8)] = u;

            a[(r1, 3)] = -x;
            a[(r1, 4)] = -y;
            a[(r1, 5)] = -1.0;
            a[(r1, 6)] = v * x;
            a[(r1, 7)] = v * y;
            a[(r1, 8)] = v;
        }

        let svd = a.svd(false, true);
        let v_t = svd.v_t.ok_or(CalibrationError::SingularHomography)?;
        let last_row = v_t.row(8);

        let h_norm = Matrix3::new(
            last_row[0],
            last_row[1],
            last_row[2],
            last_row[3],
            last_row[4],
            last_row[5],
            last_row[6],
            last_row[7],
            last_row[8],
        );

        let t_dst_inv = t_dst
            .try_inverse()
            .ok_or(CalibrationError::SingularHomography)?;
        let mut h_mat = t_dst_inv * h_norm * t_src;
        if h_mat[(2, 2)].abs() > 1e-12 {
            h_mat /= h_mat[(2, 2)];
        }
        let h_inv_mat = h_mat
            .try_inverse()
            .ok_or(CalibrationError::SingularHomography)?;

        Ok(Self {
            h: mat3_to_array(&h_mat),
            h_inv: mat3_to_array(&h_inv_mat),
            src_px,
            dst_norm,
        })
    }

    /// Map camera pixel `(u, v)` into normalized projector space `[0..1, 0..1]`.
    #[inline]
    pub fn project(&self, pt_px: [f32; 2]) -> [f32; 2] {
        apply_homography(&self.h, pt_px)
    }

    /// Map normalized projector coordinates `[0..1, 0..1]` back into camera pixel `(u, v)`.
    #[inline]
    pub fn inverse_project(&self, pt_norm: [f32; 2]) -> [f32; 2] {
        apply_homography(&self.h_inv, pt_norm)
    }

    /// Full projected screen quad `(TL, TR, BR, BL)` in camera pixel coordinates (`[0..1]^2` corners).
    pub fn source_quad(&self) -> [[f32; 2]; 4] {
        [
            self.inverse_project([0.0, 0.0]),
            self.inverse_project([1.0, 0.0]),
            self.inverse_project([1.0, 1.0]),
            self.inverse_project([0.0, 1.0]),
        ]
    }

    /// The original 4 camera pixels used to solve this homography.
    pub fn calibration_points_px(&self) -> [[f32; 2]; 4] {
        self.src_px
    }

    pub fn calibration_targets_norm(&self) -> [[f32; 2]; 4] {
        self.dst_norm
    }
}

/// Fitted 3D surface plane `dot(normal, P) + offset_mm = 0`, with unit `normal` oriented toward camera.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfacePlane {
    normal: [f32; 3],
    offset_mm: f32,
    inlier_ratio: f32,
}

impl SurfacePlane {
    /// Fit a 3D plane from camera-space millimeter points using deterministic RANSAC + PCA inlier refinement.
    pub fn fit_ransac(points_3d_mm: &[[f32; 3]]) -> Result<Self, CalibrationError> {
        if points_3d_mm.len() < 3 {
            return Err(CalibrationError::InsufficientPoints(points_3d_mm.len()));
        }

        // Subsample deterministically to <= 4000 points for fast sub-millisecond RANSAC.
        let stride = (points_3d_mm.len() / 4000).max(1);
        let sample: Vec<[f32; 3]> = points_3d_mm
            .iter()
            .step_by(stride)
            .copied()
            .filter(|p| p[2] > 100.0 && p[0].is_finite() && p[1].is_finite() && p[2].is_finite())
            .collect();
        if sample.len() < 3 {
            return Err(CalibrationError::InsufficientPoints(sample.len()));
        }

        let n_pts = sample.len();
        let inlier_thresh_mm = 18.0_f32;
        let iterations = 160;
        let mut rng = 0x517C_C1B7_2722_0A95_u64;

        let mut best_normal = Vector3::<f64>::new(0.0, 0.0, -1.0);
        let mut best_d = 0.0_f64;
        let mut best_inliers = 0usize;

        for _ in 0..iterations {
            let i0 = (next_rand(&mut rng) as usize) % n_pts;
            let i1 = (next_rand(&mut rng) as usize) % n_pts;
            let i2 = (next_rand(&mut rng) as usize) % n_pts;
            if i0 == i1 || i1 == i2 || i0 == i2 {
                continue;
            }
            let p0 = Vector3::new(sample[i0][0] as f64, sample[i0][1] as f64, sample[i0][2] as f64);
            let p1 = Vector3::new(sample[i1][0] as f64, sample[i1][1] as f64, sample[i1][2] as f64);
            let p2 = Vector3::new(sample[i2][0] as f64, sample[i2][1] as f64, sample[i2][2] as f64);

            let cross = (p1 - p0).cross(&(p2 - p0));
            let norm_len = cross.norm();
            if norm_len < 100.0 {
                continue;
            }
            let mut n = cross / norm_len;
            let mut d = -n.dot(&p0);
            // Orient normal toward camera origin (0,0,0) => d > 0.
            if d < 0.0 {
                n = -n;
                d = -d;
            }

            let mut count = 0usize;
            for p in &sample {
                let dist = (n.x * p[0] as f64 + n.y * p[1] as f64 + n.z * p[2] as f64 + d).abs();
                if dist <= inlier_thresh_mm as f64 {
                    count += 1;
                }
            }
            if count > best_inliers {
                best_inliers = count;
                best_normal = n;
                best_d = d;
            }
        }

        if best_inliers < 3 {
            return Err(CalibrationError::PlaneFitFailed);
        }

        // Least-squares PCA refinement across all inliers.
        let mut mean = Vector3::<f64>::zeros();
        let mut inlier_pts = Vec::with_capacity(best_inliers);
        for p in &sample {
            let v = Vector3::new(p[0] as f64, p[1] as f64, p[2] as f64);
            let dist = (best_normal.dot(&v) + best_d).abs();
            if dist <= inlier_thresh_mm as f64 {
                mean += v;
                inlier_pts.push(v);
            }
        }
        if inlier_pts.len() < 3 {
            return Err(CalibrationError::PlaneFitFailed);
        }
        mean /= inlier_pts.len() as f64;

        let mut cov = Matrix3::<f64>::zeros();
        for v in &inlier_pts {
            let diff = v - mean;
            cov += diff * diff.transpose();
        }
        let eig = SymmetricEigen::new(cov);
        let mut min_idx = 0;
        if eig.eigenvalues[1] < eig.eigenvalues[min_idx] {
            min_idx = 1;
        }
        if eig.eigenvalues[2] < eig.eigenvalues[min_idx] {
            min_idx = 2;
        }
        let mut normal = eig.eigenvectors.column(min_idx).into_owned().normalize();
        let mut d = -normal.dot(&mean);
        if d < 0.0 {
            normal = -normal;
            d = -d;
        }

        let inlier_ratio = inlier_pts.len() as f32 / sample.len() as f32;
        Ok(Self {
            normal: [normal.x as f32, normal.y as f32, normal.z as f32],
            offset_mm: d as f32,
            inlier_ratio,
        })
    }

    /// True perpendicular distance (mm) from the surface plane toward the camera (`> 0` in front of wall/floor).
    #[inline]
    pub fn signed_height_mm(&self, p_mm: [f32; 3]) -> f32 {
        self.normal[0] * p_mm[0]
            + self.normal[1] * p_mm[1]
            + self.normal[2] * p_mm[2]
            + self.offset_mm
    }

    /// Orthogonally project a 3D point onto the fitted surface plane in camera mm space.
    #[inline]
    pub fn project_point_to_plane_mm(&self, p_mm: [f32; 3]) -> [f32; 3] {
        let h = self.signed_height_mm(p_mm);
        [
            p_mm[0] - h * self.normal[0],
            p_mm[1] - h * self.normal[1],
            p_mm[2] - h * self.normal[2],
        ]
    }

    /// Orthogonally project a 3D point onto the surface plane and re-project to camera pixel `(u, v)`.
    #[inline]
    pub fn project_point_to_plane_px(
        &self,
        p_mm: [f32; 3],
        intrinsics: &CameraIntrinsics,
    ) -> [f32; 2] {
        let foot = self.project_point_to_plane_mm(p_mm);
        intrinsics.project_mm(foot).unwrap_or_else(|| {
            intrinsics
                .project_mm(p_mm)
                .unwrap_or([intrinsics.cx, intrinsics.cy])
        })
    }

    pub fn normal(&self) -> [f32; 3] {
        self.normal
    }

    pub fn offset_mm(&self) -> f32 {
        self.offset_mm
    }

    pub fn inlier_ratio(&self) -> f32 {
        self.inlier_ratio
    }

    /// Angle (degrees) between the surface normal and the camera optical axis (`-Z`).
    pub fn tilt_angle_deg(&self) -> f32 {
        let cos_theta = (-self.normal[2]).clamp(-1.0, 1.0);
        cos_theta.acos().to_degrees()
    }
}

/// Output from a successful 1-click sequential differential flash calibration.
#[derive(Clone, Debug)]
pub struct AutoCalibResult {
    pub homography: Homography,
    pub detected_corners_px: [[f32; 2]; 4],
    pub corner_snrs: [f32; 4],
}

/// Pure-Rust optical auto-calibrator using sequential D2C RGB corner flash differencing.
pub struct FlashAutoCalibrator;

impl FlashAutoCalibrator {
    /// Extract sub-pixel centroids from 1 dark baseline frame + 4 sequential corner flash frames.
    pub fn solve_from_frames(
        baseline: &ColorFrame,
        corner_flashes: &[ColorFrame; 4],
    ) -> Result<AutoCalibResult, AutoCalibError> {
        let w = baseline.width as usize;
        let h = baseline.height as usize;
        let expected_rgb = w * h * 3;
        if baseline.rgb8.len() != expected_rgb || w == 0 || h == 0 {
            return Err(AutoCalibError::FrameSizeMismatch);
        }
        for f in corner_flashes {
            if f.width != baseline.width || f.height != baseline.height || f.rgb8.len() != expected_rgb {
                return Err(AutoCalibError::FrameSizeMismatch);
            }
        }

        let base_luma = rgb_to_luma(&baseline.rgb8);
        let mut corners_px = [[0.0_f32; 2]; 4];
        let mut snrs = [0.0_f32; 4];

        for (k, flash_frame) in corner_flashes.iter().enumerate() {
            let flash_luma = rgb_to_luma(&flash_frame.rgb8);
            let mut diff = vec![0.0_f32; w * h];
            let mut peak_val = 0.0_f32;
            let mut peak_idx = 0usize;
            let mut sum_diff = 0.0_f64;
            let mut sum_diff_sq = 0.0_f64;

            for i in 0..(w * h) {
                let d = (flash_luma[i] - base_luma[i]).max(0.0);
                diff[i] = d;
                sum_diff += d as f64;
                sum_diff_sq += (d as f64) * (d as f64);
                if d > peak_val {
                    peak_val = d;
                    peak_idx = i;
                }
            }

            let mean = sum_diff / (w * h) as f64;
            let variance = (sum_diff_sq / (w * h) as f64 - mean * mean).max(1.0);
            let std_dev = variance.sqrt() as f32;
            let snr = (peak_val - mean as f32) / std_dev.max(1.0);

            if peak_val < 22.0 || snr < 4.5 {
                return Err(AutoCalibError::LowContrast { corner_index: k });
            }

            let peak_x = (peak_idx % w) as i32;
            let peak_y = (peak_idx / w) as i32;
            let thresh = (peak_val * 0.48).max(15.0);
            let search_r = 56_i32;

            let x0 = (peak_x - search_r).max(0) as usize;
            let x1 = (peak_x + search_r).min(w as i32 - 1) as usize;
            let y0 = (peak_y - search_r).max(0) as usize;
            let y1 = (peak_y + search_r).min(h as i32 - 1) as usize;

            let mut w_sum = 0.0_f64;
            let mut x_sum = 0.0_f64;
            let mut y_sum = 0.0_f64;
            let mut count = 0usize;

            for y in y0..=y1 {
                for x in x0..=x1 {
                    let v = diff[y * w + x];
                    if v >= thresh {
                        let weight = (v - thresh * 0.5) as f64;
                        w_sum += weight;
                        x_sum += (x as f64) * weight;
                        y_sum += (y as f64) * weight;
                        count += 1;
                    }
                }
            }

            if count < 4 || w_sum <= 1e-3 {
                return Err(AutoCalibError::LowContrast { corner_index: k });
            }

            let cx = x_sum / w_sum;
            let cy = y_sum / w_sum;

            // Spatial compactness check (weighted RMS radius around centroid).
            let mut r2_sum = 0.0_f64;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let v = diff[y * w + x];
                    if v >= thresh {
                        let weight = (v - thresh * 0.5) as f64;
                        let dx = x as f64 - cx;
                        let dy = y as f64 - cy;
                        r2_sum += (dx * dx + dy * dy) * weight;
                    }
                }
            }
            let rms_radius = (r2_sum / w_sum).sqrt();
            if rms_radius > 42.0 {
                return Err(AutoCalibError::CompactnessFailed { corner_index: k });
            }

            corners_px[k] = [cx as f32, cy as f32];
            snrs[k] = snr;
        }

        let homography = Homography::from_quad(corners_px, CALIB_CORNERS_NORM)?;
        Ok(AutoCalibResult {
            homography,
            detected_corners_px: corners_px,
            corner_snrs: snrs,
        })
    }
}

fn rgb_to_luma(rgb8: &[u8]) -> Vec<f32> {
    rgb8.chunks_exact(3)
        .map(|c| 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32)
        .collect()
}

fn validate_convex_quad(pts: &[[f32; 2]; 4], min_area: f32) -> Result<(), CalibrationError> {
    for p in pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            return Err(CalibrationError::DegenerateQuad(
                "non-finite coordinates".into(),
            ));
        }
    }
    let mut area2 = 0.0_f32;
    let mut sign = 0.0_f32;
    for i in 0..4 {
        let a = pts[i];
        let b = pts[(i + 1) % 4];
        let c = pts[(i + 2) % 4];
        area2 += a[0] * b[1] - b[0] * a[1];

        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let bcx = c[0] - b[0];
        let bcy = c[1] - b[1];
        let cross = abx * bcy - aby * bcx;
        if cross.abs() < 1e-4 {
            return Err(CalibrationError::DegenerateQuad(
                "collinear quad vertices".into(),
            ));
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return Err(CalibrationError::DegenerateQuad(
                "concave or self-intersecting quad".into(),
            ));
        }
    }
    if 0.5 * area2.abs() < min_area {
        return Err(CalibrationError::DegenerateQuad(format!(
            "quad area {:.2} below minimum {:.2}",
            0.5 * area2.abs(),
            min_area
        )));
    }
    Ok(())
}

fn normalize_points(pts: &[[f32; 2]; 4]) -> ([[f64; 2]; 4], Matrix3<f64>) {
    let mut mx = 0.0_f64;
    let mut my = 0.0_f64;
    for p in pts {
        mx += p[0] as f64;
        my += p[1] as f64;
    }
    mx /= 4.0;
    my /= 4.0;

    let mut mean_dist = 0.0_f64;
    for p in pts {
        let dx = p[0] as f64 - mx;
        let dy = p[1] as f64 - my;
        mean_dist += (dx * dx + dy * dy).sqrt();
    }
    mean_dist = (mean_dist / 4.0).max(1e-6);
    let s = std::f64::consts::SQRT_2 / mean_dist;

    let t = Matrix3::new(s, 0.0, -s * mx, 0.0, s, -s * my, 0.0, 0.0, 1.0);
    let mut out = [[0.0_f64; 2]; 4];
    for i in 0..4 {
        out[i] = [(pts[i][0] as f64 - mx) * s, (pts[i][1] as f64 - my) * s];
    }
    (out, t)
}

#[inline]
fn apply_homography(m: &[[f64; 3]; 3], pt: [f32; 2]) -> [f32; 2] {
    let x = pt[0] as f64;
    let y = pt[1] as f64;
    let w = m[2][0] * x + m[2][1] * y + m[2][2];
    let inv_w = if w.abs() > 1e-12 { 1.0 / w } else { 1.0 };
    let ox = (m[0][0] * x + m[0][1] * y + m[0][2]) * inv_w;
    let oy = (m[1][0] * x + m[1][1] * y + m[1][2]) * inv_w;
    [ox as f32, oy as f32]
}

fn mat3_to_array(m: &Matrix3<f64>) -> [[f64; 3]; 3] {
    [
        [m[(0, 0)], m[(0, 1)], m[(0, 2)]],
        [m[(1, 0)], m[(1, 1)], m[(1, 2)]],
        [m[(2, 0)], m[(2, 1)], m[(2, 2)]],
    ]
}

#[inline]
fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}
