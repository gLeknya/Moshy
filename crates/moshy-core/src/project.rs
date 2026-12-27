use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MoshyError, Result};

/// Current `.moshy` project schema version.
pub const PROJECT_VERSION: u32 = 1;

/// Target output resolution and frame rate for the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetFormat {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

impl TargetFormat {
    pub const fn new(width: u32, height: u32, fps_num: u32, fps_den: u32) -> Self {
        Self {
            width,
            height,
            fps_num,
            fps_den,
        }
    }

    pub const fn p1080_30() -> Self {
        Self::new(1920, 1080, 30, 1)
    }

    pub const fn p1080_60() -> Self {
        Self::new(1920, 1080, 60, 1)
    }

    pub const fn p720_30() -> Self {
        Self::new(1280, 720, 30, 1)
    }

    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            0.0
        } else {
            self.fps_num as f64 / self.fps_den as f64
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 || !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(MoshyError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        if self.fps_num == 0 || self.fps_den == 0 {
            return Err(MoshyError::InvalidProject(
                "TargetFormat fps_num and fps_den must be > 0".to_string(),
            ));
        }
        Ok(())
    }
}

impl Default for TargetFormat {
    fn default() -> Self {
        Self::p1080_30()
    }
}

/// A video clip placed on the timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoClip {
    pub id: u64,
    pub name: String,
    pub source_path: PathBuf,
    pub proxy_avi_path: Option<PathBuf>,
    pub full_avi_path: Option<PathBuf>,
    pub timeline_start_frame: u64,
    pub source_in_frame: u64,
    pub duration_frames: u64,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    #[serde(default)]
    pub proxy_width: u32,
    #[serde(default)]
    pub proxy_height: u32,
    #[serde(default)]
    pub layer: i32,
    #[serde(default)]
    pub drop_leading_iframe: bool,
    #[serde(default)]
    pub audio_wav_path: Option<PathBuf>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub reversed: bool,
    #[serde(default = "default_clip_speed")]
    pub speed: f32,
    #[serde(default)]
    pub retimed_proxy_avi_path: Option<PathBuf>,
}

fn default_clip_speed() -> f32 {
    1.0
}

impl VideoClip {
    pub fn timeline_end_frame(&self) -> u64 {
        self.timeline_start_frame.saturating_add(self.duration_frames)
    }

    pub fn is_retimed(&self) -> bool {
        self.reversed || (self.speed - 1.0).abs() > 0.01
    }

    pub fn effective_proxy_path(&self) -> Option<&PathBuf> {
        if self.is_retimed() {
            self.retimed_proxy_avi_path
                .as_ref()
                .or(self.proxy_avi_path.as_ref())
        } else {
            self.proxy_avi_path.as_ref()
        }
    }
}

/// Datamosh effect kinds executed non-destructively by `mosh_vm`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MoshEffectKind {
    /// Drops I-VOP frames in the active range so subsequent P-VOPs smear onto previous pixels.
    DropIFrame {
        /// If false, frame 0 of the entire stream is always preserved as an initial reference.
        include_first_in_stream: bool,
        /// If true, replaces a dropped I-VOP with the preceding P-VOP to keep frame count constant.
        preserve_frame_count: bool,
    },
    /// Repeats a P-VOP frame multiple times to create motion vector blooming/melting.
    HoldPFrame {
        /// Offset from the effect's start_frame to pick the P-VOP (falls back to nearest P-VOP).
        source_frame_offset: u64,
        /// Refresh interval in frames (`hold_interval`).
        repeat_count: u32,
    },
    /// Amplifies/perturbs P-VOP motion vectors / macroblocks deterministically.
    MotionVectorBoost {
        gain: f32,
        threshold: u8,
    },
    /// Applies deterministic PRNG byte glitching to VOP payload bytes while preserving headers/start codes.
    ByteGlitch {
        seed: u64,
        intensity: f32,
        preserve_headers: bool,
    },
    /// Transfers P-VOP motion vectors from a donor clip onto the target clip's reference pixels.
    MotionTransfer {
        #[serde(default)]
        donor_clip_id: Option<String>,
        #[serde(default = "default_transfer_intensity")]
        intensity: f32,
    },
}

fn default_transfer_intensity() -> f32 {
    1.0
}

/// A baked single-frame `I-VOP` keyframe overriding `timeline_frame` non-destructively.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BakedIFrame {
    pub id: String,
    pub timeline_frame: u64,
    pub proxy_ivop_path: PathBuf,
    #[serde(default)]
    pub fullres_ivop_path: Option<PathBuf>,
}

/// A non-destructive datamosh effect clip placed on the effect track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoshEffectClip {
    pub id: u64,
    pub name: String,
    pub start_frame: u64,
    pub duration_frames: u64,
    pub enabled: bool,
    #[serde(default)]
    pub layer: i32,
    pub kind: MoshEffectKind,
    #[serde(default)]
    pub fade_in_frames: u64,
    #[serde(default)]
    pub fade_out_frames: u64,
}

impl MoshEffectClip {
    pub fn end_frame(&self) -> u64 {
        self.start_frame.saturating_add(self.duration_frames)
    }

    pub fn contains_frame(&self, frame: u64) -> bool {
        self.enabled && frame >= self.start_frame && frame < self.end_frame()
    }

    /// Clamps `fade_in_frames + fade_out_frames <= duration_frames`.
    pub fn clamp_fades(&mut self) {
        self.fade_in_frames = self.fade_in_frames.min(self.duration_frames);
        self.fade_out_frames = self
            .fade_out_frames
            .min(self.duration_frames.saturating_sub(self.fade_in_frames));
    }

    /// Computes the `[0.0, 1.0]` Fade In / Fade Out envelope weight at `timeline_frame`.
    pub fn envelope_weight(&self, timeline_frame: u64) -> f32 {
        if self.duration_frames == 0
            || timeline_frame < self.start_frame
            || timeline_frame >= self.start_frame + self.duration_frames
        {
            return 0.0;
        }
        let local_f = timeline_frame - self.start_frame;
        let rem_f = (self.duration_frames - 1) - local_f;
        let fade_in_w = if self.fade_in_frames > 0 && local_f < self.fade_in_frames {
            (local_f as f32 + 1.0) / (self.fade_in_frames as f32 + 1.0)
        } else {
            1.0
        };
        let fade_out_w = if self.fade_out_frames > 0 && rem_f < self.fade_out_frames {
            (rem_f as f32 + 1.0) / (self.fade_out_frames as f32 + 1.0)
        } else {
            1.0
        };
        fade_in_w.min(fade_out_w).clamp(0.0, 1.0)
    }
}

/// Per-layer control state persisted in `.moshy` projects.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LayerState {
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub muted: bool, // applies only to media layers (containing at least one VideoClip)
}

/// Root `.moshy` project document (v1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoshyProject {
    pub version: u32,
    pub name: String,
    pub target_format: Option<TargetFormat>,
    pub clips: Vec<VideoClip>,
    pub effects: Vec<MoshEffectClip>,
    #[serde(default)]
    pub baked_frames: Vec<BakedIFrame>,
    #[serde(default)]
    pub layers: std::collections::BTreeMap<i32, LayerState>,
    pub next_id: u64,
}

impl MoshyProject {
    pub fn new(name: impl Into<String>, target_format: Option<TargetFormat>) -> Self {
        Self {
            version: PROJECT_VERSION,
            name: name.into(),
            target_format,
            clips: Vec::new(),
            effects: Vec::new(),
            baked_frames: Vec::new(),
            layers: std::collections::BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn layer_state(&self, layer: i32) -> LayerState {
        self.layers.get(&layer).cloned().unwrap_or_default()
    }

    pub fn is_layer_locked(&self, layer: i32) -> bool {
        self.layers.get(&layer).is_some_and(|s| s.locked)
    }

    pub fn is_layer_hidden(&self, layer: i32) -> bool {
        self.layers.get(&layer).is_some_and(|s| s.hidden)
    }

    pub fn is_layer_muted(&self, layer: i32) -> bool {
        self.layers.get(&layer).is_some_and(|s| s.muted)
    }

    pub fn layer_has_media(&self, layer: i32) -> bool {
        self.clips.iter().any(|c| c.layer == layer)
    }

    pub fn effective_target_format(&self) -> TargetFormat {
        self.target_format.unwrap_or_default()
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub fn add_clip(&mut self, mut clip: VideoClip) -> u64 {
        if clip.id == 0 {
            clip.id = self.alloc_id();
        } else if clip.id >= self.next_id {
            self.next_id = clip.id.saturating_add(1);
        }
        if self.target_format.is_none()
            && clip.width > 0
            && clip.height > 0
            && clip.fps_num > 0
            && clip.fps_den > 0
        {
            self.target_format = Some(TargetFormat::new(
                clip.width,
                clip.height,
                clip.fps_num,
                clip.fps_den,
            ));
        }
        let id = clip.id;
        self.clips.push(clip);
        id
    }

    pub fn remove_clip(&mut self, id: u64) -> Option<VideoClip> {
        let idx = self.clips.iter().position(|c| c.id == id)?;
        let removed = self.clips.remove(idx);
        if self.clips.is_empty() {
            self.target_format = None;
        }
        Some(removed)
    }

    pub fn add_effect(&mut self, mut effect: MoshEffectClip) -> u64 {
        if effect.id == 0 {
            effect.id = self.alloc_id();
        } else if effect.id >= self.next_id {
            self.next_id = effect.id.saturating_add(1);
        }
        let id = effect.id;
        self.effects.push(effect);
        id
    }

    pub fn remove_effect(&mut self, id: u64) -> Option<MoshEffectClip> {
        let idx = self.effects.iter().position(|e| e.id == id)?;
        Some(self.effects.remove(idx))
    }

    pub fn total_duration_frames(&self) -> u64 {
        let clip_end = self
            .clips
            .iter()
            .map(VideoClip::timeline_end_frame)
            .max()
            .unwrap_or(0);
        let effect_end = self
            .effects
            .iter()
            .map(MoshEffectClip::end_frame)
            .max()
            .unwrap_or(0);
        clip_end.max(effect_end)
    }

    /// Computes dynamic `[start, end)` bounds across all clips and effects, or `None` if empty.
    pub fn timeline_bounds(&self) -> Option<(i64, i64)> {
        let mut intervals: Vec<(i64, i64)> = Vec::with_capacity(self.clips.len() + self.effects.len());
        for c in &self.clips {
            intervals.push((c.timeline_start_frame as i64, c.timeline_end_frame() as i64));
        }
        for e in &self.effects {
            intervals.push((e.start_frame as i64, e.end_frame() as i64));
        }
        compute_timeline_bounds(&intervals)
    }

    pub fn effects_at_frame(&self, frame: u64) -> Vec<&MoshEffectClip> {
        self.effects
            .iter()
            .filter(|e| e.contains_frame(frame))
            .collect()
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != PROJECT_VERSION {
            return Err(MoshyError::UnsupportedVersion(self.version));
        }
        if let Some(tf) = self.target_format {
            tf.validate()?;
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let json = fs::read_to_string(path)?;
        let project: Self = serde_json::from_str(&json)?;
        project.validate()?;
        Ok(project)
    }
}

/// Computes `[min_start, max_end)` over a slice of frame intervals, returning `None` if empty.
pub fn compute_timeline_bounds(intervals: &[(i64, i64)]) -> Option<(i64, i64)> {
    let &(first_s, first_e) = intervals.first()?;
    let mut min_s = first_s;
    let mut max_e = first_e;
    for &(s, e) in &intervals[1..] {
        min_s = min_s.min(s);
        max_e = max_e.max(e);
    }
    Some((min_s, max_e))
}

/// Generic bounded Undo/Redo stack for project snapshots.
#[derive(Debug, Clone)]
pub struct UndoStack<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    max_history: usize,
}

impl<T> UndoStack<T> {
    pub fn new(max_history: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            max_history: max_history.max(1),
        }
    }

    pub fn push(&mut self, previous_state: T) {
        if self.undo.len() >= self.max_history {
            self.undo.remove(0);
        }
        self.undo.push(previous_state);
        self.redo.clear();
    }

    pub fn undo(&mut self, current_state: T) -> Option<T> {
        let prev = self.undo.pop()?;
        self.redo.push(current_state);
        Some(prev)
    }

    pub fn redo(&mut self, current_state: T) -> Option<T> {
        let next = self.redo.pop()?;
        self.undo.push(current_state);
        Some(next)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_save_load_roundtrip_and_version_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.moshy");

        let mut project = MoshyProject::new("Test Mosh", None);
        assert!(project.target_format.is_none());
        project.add_clip(VideoClip {
            id: 0,
            name: "clip1".into(),
            source_path: PathBuf::from("input.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 90,
            width: 640,
            height: 350,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 352,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        assert_eq!(
            project.target_format,
            Some(TargetFormat::new(640, 350, 30, 1))
        );
        project.add_effect(MoshEffectClip {
            id: 0,
            name: "drop_i".into(),
            start_frame: 30,
            duration_frames: 30,
            enabled: true,
            layer: 1,
            kind: MoshEffectKind::DropIFrame {
                include_first_in_stream: false,
                preserve_frame_count: true,
            },
            fade_in_frames: 0,
            fade_out_frames: 0,
        });

        project.save(&path).unwrap();
        let loaded = MoshyProject::load(&path).unwrap();
        assert_eq!(project, loaded);
        assert_eq!(loaded.total_duration_frames(), 90);
        assert_eq!(loaded.effects_at_frame(45).len(), 1);
        assert_eq!(loaded.effects_at_frame(10).len(), 0);

        // Bad version check
        let mut bad = loaded.clone();
        bad.version = 99;
        let bad_path = dir.path().join("bad.moshy");
        fs::write(&bad_path, serde_json::to_string(&bad).unwrap()).unwrap();
        let err = MoshyProject::load(&bad_path).unwrap_err();
        assert!(matches!(err, MoshyError::UnsupportedVersion(99)));
    }

    #[test]
    fn undo_redo_stack_works_and_clears_redo_on_new_edit() {
        let mut stack = UndoStack::new(2);
        let mut current = MoshyProject::new("v0", Some(TargetFormat::p720_30()));

        stack.push(current.clone());
        current.name = "v1".into();

        stack.push(current.clone());
        current.name = "v2".into();

        stack.push(current.clone());
        current.name = "v3".into();

        // max_history = 2, so v0 was evicted
        assert_eq!(stack.undo_len(), 2);
        current = stack.undo(current).unwrap();
        assert_eq!(current.name, "v2");
        assert!(stack.can_redo());

        current = stack.redo(current).unwrap();
        assert_eq!(current.name, "v3");
        assert!(!stack.can_redo());

        // Undo then push new edit -> redo cleared
        current = stack.undo(current).unwrap();
        assert_eq!(current.name, "v2");
        stack.push(current.clone());
        current.name = "v2_branch".into();
        assert!(!stack.can_redo());
    }

    #[test]
    fn legacy_project_without_layers_deserializes_with_defaults() {
        let json = r#"{
            "version": 1,
            "name": "Legacy",
            "target_format": { "width": 1280, "height": 720, "fps_num": 30, "fps_den": 1 },
            "clips": [],
            "effects": [],
            "next_id": 1
        }"#;
        let mut proj: MoshyProject = serde_json::from_str(json).unwrap();
        assert!(proj.layers.is_empty());
        assert_eq!(proj.layer_state(0), LayerState::default());
        assert!(!proj.is_layer_locked(0));
        assert!(!proj.is_layer_hidden(0));
        assert!(!proj.is_layer_muted(0));
        assert!(!proj.layer_has_media(0));

        proj.add_clip(VideoClip {
            id: 0,
            name: "c".into(),
            source_path: PathBuf::from("c.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 10,
            width: 1280,
            height: 720,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: 2,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        assert!(proj.layer_has_media(2));
        assert!(!proj.layer_has_media(0));
    }

    #[test]
    fn timeline_bounds_handles_empty_shifted_and_negative_ranges() {
        assert_eq!(compute_timeline_bounds(&[]), None);
        assert_eq!(compute_timeline_bounds(&[(50, 120)]), Some((50, 120)));
        assert_eq!(compute_timeline_bounds(&[(-30, 40)]), Some((-30, 40)));
        assert_eq!(
            compute_timeline_bounds(&[(50, 120), (-30, 40), (10, 200)]),
            Some((-30, 200))
        );

        let mut proj = MoshyProject::new("bounds", Some(TargetFormat::p720_30()));
        assert_eq!(proj.timeline_bounds(), None);
        proj.add_clip(VideoClip {
            id: 0,
            name: "shifted".into(),
            source_path: PathBuf::from("s.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 50,
            source_in_frame: 0,
            duration_frames: 70,
            width: 1280,
            height: 720,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        assert_eq!(proj.timeline_bounds(), Some((50, 120)));
    }

    #[test]
    fn remove_last_clip_resets_target_format_and_undo_restores_it() {
        let mut proj = MoshyProject::new("reset_fmt", None);
        let mut undo = UndoStack::new(10);
        assert_eq!(proj.target_format, None);

        let c1 = proj.add_clip(VideoClip {
            id: 0,
            name: "first.mp4".into(),
            source_path: PathBuf::from("first.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 30,
            width: 1920,
            height: 1080,
            fps_num: 60,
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
        assert_eq!(proj.target_format, Some(TargetFormat::p1080_60()));

        let c2 = proj.add_clip(VideoClip {
            id: 0,
            name: "second.mp4".into(),
            source_path: PathBuf::from("second.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 30,
            source_in_frame: 0,
            duration_frames: 30,
            width: 1280,
            height: 720,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        // Deleting one of two clips keeps target_format locked
        proj.remove_clip(c1);
        assert_eq!(proj.target_format, Some(TargetFormat::p1080_60()));

        // Deleting the last clip resets target_format to None
        undo.push(proj.clone());
        proj.remove_clip(c2);
        assert!(proj.clips.is_empty());
        assert_eq!(proj.target_format, None);

        // Undo restores both the clip and previous target_format
        let restored = undo.undo(proj.clone()).expect("undo snapshot");
        assert_eq!(restored.clips.len(), 1);
        assert_eq!(restored.target_format, Some(TargetFormat::p1080_60()));

        // Removing again and adding a new clip adopts the new clip's format
        proj.add_clip(VideoClip {
            id: 0,
            name: "third.mp4".into(),
            source_path: PathBuf::from("third.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 24,
            width: 1280,
            height: 720,
            fps_num: 24,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        assert_eq!(proj.target_format, Some(TargetFormat::new(1280, 720, 24, 1)));
    }
}
