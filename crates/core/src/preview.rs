use crate::model::{ClipId, Rotation, VideoFilters};
use crate::probe::configure_no_window;
use lru::LruCache;
use parking_lot::{Condvar, Mutex};
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Decoded RGBA frame ready for upload to an `egui::TextureHandle`.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub virtual_ms: u64,
}

#[derive(Debug, Clone)]
pub struct FrameRequest {
    pub seq: u64,
    pub clip_id: ClipId,
    pub path: PathBuf,
    pub source_ms: u64,
    pub virtual_ms: u64,
    pub frame_bucket_ms: u64,
    pub target_w: u32,
    pub target_h: u32,
    pub filter_sig: String,
}

#[derive(Debug, Clone)]
pub enum PreviewEvent {
    ScrubFrame { seq: u64, frame: Arc<DecodedFrame> },
    PlaybackFrame { frame: Arc<DecodedFrame> },
    PlaybackEnded { final_virtual_ms: u64 },
}

/// Computes preview dimensions capped within `max_w x max_h` while keeping even dimensions.
pub fn compute_preview_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (640, 360);
    }
    let scale = (max_w as f64 / src_w as f64)
        .min(max_h as f64 / src_h as f64)
        .min(1.0);
    let w = (((src_w as f64 * scale).round() as u32) / 2 * 2).max(2);
    let h = (((src_h as f64 * scale).round() as u32) / 2 * 2).max(2);
    (w, h)
}

/// Builds a lightweight preview `-vf` string reflecting rotation/flip/resize/crop when active.
pub fn build_preview_vf(filters: &VideoFilters, target_w: u32, target_h: u32) -> String {
    let mut parts = Vec::new();
    if let Some(c) = filters.crop {
        let cw = (c.width / 2 * 2).max(2);
        let ch = (c.height / 2 * 2).max(2);
        parts.push(format!("crop={cw}:{ch}:{}:{}", c.x, c.y));
    }
    match filters.rotate {
        Rotation::None => {}
        Rotation::Cw90 => parts.push("transpose=1".into()),
        Rotation::Cw180 => parts.push("transpose=1,transpose=1".into()),
        Rotation::Cw270 => parts.push("transpose=2".into()),
    }
    if filters.flip_h {
        parts.push("hflip".into());
    }
    if filters.flip_v {
        parts.push("vflip".into());
    }
    parts.push(format!(
        "scale={target_w}:{target_h}:force_original_aspect_ratio=decrease,pad={target_w}:{target_h}:(ow-iw)/2:(oh-ih)/2"
    ));
    parts.join(",")
}

type PreviewCacheKey = (ClipId, u64, u32, u32, String);

/// Background service that coalesces scrubbing frame requests and manages real-time playback.
pub struct PreviewEngine {
    pending: Arc<(Mutex<Option<FrameRequest>>, Condvar)>,
    cache: Arc<Mutex<LruCache<PreviewCacheKey, Arc<DecodedFrame>>>>,
    seq_counter: AtomicU64,
    shutdown: Arc<AtomicBool>,
    event_tx: Sender<PreviewEvent>,
    event_rx: Receiver<PreviewEvent>,
    playback_stop: Option<Arc<AtomicBool>>,
    playback_thread: Option<std::thread::JoinHandle<()>>,
    _scrub_worker: Option<std::thread::JoinHandle<()>>,
}

impl PreviewEngine {
    pub fn new(on_event_notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        let pending = Arc::new((Mutex::new(None::<FrameRequest>), Condvar::new()));
        let cache = Arc::new(Mutex::new(
            LruCache::<PreviewCacheKey, Arc<DecodedFrame>>::new(NonZeroUsize::new(64).unwrap()),
        ));
        let shutdown = Arc::new(AtomicBool::new(false));

        let pending_w = Arc::clone(&pending);
        let cache_w = Arc::clone(&cache);
        let shutdown_w = Arc::clone(&shutdown);
        let tx_w = event_tx.clone();
        let notify_w = Arc::clone(&on_event_notify);

        let scrub_worker = std::thread::spawn(move || {
            let (lock, cvar) = &*pending_w;
            loop {
                let req = {
                    let mut guard = lock.lock();
                    while guard.is_none() && !shutdown_w.load(Ordering::Relaxed) {
                        cvar.wait(&mut guard);
                    }
                    if shutdown_w.load(Ordering::Relaxed) {
                        return;
                    }
                    guard.take()
                };

                let Some(req) = req else { continue };
                let bucket = (req.source_ms / req.frame_bucket_ms.max(1)) * req.frame_bucket_ms.max(1);
                let cache_key = (
                    req.clip_id,
                    bucket,
                    req.target_w,
                    req.target_h,
                    req.filter_sig.clone(),
                );

                if let Some(hit) = cache_w.lock().get(&cache_key).cloned() {
                    let mut frame = (*hit).clone();
                    frame.virtual_ms = req.virtual_ms;
                    let _ = tx_w.send(PreviewEvent::ScrubFrame {
                        seq: req.seq,
                        frame: Arc::new(frame),
                    });
                    notify_w();
                    continue;
                }

                if let Some(rgba) = decode_single_frame(
                    &req.path,
                    req.source_ms,
                    req.target_w,
                    req.target_h,
                    &req.filter_sig,
                ) {
                    let frame = Arc::new(DecodedFrame {
                        width: req.target_w,
                        height: req.target_h,
                        rgba,
                        virtual_ms: req.virtual_ms,
                    });
                    cache_w.lock().put(cache_key, Arc::clone(&frame));
                    let _ = tx_w.send(PreviewEvent::ScrubFrame {
                        seq: req.seq,
                        frame,
                    });
                    notify_w();
                }
            }
        });

        Self {
            pending,
            cache,
            seq_counter: AtomicU64::new(1),
            shutdown,
            event_tx,
            event_rx,
            playback_stop: None,
            playback_thread: None,
            _scrub_worker: Some(scrub_worker),
        }
    }

    pub fn clear_cache(&self) {
        self.cache.lock().clear();
    }

    /// Requests a single decoded frame for scrubbing or stepping; newer calls supersede older ones.
    #[allow(clippy::too_many_arguments)]
    pub fn request_frame(
        &self,
        clip_id: ClipId,
        path: PathBuf,
        source_ms: u64,
        virtual_ms: u64,
        frame_bucket_ms: u64,
        src_w: u32,
        src_h: u32,
        filters: &VideoFilters,
    ) -> u64 {
        let (target_w, target_h) = compute_preview_size(src_w, src_h, 960, 540);
        let filter_sig = build_preview_vf(filters, target_w, target_h);
        let seq = self.seq_counter.fetch_add(1, Ordering::Relaxed);

        let (lock, cvar) = &*self.pending;
        *lock.lock() = Some(FrameRequest {
            seq,
            clip_id,
            path,
            source_ms,
            virtual_ms,
            frame_bucket_ms,
            target_w,
            target_h,
            filter_sig,
        });
        cvar.notify_one();
        seq
    }

    /// Starts real-time playback of the given source clip segment from `source_start_ms`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_playback(
        &mut self,
        path: PathBuf,
        source_start_ms: u64,
        source_end_ms: u64,
        virtual_start_ms: u64,
        fps: f64,
        src_w: u32,
        src_h: u32,
        filters: &VideoFilters,
        has_audio: bool,
        muted: bool,
        on_event_notify: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.stop_playback();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let tx = self.event_tx.clone();
        let (target_w, target_h) = compute_preview_size(src_w, src_h, 960, 540);
        let preview_fps = fps.clamp(1.0, 30.0);
        let vf = format!(
            "fps={preview_fps:.3},{}",
            build_preview_vf(filters, target_w, target_h)
        );

        let handle = std::thread::spawn(move || {
            run_playback_loop(
                &path,
                source_start_ms,
                source_end_ms,
                virtual_start_ms,
                preview_fps,
                target_w,
                target_h,
                &vf,
                has_audio && !muted,
                &stop_clone,
                &tx,
                &on_event_notify,
            );
        });

        self.playback_stop = Some(stop_flag);
        self.playback_thread = Some(handle);
    }

    pub fn stop_playback(&mut self) {
        if let Some(flag) = self.playback_stop.take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.playback_thread.take() {
            let _ = handle.join();
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playback_stop
            .as_ref()
            .map(|f| !f.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    pub fn try_recv_events(&self) -> Vec<PreviewEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

impl Drop for PreviewEngine {
    fn drop(&mut self) {
        self.stop_playback();
        self.shutdown.store(true, Ordering::Relaxed);
        self.pending.1.notify_all();
        if let Some(worker) = self._scrub_worker.take() {
            let _ = worker.join();
        }
    }
}

fn decode_single_frame(
    path: &Path,
    source_ms: u64,
    target_w: u32,
    target_h: u32,
    vf: &str,
) -> Option<Vec<u8>> {
    let mut cmd = Command::new("ffmpeg");
    configure_no_window(&mut cmd);
    let ss = format!("{:.3}", source_ms as f64 / 1000.0);
    cmd.args(["-v", "error", "-ss", &ss, "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let output = cmd.output().ok()?;
    let expected = (target_w as usize) * (target_h as usize) * 4;
    if output.status.success() && output.stdout.len() >= expected {
        Some(output.stdout[..expected].to_vec())
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn run_playback_loop(
    path: &Path,
    source_start_ms: u64,
    source_end_ms: u64,
    virtual_start_ms: u64,
    preview_fps: f64,
    target_w: u32,
    target_h: u32,
    vf: &str,
    play_audio: bool,
    stop: &AtomicBool,
    tx: &Sender<PreviewEvent>,
    notify: &Arc<dyn Fn() + Send + Sync>,
) {
    let duration_ms = source_end_ms.saturating_sub(source_start_ms);
    if duration_ms == 0 {
        let _ = tx.send(PreviewEvent::PlaybackEnded {
            final_virtual_ms: virtual_start_ms,
        });
        notify();
        return;
    }

    let ss = format!("{:.3}", source_start_ms as f64 / 1000.0);
    let t_dur = format!("{:.3}", duration_ms as f64 / 1000.0);

    // Optional audio worker feeding rodio Sink
    let audio_stop = Arc::new(AtomicBool::new(false));
    let audio_thread = if play_audio {
        let path_a = path.to_path_buf();
        let ss_a = ss.clone();
        let t_a = t_dur.clone();
        let stop_a = Arc::clone(&audio_stop);
        let stop_main = stop as *const AtomicBool as usize;
        let _ = stop_main;
        Some(std::thread::spawn(move || {
            play_audio_stream(&path_a, &ss_a, &t_a, &stop_a);
        }))
    } else {
        None
    };

    let mut vcmd = Command::new("ffmpeg");
    configure_no_window(&mut vcmd);
    vcmd.args(["-v", "error", "-ss", &ss, "-t", &t_dur, "-i"])
        .arg(path)
        .args([
            "-an",
            "-vf",
            vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let Ok(mut child) = vcmd.spawn() else {
        audio_stop.store(true, Ordering::Relaxed);
        if let Some(h) = audio_thread {
            let _ = h.join();
        }
        let _ = tx.send(PreviewEvent::PlaybackEnded {
            final_virtual_ms: virtual_start_ms,
        });
        notify();
        return;
    };

    let Some(mut stdout) = child.stdout.take() else {
        kill_child(&mut child);
        audio_stop.store(true, Ordering::Relaxed);
        return;
    };

    let frame_bytes = (target_w as usize) * (target_h as usize) * 4;
    let frame_interval = Duration::from_secs_f64(1.0 / preview_fps);
    let start_instant = Instant::now();
    let mut frame_index: u64 = 0;
    let mut last_virtual_ms = virtual_start_ms;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let mut buf = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut buf).is_err() {
            break;
        }

        let target_elapsed = frame_interval.mul_f64(frame_index as f64);
        let now_elapsed = start_instant.elapsed();
        if target_elapsed > now_elapsed {
            let sleep_dur = target_elapsed - now_elapsed;
            // Sleep in small increments so pause responds immediately
            let mut slept = Duration::ZERO;
            while slept < sleep_dur && !stop.load(Ordering::Relaxed) {
                let chunk = (sleep_dur - slept).min(Duration::from_millis(10));
                std::thread::sleep(chunk);
                slept += chunk;
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let elapsed_ms = ((frame_index as f64 / preview_fps) * 1000.0).round() as u64;
        last_virtual_ms = virtual_start_ms + elapsed_ms.min(duration_ms);
        let frame = Arc::new(DecodedFrame {
            width: target_w,
            height: target_h,
            rgba: buf,
            virtual_ms: last_virtual_ms,
        });
        let _ = tx.send(PreviewEvent::PlaybackFrame { frame });
        notify();
        frame_index += 1;
    }

    kill_child(&mut child);
    audio_stop.store(true, Ordering::Relaxed);
    if let Some(h) = audio_thread {
        let _ = h.join();
    }
    if !stop.load(Ordering::Relaxed) {
        let _ = tx.send(PreviewEvent::PlaybackEnded {
            final_virtual_ms: last_virtual_ms,
        });
        notify();
    }
}

fn play_audio_stream(path: &Path, ss: &str, t_dur: &str, stop: &AtomicBool) {
    let Ok((_stream, stream_handle)) = rodio::OutputStream::try_default() else {
        return;
    };
    let Ok(sink) = rodio::Sink::try_new(&stream_handle) else {
        return;
    };

    let mut acmd = Command::new("ffmpeg");
    configure_no_window(&mut acmd);
    acmd.args(["-v", "error", "-ss", ss, "-t", t_dur, "-i"])
        .arg(path)
        .args(["-vn", "-f", "s16le", "-ac", "2", "-ar", "48000", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let Ok(mut child) = acmd.spawn() else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        kill_child(&mut child);
        return;
    };

    // ~100ms chunks at 48kHz stereo s16le = 4800 * 2 * 2 = 19200 bytes
    let mut byte_buf = [0u8; 19_200];
    while !stop.load(Ordering::Relaxed) {
        match stdout.read(&mut byte_buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let usable = n - (n % 2);
                if usable == 0 {
                    continue;
                }
                let samples: Vec<i16> = byte_buf[..usable]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes(*c))
                    .collect();
                sink.append(rodio::buffer::SamplesBuffer::new(2, 48_000, samples));
                // Avoid buffering too far ahead in memory
                while sink.len() > 8 && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    if stop.load(Ordering::Relaxed) {
        sink.stop();
    } else {
        while !sink.empty() && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    kill_child(&mut child);
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}
