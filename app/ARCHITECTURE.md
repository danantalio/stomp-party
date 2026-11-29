# Projector-Based Interactive Depth-Camera Arcade Engine — Architecture

## 1. Deep-Module Workspace DAG

This Rust workspace uses **Deep Module** boundaries to isolate responsibilities. Current Dependency Rule concerns are listed under `## Layer Map & Dependency Rule` below:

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

On macOS, the projector viewport uses active CoreGraphics display bounds rather than assumed monitor coordinates. The saved projector monitor selection is used for output placement; a selected non-primary display gets a borderless window sized and positioned to that display rather than native fullscreen.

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

## Layer Map & Dependency Rule

The workspace dependency graph is acyclic. Business rules and algorithms remain independently testable; UI, audio, local storage, and hardware composition live at the edge.

| Layer | Components | Responsibility |
|---|---|---|
| Business rules | `arcade_core`, `calibration`, `vision` | Game simulation and canvas model; geometric calibration; depth-frame interaction tracking. These crates do not depend on the app UI. |
| Input boundary contracts and drivers | `depth_input` | Defines `DepthSource`, `DriverFactory`, and frame DTOs; supplies Mock, Recorded, and Orbbec implementations. `calibration` and `vision` consume only `CameraIntrinsics`, `ColorFrame`, and `DepthFrame`; vendor symbols stay in `depth_input::orbbec`. |
| Application adapters and composition root | `app` | Wires the crates and adapts game/vision outputs to egui, audio to rodio, and presets/clips to local TOML/filesystem storage. |
| Frameworks and external drivers | `eframe`/`egui`/`winit`, `rodio`, `directories`/`toml`, Orbbec SDK | Platform UI, audio, local storage, and camera hardware details. The Orbbec SDK is dynamically loaded only by `depth_input::orbbec`. |

Current source dependency graph:

```text
app -> arcade_core, vision, calibration, depth_input
vision -> calibration, depth_input
calibration -> depth_input
arcade_core -> serde, png
depth_input -> serde, thiserror, tracing, crossbeam-channel, libloading
```

| Violation | Location | Fix | Status | Owner | Priority |
|---|---|---|---|---|---|
| PNG file encoding and its `png` dependency are inside `arcade_core` | `crates/arcade_core/src/rasterizer.rs::save_rgba_png` | Move PNG encoding to `app` or a presentation adapter; keep `RgbaImage` and canvas rasterization in `arcade_core` | Tracked; defer the code move to a separate boundary change | arcade_core maintainers | P1 |
| Core `Rgba` derives Serde traits without an in-repository serialization consumer | `crates/arcade_core/src/lib.rs::Rgba` | Confirm an external serialization contract; otherwise remove the derives or serialize through an outer DTO | Tracked; defer until the consumer contract is confirmed | arcade_core maintainers | P2 |

Business-rule test suites run without the UI/runtime: `cargo test -p arcade_core -p calibration -p vision`. The workspace gate is `cargo test --workspace`.

## Decision Log

| Date | Decision | Rationale |
|---|---|---|
| 2026-11-28 | Keep the current acyclic workspace and single-process application; do not plan a service split. | The product is not in production and has no real-user load baseline; a network boundary would add complexity without a demonstrated need. |
| 2026-11-28 | Keep Orbbec behind `DepthSource`/`DriverFactory`; do not add another wrapper or split the driver crate in this phase. | Vendor loading and symbols are confined to `depth_input::orbbec`; business crates consume only the input contracts and DTOs. |
| 2026-11-28 | Defer moving PNG encoding out of `arcade_core` and defer changing `Rgba` Serde traits until their consumers are confirmed. | Both are tracked Dependency Rule concerns; preserve existing tested behavior while the outer adapter and serialization contracts are decided. |
| 2026-11-28 | Architecture assessment: 7/10. | The graph is acyclic, business-rule tests are framework-free, and `app` is the composition root; the PNG encoder and Serde derives are the two recorded boundary concerns. |
