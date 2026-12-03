use crate::ui::{modals, sidebar, timeline, viewport};
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use mp4cutnjoin_core::edl::TimelineProject;
use mp4cutnjoin_core::model::{ClipId, ExportConfig, IndexingState, MediaClip};
use mp4cutnjoin_core::preset::{load_all_presets, ExportPreset};
use mp4cutnjoin_core::preview::{PreviewEngine, PreviewEvent};
use mp4cutnjoin_core::probe::{probe_media, scan_keyframes};
use mp4cutnjoin_core::queue::JobQueueManager;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

pub enum ProbeEvent {
    ClipLoaded {
        append: bool,
        result: Result<Box<MediaClip>, String>,
    },
    KeyframeBatch {
        clip_id: ClipId,
        count: usize,
    },
    KeyframesFinished {
        clip_id: ClipId,
        keyframes_ms: Result<Vec<u64>, String>,
    },
}

pub enum AppAction {
    OpenFileDialog,
    AppendFileDialog,
    ExportNowDialog,
    AddToQueueDialog,
    SeekTo(u64),
    StepFrame(i64),
    PrevKeyframe,
    NextKeyframe,
    TogglePlay,
    RestartPlayback,
    SetMarkerA,
    SetMarkerB,
    SnapMarkersToKeyframes,
    DeleteSelection,
    TrimToSelection,
}

pub struct AvidemuxApp {
    pub project: TimelineProject,
    pub config: ExportConfig,
    pub presets: Vec<ExportPreset>,
    pub selected_preset_idx: Option<usize>,

    pub preview: PreviewEngine,
    pub preview_texture: Option<TextureHandle>,
    pub last_scrub_seq: u64,
    pub muted: bool,

    pub queue: JobQueueManager,
    pub probe_tx: Sender<ProbeEvent>,
    pub probe_rx: Receiver<ProbeEvent>,
    pub scan_cancels: Vec<Arc<AtomicBool>>,

    pub jump_time_input: String,
    pub status_error: Option<String>,
    pub show_filters_modal: bool,
    pub show_codec_modal: bool,
    pub show_queue_modal: bool,
    pub show_save_preset_modal: bool,
    pub new_preset_name: String,
    pub new_preset_desc: String,
    repaint_notify: Arc<dyn Fn() + Send + Sync>,
}

impl AvidemuxApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        let repaint_notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());

        let (probe_tx, probe_rx) = mpsc::channel();
        let presets = load_all_presets();
        let default_config = presets.first().map(|p| p.config.clone()).unwrap_or_default();

        Self {
            project: TimelineProject::new(),
            config: default_config,
            presets,
            selected_preset_idx: Some(0),
            preview: PreviewEngine::new(Arc::clone(&repaint_notify)),
            preview_texture: None,
            last_scrub_seq: 0,
            muted: false,
            queue: JobQueueManager::new(Arc::clone(&repaint_notify)),
            probe_tx,
            probe_rx,
            scan_cancels: Vec::new(),
            jump_time_input: String::new(),
            status_error: None,
            show_filters_modal: false,
            show_codec_modal: false,
            show_queue_modal: false,
            show_save_preset_modal: false,
            new_preset_name: String::new(),
            new_preset_desc: String::new(),
            repaint_notify,
        }
    }

    pub fn apply_preset(&mut self, idx: usize) {
        if let Some(p) = self.presets.get(idx) {
            self.config = p.config.clone();
            self.selected_preset_idx = Some(idx);
            self.request_current_frame();
        }
    }

    pub fn load_file_async(&mut self, path: PathBuf, append: bool) {
        if !append {
            self.preview.stop_playback();
            self.preview.clear_cache();
            self.cancel_all_scans();
        }
        let tx = self.probe_tx.clone();
        let notify = Arc::clone(&self.repaint_notify);
        std::thread::spawn(move || {
            let result = probe_media(&path).map(Box::new).map_err(|e| e.to_string());
            let _ = tx.send(ProbeEvent::ClipLoaded { append, result });
            notify();
        });
    }

    fn start_keyframe_scan(&mut self, clip_id: ClipId, path: PathBuf) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.scan_cancels.push(Arc::clone(&cancel));
        let tx = self.probe_tx.clone();
        let notify = Arc::clone(&self.repaint_notify);

        std::thread::spawn(move || {
            let tx_b = tx.clone();
            let notify_b = Arc::clone(&notify);
            let res = scan_keyframes(&path, &cancel, move |found| {
                let _ = tx_b.send(ProbeEvent::KeyframeBatch {
                    clip_id,
                    count: found,
                });
                notify_b();
            });
            let _ = tx.send(ProbeEvent::KeyframesFinished {
                clip_id,
                keyframes_ms: res.map_err(|e| e.to_string()),
            });
            notify();
        });
    }

    fn cancel_all_scans(&mut self) {
        for flag in self.scan_cancels.drain(..) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn request_current_frame(&mut self) {
        if self.preview.is_playing() {
            return;
        }
        let Some((_, clip, source_ms)) = self.project.map_virtual_to_source(self.project.playhead_ms)
        else {
            return;
        };
        let (src_w, src_h, bucket) = clip
            .video
            .as_ref()
            .map(|v| (v.width, v.height, v.frame_duration_ms()))
            .unwrap_or((640, 360, 33));

        self.last_scrub_seq = self.preview.request_frame(
            clip.id,
            clip.path.clone(),
            source_ms,
            self.project.playhead_ms,
            bucket,
            src_w,
            src_h,
            &self.config.filters,
        );
    }

    fn start_playback_at_playhead(&mut self) {
        let virtual_pos = self.project.playhead_ms;
        let ranges = self.project.segment_virtual_ranges();
        let Some((seg_idx, v_start, v_end, seg)) = ranges
            .into_iter()
            .find(|(_, vs, ve, _)| virtual_pos < *ve || *vs == *ve)
        else {
            return;
        };
        let _ = seg_idx;
        let offset = virtual_pos.saturating_sub(v_start);
        let source_start = (seg.source_start_ms + offset).min(seg.source_end_ms);
        if source_start >= seg.source_end_ms {
            return;
        }
        let Some(clip) = self.project.clip_by_id(seg.clip_id).cloned() else {
            return;
        };
        let (fps, w, h) = clip
            .video
            .as_ref()
            .map(|v| (v.fps(), v.width, v.height))
            .unwrap_or((30.0, 640, 360));
        let has_audio = clip.audio.is_some();

        self.preview.start_playback(
            clip.path,
            source_start,
            seg.source_end_ms,
            virtual_pos.min(v_end),
            fps,
            w,
            h,
            &self.config.filters,
            has_audio,
            self.muted,
            Arc::clone(&self.repaint_notify),
        );
    }

    fn process_async_events(&mut self, ctx: &Context) {
        while let Ok(ev) = self.probe_rx.try_recv() {
            match ev {
                ProbeEvent::ClipLoaded { append, result } => match result {
                    Ok(clip) => {
                        let clip = *clip;
                        let path = clip.path.clone();
                        let clip_id = if append {
                            self.project.append_clip(clip)
                        } else {
                            self.project.open_clip(clip)
                        };
                        self.status_error = None;
                        self.start_keyframe_scan(clip_id, path);
                        self.request_current_frame();
                    }
                    Err(err) => {
                        self.status_error = Some(format!("Failed to load media: {err}"));
                    }
                },
                ProbeEvent::KeyframeBatch { clip_id, count } => {
                    if let Some(c) = self.project.clips.iter_mut().find(|c| c.id == clip_id) {
                        c.indexing_state = IndexingState::Scanning { found: count };
                    }
                }
                ProbeEvent::KeyframesFinished {
                    clip_id,
                    keyframes_ms,
                } => match keyframes_ms {
                    Ok(kfs) => {
                        self.project
                            .update_clip_keyframes(clip_id, kfs, IndexingState::Ready);
                    }
                    Err(e) => {
                        self.project.update_clip_keyframes(
                            clip_id,
                            Vec::new(),
                            IndexingState::Failed(e),
                        );
                    }
                },
            }
        }

        for ev in self.preview.try_recv_events() {
            match ev {
                PreviewEvent::ScrubFrame { seq, frame } => {
                    if seq >= self.last_scrub_seq {
                        self.upload_frame_texture(ctx, &frame);
                    }
                }
                PreviewEvent::PlaybackFrame { frame } => {
                    self.project.set_playhead(frame.virtual_ms);
                    self.upload_frame_texture(ctx, &frame);
                }
                PreviewEvent::PlaybackEnded { final_virtual_ms } => {
                    self.preview.stop_playback();
                    let total = self.project.total_duration_ms();
                    if final_virtual_ms + 20 < total {
                        // Advance seamlessly to next segment in multi-segment timeline
                        self.project.set_playhead(final_virtual_ms + 1);
                        self.start_playback_at_playhead();
                    } else {
                        self.project.set_playhead(total);
                        self.request_current_frame();
                    }
                }
            }
        }
    }

    fn upload_frame_texture(
        &mut self,
        ctx: &Context,
        frame: &mp4cutnjoin_core::preview::DecodedFrame,
    ) {
        let color_img =
            ColorImage::from_rgba_unmultiplied([frame.width as usize, frame.height as usize], &frame.rgba);
        match &mut self.preview_texture {
            Some(tex) => tex.set(color_img, TextureOptions::LINEAR),
            None => {
                self.preview_texture = Some(ctx.load_texture(
                    "video_preview_frame",
                    color_img,
                    TextureOptions::LINEAR,
                ));
            }
        }
    }

    fn handle_shortcuts(&self, ctx: &Context, actions: &mut Vec<AppAction>) {
        if ctx.wants_keyboard_input() {
            return;
        }
        ctx.input(|i| {
            if i.modifiers.ctrl && i.key_pressed(egui::Key::O) {
                actions.push(AppAction::OpenFileDialog);
            } else if i.modifiers.ctrl && i.key_pressed(egui::Key::A) {
                actions.push(AppAction::AppendFileDialog);
            } else if i.modifiers.ctrl && i.key_pressed(egui::Key::S) {
                actions.push(AppAction::ExportNowDialog);
            } else if i.key_pressed(egui::Key::Space) {
                actions.push(AppAction::TogglePlay);
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                actions.push(AppAction::StepFrame(-1));
            } else if i.key_pressed(egui::Key::ArrowRight) {
                actions.push(AppAction::StepFrame(1));
            } else if i.key_pressed(egui::Key::ArrowDown) {
                actions.push(AppAction::PrevKeyframe);
            } else if i.key_pressed(egui::Key::ArrowUp) {
                actions.push(AppAction::NextKeyframe);
            } else if i.key_pressed(egui::Key::OpenBracket) {
                actions.push(AppAction::SetMarkerA);
            } else if i.key_pressed(egui::Key::CloseBracket) {
                actions.push(AppAction::SetMarkerB);
            } else if i.key_pressed(egui::Key::Delete) {
                actions.push(AppAction::DeleteSelection);
            }
        });
    }

    fn execute_actions(&mut self, actions: Vec<AppAction>) {
        for action in actions {
            match action {
                AppAction::OpenFileDialog => {
                    if let Some(path) = pick_video_file("Open Video") {
                        self.load_file_async(path, false);
                    }
                }
                AppAction::AppendFileDialog => {
                    if let Some(path) = pick_video_file("Append Video") {
                        self.load_file_async(path, true);
                    }
                }
                AppAction::ExportNowDialog => {
                    if let Some(path) = self.pick_save_path() {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Export".into());
                        self.queue.enqueue(
                            name,
                            path,
                            self.project.clone(),
                            self.config.clone(),
                            true,
                        );
                        self.show_queue_modal = true;
                    }
                }
                AppAction::AddToQueueDialog => {
                    if let Some(path) = self.pick_save_path() {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Queued Export".into());
                        self.queue.enqueue(
                            name,
                            path,
                            self.project.clone(),
                            self.config.clone(),
                            false,
                        );
                        self.show_queue_modal = true;
                    }
                }
                AppAction::SeekTo(ms) => {
                    let was_playing = self.preview.is_playing();
                    if was_playing {
                        self.preview.stop_playback();
                    }
                    self.project.set_playhead(ms);
                    if was_playing {
                        self.start_playback_at_playhead();
                    } else {
                        self.request_current_frame();
                    }
                }
                AppAction::StepFrame(delta) => {
                    self.preview.stop_playback();
                    self.project.step_frame(delta);
                    self.request_current_frame();
                }
                AppAction::PrevKeyframe => {
                    self.preview.stop_playback();
                    if let Some(kf) = self.project.prev_keyframe(self.project.playhead_ms) {
                        self.project.set_playhead(kf);
                        self.request_current_frame();
                    }
                }
                AppAction::NextKeyframe => {
                    self.preview.stop_playback();
                    if let Some(kf) = self.project.next_keyframe(self.project.playhead_ms) {
                        self.project.set_playhead(kf);
                        self.request_current_frame();
                    }
                }
                AppAction::TogglePlay => {
                    if self.preview.is_playing() {
                        self.preview.stop_playback();
                        self.request_current_frame();
                    } else {
                        if self.project.playhead_ms >= self.project.total_duration_ms() {
                            self.project.set_playhead(0);
                        }
                        self.start_playback_at_playhead();
                    }
                }
                AppAction::RestartPlayback => {
                    if self.preview.is_playing() {
                        self.preview.stop_playback();
                        self.start_playback_at_playhead();
                    }
                }
                AppAction::SetMarkerA => {
                    self.project.set_marker_a(self.project.playhead_ms);
                }
                AppAction::SetMarkerB => {
                    self.project.set_marker_b(self.project.playhead_ms);
                }
                AppAction::SnapMarkersToKeyframes => {
                    if let Some(a) = self.project.marker_a_ms {
                        if let Some(kf) = self.project.nearest_keyframe(a) {
                            self.project.set_marker_a(kf);
                        }
                    }
                    if let Some(b) = self.project.marker_b_ms {
                        if let Some(kf) = self.project.nearest_keyframe(b) {
                            self.project.set_marker_b(kf);
                        }
                    }
                }
                AppAction::DeleteSelection => {
                    self.preview.stop_playback();
                    if let Err(e) = self.project.delete_selection() {
                        self.status_error = Some(e.to_string());
                    } else {
                        self.request_current_frame();
                    }
                }
                AppAction::TrimToSelection => {
                    self.preview.stop_playback();
                    if let Err(e) = self.project.trim_to_selection() {
                        self.status_error = Some(e.to_string());
                    } else {
                        self.request_current_frame();
                    }
                }
            }
        }
    }

    fn pick_save_path(&self) -> Option<PathBuf> {
        let ext = self.config.container.extension();
        let default_name = self
            .project
            .clips
            .first()
            .and_then(|c| c.path.file_stem())
            .map(|s| format!("{}_edited.{ext}", s.to_string_lossy()))
            .unwrap_or_else(|| format!("output.{ext}"));

        rfd::FileDialog::new()
            .set_title("Save Video")
            .set_file_name(&default_name)
            .add_filter(self.config.container.display_name(), &[ext])
            .save_file()
    }
}

impl eframe::App for AvidemuxApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.process_async_events(ctx);

        // Handle Drag & Drop files
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for (idx, file) in dropped.into_iter().enumerate() {
            if let Some(path) = file.path {
                let append = idx > 0 || !self.project.is_empty();
                self.load_file_async(path, append);
            }
        }

        let mut actions = Vec::new();
        self.handle_shortcuts(ctx, &mut actions);

        // Ctrl+Z / Ctrl+Y undo/redo
        if !ctx.wants_keyboard_input() {
            let changed = ctx.input(|i| {
                (i.modifiers.ctrl && i.key_pressed(egui::Key::Z) && self.project.undo())
                    || (i.modifiers.ctrl && i.key_pressed(egui::Key::Y) && self.project.redo())
            });
            if changed {
                self.request_current_frame();
            }
        }

        // Top Menu Bar
        egui::TopBottomPanel::top("top_menu_bar").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Open Video... (Ctrl+O)").clicked() {
                        actions.push(AppAction::OpenFileDialog);
                        ui.close_menu();
                    }
                    if ui
                        .add_enabled(!self.project.is_empty(), egui::Button::new("Append Video... (Ctrl+A)"))
                        .clicked()
                    {
                        actions.push(AppAction::AppendFileDialog);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(!self.project.is_empty(), egui::Button::new("Save Video... (Ctrl+S)"))
                        .clicked()
                    {
                        actions.push(AppAction::ExportNowDialog);
                        ui.close_menu();
                    }
                    if ui
                        .add_enabled(!self.project.is_empty(), egui::Button::new("Add to Job Queue..."))
                        .clicked()
                    {
                        actions.push(AppAction::AddToQueueDialog);
                        ui.close_menu();
                    }
                });

                ui.menu_button("Edit", |ui| {
                    if ui
                        .add_enabled(self.project.can_undo(), egui::Button::new("Undo (Ctrl+Z)"))
                        .clicked()
                    {
                        if self.project.undo() {
                            self.request_current_frame();
                        }
                        ui.close_menu();
                    }
                    if ui
                        .add_enabled(self.project.can_redo(), egui::Button::new("Redo (Ctrl+Y)"))
                        .clicked()
                    {
                        if self.project.redo() {
                            self.request_current_frame();
                        }
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(!self.project.is_empty(), egui::Button::new("Delete [A..B] (Del)"))
                        .clicked()
                    {
                        actions.push(AppAction::DeleteSelection);
                        ui.close_menu();
                    }
                    if ui
                        .add_enabled(!self.project.is_empty(), egui::Button::new("Trim to [A..B]"))
                        .clicked()
                    {
                        actions.push(AppAction::TrimToSelection);
                        ui.close_menu();
                    }
                });

                ui.menu_button("View", |ui| {
                    if ui.button("Video Filters").clicked() {
                        self.show_filters_modal = true;
                        ui.close_menu();
                    }
                    if ui.button("Job Queue").clicked() {
                        self.show_queue_modal = true;
                        ui.close_menu();
                    }
                });
            });
        });

        // Left Sidebar (Avidemux Codec & Muxer panel)
        egui::SidePanel::left("avidemux_sidebar")
            .resizable(false)
            .exact_width(250.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    sidebar::render_sidebar(ui, self, &mut actions);
                });
            });

        // Bottom Timeline & Transport Controls
        egui::TopBottomPanel::bottom("timeline_panel")
            .resizable(false)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                timeline::render_timeline(ui, self, &mut actions);
                ui.add_space(4.0);
            });

        // Center Video Preview Viewport
        egui::CentralPanel::default().show(ctx, |ui| {
            viewport::render_viewport(ui, self, &mut actions);
        });

        modals::render_modals(ctx, self);
        self.execute_actions(actions);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cancel_all_scans();
        self.preview.stop_playback();
        self.queue.cancel_active();
    }
}

fn pick_video_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(
            "Video Files",
            &["mp4", "mkv", "mov", "avi", "webm", "m4v", "ts", "flv", "wmv"],
        )
        .add_filter("All Files", &["*"])
        .pick_file()
}
