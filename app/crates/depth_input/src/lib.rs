mod mock;
mod orbbec;
mod recorder;
mod registry;

pub use mock::{
    MockBallImpact, MockDepthDriver, MockFlashPattern, MockFloorPlayer, MockSimHandle,
    MockSurfaceMode,
};
pub use orbbec::{orbbec_loaded_sdk_dir, orbbec_runtime_status, set_orbbec_sdk_hint};
pub use recorder::{DepthRecorder, RecordedDepthDriver};
pub use registry::{DepthDriverRegistry, DriverFactory};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Pinhole depth camera intrinsics aligned with the depth image grid.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraIntrinsics {
    pub fx: f32,
    pub fy: f32,
    pub cx: f32,
    pub cy: f32,
    pub width: u32,
    pub height: u32,
}

impl CameraIntrinsics {
    /// Default intrinsics approximating an Orbbec Gemini 335 at 848x480 (~86° x 55° FOV).
    pub fn gemini_335_default() -> Self {
        Self {
            fx: 458.0,
            fy: 458.0,
            cx: 424.0,
            cy: 240.0,
            width: 848,
            height: 480,
        }
    }

    /// Unproject a pixel `(u, v)` with depth `z_mm` into 3D camera-space coordinates (mm).
    #[inline]
    pub fn unproject_mm(&self, u: f32, v: f32, z_mm: f32) -> [f32; 3] {
        let x = (u - self.cx) * z_mm / self.fx;
        let y = (v - self.cy) * z_mm / self.fy;
        [x, y, z_mm]
    }

    /// Project a 3D camera-space point (mm) onto pixel coordinates `(u, v)`.
    #[inline]
    pub fn project_mm(&self, p_mm: [f32; 3]) -> Option<[f32; 2]> {
        if p_mm[2] <= 1.0 {
            return None;
        }
        let u = p_mm[0] * self.fx / p_mm[2] + self.cx;
        let v = p_mm[1] * self.fy / p_mm[2] + self.cy;
        Some([u, v])
    }
}

/// 16-bit millimeter depth map; `0` denotes invalid/shadow/no-return pixels.
#[derive(Clone, Debug)]
pub struct DepthFrame {
    pub width: u32,
    pub height: u32,
    pub data_mm: Vec<u16>,
    pub timestamp_ms: u64,
    pub intrinsics: CameraIntrinsics,
}

/// Depth-to-Color (D2C) aligned RGB8 frame where pixel `(u, v)` maps 1:1 to `DepthFrame (u, v)`.
/// Used during setup/calibration so projected crosshairs and flash markers are visible.
#[derive(Clone, Debug)]
pub struct ColorFrame {
    pub width: u32,
    pub height: u32,
    pub rgb8: Vec<u8>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriverKind {
    Mock,
    Recorded,
    Orbbec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connected,
    Reconnecting,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraDescriptor {
    pub id: String,
    pub name: String,
    pub driver_kind: DriverKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub enable_color: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            width: 848,
            height: 480,
            fps: 60,
            enable_color: true,
        }
    }
}

#[derive(Debug, Error)]
pub enum DepthError {
    #[error("camera device not found: {0}")]
    DeviceNotFound(String),
    #[error("invalid stream configuration: {0}")]
    InvalidConfig(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt depthclip file: {0}")]
    CorruptClip(String),
    #[error("hardware SDK error: {0}")]
    Hardware(String),
}

pub trait DepthSource: Send {
    fn descriptor(&self) -> &CameraDescriptor;
    fn connection_state(&self) -> ConnectionState;
    fn start(&mut self, config: StreamConfig) -> Result<(), DepthError>;
    fn set_color_enabled(&mut self, enabled: bool);
    fn try_next_depth_frame(&mut self) -> Option<DepthFrame>;
    fn try_next_color_frame(&mut self) -> Option<ColorFrame>;
    fn stop(&mut self);
    /// Optional human-readable last connection/stream error for Operator UI diagnostics.
    fn last_error(&self) -> Option<String> {
        None
    }
    /// True when the OS blocked raw USB depth access and requires administrator authorization.
    fn needs_admin_usb_permission(&self) -> bool {
        false
    }
}
