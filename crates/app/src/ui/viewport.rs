use crate::app::{AppAction, AvidemuxApp};
use egui::{Color32, Pos2, Rect, RichText, Stroke, Ui, Vec2};
use mp4cutnjoin_core::model::format_time_ms;

pub fn render_viewport(ui: &mut Ui, app: &mut AvidemuxApp, actions: &mut Vec<AppAction>) {
    let available = ui.available_rect_before_wrap();

    // Subtle dark cinema background
    ui.painter()
        .rect_filled(available, 4.0, Color32::from_rgb(16, 18, 22));

    if let Some(err) = app.status_error.clone() {
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("status_error_banner"))
            .fixed_pos(available.left_top() + Vec2::new(12.0, 12.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(150, 35, 35, 225))
                    .corner_radius(6.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&err).color(Color32::WHITE));
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
            });
        if dismiss {
            app.status_error = None;
        }
    }

    if app.project.is_empty() {
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(available), |ui| {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((available.height() * 0.34).max(20.0));
                    ui.heading("mp4cutnjoin — Avidemux Rust");
                    ui.add_space(8.0);
                    ui.label("Drag & drop MP4 / MKV / AVI / WebM files here, or open a video to begin.");
                    ui.add_space(12.0);
                    if ui.button("  Open Video (Ctrl+O)  ").clicked() {
                        actions.push(AppAction::OpenFileDialog);
                    }
                });
            });
        });
        return;
    }

    // Draw decoded frame texture preserving aspect ratio
    if let Some(tex) = &app.preview_texture {
        let tex_size = tex.size_vec2();
        let pad = 12.0;
        let max_w = (available.width() - pad * 2.0).max(1.0);
        let max_h = (available.height() - pad * 2.0).max(1.0);
        let scale = (max_w / tex_size.x).min(max_h / tex_size.y);
        let draw_size = tex_size * scale;
        let center = available.center();
        let img_rect = Rect::from_center_size(center, draw_size);

        ui.painter().image(
            tex.id(),
            img_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        // Draw crop overlay preview if crop is configured and preview filter isn't hiding original bounds
        if let Some(crop) = app.config.filters.crop {
            if let Some((_, clip, _)) = app.project.map_virtual_to_source(app.project.playhead_ms) {
                if let Some(v) = &clip.video {
                    if v.width > 0 && v.height > 0 && !app.show_filters_modal {
                        let rx = img_rect.min.x + (crop.x as f32 / v.width as f32) * img_rect.width();
                        let ry = img_rect.min.y + (crop.y as f32 / v.height as f32) * img_rect.height();
                        let rw = (crop.width as f32 / v.width as f32) * img_rect.width();
                        let rh = (crop.height as f32 / v.height as f32) * img_rect.height();
                        let crop_rect = Rect::from_min_size(Pos2::new(rx, ry), Vec2::new(rw, rh))
                            .intersect(img_rect);
                        ui.painter().rect_stroke(
                            crop_rect,
                            0.0,
                            Stroke::new(2.0_f32, Color32::from_rgb(80, 220, 120)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
        }
    } else {
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(available), |ui| {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
        });
    }

    // Top-left OSD badge (current clip + timestamp + keyframe indicator)
    if let Some((_, clip, source_ms)) = app.project.map_virtual_to_source(app.project.playhead_ms) {
        let is_kf = app.project.is_at_keyframe(app.project.playhead_ms, 45);
        let badge_text = if is_kf {
            format!(
                "{} | src {} | [I-FRAME]",
                clip.file_name(),
                format_time_ms(source_ms)
            )
        } else {
            format!(
                "{} | src {}",
                clip.file_name(),
                format_time_ms(source_ms)
            )
        };
        let badge_pos = available.left_top() + Vec2::new(10.0, 10.0);
        egui::Area::new(egui::Id::new("viewport_osd"))
            .fixed_pos(badge_pos)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(12, 14, 18, 190))
                    .corner_radius(4.0)
                    .inner_margin(Vec2::new(8.0, 4.0))
                    .show(ui, |ui| {
                        let color = if is_kf {
                            Color32::from_rgb(100, 235, 140)
                        } else {
                            Color32::from_rgb(220, 225, 235)
                        };
                        ui.label(RichText::new(badge_text).monospace().small().color(color));
                    });
            });
    }
}
