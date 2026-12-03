use crate::error::{CoreError, Result};
use crate::model::{
    ClipId, CompatibilityWarning, ContainerFormat, ExportConfig, IndexingState, MediaClip,
    TimelineSegment, VideoOutput,
};
use std::collections::HashMap;

#[derive(Debug, Clone)]
struct EditSnapshot {
    segments: Vec<TimelineSegment>,
    marker_a_ms: Option<u64>,
    marker_b_ms: Option<u64>,
}

/// Non-destructive Avidemux-style timeline state supporting multi-clip append,
/// A/B range cutting/trimming, keyframe navigation, and undo/redo.
#[derive(Debug, Clone, Default)]
pub struct TimelineProject {
    pub clips: Vec<MediaClip>,
    pub segments: Vec<TimelineSegment>,
    pub marker_a_ms: Option<u64>,
    pub marker_b_ms: Option<u64>,
    pub playhead_ms: u64,
    next_clip_id: ClipId,
    undo_stack: Vec<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
}

impl TimelineProject {
    pub fn new() -> Self {
        Self {
            next_clip_id: 1,
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.clips.is_empty() || self.segments.is_empty()
    }

    pub fn allocate_clip_id(&mut self) -> ClipId {
        let id = self.next_clip_id.max(1);
        self.next_clip_id = id + 1;
        id
    }

    /// Replaces the entire project with a single newly opened clip.
    pub fn open_clip(&mut self, mut clip: MediaClip) -> ClipId {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.clips.clear();
        self.segments.clear();
        self.next_clip_id = 1;

        let id = self.allocate_clip_id();
        clip.id = id;
        let duration = clip.duration_ms;
        self.clips.push(clip);
        self.segments.push(TimelineSegment {
            clip_id: id,
            source_start_ms: 0,
            source_end_ms: duration,
        });
        self.playhead_ms = 0;
        self.marker_a_ms = Some(0);
        self.marker_b_ms = Some(duration);
        id
    }

    /// Appends an additional clip to the end of the timeline (Avidemux Append).
    pub fn append_clip(&mut self, mut clip: MediaClip) -> ClipId {
        if self.clips.is_empty() {
            return self.open_clip(clip);
        }
        self.push_undo();
        let old_total = self.total_duration_ms();
        let id = self.allocate_clip_id();
        clip.id = id;
        let duration = clip.duration_ms;
        self.clips.push(clip);
        self.segments.push(TimelineSegment {
            clip_id: id,
            source_start_ms: 0,
            source_end_ms: duration,
        });
        if self.marker_b_ms == Some(old_total) {
            self.marker_b_ms = Some(old_total + duration);
        }
        id
    }

    /// Updates a clip's keyframe list once background indexing completes or progresses.
    pub fn update_clip_keyframes(
        &mut self,
        clip_id: ClipId,
        keyframes_ms: Vec<u64>,
        state: IndexingState,
    ) {
        if let Some(clip) = self.clips.iter_mut().find(|c| c.id == clip_id) {
            clip.keyframes_ms = keyframes_ms;
            clip.indexing_state = state;
        }
    }

    pub fn clip_by_id(&self, clip_id: ClipId) -> Option<&MediaClip> {
        self.clips.iter().find(|c| c.id == clip_id)
    }

    /// Total duration of all active timeline segments in milliseconds.
    pub fn total_duration_ms(&self) -> u64 {
        self.segments.iter().map(|s| s.duration_ms()).sum()
    }

    /// Returns nominal frame duration at current playhead (fallback 33 ms).
    pub fn current_frame_duration_ms(&self) -> u64 {
        if let Some((_, clip, _)) = self.map_virtual_to_source(self.playhead_ms) {
            if let Some(v) = &clip.video {
                return v.frame_duration_ms();
            }
        }
        self.clips
            .first()
            .and_then(|c| c.video.as_ref())
            .map(|v| v.frame_duration_ms())
            .unwrap_or(33)
    }

    /// Clamps and sets the current virtual playhead position.
    pub fn set_playhead(&mut self, ms: u64) {
        self.playhead_ms = ms.min(self.total_duration_ms());
    }

    pub fn step_frame(&mut self, delta_frames: i64) {
        let step = self.current_frame_duration_ms() as i64;
        let target = (self.playhead_ms as i64 + delta_frames * step).max(0) as u64;
        self.set_playhead(target);
    }

    /// Sets Marker A at `ms`, adjusting Marker B if `A > B`.
    pub fn set_marker_a(&mut self, ms: u64) {
        let total = self.total_duration_ms();
        let a = ms.min(total);
        self.marker_a_ms = Some(a);
        if let Some(b) = self.marker_b_ms {
            if a > b {
                self.marker_b_ms = Some(a);
            }
        }
    }

    /// Sets Marker B at `ms`, adjusting Marker A if `B < A`.
    pub fn set_marker_b(&mut self, ms: u64) {
        let total = self.total_duration_ms();
        let b = ms.min(total);
        self.marker_b_ms = Some(b);
        if let Some(a) = self.marker_a_ms {
            if b < a {
                self.marker_a_ms = Some(b);
            }
        }
    }

    pub fn selection_range(&self) -> Option<(u64, u64)> {
        match (self.marker_a_ms, self.marker_b_ms) {
            (Some(a), Some(b)) if b > a => Some((a, b)),
            _ => None,
        }
    }

    /// Maps a virtual timeline timestamp to `(segment_index, &MediaClip, source_ms)`.
    pub fn map_virtual_to_source(&self, virtual_ms: u64) -> Option<(usize, &MediaClip, u64)> {
        if self.segments.is_empty() {
            return None;
        }
        let mut cursor = 0u64;
        for (idx, seg) in self.segments.iter().enumerate() {
            let dur = seg.duration_ms();
            let seg_end = cursor + dur;
            if virtual_ms < seg_end || idx == self.segments.len() - 1 {
                let offset = virtual_ms.saturating_sub(cursor).min(dur);
                let source_ms = (seg.source_start_ms + offset).min(seg.source_end_ms);
                let clip = self.clip_by_id(seg.clip_id)?;
                return Some((idx, clip, source_ms));
            }
            cursor = seg_end;
        }
        None
    }

    /// Returns `(virtual_start_ms, virtual_end_ms)` for each active segment.
    pub fn segment_virtual_ranges(&self) -> Vec<(usize, u64, u64, &TimelineSegment)> {
        let mut out = Vec::with_capacity(self.segments.len());
        let mut cursor = 0u64;
        for (idx, seg) in self.segments.iter().enumerate() {
            let dur = seg.duration_ms();
            out.push((idx, cursor, cursor + dur, seg));
            cursor += dur;
        }
        out
    }

    /// Computes all keyframe timestamps mapped onto the active virtual timeline.
    pub fn virtual_keyframes_ms(&self) -> Vec<u64> {
        let mut clip_map: HashMap<ClipId, &MediaClip> = HashMap::new();
        for c in &self.clips {
            clip_map.insert(c.id, c);
        }

        let mut out = Vec::new();
        let mut virtual_cursor = 0u64;
        for seg in &self.segments {
            if let Some(clip) = clip_map.get(&seg.clip_id) {
                for &kf in &clip.keyframes_ms {
                    if kf >= seg.source_start_ms && kf <= seg.source_end_ms {
                        out.push(virtual_cursor + (kf - seg.source_start_ms));
                    }
                }
            }
            virtual_cursor += seg.duration_ms();
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn prev_keyframe(&self, virtual_ms: u64) -> Option<u64> {
        let kfs = self.virtual_keyframes_ms();
        kfs.into_iter().rev().find(|&kf| kf < virtual_ms)
    }

    pub fn next_keyframe(&self, virtual_ms: u64) -> Option<u64> {
        let kfs = self.virtual_keyframes_ms();
        kfs.into_iter().find(|&kf| kf > virtual_ms)
    }

    pub fn nearest_keyframe(&self, virtual_ms: u64) -> Option<u64> {
        let kfs = self.virtual_keyframes_ms();
        kfs.into_iter()
            .min_by_key(|&kf| kf.abs_diff(virtual_ms))
    }

    pub fn is_at_keyframe(&self, virtual_ms: u64, tolerance_ms: u64) -> bool {
        self.virtual_keyframes_ms()
            .iter()
            .any(|&kf| kf.abs_diff(virtual_ms) <= tolerance_ms)
    }

    /// Deletes the selected range `[A, B]` from the timeline non-destructively.
    pub fn delete_selection(&mut self) -> Result<()> {
        let (a, b) = self
            .selection_range()
            .ok_or_else(|| CoreError::InvalidEdit("Select a valid [A, B] range first".into()))?;
        let total = self.total_duration_ms();
        if b - a >= total {
            return Err(CoreError::InvalidEdit(
                "Cannot delete the entire timeline".into(),
            ));
        }

        self.push_undo();
        let mut new_segments = Vec::with_capacity(self.segments.len() + 1);
        let mut cursor = 0u64;

        for seg in &self.segments {
            let seg_len = seg.duration_ms();
            let seg_start = cursor;
            let seg_end = cursor + seg_len;
            cursor = seg_end;

            // Completely outside [a, b]
            if seg_end <= a || seg_start >= b {
                new_segments.push(seg.clone());
                continue;
            }

            // Left remainder before `a`
            if seg_start < a {
                let keep_left = a - seg_start;
                new_segments.push(TimelineSegment {
                    clip_id: seg.clip_id,
                    source_start_ms: seg.source_start_ms,
                    source_end_ms: seg.source_start_ms + keep_left,
                });
            }

            // Right remainder after `b`
            if seg_end > b {
                let cut_offset = b - seg_start;
                new_segments.push(TimelineSegment {
                    clip_id: seg.clip_id,
                    source_start_ms: seg.source_start_ms + cut_offset,
                    source_end_ms: seg.source_end_ms,
                });
            }
        }

        self.segments = merge_adjacent_segments(new_segments);
        let new_total = self.total_duration_ms();
        self.playhead_ms = a.min(new_total);
        self.marker_a_ms = Some(self.playhead_ms);
        self.marker_b_ms = Some(new_total);
        Ok(())
    }

    /// Keeps only the selected range `[A, B]` and removes everything outside it.
    pub fn trim_to_selection(&mut self) -> Result<()> {
        let (a, b) = self
            .selection_range()
            .ok_or_else(|| CoreError::InvalidEdit("Select a valid [A, B] range first".into()))?;

        self.push_undo();
        let mut new_segments = Vec::new();
        let mut cursor = 0u64;

        for seg in &self.segments {
            let seg_len = seg.duration_ms();
            let seg_start = cursor;
            let seg_end = cursor + seg_len;
            cursor = seg_end;

            let overlap_start = seg_start.max(a);
            let overlap_end = seg_end.min(b);
            if overlap_end > overlap_start {
                let left_off = overlap_start - seg_start;
                let right_off = overlap_end - seg_start;
                new_segments.push(TimelineSegment {
                    clip_id: seg.clip_id,
                    source_start_ms: seg.source_start_ms + left_off,
                    source_end_ms: seg.source_start_ms + right_off,
                });
            }
        }

        if new_segments.is_empty() {
            return Err(CoreError::InvalidEdit("Trim produced empty timeline".into()));
        }

        self.segments = merge_adjacent_segments(new_segments);
        let new_total = self.total_duration_ms();
        self.playhead_ms = 0;
        self.marker_a_ms = Some(0);
        self.marker_b_ms = Some(new_total);
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(EditSnapshot {
                segments: self.segments.clone(),
                marker_a_ms: self.marker_a_ms,
                marker_b_ms: self.marker_b_ms,
            });
            self.segments = prev.segments;
            self.marker_a_ms = prev.marker_a_ms;
            self.marker_b_ms = prev.marker_b_ms;
            self.playhead_ms = self.playhead_ms.min(self.total_duration_ms());
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(EditSnapshot {
                segments: self.segments.clone(),
                marker_a_ms: self.marker_a_ms,
                marker_b_ms: self.marker_b_ms,
            });
            self.segments = next.segments;
            self.marker_a_ms = next.marker_a_ms;
            self.marker_b_ms = next.marker_b_ms;
            self.playhead_ms = self.playhead_ms.min(self.total_duration_ms());
            true
        } else {
            false
        }
    }

    /// Validates whether `ExportConfig` is compatible with the current timeline and clips.
    pub fn check_compatibility(&self, config: &ExportConfig) -> Vec<CompatibilityWarning> {
        let mut warnings = Vec::new();
        if self.is_empty() {
            return warnings;
        }

        if config.video.is_copy() && config.filters.is_active() {
            warnings.push(CompatibilityWarning::FiltersRequireReencode);
        }

        if config.container == ContainerFormat::Webm {
            let compatible = matches!(
                config.video,
                VideoOutput::Vp9 { .. } | VideoOutput::Av1 { .. } | VideoOutput::Copy
            );
            if !compatible {
                warnings.push(CompatibilityWarning::WebmRequiresVp9OrAv1);
            }
        }

        if config.video.is_copy() {
            // 1. Check non-keyframe cut start points
            for (idx, seg) in self.segments.iter().enumerate() {
                if seg.source_start_ms > 0 {
                    if let Some(clip) = self.clip_by_id(seg.clip_id) {
                        if matches!(clip.indexing_state, IndexingState::Ready)
                            && !clip.keyframes_ms.is_empty()
                        {
                            let near_kf = clip
                                .keyframes_ms
                                .iter()
                                .any(|&kf| kf.abs_diff(seg.source_start_ms) <= 60);
                            if !near_kf {
                                warnings.push(CompatibilityWarning::NonKeyframeCutStart {
                                    segment_index: idx,
                                    start_ms: seg.source_start_ms,
                                });
                            }
                        }
                    }
                }
            }

            // 2. Check stream uniformity across appended clips
            if let Some(first_seg) = self.segments.first() {
                if let Some(first_clip) = self.clip_by_id(first_seg.clip_id) {
                    for seg in self.segments.iter().skip(1) {
                        if seg.clip_id == first_clip.id {
                            continue;
                        }
                        if let Some(other) = self.clip_by_id(seg.clip_id) {
                            if let (Some(v1), Some(v2)) = (&first_clip.video, &other.video) {
                                if v1.codec != v2.codec
                                    || v1.width != v2.width
                                    || v1.height != v2.height
                                    || v1.pix_fmt != v2.pix_fmt
                                {
                                    warnings.push(CompatibilityWarning::IncompatibleStreams {
                                        reason: format!(
                                            "{} ({} {}x{}) differs from {} ({} {}x{})",
                                            first_clip.file_name(),
                                            v1.codec,
                                            v1.width,
                                            v1.height,
                                            other.file_name(),
                                            v2.codec,
                                            v2.width,
                                            v2.height
                                        ),
                                    });
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        warnings
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(EditSnapshot {
            segments: self.segments.clone(),
            marker_a_ms: self.marker_a_ms,
            marker_b_ms: self.marker_b_ms,
        });
        self.redo_stack.clear();
    }
}

fn merge_adjacent_segments(segments: Vec<TimelineSegment>) -> Vec<TimelineSegment> {
    let mut merged: Vec<TimelineSegment> = Vec::with_capacity(segments.len());
    for seg in segments {
        if seg.duration_ms() == 0 {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if last.clip_id == seg.clip_id && last.source_end_ms == seg.source_start_ms {
                last.source_end_ms = seg.source_end_ms;
                continue;
            }
        }
        merged.push(seg);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioStreamInfo, VideoStreamInfo};
    use std::path::PathBuf;

    fn sample_clip(name: &str, dur_ms: u64, width: u32, codec: &str, kfs: Vec<u64>) -> MediaClip {
        MediaClip {
            id: 0,
            path: PathBuf::from(name),
            duration_ms: dur_ms,
            format_name: "mp4".into(),
            video: Some(VideoStreamInfo {
                codec: codec.into(),
                width,
                height: 1080,
                fps_num: 30,
                fps_den: 1,
                pix_fmt: "yuv420p".into(),
                bit_rate: None,
            }),
            audio: Some(AudioStreamInfo {
                codec: "aac".into(),
                sample_rate: 48000,
                channels: 2,
                bit_rate: None,
            }),
            keyframes_ms: kfs,
            indexing_state: IndexingState::Ready,
        }
    }

    #[test]
    fn delete_middle_splits_segment_and_undo_restores() {
        let mut proj = TimelineProject::new();
        proj.open_clip(sample_clip("a.mp4", 10_000, 1920, "h264", vec![0, 2000, 4000, 6000, 8000]));
        proj.set_marker_a(2_000);
        proj.set_marker_b(5_000);
        proj.delete_selection().unwrap();

        assert_eq!(proj.segments.len(), 2);
        assert_eq!(proj.total_duration_ms(), 7_000);
        assert_eq!(proj.segments[0].source_end_ms, 2_000);
        assert_eq!(proj.segments[1].source_start_ms, 5_000);

        // Map virtual 2500ms -> source 5500ms
        let (_, _, src_ms) = proj.map_virtual_to_source(2_500).unwrap();
        assert_eq!(src_ms, 5_500);

        assert!(proj.undo());
        assert_eq!(proj.total_duration_ms(), 10_000);
        assert_eq!(proj.segments.len(), 1);
    }

    #[test]
    fn append_and_trim_across_two_clips() {
        let mut proj = TimelineProject::new();
        proj.open_clip(sample_clip("a.mp4", 5_000, 1920, "h264", vec![0, 2000]));
        proj.append_clip(sample_clip("b.mp4", 5_000, 1920, "h264", vec![0, 2000]));
        assert_eq!(proj.total_duration_ms(), 10_000);

        proj.set_marker_a(3_000);
        proj.set_marker_b(7_000);
        proj.trim_to_selection().unwrap();

        assert_eq!(proj.total_duration_ms(), 4_000);
        assert_eq!(proj.segments.len(), 2);
        assert_eq!(proj.segments[0].source_start_ms, 3_000);
        assert_eq!(proj.segments[0].source_end_ms, 5_000);
        assert_eq!(proj.segments[1].source_start_ms, 0);
        assert_eq!(proj.segments[1].source_end_ms, 2_000);
    }

    #[test]
    fn compatibility_warns_on_non_keyframe_and_mismatched_append() {
        let mut proj = TimelineProject::new();
        proj.open_clip(sample_clip("a.mp4", 10_000, 1920, "h264", vec![0, 2000, 4000]));
        proj.set_marker_a(1_500);
        proj.set_marker_b(8_000);
        proj.trim_to_selection().unwrap();
        proj.append_clip(sample_clip("b.mp4", 5_000, 1280, "hevc", vec![0]));

        let warnings = proj.check_compatibility(&ExportConfig::default());
        assert!(warnings.iter().any(|w| matches!(w, CompatibilityWarning::NonKeyframeCutStart { .. })));
        assert!(warnings.iter().any(|w| matches!(w, CompatibilityWarning::IncompatibleStreams { .. })));
    }
}
