use crate::edl::TimelineProject;
use crate::error::{CoreError, Result};
use crate::model::{AudioOutput, ClipId, ExportConfig, Rotation, VideoFilters, VideoOutput};
use crate::probe::configure_no_window;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::NamedTempFile;

/// Prepared FFmpeg invocation holding CLI arguments and any temporary `ffconcat` manifest.
pub struct PreparedFfmpegCommand {
    pub args: Vec<String>,
    pub expected_duration_ms: u64,
    pub _temp_concat: Option<NamedTempFile>,
}

/// Live progress snapshot parsed from `ffmpeg -progress pipe:1`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FfmpegProgress {
    pub out_time_ms: u64,
    pub fraction: f32,
    pub fps: f32,
    pub speed: String,
}

/// Builds an `ffmpeg` CLI command for lossless copy, concat join, or filtered re-encoding.
pub fn build_export_command(
    project: &TimelineProject,
    config: &ExportConfig,
    output_path: &Path,
) -> Result<PreparedFfmpegCommand> {
    if project.is_empty() {
        return Err(CoreError::InvalidEdit("Timeline is empty".into()));
    }

    let expected_duration_ms = project.total_duration_ms().max(1);

    // Pure lossless stream copy path (single cut or multi-segment/multi-file concat)
    if config.video.is_copy() && config.audio.is_copy() && !config.filters.is_active() {
        return build_lossless_copy_command(project, config, output_path, expected_duration_ms);
    }

    build_reencode_command(project, config, output_path, expected_duration_ms)
}

fn build_lossless_copy_command(
    project: &TimelineProject,
    config: &ExportConfig,
    output_path: &Path,
    expected_duration_ms: u64,
) -> Result<PreparedFfmpegCommand> {
    let mut args = vec!["-y".to_string()];
    let mut temp_concat: Option<NamedTempFile> = None;

    if project.segments.len() == 1 {
        let seg = &project.segments[0];
        let clip = project
            .clip_by_id(seg.clip_id)
            .ok_or_else(|| CoreError::InvalidEdit("Missing clip for segment".into()))?;

        if seg.source_start_ms > 0 {
            args.push("-ss".into());
            args.push(format_secs(seg.source_start_ms));
        }
        if seg.source_end_ms < clip.duration_ms {
            args.push("-to".into());
            args.push(format_secs(seg.source_end_ms));
        }
        args.push("-i".into());
        args.push(clip.path.to_string_lossy().into_owned());
    } else {
        let mut concat_file = NamedTempFile::new()?;
        writeln!(concat_file, "ffconcat version 1.0")?;
        for seg in &project.segments {
            let clip = project
                .clip_by_id(seg.clip_id)
                .ok_or_else(|| CoreError::InvalidEdit("Missing clip for segment".into()))?;
            let escaped = escape_ffconcat_path(&clip.path);
            writeln!(concat_file, "file '{escaped}'")?;
            writeln!(concat_file, "inpoint {}", format_secs(seg.source_start_ms))?;
            writeln!(concat_file, "outpoint {}", format_secs(seg.source_end_ms))?;
        }
        concat_file.flush()?;
        let concat_path = concat_file.path().to_string_lossy().into_owned();
        args.extend([
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            concat_path,
        ]);
        temp_concat = Some(concat_file);
    }

    args.extend(["-c".into(), "copy".into()]);
    if config.faststart && config.container.supports_faststart() {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.push(output_path.to_string_lossy().into_owned());

    Ok(PreparedFfmpegCommand {
        args,
        expected_duration_ms,
        _temp_concat: temp_concat,
    })
}

fn build_reencode_command(
    project: &TimelineProject,
    config: &ExportConfig,
    output_path: &Path,
    expected_duration_ms: u64,
) -> Result<PreparedFfmpegCommand> {
    let mut args = vec!["-y".to_string()];

    // Deduplicate input clip paths -> input indices
    let mut clip_to_input_idx: HashMap<ClipId, usize> = HashMap::new();
    let mut ordered_clips: Vec<PathBuf> = Vec::new();
    for seg in &project.segments {
        if let std::collections::hash_map::Entry::Vacant(entry) = clip_to_input_idx.entry(seg.clip_id) {
            let clip = project
                .clip_by_id(seg.clip_id)
                .ok_or_else(|| CoreError::InvalidEdit("Missing clip for segment".into()))?;
            let idx = ordered_clips.len();
            ordered_clips.push(clip.path.clone());
            entry.insert(idx);
        }
    }

    for path in &ordered_clips {
        args.push("-i".into());
        args.push(path.to_string_lossy().into_owned());
    }

    let wants_audio = !matches!(config.audio, AudioOutput::None);
    let all_have_audio = project.segments.iter().all(|seg| {
        project
            .clip_by_id(seg.clip_id)
            .and_then(|c| c.audio.as_ref())
            .is_some()
    });
    let include_audio = wants_audio && all_have_audio;

    // Build filter_complex graph for trimming, concatenation, and video filters
    let mut fc_parts: Vec<String> = Vec::new();
    let mut concat_inputs = String::new();

    // Target resolution for uniform concat if clips differ and user didn't specify resize
    let first_video = project
        .clip_by_id(project.segments[0].clip_id)
        .and_then(|c| c.video.as_ref());
    let needs_uniform_scale = project.segments.len() > 1
        && project
            .segments
            .iter()
            .filter_map(|s| project.clip_by_id(s.clip_id)?.video.as_ref())
            .any(|v| {
                first_video
                    .map(|fv| fv.width != v.width || fv.height != v.height)
                    .unwrap_or(false)
            });

    for (i, seg) in project.segments.iter().enumerate() {
        let in_idx = clip_to_input_idx[&seg.clip_id];
        let start = format_secs(seg.source_start_ms);
        let end = format_secs(seg.source_end_ms);

        let mut vchain = format!(
            "[{in_idx}:v]trim=start={start}:end={end},setpts=PTS-STARTPTS"
        );
        if needs_uniform_scale {
            if let Some(fv) = first_video {
                vchain.push_str(&format!(
                    ",scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2,setsar=1",
                    fv.width, fv.height, fv.width, fv.height
                ));
            }
        }
        vchain.push_str(&format!("[v{i}]"));
        fc_parts.push(vchain);

        if include_audio {
            fc_parts.push(format!(
                "[{in_idx}:a]atrim=start={start}:end={end},asetpts=PTS-STARTPTS[a{i}]"
            ));
            concat_inputs.push_str(&format!("[v{i}][a{i}]"));
        } else {
            concat_inputs.push_str(&format!("[v{i}]"));
        }
    }

    let n = project.segments.len();
    let video_filter_chain = build_video_filter_chain(&config.filters);
    if include_audio {
        if video_filter_chain.is_empty() {
            fc_parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=1[vout][aout]"));
        } else {
            fc_parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=1[vcat][aout]"));
            fc_parts.push(format!("[vcat]{video_filter_chain}[vout]"));
        }
    } else if video_filter_chain.is_empty() {
        fc_parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=0[vout]"));
    } else {
        fc_parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=0[vcat]"));
        fc_parts.push(format!("[vcat]{video_filter_chain}[vout]"));
    }

    args.extend(["-filter_complex".into(), fc_parts.join(";")]);
    args.extend(["-map".into(), "[vout]".into()]);
    if include_audio {
        args.extend(["-map".into(), "[aout]".into()]);
    } else {
        args.push("-an".into());
    }

    // Video encoder flags (if user left Copy while filters are active, fallback to libx264 CRF 18)
    let effective_video = if config.video.is_copy() {
        VideoOutput::H264 {
            crf: 18,
            preset: "medium".into(),
        }
    } else {
        config.video.clone()
    };

    match effective_video {
        VideoOutput::Copy => unreachable!(),
        VideoOutput::H264 { crf, preset } => {
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-crf".into(),
                crf.to_string(),
                "-preset".into(),
                preset,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        VideoOutput::H265 { crf, preset } => {
            args.extend([
                "-c:v".into(),
                "libx265".into(),
                "-crf".into(),
                crf.to_string(),
                "-preset".into(),
                preset,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        VideoOutput::Av1 { crf, preset } => {
            args.extend([
                "-c:v".into(),
                "libsvtav1".into(),
                "-crf".into(),
                crf.to_string(),
                "-preset".into(),
                preset.to_string(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        VideoOutput::Vp9 { crf } => {
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                crf.to_string(),
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
    }

    if include_audio {
        // Filter graph outputs uncompressed audio, so Copy falls back to AAC 192k
        let effective_audio = if config.audio.is_copy() {
            AudioOutput::Aac { kbps: 192 }
        } else {
            config.audio.clone()
        };
        match effective_audio {
            AudioOutput::Copy | AudioOutput::None => {}
            AudioOutput::Aac { kbps } => {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), format!("{kbps}k")]);
            }
            AudioOutput::Opus { kbps } => {
                args.extend([
                    "-c:a".into(),
                    "libopus".into(),
                    "-b:a".into(),
                    format!("{kbps}k"),
                ]);
            }
            AudioOutput::Mp3 { kbps } => {
                args.extend([
                    "-c:a".into(),
                    "libmp3lame".into(),
                    "-b:a".into(),
                    format!("{kbps}k"),
                ]);
            }
        }
    }

    if config.faststart && config.container.supports_faststart() {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.push(output_path.to_string_lossy().into_owned());

    Ok(PreparedFfmpegCommand {
        args,
        expected_duration_ms,
        _temp_concat: None,
    })
}

/// Compiles `VideoFilters` into an FFmpeg `-vf` filter chain string.
pub fn build_video_filter_chain(filters: &VideoFilters) -> String {
    let mut chain = Vec::new();
    if filters.deinterlace {
        chain.push("yadif".to_string());
    }
    if let Some(c) = filters.crop {
        let w = (c.width / 2) * 2;
        let h = (c.height / 2) * 2;
        chain.push(format!("crop={}:{}:{}:{}", w.max(2), h.max(2), c.x, c.y));
    }
    if let Some((w, h)) = filters.resize {
        let ew = (w / 2) * 2;
        let eh = (h / 2) * 2;
        chain.push(format!("scale={}:{}", ew.max(2), eh.max(2)));
    }
    match filters.rotate {
        Rotation::None => {}
        Rotation::Cw90 => chain.push("transpose=1".into()),
        Rotation::Cw180 => chain.push("transpose=1,transpose=1".into()),
        Rotation::Cw270 => chain.push("transpose=2".into()),
    }
    if filters.flip_h {
        chain.push("hflip".into());
    }
    if filters.flip_v {
        chain.push("vflip".into());
    }
    chain.join(",")
}

/// Runs a prepared `ffmpeg` command, streaming progress and stderr log lines.
pub fn run_ffmpeg_with_progress<FP, FL>(
    prepared: PreparedFfmpegCommand,
    cancel: &Arc<AtomicBool>,
    mut on_progress: FP,
    mut on_log: FL,
) -> Result<()>
where
    FP: FnMut(FfmpegProgress),
    FL: FnMut(String),
{
    let mut cmd = Command::new("ffmpeg");
    configure_no_window(&mut cmd);
    cmd.args(["-progress", "pipe:1", "-nostats"])
        .args(&prepared.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::ProbeFailed("Missing ffmpeg stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::ProbeFailed("Missing ffmpeg stderr".into()))?;

    let (log_tx, log_rx) = std::sync::mpsc::channel::<String>();
    let stderr_handle = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(|l| l.ok()) {
            let _ = log_tx.send(line);
        }
    });

    let mut state = FfmpegProgress::default();
    let mut tail_errors: Vec<String> = Vec::new();
    let reader = BufReader::new(stdout);

    for line in reader.lines() {
        while let Ok(log_line) = log_rx.try_recv() {
            if tail_errors.len() >= 25 {
                tail_errors.remove(0);
            }
            tail_errors.push(log_line.clone());
            on_log(log_line);
        }

        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            return Err(CoreError::Cancelled);
        }

        let line = line?;
        if parse_progress_line(&line, prepared.expected_duration_ms, &mut state) {
            on_progress(state.clone());
        }
    }

    let status = child.wait()?;
    let _ = stderr_handle.join();
    while let Ok(log_line) = log_rx.try_recv() {
        if tail_errors.len() >= 25 {
            tail_errors.remove(0);
        }
        tail_errors.push(log_line.clone());
        on_log(log_line);
    }

    if !status.success() {
        return Err(CoreError::FfmpegFailed {
            code: status.code(),
            message: tail_errors.join("\n"),
        });
    }

    state.fraction = 1.0;
    on_progress(state);
    Ok(())
}

/// Parses one key=value line from `ffmpeg -progress pipe:1`. Returns `true` when a progress block ends.
pub fn parse_progress_line(line: &str, expected_duration_ms: u64, state: &mut FfmpegProgress) -> bool {
    let Some((key, val)) = line.trim().split_once('=') else {
        return false;
    };
    match key {
        "out_time_us" => {
            if let Ok(us) = val.trim().parse::<u64>() {
                state.out_time_ms = us / 1000;
                state.fraction =
                    (state.out_time_ms as f32 / expected_duration_ms.max(1) as f32).clamp(0.0, 0.999);
            }
            false
        }
        "fps" => {
            if let Ok(fps) = val.trim().parse::<f32>() {
                state.fps = fps;
            }
            false
        }
        "speed" => {
            state.speed = val.trim().to_string();
            false
        }
        "progress" => {
            if val.trim() == "end" {
                state.fraction = 1.0;
            }
            true
        }
        _ => false,
    }
}

fn format_secs(ms: u64) -> String {
    format!("{:.3}", ms as f64 / 1000.0)
}

fn escape_ffconcat_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "'\\''")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AudioStreamInfo, ContainerFormat, CropRect, IndexingState, MediaClip, VideoStreamInfo,
    };

    fn dummy_clip(name: &str, dur_ms: u64) -> MediaClip {
        MediaClip {
            id: 0,
            path: PathBuf::from(name),
            duration_ms: dur_ms,
            format_name: "mp4".into(),
            video: Some(VideoStreamInfo {
                codec: "h264".into(),
                width: 1280,
                height: 720,
                fps_num: 30,
                fps_den: 1,
                pix_fmt: "yuv420p".into(),
                bit_rate: None,
            }),
            audio: Some(AudioStreamInfo {
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                bit_rate: None,
            }),
            keyframes_ms: vec![0, 2000, 4000],
            indexing_state: IndexingState::Ready,
        }
    }

    #[test]
    fn lossless_single_cut_builds_ss_to_copy() {
        let mut proj = TimelineProject::new();
        proj.open_clip(dummy_clip("input.mp4", 10_000));
        proj.set_marker_a(2_000);
        proj.set_marker_b(6_000);
        proj.trim_to_selection().unwrap();

        let cmd = build_export_command(&proj, &ExportConfig::default(), Path::new("out.mp4")).unwrap();
        assert!(cmd.args.contains(&"-ss".to_string()));
        assert!(cmd.args.contains(&"2.000".to_string()));
        assert!(cmd.args.contains(&"-to".to_string()));
        assert!(cmd.args.contains(&"6.000".to_string()));
        assert!(cmd.args.contains(&"copy".to_string()));
        assert!(cmd._temp_concat.is_none());
    }

    #[test]
    fn lossless_multi_segment_uses_concat_manifest() {
        let mut proj = TimelineProject::new();
        proj.open_clip(dummy_clip("a.mp4", 5_000));
        proj.append_clip(dummy_clip("b.mp4", 5_000));

        let cmd = build_export_command(&proj, &ExportConfig::default(), Path::new("joined.mp4")).unwrap();
        assert!(cmd.args.contains(&"concat".to_string()));
        assert!(cmd._temp_concat.is_some());
    }

    #[test]
    fn reencode_with_filters_builds_filter_complex_and_x264() {
        let mut proj = TimelineProject::new();
        proj.open_clip(dummy_clip("in.mp4", 6_000));

        let cfg = ExportConfig {
            video: VideoOutput::H264 {
                crf: 21,
                preset: "fast".into(),
            },
            audio: AudioOutput::Opus { kbps: 128 },
            container: ContainerFormat::Mkv,
            faststart: false,
            filters: VideoFilters {
                deinterlace: true,
                crop: Some(CropRect {
                    x: 10,
                    y: 20,
                    width: 641,
                    height: 360,
                }),
                resize: Some((1280, 720)),
                rotate: Rotation::Cw90,
                flip_h: true,
                flip_v: false,
            },
        };

        let cmd = build_export_command(&proj, &cfg, Path::new("out.mkv")).unwrap();
        let fc_idx = cmd.args.iter().position(|a| a == "-filter_complex").unwrap();
        let fc = &cmd.args[fc_idx + 1];
        assert!(fc.contains("yadif"));
        assert!(fc.contains("crop=640:360:10:20"));
        assert!(fc.contains("scale=1280:720"));
        assert!(fc.contains("transpose=1"));
        assert!(fc.contains("hflip"));
        assert!(cmd.args.contains(&"libx264".to_string()));
        assert!(cmd.args.contains(&"libopus".to_string()));
    }

    #[test]
    fn parses_ffmpeg_progress_lines() {
        let mut p = FfmpegProgress::default();
        assert!(!parse_progress_line("out_time_us=2500000", 5_000, &mut p));
        assert_eq!(p.out_time_ms, 2_500);
        assert!((p.fraction - 0.5).abs() < 0.01);
        assert!(parse_progress_line("progress=end", 5_000, &mut p));
        assert_eq!(p.fraction, 1.0);
    }
}
