use calibration::{Homography, SurfacePlane};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use thiserror::Error;
use vision::{SurfaceProfile, VisionConfig};

#[derive(Debug, Error)]
pub enum PresetError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to serialize preset TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("failed to parse preset TOML: {0}")]
    Deserialize(#[from] toml::de::Error),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArcadePreset {
    pub name: String,
    pub profile: SurfaceProfile,
    pub camera_id: String,
    pub projector_monitor_index: usize,
    pub vision_config: VisionConfig,
    pub homography: Option<Homography>,
    pub surface_plane: Option<SurfacePlane>,
    #[serde(default)]
    pub high_scores: HashMap<String, Vec<u32>>,
}

impl ArcadePreset {
    pub fn default_wall() -> Self {
        Self {
            name: "wall_party_default".into(),
            profile: SurfaceProfile::Wall,
            camera_id: "mock-angled-wall".into(),
            projector_monitor_index: 1,
            vision_config: VisionConfig::wall_default(),
            homography: None,
            surface_plane: None,
            high_scores: HashMap::new(),
        }
    }

    #[allow(dead_code)]
    pub fn default_floor() -> Self {
        Self {
            name: "floor_pond_default".into(),
            profile: SurfaceProfile::Floor,
            camera_id: "mock-angled-floor".into(),
            projector_monitor_index: 1,
            vision_config: VisionConfig::floor_default(),
            homography: None,
            surface_plane: None,
            high_scores: HashMap::new(),
        }
    }

    /// Record a completed round score into the Top-5 descending leaderboard for `game_id`.
    pub fn record_high_score(&mut self, game_id: &str, score: u32) {
        if score == 0 {
            return;
        }
        let scores = self.high_scores.entry(game_id.to_string()).or_default();
        scores.push(score);
        scores.sort_unstable_by(|a, b| b.cmp(a));
        scores.truncate(5);
    }

    pub fn high_scores_for(&self, game_id: &str) -> &[u32] {
        self.high_scores
            .get(game_id)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
}

/// Atomic TOML preset & clip storage backed by OS app data directories.
pub struct PresetStore {
    base_dir: PathBuf,
    presets_dir: PathBuf,
    clips_dir: PathBuf,
}

impl PresetStore {
    pub fn open_default() -> Self {
        let base = ProjectDirs::from("com", "ProjectorArcade", "DepthArcade")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".projector_arcade"));
        Self::open_in_dir(base)
    }

    pub fn open_in_dir(base: PathBuf) -> Self {
        let presets_dir = base.join("presets");
        let clips_dir = base.join("clips");
        let _ = std::fs::create_dir_all(&presets_dir);
        let _ = std::fs::create_dir_all(&clips_dir);
        Self {
            base_dir: base,
            presets_dir,
            clips_dir,
        }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn clips_dir(&self) -> &Path {
        &self.clips_dir
    }

    pub fn list_presets(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.presets_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        names.push(stem.to_string());
                    }
                }
            }
        }
        names.sort();
        names
    }

    pub fn load_preset(&self, name: &str) -> Result<ArcadePreset, PresetError> {
        let path = self.preset_path(name);
        let text = std::fs::read_to_string(path)?;
        let preset = toml::from_str(&text)?;
        Ok(preset)
    }

    /// Atomically write `<preset>.toml` via `.tmp` + rename so crashes never corrupt calibration.
    pub fn save_preset(&self, preset: &ArcadePreset) -> Result<PathBuf, PresetError> {
        std::fs::create_dir_all(&self.presets_dir)?;
        let final_path = self.preset_path(&preset.name);
        let tmp_path = final_path.with_extension("toml.tmp");
        let content = toml::to_string_pretty(preset)?;
        std::fs::write(&tmp_path, content)?;
        std::fs::rename(&tmp_path, &final_path)?;
        Ok(final_path)
    }

    pub fn list_clips(&self) -> Vec<PathBuf> {
        let mut clips = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.clips_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("depthclip") {
                    clips.push(p);
                }
            }
        }
        clips.sort();
        clips
    }

    fn preset_path(&self, name: &str) -> PathBuf {
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem = if safe.is_empty() { "default".into() } else { safe };
        self.presets_dir.join(format!("{stem}.toml"))
    }
}
