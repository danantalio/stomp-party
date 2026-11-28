# Mechanics & Tuning Reference

Every numerical parameter shaping camera capture, 3D vision, calibration, and gameplay across both Wall Mode (**Target Smash**) and Floor Mode (**Floor Ripples**). All values are sourced from the user project specification or marked as estimated defaults where tuning leeway exists.

## Camera & 3D Calibration
- **Depth Stream Resolution**: `848 x 480` (fallback `640 x 480`) — source: user specification (Section 2.1).
- **Target Frame Rate**: `60 FPS` (required to capture 15–30 ms foam ball bounces) — source: user specification (Section 2.1).
- **Mock Camera Intrinsics**: `fx = 458.0`, `fy = 458.0`, `cx = 424.0`, `cy = 240.0` (~86°×55° FOV) — estimated to match Orbbec Gemini 335.
- **Mock Sensor Noise / Dropout**: `±3 mm` stereo IR jitter, `2%` invalid `0`-value pixels — source: user specification (Section 2.1).
- **Baseline Capture Frame Count**: `30 frames` after a `3.0 s` countdown — source: user specification (Section 2.3 & 2.5).
- **RANSAC Plane Inlier Threshold**: `18.0 mm` (160 iterations + PCA refinement) — estimated.
- **Inset Calibration Corners**: `[0.06, 0.06]`, `[0.94, 0.06]`, `[0.94, 0.94]`, `[0.06, 0.94]` — source: user specification (Section 2.2).
- **Auto-Flash Settle Delay**: `210 ms` per corner (~1.2 s total) — source: user specification (Section 2.2).
- **Physical Hold Calibration Lock Duration**: `1.0 s` — source: user specification (Section 2.5).

## 3D Vision Pipeline
- **Wall Mode Height Band**: `35.0 mm` to `320.0 mm` perpendicular to surface plane — source: user specification (Section 2.3).
- **Floor Mode Height Band**: `70.0 mm` to `1600.0 mm` perpendicular to surface plane — source: user specification (Section 2.3).
- **Physical Blob Area Filter**: `25.0 cm²` minimum (`1800.0 cm²` max Wall, `8500.0 cm²` max Floor), minimum `12` pixels — source: user specification (Section 2.3).
- **Local Spatial-Temporal Debouncer**: `180 ms` cooldown within `0.06` normalized radius — source: user specification (Section 2.3).
- **ROI Polygon Margin**: `14.0 px` — source: user specification (Section 2.3).
- **Floor Mode Foot Percentile**: Lowest `25%` perpendicular height points + front-half-cylinder radius compensation `(2 / π) * R` — source: user specification (Section 2.3) + 3D geometry.

## Target Smash (Wall Mode)
- **Round Duration**: `60.0 s` — source: user specification (Section 2.4).
- **Scoring**: Standard Balloon = `100 pts`, Fast Mini = `250 pts`, 2-Hit Armored Shield = `300 pts`, Golden Star = `500 pts` — source: user specification (Section 2.4).
- **Combo Multiplier**: Escalates per consecutive hit within `2.6 s` (capped at `x8`), triggers decayed `ScreenShake` at `5x+` — source: user specification (Section 2.4) & estimated window.
- **Kid-Friendly Impact Radius Tolerance**: `target.radius + 0.048` uniform canvas units — estimated.
- **On-Wall Replay Button Grace Delay**: `2.0 s` post-round before arming — source: user specification (Section 2.4).
- **Persistent Leaderboard Size**: Top `5` scores saved atomically per preset — source: user specification (Section 2.4 & 2.5).

## Floor Ripples (Floor Mode)
- **Drifting Luminous Orbs**: `260` particles with radial fluid repulsion, swirl, viscous drag, and velocity trails — source: user specification (Section 2.4, `250+`).
- **Neon Koi Count**: `6` autonomous glowing koi darting smoothly around players' feet — estimated.
- **Audio Scale**: 8-note C-major pentatonic water chimes (`261.63 Hz` – `659.25 Hz`) — source: user specification (Section 2.4).
- **Hotkeys**: `Space` or `B` toggles Blank Projector; `F11` toggles borderless fullscreen — source: user specification (Section 2.5).
