use mp4cutnjoin_core::edl::TimelineProject;
use mp4cutnjoin_core::ffmpeg::{build_export_command, run_ffmpeg_with_progress};
use mp4cutnjoin_core::model::{
    AudioOutput, ContainerFormat, CropRect, ExportConfig, Rotation, VideoFilters, VideoOutput,
};
use mp4cutnjoin_core::probe::{probe_media, scan_keyframes};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::TempDir;

fn generate_test_mp4(path: &Path, duration_secs: u32, width: u32, height: u32, freq: u32) {
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={width}x{height}:rate=30:duration={duration_secs}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={freq}:sample_rate=48000:duration={duration_secs}"),
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg must be installed for e2e tests");
    assert!(status.success(), "Failed generating synthetic clip");
}

#[test]
fn e2e_probe_keyframes_lossless_cut_join_and_filter_reencode() {
    let tmp = TempDir::new().unwrap();
    let clip1_path = tmp.path().join("clip1.mp4");
    let clip2_path = tmp.path().join("clip2.mp4");

    generate_test_mp4(&clip1_path, 4, 640, 360, 440);
    generate_test_mp4(&clip2_path, 4, 640, 360, 660);

    // 1. Probe & keyframe scan
    let mut clip1 = probe_media(&clip1_path).unwrap();
    let clip2 = probe_media(&clip2_path).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let kfs1 = scan_keyframes(&clip1_path, &cancel, |_| {}).unwrap();
    assert!(kfs1.len() >= 3, "Expected at least 3 keyframes in 4s @ g=30, got {kfs1:?}");
    clip1.keyframes_ms = kfs1;

    // 2. Lossless Cut [1s..3s] -> ~2s
    let mut proj = TimelineProject::new();
    proj.open_clip(clip1.clone());
    proj.set_marker_a(1_000);
    proj.set_marker_b(3_000);
    proj.trim_to_selection().unwrap();

    let cut_out = tmp.path().join("cut_lossless.mp4");
    let cmd = build_export_command(&proj, &ExportConfig::default(), &cut_out).unwrap();
    run_ffmpeg_with_progress(cmd, &cancel, |_| {}, |_| {}).unwrap();

    let cut_probe = probe_media(&cut_out).unwrap();
    assert!(
        (1_700..=2_300).contains(&cut_probe.duration_ms),
        "Unexpected cut duration: {}ms",
        cut_probe.duration_ms
    );

    // 3. Lossless Join (2s cut + 4s clip2 -> ~6s)
    proj.append_clip(clip2);
    let join_out = tmp.path().join("joined_lossless.mp4");
    let join_cmd = build_export_command(&proj, &ExportConfig::default(), &join_out).unwrap();
    run_ffmpeg_with_progress(join_cmd, &cancel, |_| {}, |_| {}).unwrap();

    let join_probe = probe_media(&join_out).unwrap();
    assert!(
        (5_500..=6_500).contains(&join_probe.duration_ms),
        "Unexpected joined duration: {}ms",
        join_probe.duration_ms
    );

    // 4. Re-encode with Crop (320x240) + Resize (480x270 -> 480x270) + Rotate 90deg CW -> output 270x480
    let mut filter_proj = TimelineProject::new();
    filter_proj.open_clip(clip1);
    filter_proj.set_marker_a(0);
    filter_proj.set_marker_b(2_000);
    filter_proj.trim_to_selection().unwrap();

    let cfg = ExportConfig {
        video: VideoOutput::H264 {
            crf: 26,
            preset: "ultrafast".into(),
        },
        audio: AudioOutput::Aac { kbps: 128 },
        container: ContainerFormat::Mkv,
        faststart: false,
        filters: VideoFilters {
            deinterlace: false,
            crop: Some(CropRect {
                x: 100,
                y: 50,
                width: 320,
                height: 240,
            }),
            resize: Some((480, 270)),
            rotate: Rotation::Cw90,
            flip_h: false,
            flip_v: false,
        },
    };

    let filter_out = tmp.path().join("filtered.mkv");
    let filter_cmd = build_export_command(&filter_proj, &cfg, &filter_out).unwrap();
    run_ffmpeg_with_progress(filter_cmd, &cancel, |_| {}, |_| {}).unwrap();

    let filter_probe = probe_media(&filter_out).unwrap();
    let v = filter_probe.video.unwrap();
    assert_eq!((v.width, v.height), (270, 480));
}
