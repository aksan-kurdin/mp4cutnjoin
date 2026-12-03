use crate::app::AvidemuxApp;
use egui::{Context, RichText};
use mp4cutnjoin_core::model::{AudioOutput, CropRect, Rotation, VideoFilters, VideoOutput};
use mp4cutnjoin_core::preset::{save_user_presets, ExportPreset};
use mp4cutnjoin_core::queue::JobStatus;

pub fn render_modals(ctx: &Context, app: &mut AvidemuxApp) {
    render_filters_modal(ctx, app);
    render_codec_modal(ctx, app);
    render_queue_modal(ctx, app);
    render_save_preset_modal(ctx, app);
}

fn render_filters_modal(ctx: &Context, app: &mut AvidemuxApp) {
    if !app.show_filters_modal {
        return;
    }
    let mut open = app.show_filters_modal;
    let src_dims = app
        .project
        .clips
        .first()
        .and_then(|c| c.video.as_ref())
        .map(|v| (v.width, v.height))
        .unwrap_or((1920, 1080));

    egui::Window::new("Video Filter Manager")
        .open(&mut open)
        .resizable(true)
        .default_width(380.0)
        .show(ctx, |ui| {
            let mut changed = false;

            if ui
                .checkbox(&mut app.config.filters.deinterlace, "Deinterlace (yadif)")
                .changed()
            {
                changed = true;
            }

            ui.separator();
            // Crop
            let mut crop_enabled = app.config.filters.crop.is_some();
            if ui.checkbox(&mut crop_enabled, "Crop").changed() {
                app.config.filters.crop = if crop_enabled {
                    Some(CropRect {
                        x: 0,
                        y: 0,
                        width: src_dims.0,
                        height: src_dims.1,
                    })
                } else {
                    None
                };
                changed = true;
            }
            if let Some(crop) = &mut app.config.filters.crop {
                ui.indent("crop_fields", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("X:");
                        changed |= ui
                            .add(egui::DragValue::new(&mut crop.x).range(0..=src_dims.0))
                            .changed();
                        ui.label("Y:");
                        changed |= ui
                            .add(egui::DragValue::new(&mut crop.y).range(0..=src_dims.1))
                            .changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("W:");
                        changed |= ui
                            .add(egui::DragValue::new(&mut crop.width).range(2..=src_dims.0.max(2)))
                            .changed();
                        ui.label("H:");
                        changed |= ui
                            .add(egui::DragValue::new(&mut crop.height).range(2..=src_dims.1.max(2)))
                            .changed();
                    });
                });
            }

            ui.separator();
            // Resize
            let mut resize_enabled = app.config.filters.resize.is_some();
            if ui.checkbox(&mut resize_enabled, "Resize (Scale)").changed() {
                app.config.filters.resize = if resize_enabled {
                    Some(src_dims)
                } else {
                    None
                };
                changed = true;
            }
            if let Some((w, h)) = &mut app.config.filters.resize {
                ui.indent("resize_fields", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("W:");
                        changed |= ui.add(egui::DragValue::new(w).range(2..=7680)).changed();
                        ui.label("H:");
                        changed |= ui.add(egui::DragValue::new(h).range(2..=4320)).changed();
                    });
                    ui.horizontal(|ui| {
                        for (lw, lh, label) in [
                            (1920, 1080, "1080p"),
                            (1280, 720, "720p"),
                            (854, 480, "480p"),
                        ] {
                            if ui.small_button(label).clicked() {
                                *w = lw;
                                *h = lh;
                                changed = true;
                            }
                        }
                    });
                });
            }

            ui.separator();
            // Rotate & Flip
            ui.horizontal(|ui| {
                ui.label("Rotate:");
                egui::ComboBox::from_id_salt("rotate_combo")
                    .selected_text(app.config.filters.rotate.display_name())
                    .show_ui(ui, |ui| {
                        for &rot in Rotation::all() {
                            if ui
                                .selectable_label(
                                    app.config.filters.rotate == rot,
                                    rot.display_name(),
                                )
                                .clicked()
                            {
                                app.config.filters.rotate = rot;
                                changed = true;
                            }
                        }
                    });
            });
            ui.horizontal(|ui| {
                changed |= ui
                    .checkbox(&mut app.config.filters.flip_h, "Horizontal Flip")
                    .changed();
                changed |= ui
                    .checkbox(&mut app.config.filters.flip_v, "Vertical Flip")
                    .changed();
            });

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Clear All Filters").clicked() {
                    app.config.filters = VideoFilters::default();
                    changed = true;
                }
            });

            if changed {
                app.selected_preset_idx = None;
                app.request_current_frame();
            }
        });
    app.show_filters_modal = open;
}

fn render_codec_modal(ctx: &Context, app: &mut AvidemuxApp) {
    if !app.show_codec_modal {
        return;
    }
    let mut open = app.show_codec_modal;
    egui::Window::new("Encoder Configuration")
        .open(&mut open)
        .resizable(false)
        .default_width(340.0)
        .show(ctx, |ui| {
            ui.heading("Video Encoder");
            match &mut app.config.video {
                VideoOutput::Copy => {
                    ui.label("Stream Copy mode has no encoder parameters.");
                }
                VideoOutput::H264 { crf, preset } | VideoOutput::H265 { crf, preset } => {
                    ui.add(egui::Slider::new(crf, 14..=36).text("CRF (lower = higher quality)"));
                    egui::ComboBox::from_label("Encoder Speed Preset")
                        .selected_text(preset.as_str())
                        .show_ui(ui, |ui| {
                            for p in ["ultrafast", "superfast", "veryfast", "fast", "medium", "slow"] {
                                if ui.selectable_label(preset == p, p).clicked() {
                                    *preset = p.to_string();
                                }
                            }
                        });
                }
                VideoOutput::Av1 { crf, preset } => {
                    ui.add(egui::Slider::new(crf, 18..=45).text("CRF"));
                    ui.add(egui::Slider::new(preset, 2..=10).text("SVT-AV1 Preset"));
                }
                VideoOutput::Vp9 { crf } => {
                    ui.add(egui::Slider::new(crf, 18..=45).text("CRF"));
                }
            }

            ui.separator();
            ui.heading("Audio Encoder");
            match &mut app.config.audio {
                AudioOutput::Copy => {
                    ui.label("Audio Copy mode has no encoder parameters.");
                }
                AudioOutput::None => {
                    ui.label("Audio stream will be omitted.");
                }
                AudioOutput::Aac { kbps }
                | AudioOutput::Opus { kbps }
                | AudioOutput::Mp3 { kbps } => {
                    ui.horizontal(|ui| {
                        ui.label("Bitrate (kbps):");
                        for rate in [96, 128, 192, 256, 320] {
                            ui.selectable_value(kbps, rate, format!("{rate}"));
                        }
                    });
                }
            }
        });
    app.show_codec_modal = open;
}

fn render_queue_modal(ctx: &Context, app: &mut AvidemuxApp) {
    if !app.show_queue_modal {
        return;
    }
    let mut open = app.show_queue_modal;
    egui::Window::new("Job Queue")
        .open(&mut open)
        .resizable(true)
        .default_size([560.0, 380.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Start Queue").clicked() {
                    app.queue.start_all();
                }
                if ui.button("Cancel Active").clicked() {
                    app.queue.cancel_active();
                }
                if ui.button("Clear Finished").clicked() {
                    app.queue.clear_finished();
                }
            });
            ui.separator();

            let jobs = app.queue.snapshot();
            if jobs.is_empty() {
                ui.label(RichText::new("No export jobs in queue.").weak());
                return;
            }

            egui::ScrollArea::vertical().show(ui, |ui| {
                for job in jobs {
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("#{} {}", job.id, job.name)).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| match &job.status {
                                    JobStatus::Pending => {
                                        if ui.small_button("Remove").clicked() {
                                            app.queue.remove_job(job.id);
                                        }
                                        ui.label("Pending");
                                    }
                                    JobStatus::Running(p) => {
                                        ui.label(format!(
                                            "Running {:.1}% ({:.1} fps, {})",
                                            p.fraction * 100.0,
                                            p.fps,
                                            p.speed
                                        ));
                                    }
                                    JobStatus::Completed => {
                                        ui.label(
                                            RichText::new("Completed")
                                                .color(egui::Color32::from_rgb(100, 225, 130)),
                                        );
                                    }
                                    JobStatus::Cancelled => {
                                        ui.label(
                                            RichText::new("Cancelled")
                                                .color(egui::Color32::from_rgb(235, 190, 80)),
                                        );
                                    }
                                    JobStatus::Failed(_) => {
                                        ui.label(
                                            RichText::new("Failed")
                                                .color(egui::Color32::from_rgb(245, 95, 95)),
                                        );
                                    }
                                },
                            );
                        });
                        ui.label(
                            RichText::new(job.output_path.display().to_string())
                                .small()
                                .weak(),
                        );

                        if let JobStatus::Running(p) = &job.status {
                            ui.add(egui::ProgressBar::new(p.fraction).show_percentage());
                        } else if let JobStatus::Failed(err) = &job.status {
                            ui.label(
                                RichText::new(err)
                                    .small()
                                    .color(egui::Color32::from_rgb(245, 120, 120)),
                            );
                        }

                        if !job.logs.is_empty() {
                            egui::CollapsingHeader::new("FFmpeg Logs")
                                .id_salt(format!("job_logs_{}", job.id))
                                .show(ui, |ui| {
                                    let log_text = job.logs.join("\n");
                                    ui.label(RichText::new(log_text).monospace().small());
                                });
                        }
                    });
                }
            });
        });
    app.show_queue_modal = open;
}

fn render_save_preset_modal(ctx: &Context, app: &mut AvidemuxApp) {
    if !app.show_save_preset_modal {
        return;
    }
    let mut open = app.show_save_preset_modal;
    egui::Window::new("Save Export Preset")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.label("Preset Name:");
            ui.text_edit_singleline(&mut app.new_preset_name);
            ui.label("Description:");
            ui.text_edit_singleline(&mut app.new_preset_desc);
            ui.horizontal(|ui| {
                let can_save = !app.new_preset_name.trim().is_empty();
                if ui.add_enabled(can_save, egui::Button::new("Save")).clicked() {
                    let preset = ExportPreset {
                        name: app.new_preset_name.trim().to_string(),
                        description: app.new_preset_desc.trim().to_string(),
                        config: app.config.clone(),
                        builtin: false,
                    };
                    app.presets.push(preset);
                    app.selected_preset_idx = Some(app.presets.len() - 1);
                    let _ = save_user_presets(&app.presets);
                    app.new_preset_name.clear();
                    app.new_preset_desc.clear();
                    app.show_save_preset_modal = false;
                }
            });
        });
    if !open {
        app.show_save_preset_modal = false;
    }
}
