//! Pure-Rust dynamic runtime driver for Orbbec Gemini 335 via OrbbecSDK v2 (`libOrbbecSDK`).
//!
//! Loads `libOrbbecSDK.dylib` (macOS) or `libOrbbecSDK.so` (Linux) dynamically at runtime using
//! `libloading` so default builds remain 100% pure Rust with zero C++/CMake build prerequisites,
//! while automatically discovering and streaming from connected Orbbec Gemini 335 cameras when
//! OrbbecSDK v2 (or OrbbecViewer) is present on the machine.
//!
//! No SDK FFI types ever leave this module.

use crate::{
    CameraDescriptor, CameraIntrinsics, ColorFrame, ConnectionState, DepthError, DepthFrame,
    DepthSource, DriverFactory, DriverKind, StreamConfig,
};
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STATE_DISCONNECTED: u8 = 0;
const STATE_CONNECTED: u8 = 1;
const STATE_RECONNECTING: u8 = 2;

// Exact OrbbecSDK v2 C enum constants from `include/libobsensor/h/ObTypes.h`.
const OB_SENSOR_COLOR: c_int = 2;
const OB_SENSOR_DEPTH: c_int = 3;

const OB_FORMAT_UNKNOWN: c_int = -1;
const OB_FORMAT_YUYV: c_int = 0;
const OB_FORMAT_YUY2: c_int = 1;
const OB_FORMAT_UYVY: c_int = 2;
const OB_FORMAT_NV12: c_int = 3;
const OB_FORMAT_NV21: c_int = 4;
const OB_FORMAT_MJPG: c_int = 5;
const OB_FORMAT_Y16: c_int = 8;
const OB_FORMAT_I420: c_int = 15;
const OB_FORMAT_RGB: c_int = 22;
const OB_FORMAT_BGR: c_int = 23;
const OB_FORMAT_BGRA: c_int = 25;
const OB_FORMAT_Z16: c_int = 28;
const OB_FORMAT_RGBA: c_int = 31;

const ALIGN_D2C_HW_MODE: c_int = 1;
const ALIGN_D2C_SW_MODE: c_int = 2;

const OB_LOG_SEVERITY_ERROR: c_int = 3;
const OB_FRAME_AGGREGATE_OUTPUT_ANY_SITUATION: c_int = 2;

// Opaque C handles.
type ObContext = c_void;
type ObDeviceList = c_void;
type ObDevice = c_void;
type ObPipeline = c_void;
type ObConfig = c_void;
type ObStreamProfileList = c_void;
type ObStreamProfile = c_void;
type ObFrame = c_void;
type ObFilter = c_void;
type ObError = c_void;

/// Matches `OBCameraIntrinsic` from `ObTypes.h` (`#pragma pack(push, 1)` -> 20 bytes, no padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct ObCameraIntrinsic {
    fx: f32,
    fy: f32,
    cx: f32,
    cy: f32,
    width: i16,
    height: i16,
}

#[allow(dead_code)]
struct OrbbecApi {
    // Keep library handle alive for the lifetime of the loaded function pointers.
    _lib: Library,
    loaded_path: PathBuf,

    ob_set_logger_severity: unsafe extern "C" fn(c_int, *mut *mut ObError),
    ob_error_get_message: unsafe extern "C" fn(*const ObError) -> *const c_char,
    ob_delete_error: unsafe extern "C" fn(*mut ObError),

    ob_create_context: unsafe extern "C" fn(*mut *mut ObError) -> *mut ObContext,
    ob_delete_context: unsafe extern "C" fn(*mut ObContext, *mut *mut ObError),
    ob_query_device_list:
        unsafe extern "C" fn(*mut ObContext, *mut *mut ObError) -> *mut ObDeviceList,
    ob_delete_device_list: unsafe extern "C" fn(*mut ObDeviceList, *mut *mut ObError),

    ob_device_list_get_count: unsafe extern "C" fn(*const ObDeviceList, *mut *mut ObError) -> u32,
    ob_device_list_get_device_name:
        unsafe extern "C" fn(*const ObDeviceList, u32, *mut *mut ObError) -> *const c_char,
    ob_device_list_get_device_serial_number:
        unsafe extern "C" fn(*const ObDeviceList, u32, *mut *mut ObError) -> *const c_char,
    ob_device_list_get_device_connection_type:
        unsafe extern "C" fn(*const ObDeviceList, u32, *mut *mut ObError) -> *const c_char,
    ob_device_list_get_device:
        unsafe extern "C" fn(*const ObDeviceList, u32, *mut *mut ObError) -> *mut ObDevice,
    ob_device_list_get_device_by_serial_number: unsafe extern "C" fn(
        *const ObDeviceList,
        *const c_char,
        *mut *mut ObError,
    ) -> *mut ObDevice,
    ob_delete_device: unsafe extern "C" fn(*mut ObDevice, *mut *mut ObError),

    ob_create_pipeline_with_device:
        unsafe extern "C" fn(*const ObDevice, *mut *mut ObError) -> *mut ObPipeline,
    ob_delete_pipeline: unsafe extern "C" fn(*mut ObPipeline, *mut *mut ObError),
    ob_pipeline_start_with_config:
        unsafe extern "C" fn(*mut ObPipeline, *const ObConfig, *mut *mut ObError),
    ob_pipeline_stop: unsafe extern "C" fn(*mut ObPipeline, *mut *mut ObError),
    ob_pipeline_wait_for_frameset:
        unsafe extern "C" fn(*mut ObPipeline, u32, *mut *mut ObError) -> *mut ObFrame,
    ob_pipeline_get_stream_profile_list:
        unsafe extern "C" fn(*const ObPipeline, c_int, *mut *mut ObError) -> *mut ObStreamProfileList,
    ob_pipeline_enable_frame_sync: unsafe extern "C" fn(*mut ObPipeline, *mut *mut ObError),
    ob_get_d2c_depth_profile_list: Option<
        unsafe extern "C" fn(
            *const ObPipeline,
            *const ObStreamProfile,
            c_int,
            *mut *mut ObError,
        ) -> *mut ObStreamProfileList,
    >,

    ob_create_config: unsafe extern "C" fn(*mut *mut ObError) -> *mut ObConfig,
    ob_delete_config: unsafe extern "C" fn(*mut ObConfig, *mut *mut ObError),
    ob_config_enable_stream_with_stream_profile:
        unsafe extern "C" fn(*mut ObConfig, *const ObStreamProfile, *mut *mut ObError),
    ob_config_set_align_mode: unsafe extern "C" fn(*mut ObConfig, c_int, *mut *mut ObError),
    ob_config_set_depth_scale_after_align_require:
        unsafe extern "C" fn(*mut ObConfig, bool, *mut *mut ObError),
    ob_config_set_frame_aggregate_output_mode:
        unsafe extern "C" fn(*mut ObConfig, c_int, *mut *mut ObError),

    ob_stream_profile_list_get_count:
        unsafe extern "C" fn(*const ObStreamProfileList, *mut *mut ObError) -> u32,
    ob_stream_profile_list_get_profile:
        unsafe extern "C" fn(*const ObStreamProfileList, c_int, *mut *mut ObError) -> *mut ObStreamProfile,
    ob_stream_profile_list_get_video_stream_profile: unsafe extern "C" fn(
        *const ObStreamProfileList,
        c_int,
        c_int,
        c_int,
        c_int,
        *mut *mut ObError,
    ) -> *mut ObStreamProfile,
    ob_delete_stream_profile_list: unsafe extern "C" fn(*const ObStreamProfileList, *mut *mut ObError),
    ob_delete_stream_profile: unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError),
    ob_video_stream_profile_get_intrinsic:
        unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError) -> ObCameraIntrinsic,
    ob_video_stream_profile_get_width:
        unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError) -> u32,
    ob_video_stream_profile_get_height:
        unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError) -> u32,
    ob_video_stream_profile_get_fps:
        unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError) -> u32,
    ob_stream_profile_get_format:
        unsafe extern "C" fn(*const ObStreamProfile, *mut *mut ObError) -> c_int,

    ob_frameset_get_depth_frame:
        unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> *mut ObFrame,
    ob_frameset_get_color_frame:
        unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> *mut ObFrame,
    ob_delete_frame: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError),
    ob_frame_get_format: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> c_int,
    ob_frame_get_data: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> *mut u8,
    ob_frame_get_data_size: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> u32,
    ob_frame_get_stream_profile:
        unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> *mut ObStreamProfile,
    ob_video_frame_get_width: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> u32,
    ob_video_frame_get_height: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> u32,
    ob_depth_frame_get_value_scale: unsafe extern "C" fn(*const ObFrame, *mut *mut ObError) -> f32,

    // Optional post-processing filter API (used for MJPEG -> RGB decoding if needed).
    ob_create_filter: Option<
        unsafe extern "C" fn(*const c_char, *mut *mut ObError) -> *mut ObFilter,
    >,
    ob_delete_filter: Option<unsafe extern "C" fn(*mut ObFilter, *mut *mut ObError)>,
    ob_filter_set_config_value: Option<
        unsafe extern "C" fn(*mut ObFilter, *const c_char, c_double, *mut *mut ObError),
    >,
    ob_filter_process: Option<
        unsafe extern "C" fn(*mut ObFilter, *const ObFrame, *mut *mut ObError) -> *mut ObFrame,
    >,
}

// All function pointers inside `OrbbecApi` point to static C symbols in the loaded shared library.
unsafe impl Send for OrbbecApi {}
unsafe impl Sync for OrbbecApi {}

static LOADED_API: OnceLock<Result<Arc<OrbbecApi>, String>> = OnceLock::new();
static SDK_HINT_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Sets an explicit path to `libOrbbecSDK` (file or containing directory) before first SDK load.
pub fn set_orbbec_sdk_hint(path: PathBuf) {
    let _ = SDK_HINT_PATH.set(path);
}

/// Returns the directory containing the currently loaded `libOrbbecSDK` library, if loaded.
pub fn orbbec_loaded_sdk_dir() -> Option<PathBuf> {
    let api = load_orbbec_api().ok()?;
    api.loaded_path.parent().map(|p| p.to_path_buf())
}

/// Returns human-readable status of the dynamically loaded OrbbecSDK v2 runtime library.
pub fn orbbec_runtime_status() -> Result<String, String> {
    match load_orbbec_api() {
        Ok(api) => Ok(format!("OrbbecSDK loaded ({})", api.loaded_path.display())),
        Err(e) => Err(e),
    }
}

fn load_orbbec_api() -> Result<Arc<OrbbecApi>, String> {
    LOADED_API
        .get_or_init(|| unsafe { try_load_orbbec_api() })
        .clone()
}

unsafe fn load_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    let sym: Symbol<'_, T> = lib
        .get(name)
        .map_err(|e| format!("missing symbol {}: {e}", String::from_utf8_lossy(name)))?;
    Ok(*sym)
}

unsafe fn try_load_orbbec_api() -> Result<Arc<OrbbecApi>, String> {
    let candidates = find_sdk_library_candidates();
    let mut existing_file_err: Option<String> = None;
    let mut last_err = String::from("libOrbbecSDK not found in bundled runtime or system paths");

    for path in candidates {
        if has_unapproved_macos_quarantine(&path) {
            tracing::warn!(
                path = %path.display(),
                "Skipping quarantined libOrbbecSDK candidate to avoid macOS Gatekeeper stall"
            );
            let msg = format!(
                "{} is quarantined by macOS Gatekeeper (unapproved)",
                path.display()
            );
            if existing_file_err.is_none() {
                existing_file_err = Some(msg.clone());
            }
            last_err = msg;
            continue;
        }
        match Library::new(&path) {
            Ok(lib) => {
                let api = OrbbecApi {
                    ob_set_logger_severity: load_sym(&lib, b"ob_set_logger_severity\0")?,
                    ob_error_get_message: load_sym(&lib, b"ob_error_get_message\0")?,
                    ob_delete_error: load_sym(&lib, b"ob_delete_error\0")?,
                    ob_create_context: load_sym(&lib, b"ob_create_context\0")?,
                    ob_delete_context: load_sym(&lib, b"ob_delete_context\0")?,
                    ob_query_device_list: load_sym(&lib, b"ob_query_device_list\0")?,
                    ob_delete_device_list: load_sym(&lib, b"ob_delete_device_list\0")?,
                    ob_device_list_get_count: load_sym(&lib, b"ob_device_list_get_count\0")?,
                    ob_device_list_get_device_name: load_sym(
                        &lib,
                        b"ob_device_list_get_device_name\0",
                    )?,
                    ob_device_list_get_device_serial_number: load_sym(
                        &lib,
                        b"ob_device_list_get_device_serial_number\0",
                    )?,
                    ob_device_list_get_device_connection_type: load_sym(
                        &lib,
                        b"ob_device_list_get_device_connection_type\0",
                    )?,
                    ob_device_list_get_device: load_sym(&lib, b"ob_device_list_get_device\0")?,
                    ob_device_list_get_device_by_serial_number: load_sym(
                        &lib,
                        b"ob_device_list_get_device_by_serial_number\0",
                    )?,
                    ob_delete_device: load_sym(&lib, b"ob_delete_device\0")?,
                    ob_create_pipeline_with_device: load_sym(
                        &lib,
                        b"ob_create_pipeline_with_device\0",
                    )?,
                    ob_delete_pipeline: load_sym(&lib, b"ob_delete_pipeline\0")?,
                    ob_pipeline_start_with_config: load_sym(
                        &lib,
                        b"ob_pipeline_start_with_config\0",
                    )?,
                    ob_pipeline_stop: load_sym(&lib, b"ob_pipeline_stop\0")?,
                    ob_pipeline_wait_for_frameset: load_sym(
                        &lib,
                        b"ob_pipeline_wait_for_frameset\0",
                    )?,
                    ob_pipeline_get_stream_profile_list: load_sym(
                        &lib,
                        b"ob_pipeline_get_stream_profile_list\0",
                    )?,
                    ob_pipeline_enable_frame_sync: load_sym(
                        &lib,
                        b"ob_pipeline_enable_frame_sync\0",
                    )?,
                    ob_get_d2c_depth_profile_list: load_sym(
                        &lib,
                        b"ob_get_d2c_depth_profile_list\0",
                    )
                    .ok(),
                    ob_create_config: load_sym(&lib, b"ob_create_config\0")?,
                    ob_delete_config: load_sym(&lib, b"ob_delete_config\0")?,
                    ob_config_enable_stream_with_stream_profile: load_sym(
                        &lib,
                        b"ob_config_enable_stream_with_stream_profile\0",
                    )?,
                    ob_config_set_align_mode: load_sym(&lib, b"ob_config_set_align_mode\0")?,
                    ob_config_set_depth_scale_after_align_require: load_sym(
                        &lib,
                        b"ob_config_set_depth_scale_after_align_require\0",
                    )?,
                    ob_config_set_frame_aggregate_output_mode: load_sym(
                        &lib,
                        b"ob_config_set_frame_aggregate_output_mode\0",
                    )?,
                    ob_stream_profile_list_get_count: load_sym(
                        &lib,
                        b"ob_stream_profile_list_get_count\0",
                    )?,
                    ob_stream_profile_list_get_profile: load_sym(
                        &lib,
                        b"ob_stream_profile_list_get_profile\0",
                    )?,
                    ob_stream_profile_list_get_video_stream_profile: load_sym(
                        &lib,
                        b"ob_stream_profile_list_get_video_stream_profile\0",
                    )?,
                    ob_delete_stream_profile_list: load_sym(
                        &lib,
                        b"ob_delete_stream_profile_list\0",
                    )?,
                    ob_delete_stream_profile: load_sym(&lib, b"ob_delete_stream_profile\0")?,
                    ob_video_stream_profile_get_intrinsic: load_sym(
                        &lib,
                        b"ob_video_stream_profile_get_intrinsic\0",
                    )?,
                    ob_video_stream_profile_get_width: load_sym(
                        &lib,
                        b"ob_video_stream_profile_get_width\0",
                    )?,
                    ob_video_stream_profile_get_height: load_sym(
                        &lib,
                        b"ob_video_stream_profile_get_height\0",
                    )?,
                    ob_video_stream_profile_get_fps: load_sym(
                        &lib,
                        b"ob_video_stream_profile_get_fps\0",
                    )?,
                    ob_stream_profile_get_format: load_sym(
                        &lib,
                        b"ob_stream_profile_get_format\0",
                    )?,
                    ob_frameset_get_depth_frame: load_sym(
                        &lib,
                        b"ob_frameset_get_depth_frame\0",
                    )?,
                    ob_frameset_get_color_frame: load_sym(
                        &lib,
                        b"ob_frameset_get_color_frame\0",
                    )?,
                    ob_delete_frame: load_sym(&lib, b"ob_delete_frame\0")?,
                    ob_frame_get_format: load_sym(&lib, b"ob_frame_get_format\0")?,
                    ob_frame_get_data: load_sym(&lib, b"ob_frame_get_data\0")?,
                    ob_frame_get_data_size: load_sym(&lib, b"ob_frame_get_data_size\0")?,
                    ob_frame_get_stream_profile: load_sym(
                        &lib,
                        b"ob_frame_get_stream_profile\0",
                    )?,
                    ob_video_frame_get_width: load_sym(&lib, b"ob_video_frame_get_width\0")?,
                    ob_video_frame_get_height: load_sym(&lib, b"ob_video_frame_get_height\0")?,
                    ob_depth_frame_get_value_scale: load_sym(
                        &lib,
                        b"ob_depth_frame_get_value_scale\0",
                    )?,
                    ob_create_filter: load_sym(&lib, b"ob_create_filter\0").ok(),
                    ob_delete_filter: load_sym(&lib, b"ob_delete_filter\0").ok(),
                    ob_filter_set_config_value: load_sym(&lib, b"ob_filter_set_config_value\0").ok(),
                    ob_filter_process: load_sym(&lib, b"ob_filter_process\0").ok(),
                    _lib: lib,
                    loaded_path: path.clone(),
                };

                // Silence verbose SDK stdout logging so CLI output stays clean.
                let mut err: *mut ObError = ptr::null_mut();
                (api.ob_set_logger_severity)(OB_LOG_SEVERITY_ERROR, &mut err);
                api.clear_error(&mut err);

                tracing::info!(path = %path.display(), "Loaded OrbbecSDK v2 runtime library");
                return Ok(Arc::new(api));
            }
            Err(e) => {
                let msg = format!("{}: {e}", path.display());
                if path.is_absolute() && existing_file_err.is_none() {
                    existing_file_err = Some(msg.clone());
                }
                last_err = msg;
            }
        }
    }

    Err(existing_file_err.unwrap_or(last_err))
}

fn find_sdk_library_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let lib_names: &[&str] = if cfg!(target_os = "macos") {
        &["libOrbbecSDK.dylib", "libOrbbecSDK.2.dylib"]
    } else if cfg!(target_os = "windows") {
        &["OrbbecSDK.dll"]
    } else {
        &["libOrbbecSDK.so", "libOrbbecSDK.so.2"]
    };

    // Highest priority: explicit CLI/runtime hint (used when relaunched with macOS admin approval).
    if let Some(hint) = SDK_HINT_PATH.get() {
        if hint.is_file() {
            out.push(hint.clone());
        } else if hint.is_dir() {
            for name in lib_names {
                let p = hint.join(name);
                if p.is_file() && !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }

    if let Ok(p) = std::env::var("ORBBEC_SDK_LIB") {
        let pb = PathBuf::from(p);
        if pb.is_file() && !out.contains(&pb) {
            out.push(pb);
        }
    }
    if let Ok(dir) = std::env::var("ORBBEC_SDK_DIR") {
        let base = PathBuf::from(dir);
        for sub in ["", "lib", "lib/macOS", "lib/linux_x64", "lib/arm64"] {
            for name in lib_names {
                let p = if sub.is_empty() {
                    base.join(name)
                } else {
                    base.join(sub).join(name)
                };
                if p.is_file() {
                    out.push(p);
                }
            }
        }
    }

    // Check next to executable and bundled workspace `vendor/orbbec_sdk/lib`.
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent().map(|p| p.to_path_buf());
        for depth in 0..5 {
            if let Some(ref dir) = cur {
                let subs: &[&str] = if depth == 0 {
                    &["", "lib", "../lib", "vendor/orbbec_sdk/lib"]
                } else {
                    &["vendor/orbbec_sdk/lib"]
                };
                for sub in subs {
                    for name in lib_names {
                        let p = if sub.is_empty() {
                            dir.join(name)
                        } else {
                            dir.join(sub).join(name)
                        };
                        if p.is_file() && !out.contains(&p) {
                            out.push(p);
                        }
                    }
                }
                cur = dir.parent().map(|p| p.to_path_buf());
            } else {
                break;
            }
        }
    }

    // Also check relative to compile-time workspace root (`crates/depth_input/../../vendor/orbbec_sdk/lib`).
    let manifest_vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/orbbec_sdk/lib");
    for name in lib_names {
        let p = manifest_vendor.join(name);
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    }

    let std_dirs = [
        "/usr/local/lib",
        "/opt/homebrew/lib",
        "/usr/lib",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ];
    for dir in std_dirs {
        for name in lib_names {
            let p = Path::new(dir).join(name);
            if p.is_file() {
                out.push(p);
            }
        }
    }

    // Check common user-downloaded OrbbecViewer / OrbbecSDK folders (e.g., ~/Downloads/OrbbecViewer*).
    let mut scan_roots: Vec<PathBuf> = vec![PathBuf::from("/Applications"), PathBuf::from("/opt")];
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        scan_roots.push(h.join("Downloads"));
        scan_roots.push(h.join("Applications"));
        scan_roots.push(h.join("Documents"));
    }

    let mut discovered_dirs = Vec::new();
    for root in scan_roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if fname.contains("orbbec") {
                    discovered_dirs.push(p);
                }
            }
        }
    }
    // Sort descending so newer version folders (e.g. v2.10.6) are tried first.
    discovered_dirs.sort();
    discovered_dirs.reverse();
    for dir in discovered_dirs {
        for sub in ["", "lib", "Contents/MacOS", "Contents/Frameworks"] {
            for name in lib_names {
                let p = if sub.is_empty() {
                    dir.join(name)
                } else {
                    dir.join(sub).join(name)
                };
                if p.is_file() {
                    out.push(p);
                }
            }
        }
    }

    // Finally try bare library names (lets dynamic linker resolve via DYLD_LIBRARY_PATH / LD_LIBRARY_PATH).
    for name in lib_names {
        out.push(PathBuf::from(name));
    }

    out
}

/// On macOS, calling `dlopen` on a downloaded dylib (or one whose `extensions/*.dylib` plugins)
/// carries `com.apple.quarantine` without the user-approved bit (`0x0040`) causes dyld to block
/// indefinitely waiting on Gatekeeper. Perform a read-only `getxattr` check first so we safely
/// skip unapproved candidates instead of hanging the app or tests.
#[cfg(target_os = "macos")]
fn has_unapproved_macos_quarantine(dylib_path: &Path) -> bool {
    if file_has_unapproved_quarantine(dylib_path) {
        return true;
    }
    if let Some(parent) = dylib_path.parent() {
        let ext_dir = parent.join("extensions");
        if ext_dir.is_dir() && dir_has_unapproved_quarantine(&ext_dir) {
            return true;
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn dir_has_unapproved_quarantine(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if dir_has_unapproved_quarantine(&p) {
                return true;
            }
        } else if p.extension().and_then(|s| s.to_str()) == Some("dylib")
            && file_has_unapproved_quarantine(&p)
        {
            return true;
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn file_has_unapproved_quarantine(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
            position: u32,
            options: c_int,
        ) -> isize;
    }
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(cpath) = CString::new(resolved.as_os_str().as_bytes()) else {
        return false;
    };
    let mut buf = [0u8; 256];
    let n = unsafe {
        getxattr(
            cpath.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
            0,
            0,
        )
    };
    if n <= 0 {
        return false;
    }
    let text = String::from_utf8_lossy(&buf[..n as usize]);
    let flags_hex = text.split(';').next().unwrap_or("");
    let flags = u32::from_str_radix(flags_hex, 16).unwrap_or(0);
    // QTN_FLAG_USER_APPROVED = 0x0040. If not set, Gatekeeper will block `dlopen`.
    (flags & 0x0040) == 0
}

#[cfg(not(target_os = "macos"))]
fn has_unapproved_macos_quarantine(_dylib_path: &Path) -> bool {
    false
}

impl OrbbecApi {
    unsafe fn take_error(&self, err: &mut *mut ObError) -> Option<String> {
        if err.is_null() {
            return None;
        }
        let msg_ptr = (self.ob_error_get_message)(*err);
        let msg = if msg_ptr.is_null() {
            "unknown OrbbecSDK error".to_string()
        } else {
            CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
        };
        (self.ob_delete_error)(*err);
        *err = ptr::null_mut();
        Some(msg)
    }

    unsafe fn clear_error(&self, err: &mut *mut ObError) {
        if !err.is_null() {
            (self.ob_delete_error)(*err);
            *err = ptr::null_mut();
        }
    }

    unsafe fn cstr_to_string(ptr: *const c_char) -> String {
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().trim().to_string()
        }
    }
}

pub struct OrbbecFactory;

impl DriverFactory for OrbbecFactory {
    fn discover(&self) -> Vec<CameraDescriptor> {
        let Ok(api) = load_orbbec_api() else {
            return Vec::new();
        };
        unsafe { discover_devices(&api) }
    }

    fn open(&self, device_id: &str) -> Result<Box<dyn DepthSource>, DepthError> {
        if !device_id.starts_with("orbbec:") {
            return Err(DepthError::DeviceNotFound(device_id.to_string()));
        }
        let api = load_orbbec_api().map_err(DepthError::Hardware)?;
        let discovered = unsafe { discover_devices(&api) };
        let desc = discovered
            .into_iter()
            .find(|d| d.id == device_id)
            .unwrap_or_else(|| CameraDescriptor {
                id: device_id.to_string(),
                name: "Orbbec Gemini 335 (Hardware)".into(),
                driver_kind: DriverKind::Orbbec,
            });
        Ok(Box::new(OrbbecGemini335Driver::new(desc, api)))
    }
}

unsafe fn discover_devices(api: &OrbbecApi) -> Vec<CameraDescriptor> {
    let mut err: *mut ObError = ptr::null_mut();
    let ctx = (api.ob_create_context)(&mut err);
    if ctx.is_null() || api.take_error(&mut err).is_some() {
        return Vec::new();
    }

    let list = (api.ob_query_device_list)(ctx, &mut err);
    if list.is_null() || api.take_error(&mut err).is_some() {
        (api.ob_delete_context)(ctx, &mut err);
        api.clear_error(&mut err);
        return Vec::new();
    }

    let count = (api.ob_device_list_get_count)(list, &mut err);
    if api.take_error(&mut err).is_some() {
        (api.ob_delete_device_list)(list, &mut err);
        api.clear_error(&mut err);
        (api.ob_delete_context)(ctx, &mut err);
        api.clear_error(&mut err);
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let name_ptr = (api.ob_device_list_get_device_name)(list, i, &mut err);
        api.clear_error(&mut err);
        let sn_ptr = (api.ob_device_list_get_device_serial_number)(list, i, &mut err);
        api.clear_error(&mut err);
        let conn_ptr = (api.ob_device_list_get_device_connection_type)(list, i, &mut err);
        api.clear_error(&mut err);

        let name = OrbbecApi::cstr_to_string(name_ptr);
        let sn = OrbbecApi::cstr_to_string(sn_ptr);
        let conn = OrbbecApi::cstr_to_string(conn_ptr);

        let id = if sn.is_empty() {
            format!("orbbec:idx:{i}")
        } else {
            format!("orbbec:{sn}")
        };
        let display_name = if sn.is_empty() {
            format!("{} ({})", if name.is_empty() { "Orbbec Depth Camera" } else { &name }, conn)
        } else {
            format!(
                "{} (SN: {}, {})",
                if name.is_empty() { "Orbbec Depth Camera" } else { &name },
                sn,
                if conn.is_empty() { "USB" } else { &conn }
            )
        };
        out.push(CameraDescriptor {
            id,
            name: display_name,
            driver_kind: DriverKind::Orbbec,
        });
    }

    (api.ob_delete_device_list)(list, &mut err);
    api.clear_error(&mut err);
    (api.ob_delete_context)(ctx, &mut err);
    api.clear_error(&mut err);
    out
}

/// Non-blocking, USB hot-plug-resilient hardware driver for Orbbec Gemini 335 via OrbbecSDK v2.
pub struct OrbbecGemini335Driver {
    descriptor: CameraDescriptor,
    api: Arc<OrbbecApi>,
    state: Arc<AtomicU8>,
    last_err: Arc<Mutex<Option<String>>>,
    needs_admin: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    color_enabled: Arc<AtomicBool>,
    depth_rx: Option<Receiver<DepthFrame>>,
    color_rx: Option<Receiver<ColorFrame>>,
    worker: Option<JoinHandle<()>>,
}

impl OrbbecGemini335Driver {
    fn new(descriptor: CameraDescriptor, api: Arc<OrbbecApi>) -> Self {
        Self {
            descriptor,
            api,
            state: Arc::new(AtomicU8::new(STATE_DISCONNECTED)),
            last_err: Arc::new(Mutex::new(None)),
            needs_admin: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            color_enabled: Arc::new(AtomicBool::new(true)),
            depth_rx: None,
            color_rx: None,
            worker: None,
        }
    }
}

impl DepthSource for OrbbecGemini335Driver {
    fn descriptor(&self) -> &CameraDescriptor {
        &self.descriptor
    }

    fn connection_state(&self) -> ConnectionState {
        match self.state.load(Ordering::Relaxed) {
            STATE_CONNECTED => ConnectionState::Connected,
            STATE_RECONNECTING => ConnectionState::Reconnecting,
            _ => ConnectionState::Disconnected,
        }
    }

    fn start(&mut self, config: StreamConfig) -> Result<(), DepthError> {
        self.stop();
        self.stop_flag.store(false, Ordering::SeqCst);
        self.color_enabled.store(config.enable_color, Ordering::SeqCst);
        self.state.store(STATE_RECONNECTING, Ordering::Relaxed);

        // Capacity 2: drop oldest frame on backpressure so latency never accumulates.
        let (depth_tx, depth_rx) = bounded::<DepthFrame>(2);
        let (color_tx, color_rx) = bounded::<ColorFrame>(2);
        let depth_drain = depth_rx.clone();
        let color_drain = color_rx.clone();
        self.depth_rx = Some(depth_rx);
        self.color_rx = Some(color_rx);

        let api = Arc::clone(&self.api);
        let target_serial = self
            .descriptor
            .id
            .strip_prefix("orbbec:")
            .filter(|s| !s.is_empty() && !s.starts_with("idx:"))
            .map(|s| s.to_string());
        let state = Arc::clone(&self.state);
        let last_err = Arc::clone(&self.last_err);
        let needs_admin = Arc::clone(&self.needs_admin);
        needs_admin.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = last_err.lock() {
            *guard = None;
        }
        let stop_flag = Arc::clone(&self.stop_flag);
        let color_flag = Arc::clone(&self.color_enabled);

        let handle = thread::Builder::new()
            .name("orbbec-gemini335-capture".into())
            .spawn(move || {
                capture_loop(
                    api,
                    target_serial,
                    config,
                    state,
                    last_err,
                    needs_admin,
                    stop_flag,
                    color_flag,
                    depth_tx,
                    depth_drain,
                    color_tx,
                    color_drain,
                );
            })?;
        self.worker = Some(handle);
        Ok(())
    }

    fn set_color_enabled(&mut self, enabled: bool) {
        self.color_enabled.store(enabled, Ordering::Relaxed);
    }

    fn try_next_depth_frame(&mut self) -> Option<DepthFrame> {
        let rx = self.depth_rx.as_ref()?;
        let mut latest = None;
        while let Ok(f) = rx.try_recv() {
            latest = Some(f);
        }
        latest
    }

    fn try_next_color_frame(&mut self) -> Option<ColorFrame> {
        let rx = self.color_rx.as_ref()?;
        let mut latest = None;
        while let Ok(f) = rx.try_recv() {
            latest = Some(f);
        }
        latest
    }

    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.depth_rx = None;
        self.color_rx = None;
        self.state.store(STATE_DISCONNECTED, Ordering::Relaxed);
    }

    fn last_error(&self) -> Option<String> {
        self.last_err.lock().ok().and_then(|g| g.clone())
    }

    fn needs_admin_usb_permission(&self) -> bool {
        self.needs_admin.load(Ordering::Relaxed)
    }
}

impl Drop for OrbbecGemini335Driver {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ActiveSession {
    api: Arc<OrbbecApi>,
    ctx: *mut ObContext,
    device: *mut ObDevice,
    pipeline: *mut ObPipeline,
    mjpg_filter: *mut ObFilter,
    fallback_intrinsics: CameraIntrinsics,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        unsafe {
            let mut err: *mut ObError = ptr::null_mut();
            if !self.pipeline.is_null() {
                (self.api.ob_pipeline_stop)(self.pipeline, &mut err);
                self.api.clear_error(&mut err);
                (self.api.ob_delete_pipeline)(self.pipeline, &mut err);
                self.api.clear_error(&mut err);
                self.pipeline = ptr::null_mut();
            }
            if !self.mjpg_filter.is_null() {
                if let Some(del) = self.api.ob_delete_filter {
                    del(self.mjpg_filter, &mut err);
                    self.api.clear_error(&mut err);
                }
                self.mjpg_filter = ptr::null_mut();
            }
            if !self.device.is_null() {
                (self.api.ob_delete_device)(self.device, &mut err);
                self.api.clear_error(&mut err);
                self.device = ptr::null_mut();
            }
            if !self.ctx.is_null() {
                (self.api.ob_delete_context)(self.ctx, &mut err);
                self.api.clear_error(&mut err);
                self.ctx = ptr::null_mut();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    api: Arc<OrbbecApi>,
    target_serial: Option<String>,
    config: StreamConfig,
    state: Arc<AtomicU8>,
    last_err: Arc<Mutex<Option<String>>>,
    needs_admin: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    color_flag: Arc<AtomicBool>,
    depth_tx: Sender<DepthFrame>,
    depth_drain: Receiver<DepthFrame>,
    color_tx: Sender<ColorFrame>,
    color_drain: Receiver<ColorFrame>,
) {
    let start_time = Instant::now();
    let diagnostics_enabled = std::env::var_os("DEPTH_ARCADE_PERF_DIAGNOSTICS").is_some();
    let mut diagnostic_window_started = Instant::now();
    let mut diagnostic_framesets = 0u32;
    let mut diagnostic_depth_frames = 0u32;

    while !stop_flag.load(Ordering::Relaxed) {
        let want_color = color_flag.load(Ordering::Relaxed);
        let session_res = match open_session(
            Arc::clone(&api),
            target_serial.as_deref(),
            config,
            want_color,
        ) {
            Ok(s) => Ok(s),
            Err(e) if want_color && !is_usb_access_denied(&e) && !e.contains("no Orbbec camera") => {
                // On USB 2.0/2.1 links, simultaneous Depth + Color can exceed bus bandwidth;
                // fall back to Depth-only so 3D depth tracking still streams smoothly.
                tracing::warn!(error = %e, "Depth+Color start failed; retrying Depth-only");
                open_session(Arc::clone(&api), target_serial.as_deref(), config, false)
            }
            Err(e) => Err(e),
        };

        let session = match session_res {
            Ok(s) => {
                state.store(STATE_CONNECTED, Ordering::Relaxed);
                needs_admin.store(false, Ordering::Relaxed);
                if let Ok(mut g) = last_err.lock() {
                    *g = None;
                }
                tracing::info!("Orbbec Gemini 335 hardware stream started");
                s
            }
            Err(e) => {
                state.store(STATE_RECONNECTING, Ordering::Relaxed);
                let admin_needed = cfg!(target_os = "macos")
                    && is_usb_access_denied(&e)
                    && !is_running_as_root();
                needs_admin.store(admin_needed, Ordering::Relaxed);
                let friendly = format_orbbec_error(&e);
                if let Ok(mut g) = last_err.lock() {
                    *g = Some(friendly);
                }
                tracing::warn!(error = %e, "Orbbec camera open failed; retrying in 1s");
                sleep_interruptible(Duration::from_secs(1), &stop_flag);
                continue;
            }
        };

        let mut consecutive_timeouts = 0u32;

        while !stop_flag.load(Ordering::Relaxed) {
            unsafe {
                let mut err: *mut ObError = ptr::null_mut();
                let frameset =
                    (session.api.ob_pipeline_wait_for_frameset)(session.pipeline, 120, &mut err);
                if let Some(msg) = session.api.take_error(&mut err) {
                    if !frameset.is_null() {
                        (session.api.ob_delete_frame)(frameset, &mut err);
                        session.api.clear_error(&mut err);
                    }
                    tracing::warn!(error = %msg, "Orbbec frameset read error; reconnecting");
                    if let Ok(mut g) = last_err.lock() {
                        *g = Some(format_orbbec_error(&msg));
                    }
                    state.store(STATE_RECONNECTING, Ordering::Relaxed);
                    break;
                }

                if frameset.is_null() {
                    consecutive_timeouts += 1;
                    if consecutive_timeouts >= 25 {
                        tracing::warn!("Orbbec stream stalled (USB cable pull?); reconnecting");
                        state.store(STATE_RECONNECTING, Ordering::Relaxed);
                        break;
                    }
                    continue;
                }

                consecutive_timeouts = 0;
                if diagnostics_enabled {
                    diagnostic_framesets += 1;
                }
                let ts_ms = start_time.elapsed().as_millis() as u64;

                // Extract Depth Frame (16-bit mm, 0 = invalid).
                let depth_ptr = (session.api.ob_frameset_get_depth_frame)(frameset, &mut err);
                session.api.clear_error(&mut err);
                if !depth_ptr.is_null() {
                    if let Some(df) =
                        extract_depth_frame(&session.api, depth_ptr, ts_ms, session.fallback_intrinsics)
                    {
                        if diagnostics_enabled {
                            diagnostic_depth_frames += 1;
                        }
                        push_dropping_oldest(&depth_tx, &depth_drain, df);
                    }
                    (session.api.ob_delete_frame)(depth_ptr, &mut err);
                    session.api.clear_error(&mut err);
                }

                // Extract D2C-aligned Color Frame (RGB8) when enabled.
                if color_flag.load(Ordering::Relaxed) {
                    let color_ptr = (session.api.ob_frameset_get_color_frame)(frameset, &mut err);
                    session.api.clear_error(&mut err);
                    if !color_ptr.is_null() {
                        if let Some(cf) =
                            extract_color_frame(&session.api, color_ptr, session.mjpg_filter, ts_ms)
                        {
                            push_dropping_oldest(&color_tx, &color_drain, cf);
                        }
                        (session.api.ob_delete_frame)(color_ptr, &mut err);
                        session.api.clear_error(&mut err);
                    }
                }

                (session.api.ob_delete_frame)(frameset, &mut err);
                session.api.clear_error(&mut err);

                if diagnostics_enabled
                    && diagnostic_window_started.elapsed() >= Duration::from_secs(1)
                {
                    let elapsed = diagnostic_window_started.elapsed().as_secs_f64();
                    tracing::info!(
                        target: "performance",
                        capture_framesets_per_sec = diagnostic_framesets as f64 / elapsed,
                        capture_depth_frames_per_sec =
                            diagnostic_depth_frames as f64 / elapsed,
                        "PERF-DIAG Orbbec capture"
                    );
                    diagnostic_window_started = Instant::now();
                    diagnostic_framesets = 0;
                    diagnostic_depth_frames = 0;
                }
            }
        }

        drop(session);
        if !stop_flag.load(Ordering::Relaxed) {
            sleep_interruptible(Duration::from_secs(1), &stop_flag);
        }
    }

    state.store(STATE_DISCONNECTED, Ordering::Relaxed);
}

fn open_session(
    api: Arc<OrbbecApi>,
    target_serial: Option<&str>,
    stream_cfg: StreamConfig,
    enable_color: bool,
) -> Result<ActiveSession, String> {
    unsafe {
        let mut err: *mut ObError = ptr::null_mut();
        let ctx = (api.ob_create_context)(&mut err);
        if let Some(e) = api.take_error(&mut err) {
            return Err(format!("ob_create_context: {e}"));
        }
        if ctx.is_null() {
            return Err("ob_create_context returned null".into());
        }

        let dev_list = (api.ob_query_device_list)(ctx, &mut err);
        if let Some(e) = api.take_error(&mut err) {
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err(format!("ob_query_device_list: {e}"));
        }
        let count = (api.ob_device_list_get_count)(dev_list, &mut err);
        if let Some(e) = api.take_error(&mut err) {
            (api.ob_delete_device_list)(dev_list, &mut err);
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err(format!("ob_device_list_get_count: {e}"));
        }
        if count == 0 {
            (api.ob_delete_device_list)(dev_list, &mut err);
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err("no Orbbec camera connected over USB".into());
        }

        let mut device: *mut ObDevice = ptr::null_mut();
        if let Some(sn) = target_serial {
            if let Ok(csn) = CString::new(sn) {
                device = (api.ob_device_list_get_device_by_serial_number)(
                    dev_list,
                    csn.as_ptr(),
                    &mut err,
                );
                api.clear_error(&mut err);
            }
        }
        if device.is_null() {
            device = (api.ob_device_list_get_device)(dev_list, 0, &mut err);
        }
        let dev_err = api.take_error(&mut err);
        (api.ob_delete_device_list)(dev_list, &mut err);
        api.clear_error(&mut err);
        if let Some(e) = dev_err {
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err(format!("ob_device_list_get_device: {e}"));
        }
        if device.is_null() {
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err("failed to open Orbbec device handle".into());
        }

        let pipeline = (api.ob_create_pipeline_with_device)(device, &mut err);
        if let Some(e) = api.take_error(&mut err) {
            (api.ob_delete_device)(device, &mut err);
            (api.ob_delete_context)(ctx, &mut err);
            api.clear_error(&mut err);
            return Err(format!("ob_create_pipeline_with_device: {e}"));
        }

        let mut fallback_intrinsics = CameraIntrinsics::gemini_335_default();
        fallback_intrinsics.width = stream_cfg.width;
        fallback_intrinsics.height = stream_cfg.height;

        let mut session = ActiveSession {
            api: Arc::clone(&api),
            ctx,
            device,
            pipeline,
            mjpg_filter: ptr::null_mut(),
            fallback_intrinsics,
        };

        // Configure streams (depth @ 848x480@60 fallback 640x480@60/30, plus D2C color when enabled).
        let cfg = (api.ob_create_config)(&mut err);
        if let Some(e) = api.take_error(&mut err) {
            return Err(format!("ob_create_config: {e}"));
        }

        let mut selected_color_profile: *mut ObStreamProfile = ptr::null_mut();
        let mut selected_depth_profile: *mut ObStreamProfile = ptr::null_mut();
        let mut chosen_align_mode: Option<c_int> = None;

        if enable_color {
            let color_list = (api.ob_pipeline_get_stream_profile_list)(
                session.pipeline,
                OB_SENSOR_COLOR,
                &mut err,
            );
            api.clear_error(&mut err);
            if !color_list.is_null() {
                selected_color_profile = select_best_color_profile(&api, color_list, stream_cfg);
                (api.ob_delete_stream_profile_list)(color_list, &mut err);
                api.clear_error(&mut err);
            }

            // If we got a color profile, prefer a hardware-D2C-compatible depth profile so D2C aligns 1:1.
            if !selected_color_profile.is_null() {
                if let Some(get_d2c) = api.ob_get_d2c_depth_profile_list {
                    for mode in [ALIGN_D2C_HW_MODE, ALIGN_D2C_SW_MODE] {
                        let d2c_list =
                            get_d2c(session.pipeline, selected_color_profile, mode, &mut err);
                        api.clear_error(&mut err);
                        if !d2c_list.is_null() {
                            let prof = select_best_depth_profile(&api, d2c_list, stream_cfg);
                            (api.ob_delete_stream_profile_list)(d2c_list, &mut err);
                            api.clear_error(&mut err);
                            if !prof.is_null() {
                                selected_depth_profile = prof;
                                chosen_align_mode = Some(mode);
                                break;
                            }
                        }
                    }
                }
            }
        }

        // Fallback depth profile selection directly from OB_SENSOR_DEPTH.
        if selected_depth_profile.is_null() {
            let depth_list = (api.ob_pipeline_get_stream_profile_list)(
                session.pipeline,
                OB_SENSOR_DEPTH,
                &mut err,
            );
            if let Some(e) = api.take_error(&mut err) {
                if !selected_color_profile.is_null() {
                    (api.ob_delete_stream_profile)(selected_color_profile, &mut err);
                }
                (api.ob_delete_config)(cfg, &mut err);
                api.clear_error(&mut err);
                return Err(format!("ob_pipeline_get_stream_profile_list(depth): {e}"));
            }
            if !depth_list.is_null() {
                selected_depth_profile = select_best_depth_profile(&api, depth_list, stream_cfg);
                (api.ob_delete_stream_profile_list)(depth_list, &mut err);
                api.clear_error(&mut err);
            }
        }

        if selected_depth_profile.is_null() {
            if !selected_color_profile.is_null() {
                (api.ob_delete_stream_profile)(selected_color_profile, &mut err);
            }
            (api.ob_delete_config)(cfg, &mut err);
            api.clear_error(&mut err);
            return Err("no compatible depth stream profile found on Orbbec device".into());
        }

        // Read intrinsic parameters from the chosen depth profile as our baseline intrinsics.
        if let Some(intr) = read_profile_intrinsics(&api, selected_depth_profile) {
            session.fallback_intrinsics = intr;
        }
        let dw = (api.ob_video_stream_profile_get_width)(selected_depth_profile, &mut err);
        let dh = (api.ob_video_stream_profile_get_height)(selected_depth_profile, &mut err);
        let dfps = (api.ob_video_stream_profile_get_fps)(selected_depth_profile, &mut err);
        api.clear_error(&mut err);
        tracing::info!(width = dw, height = dh, fps = dfps, "Selected Orbbec depth stream profile");

        (api.ob_config_enable_stream_with_stream_profile)(cfg, selected_depth_profile, &mut err);
        if let Some(e) = api.take_error(&mut err) {
            (api.ob_delete_stream_profile)(selected_depth_profile, &mut err);
            if !selected_color_profile.is_null() {
                (api.ob_delete_stream_profile)(selected_color_profile, &mut err);
            }
            (api.ob_delete_config)(cfg, &mut err);
            api.clear_error(&mut err);
            return Err(format!("enable depth stream: {e}"));
        }

        if !selected_color_profile.is_null() {
            let cw = (api.ob_video_stream_profile_get_width)(selected_color_profile, &mut err);
            let ch = (api.ob_video_stream_profile_get_height)(selected_color_profile, &mut err);
            let cfps = (api.ob_video_stream_profile_get_fps)(selected_color_profile, &mut err);
            let cfmt = (api.ob_stream_profile_get_format)(selected_color_profile, &mut err);
            api.clear_error(&mut err);
            tracing::info!(
                width = cw,
                height = ch,
                fps = cfps,
                format = cfmt,
                "Selected Orbbec color stream profile"
            );

            (api.ob_config_enable_stream_with_stream_profile)(cfg, selected_color_profile, &mut err);
            api.clear_error(&mut err);

            let align = chosen_align_mode.unwrap_or(ALIGN_D2C_SW_MODE);
            (api.ob_config_set_align_mode)(cfg, align, &mut err);
            if api.take_error(&mut err).is_some() && align == ALIGN_D2C_HW_MODE {
                (api.ob_config_set_align_mode)(cfg, ALIGN_D2C_SW_MODE, &mut err);
                api.clear_error(&mut err);
            }
            (api.ob_config_set_depth_scale_after_align_require)(cfg, true, &mut err);
            api.clear_error(&mut err);
            (api.ob_config_set_frame_aggregate_output_mode)(
                cfg,
                OB_FRAME_AGGREGATE_OUTPUT_ANY_SITUATION,
                &mut err,
            );
            api.clear_error(&mut err);

            if cfmt == OB_FORMAT_MJPG {
                session.mjpg_filter = create_mjpg_to_rgb_filter(&api);
            }
        }

        (api.ob_delete_stream_profile)(selected_depth_profile, &mut err);
        if !selected_color_profile.is_null() {
            (api.ob_delete_stream_profile)(selected_color_profile, &mut err);
        }
        api.clear_error(&mut err);

        (api.ob_pipeline_enable_frame_sync)(session.pipeline, &mut err);
        api.clear_error(&mut err);

        (api.ob_pipeline_start_with_config)(session.pipeline, cfg, &mut err);
        let start_err = api.take_error(&mut err);
        (api.ob_delete_config)(cfg, &mut err);
        api.clear_error(&mut err);

        if let Some(e) = start_err {
            return Err(format!("ob_pipeline_start_with_config: {e}"));
        }

        Ok(session)
    }
}

unsafe fn select_best_depth_profile(
    api: &OrbbecApi,
    list: *const ObStreamProfileList,
    cfg: StreamConfig,
) -> *mut ObStreamProfile {
    let mut err: *mut ObError = ptr::null_mut();
    let tries = [
        (cfg.width as c_int, cfg.height as c_int, OB_FORMAT_Y16, cfg.fps as c_int),
        (848, 480, OB_FORMAT_Y16, 60),
        (640, 480, OB_FORMAT_Y16, 60),
        (848, 480, OB_FORMAT_Y16, 30),
        (640, 480, OB_FORMAT_Y16, 30),
        (640, 480, OB_FORMAT_Y16, 15),
        (480, 270, OB_FORMAT_Y16, 30),
        (424, 240, OB_FORMAT_Y16, 30),
        (cfg.width as c_int, cfg.height as c_int, OB_FORMAT_UNKNOWN, cfg.fps as c_int),
        (0, 0, OB_FORMAT_Y16, 60),
        (0, 0, OB_FORMAT_Y16, 30),
        (0, 0, OB_FORMAT_Y16, 0),
    ];
    for (w, h, fmt, fps) in tries {
        let p = (api.ob_stream_profile_list_get_video_stream_profile)(list, w, h, fmt, fps, &mut err);
        if api.take_error(&mut err).is_none() && !p.is_null() {
            return p;
        }
    }
    let count = (api.ob_stream_profile_list_get_count)(list, &mut err);
    api.clear_error(&mut err);
    if count > 0 {
        let p = (api.ob_stream_profile_list_get_profile)(list, 0, &mut err);
        if api.take_error(&mut err).is_none() && !p.is_null() {
            return p;
        }
    }
    ptr::null_mut()
}

unsafe fn select_best_color_profile(
    api: &OrbbecApi,
    list: *const ObStreamProfileList,
    cfg: StreamConfig,
) -> *mut ObStreamProfile {
    let mut err: *mut ObError = ptr::null_mut();
    // Prefer uncompressed RGB/YUYV at 848x480@60 or 640x480@60 for zero-overhead D2C decoding,
    // falling back to 30 FPS or MJPG if USB bandwidth is limited.
    let tries = [
        (cfg.width as c_int, cfg.height as c_int, OB_FORMAT_RGB, cfg.fps as c_int),
        (cfg.width as c_int, cfg.height as c_int, OB_FORMAT_YUYV, cfg.fps as c_int),
        (640, 480, OB_FORMAT_RGB, 60),
        (640, 480, OB_FORMAT_YUYV, 60),
        (848, 480, OB_FORMAT_RGB, 30),
        (848, 480, OB_FORMAT_YUYV, 30),
        (640, 480, OB_FORMAT_RGB, 30),
        (640, 480, OB_FORMAT_YUYV, 30),
        (848, 480, OB_FORMAT_MJPG, 60),
        (640, 480, OB_FORMAT_MJPG, 60),
        (1280, 720, OB_FORMAT_RGB, 30),
        (1280, 720, OB_FORMAT_YUYV, 30),
        (0, 0, OB_FORMAT_RGB, 0),
        (0, 0, OB_FORMAT_YUYV, 0),
    ];
    for (w, h, fmt, fps) in tries {
        let p = (api.ob_stream_profile_list_get_video_stream_profile)(list, w, h, fmt, fps, &mut err);
        if api.take_error(&mut err).is_none() && !p.is_null() {
            return p;
        }
    }
    let count = (api.ob_stream_profile_list_get_count)(list, &mut err);
    api.clear_error(&mut err);
    if count > 0 {
        let p = (api.ob_stream_profile_list_get_profile)(list, 0, &mut err);
        if api.take_error(&mut err).is_none() && !p.is_null() {
            return p;
        }
    }
    ptr::null_mut()
}

unsafe fn create_mjpg_to_rgb_filter(api: &OrbbecApi) -> *mut ObFilter {
    let (Some(create_fn), Some(set_cfg_fn)) = (api.ob_create_filter, api.ob_filter_set_config_value)
    else {
        return ptr::null_mut();
    };
    let mut err: *mut ObError = ptr::null_mut();
    let name = c"FormatConverter";
    let filter = create_fn(name.as_ptr(), &mut err);
    if api.take_error(&mut err).is_some() || filter.is_null() {
        return ptr::null_mut();
    }
    // FORMAT_MJPG_TO_RGB = 7 in OBConvertFormat.
    let key = c"format";
    set_cfg_fn(filter, key.as_ptr(), 7.0, &mut err);
    api.clear_error(&mut err);
    filter
}

unsafe fn read_profile_intrinsics(
    api: &OrbbecApi,
    profile: *const ObStreamProfile,
) -> Option<CameraIntrinsics> {
    let mut err: *mut ObError = ptr::null_mut();
    let intr = (api.ob_video_stream_profile_get_intrinsic)(profile, &mut err);
    if api.take_error(&mut err).is_some() {
        return None;
    }
    if intr.fx > 1.0 && intr.fy > 1.0 && intr.width > 0 && intr.height > 0 {
        Some(CameraIntrinsics {
            fx: intr.fx,
            fy: intr.fy,
            cx: intr.cx,
            cy: intr.cy,
            width: intr.width as u32,
            height: intr.height as u32,
        })
    } else {
        None
    }
}

unsafe fn extract_depth_frame(
    api: &OrbbecApi,
    frame: *const ObFrame,
    timestamp_ms: u64,
    fallback: CameraIntrinsics,
) -> Option<DepthFrame> {
    let mut err: *mut ObError = ptr::null_mut();
    let w = (api.ob_video_frame_get_width)(frame, &mut err);
    let h = (api.ob_video_frame_get_height)(frame, &mut err);
    let data_ptr = (api.ob_frame_get_data)(frame, &mut err);
    let data_size = (api.ob_frame_get_data_size)(frame, &mut err) as usize;
    let scale = (api.ob_depth_frame_get_value_scale)(frame, &mut err);
    let fmt = (api.ob_frame_get_format)(frame, &mut err);
    if api.take_error(&mut err).is_some() || w == 0 || h == 0 || data_ptr.is_null() {
        return None;
    }
    if fmt != OB_FORMAT_Y16 && fmt != OB_FORMAT_Z16 {
        return None;
    }

    let num_pixels = (w as usize).checked_mul(h as usize)?;
    if data_size < num_pixels * 2 {
        return None;
    }

    let raw_bytes = std::slice::from_raw_parts(data_ptr, num_pixels * 2);
    let mut data_mm = Vec::with_capacity(num_pixels);
    let scale_valid = scale.is_finite() && scale > 0.0;
    let needs_scale = scale_valid && (scale - 1.0).abs() > 1e-4;

    if needs_scale {
        for chunk in raw_bytes.chunks_exact(2) {
            let raw = u16::from_le_bytes([chunk[0], chunk[1]]);
            if raw == 0 {
                data_mm.push(0);
            } else {
                let mm = (raw as f32 * scale).round().clamp(1.0, 65535.0) as u16;
                data_mm.push(mm);
            }
        }
    } else {
        for chunk in raw_bytes.chunks_exact(2) {
            data_mm.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
    }

    let mut intrinsics = fallback;
    let prof = (api.ob_frame_get_stream_profile)(frame, &mut err);
    if api.take_error(&mut err).is_none() && !prof.is_null() {
        if let Some(live_intr) = read_profile_intrinsics(api, prof) {
            intrinsics = live_intr;
        }
        (api.ob_delete_stream_profile)(prof, &mut err);
        api.clear_error(&mut err);
    }
    intrinsics.width = w;
    intrinsics.height = h;

    Some(DepthFrame {
        width: w,
        height: h,
        data_mm,
        timestamp_ms,
        intrinsics,
    })
}

unsafe fn extract_color_frame(
    api: &OrbbecApi,
    frame: *const ObFrame,
    mjpg_filter: *mut ObFilter,
    timestamp_ms: u64,
) -> Option<ColorFrame> {
    let mut err: *mut ObError = ptr::null_mut();
    let fmt = (api.ob_frame_get_format)(frame, &mut err);
    if api.take_error(&mut err).is_some() {
        return None;
    }

    // If frame is MJPEG and we have FormatConverter filter, convert to RGB first.
    if fmt == OB_FORMAT_MJPG && !mjpg_filter.is_null() {
        if let Some(process_fn) = api.ob_filter_process {
            let converted = process_fn(mjpg_filter, frame, &mut err);
            if api.take_error(&mut err).is_none() && !converted.is_null() {
                let res = extract_uncompressed_color(api, converted, timestamp_ms);
                (api.ob_delete_frame)(converted, &mut err);
                api.clear_error(&mut err);
                return res;
            }
        }
        return None;
    }

    extract_uncompressed_color(api, frame, timestamp_ms)
}

unsafe fn extract_uncompressed_color(
    api: &OrbbecApi,
    frame: *const ObFrame,
    timestamp_ms: u64,
) -> Option<ColorFrame> {
    let mut err: *mut ObError = ptr::null_mut();
    let w = (api.ob_video_frame_get_width)(frame, &mut err);
    let h = (api.ob_video_frame_get_height)(frame, &mut err);
    let fmt = (api.ob_frame_get_format)(frame, &mut err);
    let data_ptr = (api.ob_frame_get_data)(frame, &mut err);
    let data_size = (api.ob_frame_get_data_size)(frame, &mut err) as usize;
    if api.take_error(&mut err).is_some() || w == 0 || h == 0 || data_ptr.is_null() {
        return None;
    }

    let bytes = std::slice::from_raw_parts(data_ptr, data_size);
    let pixels = (w as usize).checked_mul(h as usize)?;

    let rgb8 = match fmt {
        OB_FORMAT_RGB => {
            if bytes.len() < pixels * 3 {
                return None;
            }
            bytes[..pixels * 3].to_vec()
        }
        OB_FORMAT_BGR => {
            if bytes.len() < pixels * 3 {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 3);
            for p in bytes[..pixels * 3].chunks_exact(3) {
                out.extend_from_slice(&[p[2], p[1], p[0]]);
            }
            out
        }
        OB_FORMAT_RGBA => {
            if bytes.len() < pixels * 4 {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 3);
            for p in bytes[..pixels * 4].chunks_exact(4) {
                out.extend_from_slice(&[p[0], p[1], p[2]]);
            }
            out
        }
        OB_FORMAT_BGRA => {
            if bytes.len() < pixels * 4 {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 3);
            for p in bytes[..pixels * 4].chunks_exact(4) {
                out.extend_from_slice(&[p[2], p[1], p[0]]);
            }
            out
        }
        OB_FORMAT_YUYV | OB_FORMAT_YUY2 => {
            if bytes.len() < pixels * 2 {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 3);
            for quad in bytes[..pixels * 2].chunks_exact(4) {
                let (y0, u, y1, v) = (quad[0], quad[1], quad[2], quad[3]);
                out.extend_from_slice(&yuv_to_rgb(y0, u, v));
                out.extend_from_slice(&yuv_to_rgb(y1, u, v));
            }
            out
        }
        OB_FORMAT_UYVY => {
            if bytes.len() < pixels * 2 {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 3);
            for quad in bytes[..pixels * 2].chunks_exact(4) {
                let (u, y0, v, y1) = (quad[0], quad[1], quad[2], quad[3]);
                out.extend_from_slice(&yuv_to_rgb(y0, u, v));
                out.extend_from_slice(&yuv_to_rgb(y1, u, v));
            }
            out
        }
        OB_FORMAT_NV12 | OB_FORMAT_NV21 => {
            let y_len = pixels;
            let uv_len = pixels / 2;
            if bytes.len() < y_len + uv_len {
                return None;
            }
            let y_plane = &bytes[..y_len];
            let uv_plane = &bytes[y_len..y_len + uv_len];
            let swap_uv = fmt == OB_FORMAT_NV21;
            let mut out = Vec::with_capacity(pixels * 3);
            for row in 0..(h as usize) {
                let uv_row = (row / 2) * (w as usize);
                for col in 0..(w as usize) {
                    let y = y_plane[row * (w as usize) + col];
                    let uv_idx = uv_row + (col & !1);
                    let (u, v) = if swap_uv {
                        (uv_plane[uv_idx + 1], uv_plane[uv_idx])
                    } else {
                        (uv_plane[uv_idx], uv_plane[uv_idx + 1])
                    };
                    out.extend_from_slice(&yuv_to_rgb(y, u, v));
                }
            }
            out
        }
        OB_FORMAT_I420 => {
            let y_len = pixels;
            let uv_len = pixels / 4;
            if bytes.len() < y_len + 2 * uv_len {
                return None;
            }
            let y_plane = &bytes[..y_len];
            let u_plane = &bytes[y_len..y_len + uv_len];
            let v_plane = &bytes[y_len + uv_len..y_len + 2 * uv_len];
            let hw = (w as usize) / 2;
            let mut out = Vec::with_capacity(pixels * 3);
            for row in 0..(h as usize) {
                for col in 0..(w as usize) {
                    let y = y_plane[row * (w as usize) + col];
                    let u = u_plane[(row / 2) * hw + (col / 2)];
                    let v = v_plane[(row / 2) * hw + (col / 2)];
                    out.extend_from_slice(&yuv_to_rgb(y, u, v));
                }
            }
            out
        }
        _ => return None,
    };

    Some(ColorFrame {
        width: w,
        height: h,
        rgb8,
        timestamp_ms,
    })
}

#[inline]
fn yuv_to_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let r = (298 * c + 409 * e + 128) >> 8;
    let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
    let b = (298 * c + 516 * d + 128) >> 8;
    [
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    ]
}

fn push_dropping_oldest<T>(tx: &Sender<T>, drain_rx: &Receiver<T>, item: T) {
    match tx.try_send(item) {
        Ok(()) => {}
        Err(TrySendError::Full(item)) => {
            let _ = drain_rx.try_recv();
            let _ = tx.try_send(item);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

fn is_usb_access_denied(raw: &str) -> bool {
    raw.contains("Return Code: -3") || raw.contains("uvc_open failed")
}

#[cfg(unix)]
fn is_running_as_root() -> bool {
    extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() == 0 }
}

#[cfg(not(unix))]
fn is_running_as_root() -> bool {
    false
}

fn format_orbbec_error(raw: &str) -> String {
    if is_usb_access_denied(raw) {
        if cfg!(target_os = "macos") {
            if is_running_as_root() {
                return format!(
                    "Orbbec Gemini 335 USB interface is busy ({raw}). Close OrbbecViewer or any other camera app and unplug/replug the camera."
                );
            }
            return "macOS's built-in USB video service locks depth camera access (this will NOT appear in System Settings -> Privacy & Security -> Camera). Close OrbbecViewer if open, then click 'Approve Camera Access (Admin Prompt)' to grant macOS administrator permission.".into();
        }
        return format!(
            "USB camera permission denied ({raw}). Install Orbbec udev rules (99-obsensor-libusb.rules) and replug the camera."
        );
    }
    raw.to_string()
}

fn sleep_interruptible(dur: Duration, stop_flag: &AtomicBool) {
    let end = Instant::now() + dur;
    while Instant::now() < end && !stop_flag.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(50));
    }
}
