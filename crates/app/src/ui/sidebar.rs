use crate::app::{AppAction, AvidemuxApp};
use egui::{RichText, Ui};
use mp4cutnjoin_core::model::{
    format_time_ms, AudioOutput, CompatibilityWarning, ContainerFormat, VideoOutput,
};

pub fn render_sidebar(ui: &mut Ui, app: &mut AvidemuxApp, actions: &mut Vec<AppAction>) {
    ui.heading("Output Settings");
    ui.separator();

    // Presets
    ui.label(RichText::new("Preset").strong());
    ui.horizontal(|ui| {
        let selected_name = app
            .selected_preset_idx
            .and_then(|i| app.presets.get(i))
            .map(|p| p.name.as_str())
            .unwrap_or("Custom");

        let mut chosen_preset = None;
        egui::ComboBox::from_id_salt("preset_combo")
            .width(165.0)
            .selected_text(selected_name)
            .show_ui(ui, |ui| {
                for (idx, preset) in app.presets.iter().enumerate() {
                    let selected = app.selected_preset_idx == Some(idx);
                    if ui
                        .selectable_label(selected, &preset.name)
                        .on_hover_text(&preset.description)
                        .clicked()
                    {
                        chosen_preset = Some(idx);
                    }
                }
            });
        if let Some(idx) = chosen_preset {
            app.apply_preset(idx);
        }

        if ui.button("Save...").on_hover_text("Save current config as preset").clicked() {
            app.show_save_preset_modal = true;
        }
    });

    ui.add_space(8.0);

    // Video Output
    ui.label(RichText::new("Video Output").strong());
    let current_v_label = app.config.video.display_name();
    egui::ComboBox::from_id_salt("video_output_combo")
        .width(220.0)
        .selected_text(current_v_label)
        .show_ui(ui, |ui| {
            let variants = [
                VideoOutput::Copy,
                VideoOutput::H264 {
                    crf: 21,
                    preset: "medium".into(),
                },
                VideoOutput::H265 {
                    crf: 24,
                    preset: "medium".into(),
                },
                VideoOutput::Av1 { crf: 30, preset: 6 },
                VideoOutput::Vp9 { crf: 30 },
            ];
            for variant in variants {
                let same_kind = std::mem::discriminant(&app.config.video)
                    == std::mem::discriminant(&variant);
                if ui.selectable_label(same_kind, variant.display_name()).clicked() {
                    app.config.video = variant;
                    app.selected_preset_idx = None;
                }
            }
        });

    ui.horizontal(|ui| {
        let can_config = !app.config.video.is_copy();
        if ui
            .add_enabled(can_config, egui::Button::new("Configure"))
            .clicked()
        {
            app.show_codec_modal = true;
        }
        let filter_count = app.config.filters.active_count();
        let filter_label = if filter_count > 0 {
            format!("Filters ({filter_count})")
        } else {
            "Filters".to_string()
        };
        if ui.button(filter_label).clicked() {
            app.show_filters_modal = true;
        }
    });

    ui.add_space(8.0);

    // Audio Output
    ui.label(RichText::new("Audio Output").strong());
    let current_a_label = app.config.audio.display_name();
    egui::ComboBox::from_id_salt("audio_output_combo")
        .width(220.0)
        .selected_text(current_a_label)
        .show_ui(ui, |ui| {
            let variants = [
                AudioOutput::Copy,
                AudioOutput::Aac { kbps: 192 },
                AudioOutput::Opus { kbps: 128 },
                AudioOutput::Mp3 { kbps: 192 },
                AudioOutput::None,
            ];
            for variant in variants {
                let same_kind = std::mem::discriminant(&app.config.audio)
                    == std::mem::discriminant(&variant);
                if ui.selectable_label(same_kind, variant.display_name()).clicked() {
                    app.config.audio = variant;
                    app.selected_preset_idx = None;
                }
            }
        });

    if !matches!(app.config.audio, AudioOutput::Copy | AudioOutput::None)
        && ui.button("Audio Settings").clicked()
    {
        app.show_codec_modal = true;
    }

    ui.add_space(8.0);

    // Output Format
    ui.label(RichText::new("Output Format").strong());
    egui::ComboBox::from_id_salt("container_combo")
        .width(220.0)
        .selected_text(app.config.container.display_name())
        .show_ui(ui, |ui| {
            for &fmt in ContainerFormat::all() {
                if ui
                    .selectable_label(app.config.container == fmt, fmt.display_name())
                    .clicked()
                {
                    app.config.container = fmt;
                    app.selected_preset_idx = None;
                }
            }
        });

    if app.config.container.supports_faststart() {
        ui.checkbox(&mut app.config.faststart, "MP4 Faststart (+faststart)");
    }

    ui.add_space(10.0);
    ui.separator();

    // Compatibility Warnings
    let warnings = app.project.check_compatibility(&app.config);
    if !warnings.is_empty() {
        ui.label(
            RichText::new("Compatibility Notices")
                .strong()
                .color(egui::Color32::from_rgb(245, 180, 60)),
        );
        for w in &warnings {
            match w {
                CompatibilityWarning::FiltersRequireReencode => {
                    ui.label(
                        RichText::new("• Active filters require re-encoding (Copy cannot apply filters).")
                            .small()
                            .color(egui::Color32::from_rgb(255, 200, 100)),
                    );
                    if ui.small_button("Switch to H.264").clicked() {
                        app.config.video = VideoOutput::H264 {
                            crf: 21,
                            preset: "medium".into(),
                        };
                    }
                }
                CompatibilityWarning::NonKeyframeCutStart {
                    segment_index,
                    start_ms,
                } => {
                    ui.label(
                        RichText::new(format!(
                            "• Seg #{} starts at {} (not a keyframe); Copy cut may start at nearest I-frame.",
                            segment_index + 1,
                            format_time_ms(*start_ms)
                        ))
                        .small()
                        .color(egui::Color32::from_rgb(255, 200, 100)),
                    );
                }
                CompatibilityWarning::IncompatibleStreams { reason } => {
                    ui.label(
                        RichText::new(format!("• Mixed clips: {reason}. Re-encode recommended."))
                            .small()
                            .color(egui::Color32::from_rgb(255, 120, 100)),
                    );
                    if ui.small_button("Auto Re-encode (H.264 + AAC)").clicked() {
                        app.config.video = VideoOutput::H264 {
                            crf: 21,
                            preset: "medium".into(),
                        };
                        app.config.audio = AudioOutput::Aac { kbps: 192 };
                    }
                }
                CompatibilityWarning::WebmRequiresVp9OrAv1 => {
                    ui.label(
                        RichText::new("• WebM container requires VP9 or AV1 video codec.")
                            .small()
                            .color(egui::Color32::from_rgb(255, 120, 100)),
                    );
                }
            }
        }
        ui.separator();
    }

    // Loaded Clips Info
    ui.label(RichText::new("Loaded Clips").strong());
    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
        if app.project.clips.is_empty() {
            ui.label(RichText::new("No clips loaded").weak().italics());
        } else {
            for (idx, clip) in app.project.clips.iter().enumerate() {
                ui.group(|ui| {
                    ui.label(RichText::new(format!("{}. {}", idx + 1, clip.file_name())).strong());
                    if let Some(v) = &clip.video {
                        ui.label(
                            RichText::new(format!(
                                "{} {}x{} @ {:.2} fps",
                                v.codec,
                                v.width,
                                v.height,
                                v.fps()
                            ))
                            .small(),
                        );
                    }
                    if let Some(a) = &clip.audio {
                        ui.label(
                            RichText::new(format!(
                                "Audio: {} {}Hz {}ch",
                                a.codec, a.sample_rate, a.channels
                            ))
                            .small(),
                        );
                    }
                    let kf_text = match &clip.indexing_state {
                        mp4cutnjoin_core::model::IndexingState::Pending => "Keyframes: queued".into(),
                        mp4cutnjoin_core::model::IndexingState::Scanning { found } => {
                            format!("Keyframes: scanning ({found})...")
                        }
                        mp4cutnjoin_core::model::IndexingState::Ready => {
                            format!("Keyframes: {} indexed", clip.keyframes_ms.len())
                        }
                        mp4cutnjoin_core::model::IndexingState::Failed(e) => {
                            format!("Keyframe scan error: {e}")
                        }
                    };
                    ui.label(RichText::new(kf_text).small().weak());
                });
            }
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("Open...").clicked() {
            actions.push(AppAction::OpenFileDialog);
        }
        if ui
            .add_enabled(!app.project.is_empty(), egui::Button::new("Append..."))
            .clicked()
        {
            actions.push(AppAction::AppendFileDialog);
        }
    });
}
