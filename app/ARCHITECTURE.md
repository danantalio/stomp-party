# Projector-Based Interactive Depth-Camera Arcade Engine — Architecture

## 1. Deep-Module Workspace DAG

This Rust workspace strictly follows **Deep Module** boundaries with zero dependency leakage across crates:

```text
app/
  Cargo.toml               # Virtual workspace (default-members = ["crates/app"])
  crates/
    depth_input/           # Standalone: DepthSource trait, Registry, MockDepthDriver, .depthclip Recorder/Replay, optional Orbbec Gemini 335
    calibration/           # Depends on depth_input data types + nalgebra: 8-DOF Homography, 3D SurfacePlane RANSAC, FlashAutoCalibrator
    vision/                # Depends ONLY on depth_input + calibration: 3D perpendicular height band, cm² blobs, parallax footpoint, tracker, debouncer
    arcade_core/           # Standalone pure Rust: MiniGame trait, aspect-safe GameCanvas, SynthCue, Target Smash, Floor Ripples, RGBA PNG rasterizer
    app/                   # Binary host: eframe/egui dual-viewport Operator + Projector UI, 5-step Wizard, TOML PresetStore, rodio synth, CLI harness
```

### Dependency Isolation Guarantees
- **Orbbec SDK v2 (`libOrbbecSDK`)** never leaves `crates/depth_input/src/orbbec.rs` and is loaded dynamically at runtime via pure-Rust `libloading`. Default builds (`cargo build`, `cargo test`, `--self-test`) are 100% pure Rust with zero C++/CMake prerequisites AND automatically connect to connected Orbbec Gemini 335 cameras at runtime.
- **`nalgebra`** never leaves `crates/calibration`.
- **`egui` / `eframe` / `rodio`** never enter `depth_input`, `calibration`, `vision`, or `arcade_core`.
- **Zero `.unwrap()` / `.expect()`** in runtime camera threads, frame loops, audio init, or preset I/O.
- **Zero per-frame heap thrashing**: `VisionPipeline` pre-allocates and reuses `active_mask`, `morph_scratch`, `cc_labels`, `bfs_queue`, and `blob_pts_3d`; the Operator preview texture updates in-place via `TextureHandle::set`.

---

## 2. Building & Running

### Default Pure-Rust Build (No Hardware SDK Required)
```bash
cd app
cargo test --workspace
cargo run -p app -- --self-test --dump-screenshots ./check_output
cargo run -p app -- --demo
```

### Headless Verification & Screenshot Capture
- **Engineering Self-Test + 5 PNG Inspection Dumps**:
  ```bash
  cargo run -p app -- --self-test --dump-screenshots ./check_output
  ```
- **JSON Self-Test Report**:
  ```bash
  cargo run -p app -- --self-test ./shots/selftest.json
  ```
- **Non-Focus-Stealing Live Window Screenshot**:
  ```bash
  cargo run -p app -- --screenshot ./shots/now.png
  ```

---

## 3. Orbbec Gemini 335 Hardware Setup

The Orbbec Gemini 335 driver (`crates/depth_input/src/orbbec.rs`) loads **OrbbecSDK v2** (`libOrbbecSDK.dylib` / `libOrbbecSDK.so`) dynamically at runtime on a dedicated OS capture thread with a capacity-2 bounded `crossbeam_channel` (dropping stale frames on backpressure) and automatic 1-second USB hot-plug reconnection.

### macOS (Apple Silicon & Intel)
1. OrbbecSDK v2.10.6 universal macOS library is bundled in `app/vendor/orbbec_sdk/lib/libOrbbecSDK.dylib` (or can be overridden via `ORBBEC_SDK_LIB` / `ORBBEC_SDK_DIR` / `/usr/local/lib`).
2. Connect the Gemini 335 directly to a **USB 3.0+ (5 Gbps)** port using a USB 3 cable (USB 2.0/2.1 works with automatic lower-FPS/depth-only fallback, while USB 3.0 enables full 848×480 @ 60 FPS + RGB D2C).
3. Grant macOS USB/Camera access:
   - Close `OrbbecViewer` if open so the camera interface is free.
   - OrbbecSDK v2 uses `libuvc` on macOS, which requires administrator privileges (`sudo`) on modern macOS to open the raw USB depth interface:
     ```bash
     sudo ./target/release/app
     ```
   - You can also inspect camera detection and streaming diagnostics at any time with:
     ```bash
     ./target/debug/app --probe-camera
     ```

### Linux (Ubuntu / Debian / Arch)
1. Install OrbbecSDK v2 (`libOrbbecSDK.so`) into `/usr/local/lib` (or set `ORBBEC_SDK_LIB`) and run `sudo ldconfig`.
2. Install Orbbec USB udev rules so non-root users can open the Gemini 335:
   ```bash
   sudo cp /path/to/OrbbecSDK_v2/misc/scripts/99-obsensor-libusb.rules /etc/udev/rules.d/
   sudo udevadm control --reload-rules && sudo udevadm trigger
   ```
   Replug the Gemini 335 USB 3.0 cable and launch normally (`cargo run -p app`).

---

## 4. Extension Checklists

### Checklist: Adding a New `DepthSource` Hardware Driver (e.g., RealSense, OAK-D, LiDAR)
Zero changes are required in `calibration`, `vision`, `arcade_core`, or `app`:
1. Add an optional Cargo feature & SDK dependency in `crates/depth_input/Cargo.toml` (keep `default = []`).
2. Create `crates/depth_input/src/<vendor>.rs` gated by `#[cfg(feature = "<vendor>")]`.
3. Implement `DepthSource`:
   - Spawn a background OS thread delivering `DepthFrame` (16-bit mm, `0` = invalid) and D2C-aligned `ColorFrame` (RGB8) over capacity-2 `crossbeam_channel`s.
   - Populate real `CameraIntrinsics` from the device stream profile.
   - Handle timeouts/unplugs cleanly by transitioning `ConnectionState::Reconnecting` and retrying every 1s without panicking.
4. Implement `DriverFactory` (`discover()` + `open()`) and register it inside `DepthDriverRegistry::with_builtin_drivers()` behind `#[cfg(feature = "<vendor>")]`.

### Checklist: Adding a New `MiniGame`
Zero changes are required in `depth_input`, `calibration`, or `vision`:
1. Create `crates/arcade_core/src/<your_game>.rs` and export it in `crates/arcade_core/src/lib.rs`.
2. Implement `MiniGame`:
   - Convert normalized `[0..1, 0..1]` hits/presences via `norm_to_uniform(norm, ctx.aspect_ratio)` so all circles, physics, and hit tests stay uniform across 16:9, 16:10, and 4:3 projectors.
   - Emit pure `DrawCmd` commands onto `GameCanvas` (renders identically on live GPU `egui::Painter` and headless PNG rasterizer) and pure `SynthCue` triggers.
   - Emit `new_high_score: Some(score)` on round completion if your game has rounds.
3. Add a boundary unit test in `crates/arcade_core/tests/contract.rs`.
4. Register `Box::new(YourGame::new())` in `ArcadeApp::new` inside `crates/app/src/main.rs`.
