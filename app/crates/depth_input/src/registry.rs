use crate::{
    CameraDescriptor, DepthError, DepthSource, MockDepthDriver, MockSimHandle, MockSurfaceMode,
    RecordedDepthDriver,
};
use std::path::PathBuf;

/// Factory trait for registering pluggable depth camera backends.
pub trait DriverFactory: Send + Sync {
    fn discover(&self) -> Vec<CameraDescriptor>;
    fn open(&self, device_id: &str) -> Result<Box<dyn DepthSource>, DepthError>;
}

/// Pluggable registry discovering and instantiating depth sources without leaking vendor SDK types.
#[derive(Default)]
pub struct DepthDriverRegistry {
    factories: Vec<Box<dyn DriverFactory>>,
    recorded_clips: Vec<PathBuf>,
}

impl DepthDriverRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_builtin_drivers() -> Self {
        let mut reg = Self::new();
        // Register real hardware drivers first so connected cameras appear at the top of discovery lists.
        reg.register_factory(Box::new(crate::orbbec::OrbbecFactory));
        reg.register_factory(Box::new(MockFactory));
        reg
    }

    pub fn register_factory(&mut self, factory: Box<dyn DriverFactory>) {
        self.factories.push(factory);
    }

    pub fn add_recorded_clip(&mut self, path: PathBuf) {
        if !self.recorded_clips.contains(&path) {
            self.recorded_clips.push(path);
        }
    }

    pub fn discover(&self) -> Vec<CameraDescriptor> {
        let mut out = Vec::new();
        for f in &self.factories {
            out.extend(f.discover());
        }
        for path in &self.recorded_clips {
            if let Ok(driver) = RecordedDepthDriver::open(path) {
                out.push(driver.descriptor().clone());
            }
        }
        out
    }

    pub fn open(&self, device_id: &str) -> Result<Box<dyn DepthSource>, DepthError> {
        if let Some(clip_path) = device_id.strip_prefix("recorded:") {
            let driver = RecordedDepthDriver::open(std::path::Path::new(clip_path))?;
            return Ok(Box::new(driver));
        }
        for f in &self.factories {
            if let Ok(src) = f.open(device_id) {
                return Ok(src);
            }
        }
        Err(DepthError::DeviceNotFound(device_id.to_string()))
    }

    /// Convenience helper to open `MockDepthDriver` alongside its interactive `MockSimHandle`.
    pub fn open_mock_with_handle(mode: MockSurfaceMode) -> (Box<dyn DepthSource>, MockSimHandle) {
        let (driver, handle) = MockDepthDriver::new(mode);
        (Box::new(driver), handle)
    }
}

struct MockFactory;

impl DriverFactory for MockFactory {
    fn discover(&self) -> Vec<CameraDescriptor> {
        let (wall, _) = MockDepthDriver::new(MockSurfaceMode::Wall);
        let (floor, _) = MockDepthDriver::new(MockSurfaceMode::Floor);
        vec![wall.descriptor().clone(), floor.descriptor().clone()]
    }

    fn open(&self, device_id: &str) -> Result<Box<dyn DepthSource>, DepthError> {
        match device_id {
            "mock-angled-wall" => Ok(Box::new(MockDepthDriver::new(MockSurfaceMode::Wall).0)),
            "mock-angled-floor" => Ok(Box::new(MockDepthDriver::new(MockSurfaceMode::Floor).0)),
            _ => Err(DepthError::DeviceNotFound(device_id.to_string())),
        }
    }
}
