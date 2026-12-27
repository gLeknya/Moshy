use moshy_core::project::{MoshEffectClip, MoshEffectKind, MoshyProject, VideoClip};

use crate::canvas::Camera2D;

/// World-space height per layer (matches `Camera2D` 64-unit horizontal grid).
pub const LAYER_HEIGHT: f32 = 64.0;
#[allow(dead_code)]
pub const VIDEO_TRACK_Y: f32 = 0.0;
pub const VIDEO_TRACK_H: f32 = LAYER_HEIGHT;
#[allow(dead_code)]
pub const FX_TRACK_Y: f32 = LAYER_HEIGHT;
pub const FX_TRACK_H: f32 = LAYER_HEIGHT;

/// Snaps `candidate` to the nearest target in `targets` within a 10px screen threshold.
pub fn snap_frame(candidate: u64, targets: &[u64], px_per_frame: f32) -> (u64, Option<u64>) {
    let threshold = (10.0 / px_per_frame.max(0.01)).ceil() as u64;
    let mut best: Option<(u64, u64)> = None;
    for &t in targets {
        let dist = candidate.abs_diff(t);
        if dist <= threshold && best.is_none_or(|(_, bd)| dist < bd) {
            best = Some((t, dist));
        }
    }
    match best {
        Some((t, _)) => (t, Some(t)),
        None => (candidate, None),
    }
}

/// Collects snap target frames strictly from the `start` and `end` edges of all OTHER
/// timeline elements (`VideoClip`s and `MoshEffectClip`s). Never includes `0`, playhead,
/// or invisible layer dividers.
pub fn collect_snap_targets(
    project: &MoshyProject,
    self_id: u64,
    self_kind: TimelineBlockKind,
) -> Vec<u64> {
    let mut targets = Vec::with_capacity((project.clips.len() + project.effects.len()) * 2);
    for c in &project.clips {
        if self_kind == TimelineBlockKind::Video && c.id == self_id {
            continue;
        }
        targets.push(c.timeline_start_frame);
        targets.push(c.timeline_end_frame());
    }
    for e in &project.effects {
        if self_kind == TimelineBlockKind::Effect && e.id == self_id {
            continue;
        }
        targets.push(e.start_frame);
        targets.push(e.end_frame());
    }
    targets
}

/// Clamps a moved interval `[desired_start, desired_start + duration)` so it never overlaps `others`.
pub fn clamp_move_non_overlapping(
    desired_start: u64,
    duration: u64,
    others: &[(u64, u64)],
) -> u64 {
    let mut start = desired_start;
    let end = start.saturating_add(duration);
    for &(os, oe) in others {
        if start < oe && end > os {
            let push_left = os.saturating_sub(duration);
            let push_right = oe;
            if start.abs_diff(push_left) <= start.abs_diff(push_right) && os >= duration {
                start = push_left;
            } else {
                start = push_right;
            }
        }
    }
    start
}

/// Clamps a left-trim `[desired_start, orig_end)` so it never overlaps `others`.
pub fn clamp_trim_left_non_overlapping(
    desired_start: u64,
    orig_end: u64,
    others: &[(u64, u64)],
) -> (u64, u64) {
    let mut start = desired_start.min(orig_end.saturating_sub(1));
    for &(os, oe) in others {
        if oe <= orig_end && start < oe && orig_end > os {
            start = start.max(oe);
        }
    }
    let dur = orig_end.saturating_sub(start).max(1);
    (start, dur)
}

/// Clamps a right-trim `[start, start + desired_dur)` so it never overlaps `others`.
pub fn clamp_trim_right_non_overlapping(
    start: u64,
    desired_dur: u64,
    others: &[(u64, u64)],
) -> u64 {
    let mut max_end = start.saturating_add(desired_dur.max(1));
    for &(os, _oe) in others {
        if os > start && max_end > os {
            max_end = os;
        }
    }
    max_end.saturating_sub(start).max(1)
}

/// Kind of block on the 2D timeline canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineBlockKind {
    Video,
    Effect,
}

/// Which part of a block was hit by a pointer click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitPart {
    Body,
    TrimLeft,
    TrimRight,
    FadeIn,
    FadeOut,
}

/// Screen-space projected rectangle for a `VideoClip` or `MoshEffectClip`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedBlock {
    pub id: u64,
    pub kind: TimelineBlockKind,
    pub layer: i32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub label: String,
    pub sublabel: String,
    pub enabled: bool,
    pub locked: bool,
    pub selected: bool,
    pub effect_type: String,
    pub fade_in_px: f32,
    pub fade_out_px: f32,
    pub retime_badge: String,
}

/// Screen-space descriptor for a single dynamic timeline layer row (shared between grid and Track Headers).
#[derive(Debug, Clone, PartialEq)]
pub struct LayerRow {
    pub layer: i32,
    pub y: f32,
    pub height: f32,
    pub label: String,
    pub is_occupied: bool,
    pub is_drag_target: bool,
    pub has_media: bool,
    pub is_selected: bool,
    pub locked: bool,
    pub hidden: bool,
    pub muted: bool,
}

pub fn project_range(
    start_frame: u64,
    duration_frames: u64,
    track_y: f32,
    track_h: f32,
    camera: &Camera2D,
) -> (f32, f32, f32, f32) {
    let (x, y) = camera.world_to_screen(start_frame as f32, track_y);
    let w = (duration_frames as f32 * camera.zoom_x).max(6.0);
    let h = (track_h * camera.zoom_y).max(16.0);
    (x, y, w, h)
}

pub fn effect_type_label(kind: &MoshEffectKind) -> &'static str {
    match kind {
        MoshEffectKind::DropIFrame { .. } => "Drop I-Frame",
        MoshEffectKind::HoldPFrame { .. } => "Hold P-Frame",
        MoshEffectKind::MotionVectorBoost { .. } => "MV Boost",
        MoshEffectKind::ByteGlitch { .. } => "Byte Glitch",
        MoshEffectKind::MotionTransfer { .. } => "Motion Transfer",
    }
}

pub fn other_video_intervals_on_layer(
    clips: &[VideoClip],
    self_id: u64,
    layer: i32,
) -> Vec<(u64, u64)> {
    clips
        .iter()
        .filter(|c| c.id != self_id && c.layer == layer)
        .map(|c| (c.timeline_start_frame, c.timeline_end_frame()))
        .collect()
}

pub fn other_fx_intervals_on_layer(
    effects: &[MoshEffectClip],
    self_id: u64,
    layer: i32,
) -> Vec<(u64, u64)> {
    effects
        .iter()
        .filter(|e| e.id != self_id && e.layer == layer)
        .map(|e| (e.start_frame, e.end_frame()))
        .collect()
}

/// Computes the target `layer: i32` continuously from pointer screen Y and camera state.
pub fn target_layer_for_screen_y(pointer_y: f32, camera: &Camera2D) -> i32 {
    let layer_height = (LAYER_HEIGHT * camera.zoom_y).max(1.0);
    ((pointer_y - camera.offset_y) / layer_height).floor() as i32
}

/// Resolves the nearest unlocked layer when dragging toward `desired_layer`.
/// If `desired_layer` is unlocked, returns it directly.
pub fn resolve_unlocked_target_layer(
    project: &MoshyProject,
    desired_layer: i32,
    orig_layer: i32,
) -> i32 {
    if !project.is_layer_locked(desired_layer) {
        return desired_layer;
    }
    for dist in 1..=64 {
        let candidates = if orig_layer < desired_layer {
            [desired_layer - dist, desired_layer + dist]
        } else {
            [desired_layer + dist, desired_layer - dist]
        };
        for c in candidates {
            if !project.is_layer_locked(c) {
                return c;
            }
        }
    }
    orig_layer
}

/// Builds strictly factual screen-space layer rows matching only occupied layers
/// (and following the active dragged block's exact screen Y in real time).
/// No empty or viewport-padding rows are generated.
pub fn compute_layer_rows(
    project: &MoshyProject,
    camera: &Camera2D,
    drag_preview: Option<(i32, f32)>,
    selected_layer: Option<i32>,
) -> Vec<LayerRow> {
    use std::collections::BTreeSet;

    let mut occupied: BTreeSet<i32> = BTreeSet::new();
    for clip in &project.clips {
        occupied.insert(clip.layer);
    }
    for fx in &project.effects {
        occupied.insert(fx.layer);
    }

    if let Some((drag_layer, _)) = drag_preview {
        occupied.insert(drag_layer);
    }

    if occupied.is_empty() {
        return Vec::new();
    }

    let height = (LAYER_HEIGHT * camera.zoom_y).max(16.0);
    let mut rows = Vec::with_capacity(occupied.len());
    for layer in occupied {
        let is_drag_target = drag_preview.is_some_and(|(dl, _)| dl == layer);
        let y = if let Some((dl, drag_y)) = drag_preview {
            if dl == layer {
                drag_y
            } else {
                camera.world_to_screen(0.0, (layer as f32) * LAYER_HEIGHT).1
            }
        } else {
            camera.world_to_screen(0.0, (layer as f32) * LAYER_HEIGHT).1
        };
        let state = project.layer_state(layer);
        let has_media = project.layer_has_media(layer);
        let is_selected = selected_layer == Some(layer) || is_drag_target;
        rows.push(LayerRow {
            layer,
            y,
            height,
            label: String::new(),
            is_occupied: true,
            is_drag_target,
            has_media,
            is_selected,
            locked: state.locked,
            hidden: state.hidden,
            muted: state.muted,
        });
    }
    rows
}

pub fn project_video_clip(
    clip: &VideoClip,
    camera: &Camera2D,
    selected_item: Option<(u64, TimelineBlockKind)>,
    layer_hidden: bool,
    layer_locked: bool,
) -> ProjectedBlock {
    let track_y = (clip.layer as f32) * LAYER_HEIGHT;
    let (x, y, w, h) = project_range(
        clip.timeline_start_frame,
        clip.duration_frames,
        track_y,
        VIDEO_TRACK_H,
        camera,
    );
    let retime_badge = match (clip.reversed, (clip.speed - 1.0).abs() > 0.01) {
        (true, true) => format!("REV • {:.2}x", clip.speed),
        (true, false) => "REV".to_string(),
        (false, true) => format!("{:.2}x", clip.speed),
        (false, false) => String::new(),
    };
    ProjectedBlock {
        id: clip.id,
        kind: TimelineBlockKind::Video,
        layer: clip.layer,
        x,
        y,
        w,
        h,
        label: clip.name.clone(),
        sublabel: format!("{}f • {}×{}", clip.duration_frames, clip.width, clip.height),
        enabled: !clip.hidden && !layer_hidden,
        locked: layer_locked,
        selected: selected_item == Some((clip.id, TimelineBlockKind::Video)),
        effect_type: "video".to_string(),
        fade_in_px: 0.0,
        fade_out_px: 0.0,
        retime_badge,
    }
}

pub fn project_effect_clip(
    fx: &MoshEffectClip,
    camera: &Camera2D,
    selected_item: Option<(u64, TimelineBlockKind)>,
    layer_hidden: bool,
    layer_locked: bool,
) -> ProjectedBlock {
    let track_y = (fx.layer as f32) * LAYER_HEIGHT;
    let (x, y, w, h) = project_range(
        fx.start_frame,
        fx.duration_frames,
        track_y,
        FX_TRACK_H,
        camera,
    );
    let fade_in_px = (fx.fade_in_frames as f32 * camera.zoom_x).clamp(0.0, w);
    let fade_out_px = (fx.fade_out_frames as f32 * camera.zoom_x).clamp(0.0, (w - fade_in_px).max(0.0));
    ProjectedBlock {
        id: fx.id,
        kind: TimelineBlockKind::Effect,
        layer: fx.layer,
        x,
        y,
        w,
        h,
        label: fx.name.clone(),
        sublabel: format!("{} • {}f", effect_type_label(&fx.kind), fx.duration_frames),
        enabled: fx.enabled && !layer_hidden,
        locked: layer_locked,
        selected: selected_item == Some((fx.id, TimelineBlockKind::Effect)),
        effect_type: effect_type_label(&fx.kind).to_string(),
        fade_in_px,
        fade_out_px,
        retime_badge: String::new(),
    }
}

pub fn project_all_blocks(
    project: &MoshyProject,
    camera: &Camera2D,
    selected_item: Option<(u64, TimelineBlockKind)>,
) -> (Vec<ProjectedBlock>, Vec<ProjectedBlock>) {
    let videos = project
        .clips
        .iter()
        .map(|c| {
            project_video_clip(
                c,
                camera,
                selected_item,
                project.is_layer_hidden(c.layer),
                project.is_layer_locked(c.layer),
            )
        })
        .collect();
    let effects = project
        .effects
        .iter()
        .map(|e| {
            project_effect_clip(
                e,
                camera,
                selected_item,
                project.is_layer_hidden(e.layer),
                project.is_layer_locked(e.layer),
            )
        })
        .collect();
    (videos, effects)
}

/// Performs hit-testing on projected timeline blocks, distinguishing fade handles, trim edges, and body.
pub fn hit_test_blocks(
    blocks: &[ProjectedBlock],
    sx: f32,
    sy: f32,
    trim_edge_px: f32,
) -> Option<(u64, TimelineBlockKind, HitPart)> {
    for b in blocks.iter().rev() {
        if sx >= b.x && sx <= b.x + b.w && sy >= b.y && sy <= b.y + b.h {
            if b.kind == TimelineBlockKind::Effect && b.w >= 20.0 && sy <= b.y + 12.0 {
                let in_hx = (b.x + b.fade_in_px).clamp(b.x + 4.0, b.x + b.w - 4.0);
                let out_hx = (b.x + b.w - b.fade_out_px).clamp(b.x + 4.0, b.x + b.w - 4.0);
                if (sx - in_hx).abs() <= 7.0 {
                    return Some((b.id, b.kind, HitPart::FadeIn));
                }
                if (sx - out_hx).abs() <= 7.0 {
                    return Some((b.id, b.kind, HitPart::FadeOut));
                }
            }
            let part = if b.w >= trim_edge_px * 3.0 {
                if sx - b.x <= trim_edge_px {
                    HitPart::TrimLeft
                } else if (b.x + b.w) - sx <= trim_edge_px {
                    HitPart::TrimRight
                } else {
                    HitPart::Body
                }
            } else {
                HitPart::Body
            };
            return Some((b.id, b.kind, part));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use moshy_core::project::TargetFormat;
    use std::path::PathBuf;

    #[test]
    fn projects_video_and_fx_blocks_and_hit_tests_edges() {
        let cam = Camera2D {
            offset_x: 100.0,
            offset_y: 200.0,
            zoom_x: 10.0,
            zoom_y: 1.0,
        };
        let mut proj = MoshyProject::new("test", Some(TargetFormat::p1080_30()));
        let cid = proj.add_clip(VideoClip {
            id: 0,
            name: "clip.mp4".into(),
            source_path: PathBuf::from("clip.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 10,
            source_in_frame: 0,
            duration_frames: 30,
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 960,
            proxy_height: 544,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        let fid = proj.add_effect(MoshEffectClip {
            id: 0,
            name: "Drop I".into(),
            start_frame: 15,
            duration_frames: 20,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::DropIFrame {
                include_first_in_stream: false,
                preserve_frame_count: true,
            },
        });

        let (videos, effects) =
            project_all_blocks(&proj, &cam, Some((cid, TimelineBlockKind::Video)));

        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].x, 200.0); // 10 * 10 + 100
        assert_eq!(videos[0].w, 300.0); // 30 * 10
        assert!(videos[0].selected);

        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].x, 250.0); // 15 * 10 + 100
        assert_eq!(effects[0].w, 200.0); // 20 * 10
        assert!(!effects[0].selected);

        // Hit test left trim edge of video clip
        assert_eq!(
            hit_test_blocks(&videos, 203.0, videos[0].y + 10.0, 8.0),
            Some((cid, TimelineBlockKind::Video, HitPart::TrimLeft))
        );
        // Hit test body of video clip
        assert_eq!(
            hit_test_blocks(&videos, 350.0, videos[0].y + 10.0, 8.0),
            Some((cid, TimelineBlockKind::Video, HitPart::Body))
        );
        // Hit test FadeIn / FadeOut corner handles of FX block
        assert_eq!(
            hit_test_blocks(&effects, 254.0, effects[0].y + 6.0, 8.0),
            Some((fid, TimelineBlockKind::Effect, HitPart::FadeIn))
        );
        assert_eq!(
            hit_test_blocks(&effects, 446.0, effects[0].y + 6.0, 8.0),
            Some((fid, TimelineBlockKind::Effect, HitPart::FadeOut))
        );
        // Hit test right trim edge of FX block (below top fade handle)
        assert_eq!(
            hit_test_blocks(&effects, 446.0, effects[0].y + 24.0, 8.0),
            Some((fid, TimelineBlockKind::Effect, HitPart::TrimRight))
        );
        // Miss outside
        assert_eq!(hit_test_blocks(&videos, 50.0, 50.0, 8.0), None);
    }

    #[test]
    fn snapping_and_collision_prevention_work() {
        let targets = [0u64, 30, 90];
        // At 10 px/frame, 10px threshold = 1 frame
        assert_eq!(snap_frame(29, &targets, 10.0), (30, Some(30)));
        assert_eq!(snap_frame(25, &targets, 10.0), (25, None));

        // Non-overlapping move: existing clip at [30, 60)
        let others = [(30u64, 60u64)];
        assert_eq!(clamp_move_non_overlapping(20, 20, &others), 10);
        assert_eq!(clamp_move_non_overlapping(45, 20, &others), 60);

        // Non-overlapping right trim: existing clip at [60, 90)
        assert_eq!(clamp_trim_right_non_overlapping(30, 40, &[(60, 90)]), 30);

        // Non-overlapping left trim: existing clip at [0, 30)
        assert_eq!(
            clamp_trim_left_non_overlapping(20, 60, &[(0, 30)]),
            (30, 30)
        );

        // Multi-FX layering: FX on the same layer collide, FX on different layers can overlap
        let fx1 = MoshEffectClip {
            id: 1,
            name: "fx1".into(),
            start_frame: 10,
            duration_frames: 20,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::ByteGlitch {
                seed: 1,
                intensity: 0.2,
                preserve_headers: true,
            },
        };
        let fx2 = MoshEffectClip {
            id: 2,
            name: "fx2".into(),
            start_frame: 15,
            duration_frames: 20,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 2,
            kind: MoshEffectKind::MotionTransfer {
                donor_clip_id: None,
                intensity: 1.0,
            },
        };
        let all_fx = vec![fx1, fx2];
        assert_eq!(other_fx_intervals_on_layer(&all_fx, 1, 2).len(), 1);
        assert_eq!(other_fx_intervals_on_layer(&all_fx, 2, 2).len(), 0);
        // Moving fx3 on layer 2 can overlap fx1 on layer 1:
        let others_l2 = other_fx_intervals_on_layer(&all_fx, 99, 1);
        assert_eq!(clamp_move_non_overlapping(12, 10, &others_l2), 0);
        let others_l3 = other_fx_intervals_on_layer(&all_fx, 99, 3);
        assert_eq!(clamp_move_non_overlapping(12, 10, &others_l3), 12);
    }

    #[test]
    fn dynamic_layer_rows_has_media_and_locked_resolution() {
        use moshy_core::project::LayerState;

        let cam = Camera2D {
            offset_x: 160.0,
            offset_y: 200.0,
            zoom_x: 10.0,
            zoom_y: 1.0,
        };
        let mut proj = MoshyProject::new("dyn", Some(TargetFormat::p1080_30()));

        // Empty project -> strictly 0 rows (no layer=0 fallback, no padding rows)
        assert!(compute_layer_rows(&proj, &cam, None, None).is_empty());

        let cid = proj.add_clip(VideoClip {
            id: 0,
            name: "v0".into(),
            source_path: PathBuf::from("v0.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 20,
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 960,
            proxy_height: 544,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });

        // 1 clip on timeline -> strictly 1 row matching the clip's exact bounds
        let one_row = compute_layer_rows(&proj, &cam, None, Some(0));
        assert_eq!(one_row.len(), 1);
        assert_eq!(one_row[0].layer, 0);
        assert_eq!(one_row[0].y, 200.0);
        assert_eq!(one_row[0].height, 64.0);
        assert!(one_row[0].is_occupied && one_row[0].has_media && one_row[0].is_selected);

        // Add FX on layer 1 -> strictly 2 rows (FX-only has_media == false)
        proj.add_effect(MoshEffectClip {
            id: 0,
            name: "fx1".into(),
            start_frame: 0,
            duration_frames: 20,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::ByteGlitch {
                seed: 1,
                intensity: 0.2,
                preserve_headers: true,
            },
        });
        let two_rows = compute_layer_rows(&proj, &cam, None, Some(0));
        assert_eq!(two_rows.len(), 2);
        assert!(two_rows[0].has_media);
        assert!(!two_rows[1].has_media);

        // Simulate dragging the only clip off layer 0 to free height y=417.0 (layer 3)
        proj.clips.iter_mut().find(|c| c.id == cid).unwrap().layer = 3;
        let drag_rows = compute_layer_rows(&proj, &cam, Some((3, 417.0)), Some(3));
        assert_eq!(drag_rows.len(), 2); // layer 1 (FX) + layer 3 (moving clip); vacated layer 0 is gone!
        assert!(drag_rows.iter().all(|r| r.layer != 0));
        let row_3 = drag_rows.iter().find(|r| r.layer == 3).unwrap();
        assert!(row_3.is_occupied && row_3.is_drag_target && row_3.has_media);
        assert_eq!(row_3.y, 417.0);
        assert_eq!(row_3.height, 64.0);

        // Continuous target layer calculation (including negative and positive)
        assert_eq!(target_layer_for_screen_y(200.0 + 3.5 * 64.0, &cam), 3);
        assert_eq!(target_layer_for_screen_y(200.0 - 0.5 * 64.0, &cam), -1);

        // Locked layer resolution skips locked layers
        proj.layers.insert(
            2,
            LayerState {
                locked: true,
                hidden: false,
                muted: false,
            },
        );
        assert_eq!(resolve_unlocked_target_layer(&proj, 2, 0), 1);
        assert_eq!(resolve_unlocked_target_layer(&proj, 2, 4), 3);
        assert_eq!(resolve_unlocked_target_layer(&proj, 3, 0), 3);
    }

    #[test]
    fn collect_snap_targets_strictly_uses_other_elements() {
        let mut proj = MoshyProject::new("snap", Some(TargetFormat::p1080_30()));
        let c1 = proj.add_clip(VideoClip {
            id: 0,
            name: "c1".into(),
            source_path: PathBuf::from("c1.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 20,
            source_in_frame: 0,
            duration_frames: 40,
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 960,
            proxy_height: 544,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });

        // 1 element -> ZERO snap targets (does not snap to frame 0 or invisible dividers)
        let solo_targets = collect_snap_targets(&proj, c1, TimelineBlockKind::Video);
        assert!(solo_targets.is_empty());
        assert_eq!(snap_frame(1, &solo_targets, 10.0), (1, None));

        // 2 elements -> snaps strictly to other element's start/end (100, 150)
        let _c2 = proj.add_clip(VideoClip {
            id: 0,
            name: "c2".into(),
            source_path: PathBuf::from("c2.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 100,
            source_in_frame: 0,
            duration_frames: 50,
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 960,
            proxy_height: 544,
            layer: 1,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        let targets = collect_snap_targets(&proj, c1, TimelineBlockKind::Video);
        assert_eq!(targets, vec![100, 150]);
        assert_eq!(snap_frame(1, &targets, 10.0), (1, None));
        assert_eq!(snap_frame(99, &targets, 10.0), (100, Some(100)));
        assert_eq!(snap_frame(151, &targets, 10.0), (150, Some(150)));
    }
}
