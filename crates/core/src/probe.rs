use crate::error::{CoreError, Result};
use crate::model::{AudioStreamInfo, IndexingState, MediaClip, VideoStreamInfo};
use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    format_name: Option<String>,
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    pix_fmt: Option<String>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    bit_rate: Option<String>,
    sample_rate: Option<String>,
    channels: Option<u16>,
    duration: Option<String>,
}

/// Probes media file metadata synchronously via `ffprobe`.
pub fn probe_media(path: &Path) -> Result<MediaClip> {
    let mut cmd = Command::new("ffprobe");
    configure_no_window(&mut cmd);
    cmd.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let output = cmd.output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(CoreError::ProbeFailed(if err.is_empty() {
            format!("ffprobe exited with {:?}", output.status.code())
        } else {
            err
        }));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(path, &stdout)
}

/// Parses `ffprobe -print_format json -show_format -show_streams` output into `MediaClip`.
pub fn parse_ffprobe_json(path: &Path, json_str: &str) -> Result<MediaClip> {
    let parsed: FfprobeOutput = serde_json::from_str(json_str)?;

    let mut video: Option<VideoStreamInfo> = None;
    let mut audio: Option<AudioStreamInfo> = None;
    let mut stream_duration_ms = 0u64;

    for s in &parsed.streams {
        if let Some(dur_str) = &s.duration {
            if let Some(ms) = parse_seconds_to_ms(dur_str) {
                stream_duration_ms = stream_duration_ms.max(ms);
            }
        }
        match s.codec_type.as_deref() {
            Some("video") if video.is_none() => {
                let (fps_num, fps_den) = s
                    .avg_frame_rate
                    .as_deref()
                    .and_then(parse_fraction)
                    .filter(|&(n, d)| n > 0 && d > 0)
                    .or_else(|| s.r_frame_rate.as_deref().and_then(parse_fraction))
                    .unwrap_or((30, 1));

                video = Some(VideoStreamInfo {
                    codec: s.codec_name.clone().unwrap_or_else(|| "unknown".into()),
                    width: s.width.unwrap_or(0),
                    height: s.height.unwrap_or(0),
                    fps_num,
                    fps_den,
                    pix_fmt: s.pix_fmt.clone().unwrap_or_else(|| "yuv420p".into()),
                    bit_rate: s.bit_rate.as_deref().and_then(|b| b.parse::<u64>().ok()),
                });
            }
            Some("audio") if audio.is_none() => {
                audio = Some(AudioStreamInfo {
                    codec: s.codec_name.clone().unwrap_or_else(|| "unknown".into()),
                    sample_rate: s
                        .sample_rate
                        .as_deref()
                        .and_then(|r| r.parse::<u32>().ok())
                        .unwrap_or(48_000),
                    channels: s.channels.unwrap_or(2),
                    bit_rate: s.bit_rate.as_deref().and_then(|b| b.parse::<u64>().ok()),
                });
            }
            _ => {}
        }
    }

    if video.is_none() {
        return Err(CoreError::NoVideoStream(path.display().to_string()));
    }

    let format_name = parsed
        .format
        .as_ref()
        .and_then(|f| f.format_name.clone())
        .unwrap_or_else(|| "unknown".into());

    let duration_ms = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(parse_seconds_to_ms)
        .unwrap_or(stream_duration_ms);

    Ok(MediaClip {
        id: 0,
        path: path.to_path_buf(),
        duration_ms,
        format_name,
        video,
        audio,
        keyframes_ms: Vec::new(),
        indexing_state: IndexingState::Pending,
    })
}

/// Scans all video keyframes (I-frames) using `ffprobe -skip_frame nokey` with progress & cancel support.
pub fn scan_keyframes<F>(
    path: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_batch: F,
) -> Result<Vec<u64>>
where
    F: FnMut(usize),
{
    let mut cmd = Command::new("ffprobe");
    configure_no_window(&mut cmd);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-skip_frame",
        "nokey",
        "-show_entries",
        "frame=pts_time,pkt_dts_time",
        "-of",
        "csv=p=0",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::ProbeFailed("Failed to capture ffprobe stdout".into()))?;

    let reader = BufReader::new(stdout);
    let mut keyframes = Vec::new();

    for line in reader.lines() {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::Cancelled);
        }
        let line = line?;
        if let Some(ms) = parse_keyframe_csv_line(&line) {
            keyframes.push(ms);
            if keyframes.len() % 50 == 0 {
                on_batch(keyframes.len());
            }
        }
    }

    let status = child.wait()?;
    if !status.success() {
        return Err(CoreError::ProbeFailed(format!(
            "Keyframe scan exited with {:?}",
            status.code()
        )));
    }

    keyframes.sort_unstable();
    keyframes.dedup();
    Ok(keyframes)
}

/// Parses one CSV line from `frame=pts_time,pkt_dts_time` (e.g., `2.002000,2.002000` or `N/A,2.000`).
pub fn parse_keyframe_csv_line(line: &str) -> Option<u64> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    for col in trimmed.split(',') {
        let c = col.trim();
        if c == "N/A" || c.is_empty() {
            continue;
        }
        if let Some(ms) = parse_seconds_to_ms(c) {
            return Some(ms);
        }
    }
    None
}

fn parse_seconds_to_ms(val: &str) -> Option<u64> {
    let secs: f64 = val.trim().parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some((secs * 1000.0).round() as u64)
}

fn parse_fraction(val: &str) -> Option<(u32, u32)> {
    let mut parts = val.trim().split('/');
    let num: u32 = parts.next()?.parse().ok()?;
    let den: u32 = parts.next()?.parse().ok()?;
    if den == 0 {
        return None;
    }
    Some((num, den))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_json_sample() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1920,
                    "height": 1080,
                    "pix_fmt": "yuv420p",
                    "r_frame_rate": "30000/1001",
                    "avg_frame_rate": "30000/1001",
                    "bit_rate": "5000000"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "sample_rate": "48000",
                    "channels": 2,
                    "bit_rate": "192000"
                }
            ],
            "format": {
                "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
                "duration": "12.500000"
            }
        }"#;

        let clip = parse_ffprobe_json(Path::new("demo.mp4"), json).unwrap();
        assert_eq!(clip.duration_ms, 12_500);
        let v = clip.video.unwrap();
        assert_eq!(v.codec, "h264");
        assert_eq!(v.width, 1920);
        assert_eq!(v.fps_num, 30000);
        assert_eq!(v.fps_den, 1001);
        let a = clip.audio.unwrap();
        assert_eq!(a.codec, "aac");
        assert_eq!(a.sample_rate, 48_000);
    }

    #[test]
    fn parses_keyframe_csv_with_na_fallback() {
        assert_eq!(parse_keyframe_csv_line("0.000000,0.000000"), Some(0));
        assert_eq!(parse_keyframe_csv_line("N/A,2.500000"), Some(2500));
        assert_eq!(parse_keyframe_csv_line("N/A,N/A"), None);
    }
}
