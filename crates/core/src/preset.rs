use crate::model::{AudioOutput, ContainerFormat, ExportConfig, VideoFilters, VideoOutput};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Named export preset combining codec, container, and filter settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPreset {
    pub name: String,
    pub description: String,
    pub config: ExportConfig,
    #[serde(default)]
    pub builtin: bool,
}

/// Built-in presets matching common Avidemux workflows.
pub fn builtin_presets() -> Vec<ExportPreset> {
    vec![
        ExportPreset {
            name: "Lossless Cut & Join (Copy)".into(),
            description: "Direct stream copy without re-encoding (fastest, lossless)".into(),
            config: ExportConfig::default(),
            builtin: true,
        },
        ExportPreset {
            name: "MP4 Universal (H.264 + AAC)".into(),
            description: "Compatible MP4 with x264 CRF 21 and AAC 192 kbps".into(),
            config: ExportConfig {
                video: VideoOutput::H264 {
                    crf: 21,
                    preset: "medium".into(),
                },
                audio: AudioOutput::Aac { kbps: 192 },
                container: ContainerFormat::Mp4,
                faststart: true,
                filters: VideoFilters::default(),
            },
            builtin: true,
        },
        ExportPreset {
            name: "High Efficiency (H.265 + Opus)".into(),
            description: "Compact MKV using x265 CRF 24 and Opus 128 kbps".into(),
            config: ExportConfig {
                video: VideoOutput::H265 {
                    crf: 24,
                    preset: "medium".into(),
                },
                audio: AudioOutput::Opus { kbps: 128 },
                container: ContainerFormat::Mkv,
                faststart: false,
                filters: VideoFilters::default(),
            },
            builtin: true,
        },
        ExportPreset {
            name: "WebM VP9 (Web)".into(),
            description: "VP9 CRF 30 + Opus 128 kbps in WebM container".into(),
            config: ExportConfig {
                video: VideoOutput::Vp9 { crf: 30 },
                audio: AudioOutput::Opus { kbps: 128 },
                container: ContainerFormat::Webm,
                faststart: false,
                filters: VideoFilters::default(),
            },
            builtin: true,
        },
    ]
}

fn presets_file_path() -> Option<PathBuf> {
    ProjectDirs::from("com", "mp4cutnjoin", "mp4cutnjoin")
        .map(|dirs| dirs.config_dir().join("presets.json"))
}

/// Loads built-in presets followed by user-saved presets from disk.
pub fn load_all_presets() -> Vec<ExportPreset> {
    let mut presets = builtin_presets();
    if let Some(path) = presets_file_path() {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(mut user_presets) = serde_json::from_str::<Vec<ExportPreset>>(&raw) {
                for p in &mut user_presets {
                    p.builtin = false;
                }
                presets.extend(user_presets);
            }
        }
    }
    presets
}

/// Persists non-builtin user presets to the OS config directory.
pub fn save_user_presets(all_presets: &[ExportPreset]) -> std::io::Result<()> {
    let Some(path) = presets_file_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let user_only: Vec<&ExportPreset> = all_presets.iter().filter(|p| !p.builtin).collect();
    let json = serde_json::to_string_pretty(&user_only)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, json)
}
