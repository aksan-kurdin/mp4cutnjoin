use crate::app::{AppAction, AvidemuxApp};
use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use mp4cutnjoin_core::model::{format_time_ms, parse_time_ms};

pub fn render_timeline(ui: &mut Ui, app: &mut AvidemuxApp, actions: &mut Vec<AppAction>) {
    let total_ms = app.project.total_duration_ms();
    let has_media = !app.project.is_empty() && total_ms > 0;

    // 1. Custom Interactive Timeline Canvas
    let desired_size = Vec2::new(ui.available_width(), 44.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 4.0, Color32::from_rgb(28, 31, 38));
    painter.rect_stroke(
        rect,
        4.0,
        Stroke::new(1.0_f32, Color32::from_rgb(60, 66, 78)),
        egui::StrokeKind::Inside,
    );

    if has_media {
        let track_rect = rect.shrink2(Vec2::new(6.0, 8.0));
        let ms_to_x = |ms: u64| -> f32 {
            let ratio = (ms as f64 / total_ms as f64).clamp(0.0, 1.0) as f32;
            track_rect.left() + ratio * track_rect.width()
        };

        // Segment bands (alternating shades per clip_id)
        for (idx, v_start, v_end, seg) in app.project.segment_virtual_ranges() {
            let x1 = ms_to_x(v_start);
            let x2 = ms_to_x(v_end);
            let seg_rect = Rect::from_min_max(
                Pos2::new(x1, track_rect.top()),
                Pos2::new(x2.max(x1 + 1.0), track_rect.bottom()),
            );
            let tint = if seg.clip_id % 2 == 1 {
                Color32::from_rgb(48, 62, 82)
            } else {
                Color32::from_rgb(56, 76, 68)
            };
            painter.rect_filled(seg_rect, 2.0, tint);
            if idx > 0 {
                painter.line_segment(
                    [
                        Pos2::new(x1, track_rect.top()),
                        Pos2::new(x1, track_rect.bottom()),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgb(200, 200, 210)),
                );
            }
        }

        // [A, B] selection highlight
        if let (Some(a), Some(b)) = (app.project.marker_a_ms, app.project.marker_b_ms) {
            let x_a = ms_to_x(a.min(b));
            let x_b = ms_to_x(a.max(b));
            let sel_rect = Rect::from_min_max(
                Pos2::new(x_a, track_rect.top()),
                Pos2::new(x_b.max(x_a + 1.0), track_rect.bottom()),
            );
            painter.rect_filled(
                sel_rect,
                2.0,
                Color32::from_rgba_unmultiplied(60, 150, 255, 75),
            );
            painter.rect_stroke(
                sel_rect,
                2.0,
                Stroke::new(1.5_f32, Color32::from_rgb(90, 175, 255)),
                egui::StrokeKind::Inside,
            );
        }

        // Keyframe ticks (downsample visually if > 300 keyframes)
        let kfs = app.project.virtual_keyframes_ms();
        let stride = (kfs.len() / 300).max(1);
        for kf in kfs.into_iter().step_by(stride) {
            let x = ms_to_x(kf);
            painter.line_segment(
                [
                    Pos2::new(x, track_rect.bottom() - 7.0),
                    Pos2::new(x, track_rect.bottom()),
                ],
                Stroke::new(1.0_f32, Color32::from_rgb(130, 230, 150)),
            );
        }

        // Marker A & B handle flags
        if let Some(a) = app.project.marker_a_ms {
            let x = ms_to_x(a);
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0_f32, Color32::from_rgb(80, 190, 255)),
            );
        }
        if let Some(b) = app.project.marker_b_ms {
            let x = ms_to_x(b);
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0_f32, Color32::from_rgb(80, 190, 255)),
            );
        }

        // Playhead needle
        let px = ms_to_x(app.project.playhead_ms);
        painter.line_segment(
            [Pos2::new(px, rect.top()), Pos2::new(px, rect.bottom())],
            Stroke::new(2.5_f32, Color32::from_rgb(245, 85, 85)),
        );
        painter.circle_filled(
            Pos2::new(px, rect.top() + 5.0),
            5.0,
            Color32::from_rgb(245, 85, 85),
        );

        // Scrub interaction
        if (response.clicked() || response.dragged()) && track_rect.width() > 0.0 {
            if let Some(pos) = response.interact_pointer_pos() {
                let ratio = ((pos.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
                let target_ms = (ratio as f64 * total_ms as f64).round() as u64;
                actions.push(AppAction::SeekTo(target_ms));
            }
        }
    }

    ui.add_space(4.0);

    // 2. Transport & Edit Controls Bar
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(has_media, |ui| {
            let play_label = if app.preview.is_playing() {
                "Pause"
            } else {
                "Play"
            };
            if ui
                .button(play_label)
                .on_hover_text("Play / Pause (Space)")
                .clicked()
            {
                actions.push(AppAction::TogglePlay);
            }

            if ui
                .button("|<")
                .on_hover_text("Jump to Start")
                .clicked()
            {
                actions.push(AppAction::SeekTo(0));
            }
            if ui
                .button("<< KF")
                .on_hover_text("Previous Keyframe (Down)")
                .clicked()
            {
                actions.push(AppAction::PrevKeyframe);
            }
            if ui
                .button("< 1F")
                .on_hover_text("Previous Frame (Left)")
                .clicked()
            {
                actions.push(AppAction::StepFrame(-1));
            }
            if ui
                .button("1F >")
                .on_hover_text("Next Frame (Right)")
                .clicked()
            {
                actions.push(AppAction::StepFrame(1));
            }
            if ui
                .button("KF >>")
                .on_hover_text("Next Keyframe (Up)")
                .clicked()
            {
                actions.push(AppAction::NextKeyframe);
            }
            if ui
                .button(">|")
                .on_hover_text("Jump to End")
                .clicked()
            {
                actions.push(AppAction::SeekTo(total_ms));
            }

            ui.separator();

            if ui.button("[ Set A").on_hover_text("Set Marker A ([)").clicked() {
                actions.push(AppAction::SetMarkerA);
            }
            if ui.button("Set B ]").on_hover_text("Set Marker B (])").clicked() {
                actions.push(AppAction::SetMarkerB);
            }
            if ui
                .button("Snap A/B KF")
                .on_hover_text("Snap A & B to nearest keyframes for clean Copy cut")
                .clicked()
            {
                actions.push(AppAction::SnapMarkersToKeyframes);
            }
            if ui
                .button("Cut [A..B]")
                .on_hover_text("Delete selected [A..B] range (Delete)")
                .clicked()
            {
                actions.push(AppAction::DeleteSelection);
            }
            if ui
                .button("Trim [A..B]")
                .on_hover_text("Keep only [A..B] range")
                .clicked()
            {
                actions.push(AppAction::TrimToSelection);
            }

            ui.separator();

            let mute_label = if app.muted { "Muted" } else { "Audio On" };
            if ui.selectable_label(!app.muted, mute_label).clicked() {
                app.muted = !app.muted;
                if app.preview.is_playing() {
                    actions.push(AppAction::RestartPlayback);
                }
            }
        });
    });

    // 3. Timecode & Export Bar
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "Time: {} / {}",
                format_time_ms(app.project.playhead_ms),
                format_time_ms(total_ms)
            ))
            .monospace(),
        );

        let a_str = app
            .project
            .marker_a_ms
            .map(format_time_ms)
            .unwrap_or_else(|| "--:--:--.---".into());
        let b_str = app
            .project
            .marker_b_ms
            .map(format_time_ms)
            .unwrap_or_else(|| "--:--:--.---".into());
        let sel_str = app
            .project
            .selection_range()
            .map(|(a, b)| format_time_ms(b - a))
            .unwrap_or_else(|| "00:00:00.000".into());

        ui.label(
            RichText::new(format!("A: {a_str}  B: {b_str}  Sel: {sel_str}"))
                .monospace()
                .small(),
        );

        ui.separator();
        ui.label("Go to:");
        let resp = ui.add(
            egui::TextEdit::singleline(&mut app.jump_time_input)
                .desired_width(95.0)
                .hint_text("HH:MM:SS.mmm"),
        );
        let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.button("Go").clicked() || enter_pressed) && has_media {
            if let Some(ms) = parse_time_ms(&app.jump_time_input) {
                actions.push(AppAction::SeekTo(ms));
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let active_jobs = app
                .queue
                .snapshot()
                .iter()
                .filter(|j| matches!(j.status, mp4cutnjoin_core::queue::JobStatus::Running(_) | mp4cutnjoin_core::queue::JobStatus::Pending))
                .count();
            let queue_btn_text = if active_jobs > 0 {
                format!("Job Queue ({active_jobs})")
            } else {
                "Job Queue".into()
            };
            if ui.button(queue_btn_text).clicked() {
                app.show_queue_modal = !app.show_queue_modal;
            }

            ui.add_enabled_ui(has_media, |ui| {
                if ui.button("Save Video (Ctrl+S)").clicked() {
                    actions.push(AppAction::ExportNowDialog);
                }
                if ui.button("+ Add to Queue").clicked() {
                    actions.push(AppAction::AddToQueueDialog);
                }
            });
        });
    });
}
