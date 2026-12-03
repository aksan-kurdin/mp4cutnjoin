use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Unique identifier for a loaded media clip within a project.
pub type ClipId = u64;

/// State of background keyframe indexing for a clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexingState {
    Pending,
    Scanning { found: usize },
    Ready,
    Failed(String),
}

/// Video stream metadata probed from `ffprobe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub pix_fmt: String,
    pub bit_rate: Option<u64>,
}

impl VideoStreamInfo {
    /// Returns frames per second, falling back to 30.0 if denominator is zero.
    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 || self.fps_num == 0 {
            30.0
        } else {
            self.fps_num as f64 / self.fps_den as f64
        }
    }

    /// Returns nominal duration of one frame in milliseconds.
    pub fn frame_duration_ms(&self) -> u64 {
        let ms = (1000.0 / self.fps()).round();
        (ms as u64).max(1)
    }
}

/// Audio stream metadata probed from `ffprobe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_rate: Option<u64>,
}

/// A loaded source media file and its indexed keyframe timestamps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaClip {
    pub id: ClipId,
    pub path: PathBuf,
    pub duration_ms: u64,
    pub format_name: String,
    pub video: Option<VideoStreamInfo>,
    pub audio: Option<AudioStreamInfo>,
    /// Sorted keyframe (I-frame) timestamps in milliseconds relative to clip start.
    pub keyframes_ms: Vec<u64>,
    pub indexing_state: IndexingState,
}

impl MediaClip {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

/// A contiguous slice of a source clip forming part of the virtual timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSegment {
    pub clip_id: ClipId,
    pub source_start_ms: u64,
    pub source_end_ms: u64,
}

impl TimelineSegment {
    pub fn duration_ms(&self) -> u64 {
        self.source_end_ms.saturating_sub(self.source_start_ms)
    }
}

/// Output video codec options (Avidemux Video Output sidebar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoOutput {
    #[default]
    Copy,
    H264 { crf: u8, preset: String },
    H265 { crf: u8, preset: String },
    Av1 { crf: u8, preset: u8 },
    Vp9 { crf: u8 },
}

impl VideoOutput {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::H264 { .. } => "H.264 (x264)",
            Self::H265 { .. } => "H.265 (x265)",
            Self::Av1 { .. } => "AV1 (SVT-AV1)",
            Self::Vp9 { .. } => "VP9 (libvpx)",
        }
    }

    pub fn is_copy(&self) -> bool {
        matches!(self, Self::Copy)
    }
}

/// Output audio codec options (Avidemux Audio Output sidebar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioOutput {
    #[default]
    Copy,
    Aac { kbps: u32 },
    Opus { kbps: u32 },
    Mp3 { kbps: u32 },
    None,
}

impl AudioOutput {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Aac { .. } => "AAC (Lav)",
            Self::Opus { .. } => "Opus",
            Self::Mp3 { .. } => "MP3 (LAME)",
            Self::None => "Disable (No Audio)",
        }
    }

    pub fn is_copy(&self) -> bool {
        matches!(self, Self::Copy)
    }
}

/// Output container muxer format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ContainerFormat {
    #[default]
    Mp4,
    Mkv,
    Webm,
    Mov,
    Avi,
}

impl ContainerFormat {
    pub fn all() -> &'static [ContainerFormat] {
        &[Self::Mp4, Self::Mkv, Self::Webm, Self::Mov, Self::Avi]
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 Muxer",
            Self::Mkv => "MKV Muxer",
            Self::Webm => "WebM Muxer",
            Self::Mov => "MOV Muxer",
            Self::Avi => "AVI Muxer",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Mov => "mov",
            Self::Avi => "avi",
        }
    }

    pub fn supports_faststart(&self) -> bool {
        matches!(self, Self::Mp4 | Self::Mov)
    }
}

/// Crop rectangle in source pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// 90-degree step video rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Rotation {
    #[default]
    None,
    Cw90,
    Cw180,
    Cw270,
}

impl Rotation {
    pub fn all() -> &'static [Rotation] {
        &[Self::None, Self::Cw90, Self::Cw180, Self::Cw270]
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::None => "None (0 deg)",
            Self::Cw90 => "90 deg Clockwise",
            Self::Cw180 => "180 deg",
            Self::Cw270 => "270 deg (90 CCW)",
        }
    }
}

/// Video filter pipeline configuration (applied during re-encoding).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VideoFilters {
    pub deinterlace: bool,
    pub crop: Option<CropRect>,
    pub resize: Option<(u32, u32)>,
    pub rotate: Rotation,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl VideoFilters {
    /// Returns true if any filter modifies the video frames.
    pub fn is_active(&self) -> bool {
        self.deinterlace
            || self.crop.is_some()
            || self.resize.is_some()
            || self.rotate != Rotation::None
            || self.flip_h
            || self.flip_v
    }

    /// Counts how many individual filters are currently enabled.
    pub fn active_count(&self) -> usize {
        let mut count = 0;
        if self.deinterlace {
            count += 1;
        }
        if self.crop.is_some() {
            count += 1;
        }
        if self.resize.is_some() {
            count += 1;
        }
        if self.rotate != Rotation::None {
            count += 1;
        }
        if self.flip_h {
            count += 1;
        }
        if self.flip_v {
            count += 1;
        }
        count
    }
}

/// Full export configuration combining codecs, muxer, and filters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportConfig {
    pub video: VideoOutput,
    pub audio: AudioOutput,
    pub container: ContainerFormat,
    pub faststart: bool,
    pub filters: VideoFilters,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            video: VideoOutput::Copy,
            audio: AudioOutput::Copy,
            container: ContainerFormat::Mp4,
            faststart: true,
            filters: VideoFilters::default(),
        }
    }
}

/// Compatibility issues detected when using stream Copy mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityWarning {
    FiltersRequireReencode,
    NonKeyframeCutStart { segment_index: usize, start_ms: u64 },
    IncompatibleStreams { reason: String },
    WebmRequiresVp9OrAv1,
}

/// Formats milliseconds as `HH:MM:SS.mmm`.
pub fn format_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let millis = ms % 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    format!("{hours:02}:{mins:02}:{secs:02}.{millis:03}")
}

/// Parses `HH:MM:SS.mmm`, `MM:SS.mmm`, or seconds (`12.5`) into milliseconds.
pub fn parse_time_ms(input: &str) -> Option<u64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        1 => {
            let secs: f64 = parts[0].parse().ok()?;
            if secs < 0.0 || !secs.is_finite() {
                return None;
            }
            Some((secs * 1000.0).round() as u64)
        }
        2 => {
            let mins: u64 = parts[0].parse().ok()?;
            let secs: f64 = parts[1].parse().ok()?;
            if secs < 0.0 || secs >= 60.0 || !secs.is_finite() {
                return None;
            }
            Some(mins * 60_000 + (secs * 1000.0).round() as u64)
        }
        3 => {
            let hours: u64 = parts[0].parse().ok()?;
            let mins: u64 = parts[1].parse().ok()?;
            let secs: f64 = parts[2].parse().ok()?;
            if mins >= 60 || secs < 0.0 || secs >= 60.0 || !secs.is_finite() {
                return None;
            }
            Some(hours * 3_600_000 + mins * 60_000 + (secs * 1000.0).round() as u64)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format_and_parse_roundtrip() {
        assert_eq!(format_time_ms(0), "00:00:00.000");
        assert_eq!(format_time_ms(3_723_456), "01:02:03.456");
        assert_eq!(parse_time_ms("01:02:03.456"), Some(3_723_456));
        assert_eq!(parse_time_ms("02:03.500"), Some(123_500));
        assert_eq!(parse_time_ms("12.25"), Some(12_250));
        assert_eq!(parse_time_ms("bad"), None);
    }
}
