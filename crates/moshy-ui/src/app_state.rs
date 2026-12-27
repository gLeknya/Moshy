use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use moshy_core::audio::AudioEngine;
use moshy_core::cache::BufferPool;
use moshy_core::decoder::{
    decode_single_frame_m4v, encode_yuv420p_to_ivop, export_mp4_with_audio,
    generate_black_frame_packets, prerender_raw_yuv_cancellable, scale_yuv420p_to_ivop,
};
use moshy_core::media::{
    extract_audio_wav, is_large_media_import, probe_media, proxy_dimensions,
    proxy_dimensions_for_quality, transcode_retimed_to_avi, transcode_to_avi,
    transcode_to_avi_with_progress, PreviewQuality, TranscodeProfile,
};
use moshy_core::mosh_vm::{
    compile_project_for_export, compile_project_with_black, BlackFramePackets, CompiledM4v,
    FrameBadge,
};
use moshy_core::mpeg4::{parse_avi_mpeg4, Mpeg4Stream};
use moshy_core::perf::query_available_system_ram_mb;
use moshy_core::process::{
    detect_h264_encoder, ensure_app_dirs, ensure_app_dirs_at, resolve_ffmpeg_bin,
    resolve_ffprobe_bin, set_ffmpeg_override, set_ffprobe_override, AppDirs, HardwareEncoder,
};
use moshy_core::project::{
    BakedIFrame, MoshEffectClip, MoshEffectKind, MoshyProject, TargetFormat, UndoStack, VideoClip,
};
use moshy_core::worker::{MoshWorker, WorkerEvent};
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::canvas::Camera2D;
use crate::clipboard_win::read_clipboard_video_files;
use crate::playback::{format_timecode, PlaybackController};
use crate::recent_projects::RecentProjectsStore;
use crate::settings::{
    calculate_dir_size_bytes, clear_dir_contents, format_size_mb, AppSettings, ExportDirMode,
    PreferredEncoder, StartupBehavior, UiLanguage,
};
use crate::timeline_items::{
    clamp_move_non_overlapping, clamp_trim_left_non_overlapping,
    clamp_trim_right_non_overlapping, collect_snap_targets, compute_layer_rows, hit_test_blocks,
    other_fx_intervals_on_layer, other_video_intervals_on_layer, project_all_blocks,
    resolve_unlocked_target_layer, snap_frame, target_layer_for_screen_y, HitPart, ProjectedBlock,
    TimelineBlockKind, LAYER_HEIGHT,
};
use crate::updater::{
    check_github_update, open_folder_in_explorer, open_url_in_browser, UpdateCheckResult,
    GITHUB_REPO_URL,
};
use crate::{GridLineItem, LayerRowItem, MainWindow, RecentProjectItem, TimelineBlockItem};

const TOPBAR_HEIGHT: f32 = 0.0;
const TRIM_EDGE_PX: f32 = 6.0;
#[allow(dead_code)]
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(45);

#[derive(Debug, Clone)]
pub enum BackgroundJobEvent {
    PrerenderDone {
        generation: u64,
        ok: bool,
        yuv_path: Option<PathBuf>,
        message: String,
    },
    ImportProgress {
        progress: f32,
        label: String,
        is_large_file: bool,
    },
    ImportClipReady {
        clip: Box<VideoClip>,
        stream: Mpeg4Stream,
        drop_frame: Option<u64>,
        drop_layer: Option<i32>,
    },
    ImportDone {
        imported_count: usize,
        error: Option<String>,
    },
    ExportDone { message: String },
    UpdateCheckDone {
        result: UpdateCheckResult,
        silent: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ActiveDrag {
    pub id: u64,
    pub kind: TimelineBlockKind,
    pub part: HitPart,
    pub start_screen_x: f32,
    pub start_screen_y: f32,
    pub orig_start: u64,
    pub orig_duration: u64,
    pub orig_source_in: u64,
    pub orig_fade_in: u64,
    pub orig_fade_out: u64,
    pub orig_layer: i32,
    pub orig_world_y: f32,
    pub preview_layer: Option<i32>,
    pub preview_world_y: Option<f32>,
    pub undo_pushed: bool,
}

pub struct AppState {
    pub project: MoshyProject,
    pub project_path: Option<PathBuf>,
    pub undo_stack: UndoStack<MoshyProject>,
    pub dirty: bool,
    pub camera: Camera2D,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub playhead_frame: u64,
    pub status_text: String,
    pub generation: u64,
    pub parsed_streams: HashMap<u64, Mpeg4Stream>,
    pub compiled_m4v: Option<CompiledM4v>,
    pub worker: MoshWorker,
    pub worker_rx: Receiver<WorkerEvent>,

    pub selected_item: Option<(u64, TimelineBlockKind)>,
    pub active_drag: Option<ActiveDrag>,
    pub scrubbing_drag: bool,

    pub context_target: Option<(u64, TimelineBlockKind)>,
    pub context_world_frame: u64,
    pub context_layer: i32,
    pub fx_popover_id: Option<u64>,
    pub clip_popover_id: Option<u64>,

    pub playback: PlaybackController,
    pub show_motion_vectors: bool,
    pub prerender_status: String,
    pub prerender_dirty_at: Option<Instant>,
    pub prerender_cancel: Arc<AtomicBool>,
    pub detected_encoder: HardwareEncoder,
    pub encoder: HardwareEncoder,
    pub exporting: bool,
    pub job_tx: mpsc::Sender<BackgroundJobEvent>,
    pub job_rx: Receiver<BackgroundJobEvent>,

    pub preview_quality: PreviewQuality,
    pub proxy_cache: HashMap<(u64, PreviewQuality), PathBuf>,
    pub black_packets_cache: HashMap<(u32, u32, u32, u32), BlackFramePackets>,
    pub snap_line_x: Option<f32>,
    pub hover_trim_edge: bool,
    pub low_ram_warning: String,
    pub export_status: String,
    pub media_loading: bool,
    pub media_load_progress: f32,
    pub media_load_label: String,
    pub media_load_large_warning: bool,
    pub topbar_notice: String,
    pub topbar_notice_until: Option<Instant>,
    pub app_dirs: AppDirs,
    pub recent_projects: RecentProjectsStore,
    pub settings: AppSettings,
    pub settings_open: bool,
    pub disk_cache_size_label: String,
    pub update_checking: bool,
    pub update_status: String,
    pub update_available: bool,
    pub update_latest_version: String,
    pub update_release_url: Option<String>,
    pub last_modified_at: Instant,

    pub ctrl_tap_count: u8,
    pub ctrl_last_release: Option<Instant>,
    pub ctrl_other_key_pressed: bool,
    pub camera_anim: Option<(f32, f32, f32, f32, Instant)>,
    pub audio_engine: AudioEngine,
}

impl AppState {
    pub fn new() -> Self {
        let app_dirs = ensure_app_dirs().unwrap_or_else(|_| {
            ensure_app_dirs_at(std::env::temp_dir().join("Moshy")).expect("temp app dirs")
        });
        let settings = AppSettings::load();
        set_ffmpeg_override(settings.ffmpeg_path.clone());
        set_ffprobe_override(settings.ffprobe_path.clone());
        let (worker, worker_rx) =
            MoshWorker::spawn_with_cache_limit(8, settings.ram_cache_limit_bytes());
        let (job_tx, job_rx) = mpsc::channel();
        let detected_encoder = detect_h264_encoder(&resolve_ffmpeg_bin());
        let encoder = settings.preferred_encoder.resolve(detected_encoder);
        let default_preview_quality = settings.default_preview_quality;
        let disk_cache_size_label = format_size_mb(calculate_dir_size_bytes(&app_dirs.cache_dir));
        let project = MoshyProject::new("Untitled", None);
        Self {
            project,
            project_path: None,
            undo_stack: UndoStack::new(100),
            dirty: false,
            camera: Camera2D::default(),
            viewport_w: 1360.0,
            viewport_h: 820.0,
            playhead_frame: 0,
            status_text: "Ready".to_string(),
            generation: 0,
            parsed_streams: HashMap::new(),
            compiled_m4v: None,
            worker,
            worker_rx,
            selected_item: None,
            active_drag: None,
            scrubbing_drag: false,
            context_target: None,
            context_world_frame: 0,
            context_layer: 1,
            fx_popover_id: None,
            clip_popover_id: None,
            playback: PlaybackController::default(),
            show_motion_vectors: false,
            prerender_status: "idle".to_string(),
            prerender_dirty_at: None,
            prerender_cancel: Arc::new(AtomicBool::new(false)),
            detected_encoder,
            encoder,
            exporting: false,
            job_tx,
            job_rx,
            preview_quality: default_preview_quality,
            proxy_cache: HashMap::new(),
            black_packets_cache: HashMap::new(),
            snap_line_x: None,
            hover_trim_edge: false,
            low_ram_warning: String::new(),
            export_status: String::new(),
            media_loading: false,
            media_load_progress: 0.0,
            media_load_label: String::new(),
            media_load_large_warning: false,
            topbar_notice: String::new(),
            topbar_notice_until: None,
            app_dirs,
            recent_projects: RecentProjectsStore::load(),
            settings,
            settings_open: false,
            disk_cache_size_label,
            update_checking: false,
            update_status: String::new(),
            update_available: false,
            update_latest_version: String::new(),
            update_release_url: None,
            last_modified_at: Instant::now(),
            ctrl_tap_count: 0,
            ctrl_last_release: None,
            ctrl_other_key_pressed: false,
            camera_anim: None,
            audio_engine: AudioEngine::new(),
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_modified_at = Instant::now();
    }

    pub fn cleanup_audio_cache(&mut self) {
        self.audio_engine.clear_cache();
        for clip in &self.project.clips {
            if let Some(ref wav) = clip.audio_wav_path {
                let _ = std::fs::remove_file(wav);
            }
            if let Some(ref retimed) = clip.retimed_proxy_avi_path {
                let _ = std::fs::remove_file(retimed);
            }
        }
        for baked in &self.project.baked_frames {
            let _ = std::fs::remove_file(&baked.proxy_ivop_path);
            if let Some(ref full) = baked.fullres_ivop_path {
                let _ = std::fs::remove_file(full);
            }
        }
    }

    pub fn encoder_badge(&self) -> &'static str {
        match self.encoder {
            HardwareEncoder::Nvenc => "NVENC",
            HardwareEncoder::Libx264 => "x264",
        }
    }

    pub fn current_vop_badge(&self) -> &'static str {
        let Some(ref compiled) = self.compiled_m4v else {
            return "--";
        };
        compiled
            .frame_badges
            .get(self.playhead_frame as usize)
            .map(|b| b.as_str())
            .unwrap_or("--")
    }

    pub fn is_ru(&self) -> bool {
        self.settings.language.is_ru()
    }

    pub fn format_badge(&self) -> String {
        let Some(tf) = self.project.target_format else {
            return if self.is_ru() {
                "Нет формата".to_string()
            } else {
                "No format".to_string()
            };
        };
        let fps = tf.fps();
        if (fps - fps.round()).abs() < 0.01 {
            format!("{}×{} • {} fps", tf.width, tf.height, fps.round() as u32)
        } else {
            format!("{}×{} • {:.2} fps", tf.width, tf.height, fps)
        }
    }

    pub fn sync_all_to_ui(&self, ui: &MainWindow) {
        self.sync_project_to_ui(ui);
        self.sync_canvas_to_ui(ui);
        self.sync_fx_popover_to_ui(ui);
        self.sync_clip_popover_to_ui(ui);
        self.sync_player_to_ui(ui);
        self.sync_settings_to_ui(ui);
    }

    pub fn sync_settings_to_ui(&self, ui: &MainWindow) {
        ui.set_is_ru(self.is_ru());
        ui.set_show_frame_badge(self.settings.show_frame_badge);
        ui.set_settings_open(self.settings_open);
        ui.set_settings_language_index(self.settings.language.to_index());
        let proj_dir = self
            .settings
            .effective_projects_dir(&self.app_dirs.projects_dir)
            .to_string_lossy()
            .into_owned();
        ui.set_settings_projects_dir(SharedString::from(proj_dir));
        ui.set_settings_autosave_enabled(self.settings.autosave_enabled);
        ui.set_settings_autosave_interval_secs(self.settings.autosave_interval_secs as i32);
        ui.set_settings_startup_behavior_index(self.settings.startup_behavior.to_index());
        ui.set_settings_default_preview_quality_index(
            self.settings.default_preview_quality.to_index() as i32,
        );
        ui.set_settings_ram_cache_index(self.settings.ram_cache_index());
        ui.set_settings_disk_cache_size_label(SharedString::from(&self.disk_cache_size_label));

        let auto_tag = if self.is_ru() { " (авто)" } else { " (auto)" };
        let ffmpeg_disp = match &self.settings.ffmpeg_path {
            Some(p) => p.to_string_lossy().into_owned(),
            None => format!("{}{auto_tag}", resolve_ffmpeg_bin()),
        };
        let ffprobe_disp = match &self.settings.ffprobe_path {
            Some(p) => p.to_string_lossy().into_owned(),
            None => format!("{}{auto_tag}", resolve_ffprobe_bin()),
        };
        ui.set_settings_ffmpeg_path_display(SharedString::from(ffmpeg_disp));
        ui.set_settings_ffprobe_path_display(SharedString::from(ffprobe_disp));
        ui.set_settings_preferred_encoder_index(self.settings.preferred_encoder.to_index());
        ui.set_settings_export_dir_mode_index(self.settings.default_export_dir_mode.to_index());
        let custom_dir_disp = self
            .settings
            .default_export_dir_mode
            .custom_path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                if self.is_ru() {
                    "Не выбрана".to_string()
                } else {
                    "Not selected".to_string()
                }
            });
        ui.set_settings_export_custom_dir_display(SharedString::from(custom_dir_disp));
        ui.set_settings_update_checking(self.update_checking);
        ui.set_settings_update_status(SharedString::from(&self.update_status));
        ui.set_settings_update_available(self.update_available);
        ui.set_settings_update_latest_version(SharedString::from(&self.update_latest_version));
    }

    pub fn open_settings(&mut self, ui: &MainWindow) {
        self.disk_cache_size_label =
            format_size_mb(calculate_dir_size_bytes(&self.app_dirs.cache_dir));
        self.settings_open = true;
        self.sync_settings_to_ui(ui);
    }

    pub fn close_settings(&mut self, ui: &MainWindow) {
        self.settings_open = false;
        self.sync_settings_to_ui(ui);
    }

    fn save_settings_quietly(&self) {
        let _ = self.settings.save();
    }

    pub fn settings_set_language(&mut self, idx: i32, ui: &MainWindow) {
        self.settings.language = UiLanguage::from_index(idx);
        self.save_settings_quietly();
        self.sync_all_to_ui(ui);
    }

    pub fn settings_set_projects_dir(&mut self, dir: PathBuf, ui: &MainWindow) {
        let _ = std::fs::create_dir_all(&dir);
        self.settings.projects_dir = Some(dir);
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_open_projects_dir(&self) {
        let dir = self
            .settings
            .effective_projects_dir(&self.app_dirs.projects_dir);
        open_folder_in_explorer(&dir);
    }

    pub fn settings_toggle_autosave(&mut self, ui: &MainWindow) {
        self.settings.autosave_enabled = !self.settings.autosave_enabled;
        self.last_modified_at = Instant::now();
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_autosave_interval(&mut self, secs: i32, ui: &MainWindow) {
        self.settings.autosave_interval_secs = secs.max(15) as u32;
        self.settings.normalize();
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_startup_behavior(&mut self, idx: i32, ui: &MainWindow) {
        self.settings.startup_behavior = StartupBehavior::from_index(idx);
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_default_preview_quality(&mut self, idx: i32, ui: &MainWindow) {
        let q = PreviewQuality::from_index(idx.max(0) as usize);
        self.settings.default_preview_quality = q;
        self.save_settings_quietly();
        if self.project.clips.is_empty() {
            self.preview_quality = q;
            self.sync_player_to_ui(ui);
        } else {
            self.select_preview_quality(idx, ui);
        }
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_ram_cache_index(&mut self, idx: i32, ui: &MainWindow) {
        self.settings.set_ram_cache_index(idx);
        let _ = self
            .worker
            .set_cache_limit(self.settings.ram_cache_limit_bytes());
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_clear_disk_cache(&mut self, ui: &MainWindow) {
        let freed = clear_dir_contents(&self.app_dirs.cache_dir).unwrap_or(0);
        self.disk_cache_size_label =
            format_size_mb(calculate_dir_size_bytes(&self.app_dirs.cache_dir));
        let msg = if self.is_ru() {
            format!("Кэш очищен: {}", format_size_mb(freed))
        } else {
            format!("Cache cleared: {}", format_size_mb(freed))
        };
        self.show_notice(msg, ui);
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_toggle_show_frame_badge(&mut self, ui: &MainWindow) {
        self.settings.show_frame_badge = !self.settings.show_frame_badge;
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_ffmpeg_path(&mut self, path: Option<PathBuf>, ui: &MainWindow) {
        self.settings.ffmpeg_path = path.clone();
        set_ffmpeg_override(path);
        self.detected_encoder = detect_h264_encoder(&resolve_ffmpeg_bin());
        self.encoder = self.settings.preferred_encoder.resolve(self.detected_encoder);
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_ffprobe_path(&mut self, path: Option<PathBuf>, ui: &MainWindow) {
        self.settings.ffprobe_path = path.clone();
        set_ffprobe_override(path);
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_preferred_encoder(&mut self, idx: i32, ui: &MainWindow) {
        self.settings.preferred_encoder = PreferredEncoder::from_index(idx);
        self.encoder = self.settings.preferred_encoder.resolve(self.detected_encoder);
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_export_dir_mode(&mut self, idx: i32, ui: &MainWindow) {
        self.settings.default_export_dir_mode = match idx {
            1 => ExportDirMode::ProjectFolder,
            2 => {
                let existing = self
                    .settings
                    .default_export_dir_mode
                    .custom_path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| self.app_dirs.projects_dir.clone());
                ExportDirMode::Custom { path: existing }
            }
            _ => ExportDirMode::LastUsed,
        };
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_set_export_custom_dir(&mut self, dir: PathBuf, ui: &MainWindow) {
        self.settings.default_export_dir_mode = ExportDirMode::Custom { path: dir };
        self.save_settings_quietly();
        self.sync_settings_to_ui(ui);
    }

    pub fn settings_open_github(&self) {
        open_url_in_browser(GITHUB_REPO_URL);
    }

    pub fn start_silent_update_check(&self) {
        let tx = self.job_tx.clone();
        let cur_ver = env!("CARGO_PKG_VERSION").to_string();
        thread::spawn(move || {
            let result = check_github_update(&cur_ver);
            let _ = tx.send(BackgroundJobEvent::UpdateCheckDone {
                result,
                silent: true,
            });
        });
    }

    pub fn settings_check_updates(&mut self, ui: &MainWindow) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_available = false;
        self.update_latest_version.clear();
        self.update_status = if self.is_ru() {
            "Проверка релизов GitHub...".to_string()
        } else {
            "Checking GitHub releases...".to_string()
        };
        self.sync_settings_to_ui(ui);
        let tx = self.job_tx.clone();
        let cur_ver = env!("CARGO_PKG_VERSION").to_string();
        thread::spawn(move || {
            let result = check_github_update(&cur_ver);
            let _ = tx.send(BackgroundJobEvent::UpdateCheckDone {
                result,
                silent: false,
            });
        });
    }

    pub fn settings_open_update_release(&self) {
        let url = self
            .update_release_url
            .as_deref()
            .unwrap_or(GITHUB_REPO_URL);
        open_url_in_browser(url);
    }

    pub fn sync_project_to_ui(&self, ui: &MainWindow) {
        ui.set_is_ru(self.is_ru());
        ui.set_project_name(SharedString::from(&self.project.name));
        ui.set_project_dirty(self.dirty);
        ui.set_format_badge(SharedString::from(self.format_badge()));
        ui.set_exporting(self.exporting);
        ui.set_low_ram_warning(SharedString::from(&self.low_ram_warning));
        ui.set_export_status(SharedString::from(&self.export_status));
        ui.set_media_loading(self.media_loading);
        ui.set_media_load_progress(self.media_load_progress);
        ui.set_media_load_label(SharedString::from(&self.media_load_label));
        ui.set_media_load_large_warning(self.media_load_large_warning);
        ui.set_topbar_notice(SharedString::from(&self.topbar_notice));
        let recent_items: Vec<RecentProjectItem> = self
            .recent_projects
            .entries()
            .iter()
            .map(|e| {
                let path_hint = e
                    .path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|p| p.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        e.path
                            .file_name()
                            .map(|f| f.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                RecentProjectItem {
                    name: SharedString::from(&e.name),
                    format_label: SharedString::from(&e.format_label),
                    path_hint: SharedString::from(path_hint),
                }
            })
            .collect();
        ui.set_recent_projects(ModelRc::new(VecModel::from(recent_items)));
    }

    pub fn sync_player_to_ui(&self, ui: &MainWindow) {
        let fps = self.project.effective_target_format().fps();
        ui.set_is_playing(self.playback.is_playing);
        ui.set_loop_enabled(self.playback.loop_enabled);
        ui.set_show_motion_vectors(self.show_motion_vectors);
        ui.set_show_frame_badge(self.settings.show_frame_badge);
        ui.set_timecode(SharedString::from(format_timecode(self.playhead_frame, fps)));
        ui.set_vop_badge(SharedString::from(self.current_vop_badge()));
        ui.set_is_prerendering(self.prerender_status == "rendering");
        let q_label = if self.preview_quality == PreviewQuality::Lossless && !self.is_ru() {
            "Lossless"
        } else {
            self.preview_quality.label()
        };
        ui.set_preview_quality_label(SharedString::from(q_label));
        ui.set_preview_quality_index(self.preview_quality.to_index() as i32);
    }

    pub fn sync_canvas_to_ui(&self, ui: &MainWindow) {
        let grid = self
            .camera
            .compute_grid_lines(self.viewport_w, self.viewport_h);

        let v_items: Vec<GridLineItem> = grid
            .vertical
            .into_iter()
            .map(|g| GridLineItem {
                pos: g.pos,
                label: SharedString::from(g.label),
                major: g.major,
            })
            .collect();
        let h_items: Vec<GridLineItem> = grid
            .horizontal
            .into_iter()
            .map(|g| GridLineItem {
                pos: g.pos,
                label: SharedString::from(g.label),
                major: g.major,
            })
            .collect();

        ui.set_grid_v_lines(ModelRc::from(Rc::new(VecModel::from(v_items))));
        ui.set_grid_h_lines(ModelRc::from(Rc::new(VecModel::from(h_items))));

        let drag_preview = self.active_drag.as_ref().and_then(|d| {
            let dl = d.preview_layer?;
            let wy = d.preview_world_y?;
            let (_, sy) = self.camera.world_to_screen(0.0, wy);
            Some((dl, sy))
        });
        let selected_layer = self.selected_item.and_then(|(id, kind)| match kind {
            TimelineBlockKind::Video => self.project.clips.iter().find(|c| c.id == id).map(|c| c.layer),
            TimelineBlockKind::Effect => self.project.effects.iter().find(|e| e.id == id).map(|e| e.layer),
        });
        let rows = compute_layer_rows(&self.project, &self.camera, drag_preview, selected_layer);
        let slint_rows: Vec<LayerRowItem> = rows
            .into_iter()
            .map(|r| LayerRowItem {
                layer: r.layer,
                y: r.y,
                height: r.height,
                label: SharedString::from(r.label),
                is_occupied: r.is_occupied,
                is_drag_target: r.is_drag_target,
                has_media: r.has_media,
                is_selected: r.is_selected,
                locked: r.locked,
                hidden: r.hidden,
                muted: r.muted,
            })
            .collect();
        ui.set_layer_rows(ModelRc::from(Rc::new(VecModel::from(slint_rows))));

        let (mut videos, mut effects) =
            project_all_blocks(&self.project, &self.camera, self.selected_item);
        if let Some(ref drag) = self.active_drag {
            if let Some(wy) = drag.preview_world_y {
                let (_, drag_sy) = self.camera.world_to_screen(0.0, wy);
                let target_list = match drag.kind {
                    TimelineBlockKind::Video => &mut videos,
                    TimelineBlockKind::Effect => &mut effects,
                };
                if let Some(b) = target_list.iter_mut().find(|b| b.id == drag.id) {
                    b.y = drag_sy;
                }
            }
        }
        ui.set_video_blocks(Self::to_slint_blocks(videos));
        ui.set_fx_blocks(Self::to_slint_blocks(effects));

        let (ph_x, _) = self.camera.world_to_screen(self.playhead_frame as f32, 0.0);
        ui.set_playhead_x(ph_x);
        ui.set_playhead_frame(self.playhead_frame as i32);

        let markers: Vec<f32> = self
            .compiled_m4v
            .as_ref()
            .map(|c| {
                c.frame_badges
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| **b == FrameBadge::IFrame)
                    .map(|(idx, _)| self.camera.world_to_screen(idx as f32, 0.0).0)
                    .filter(|&x| x >= -4.0 && x <= self.viewport_w + 4.0)
                    .collect()
            })
            .unwrap_or_default();
        ui.set_iframe_markers(ModelRc::from(Rc::new(VecModel::from(markers))));
        let baked_markers: Vec<f32> = self
            .project
            .baked_frames
            .iter()
            .map(|b| self.camera.world_to_screen(b.timeline_frame as f32, 0.0).0)
            .filter(|&x| x >= -6.0 && x <= self.viewport_w + 6.0)
            .collect();
        ui.set_baked_markers(ModelRc::from(Rc::new(VecModel::from(baked_markers))));
        ui.set_has_baked_at_playhead(
            self.project
                .baked_frames
                .iter()
                .any(|b| b.timeline_frame == self.playhead_frame),
        );
        ui.set_snap_line_visible(self.snap_line_x.is_some());
        ui.set_snap_line_x(self.snap_line_x.unwrap_or(0.0));
        ui.set_hover_trim_edge(self.hover_trim_edge);
    }

    fn show_notice(&mut self, msg: impl Into<String>, ui: &MainWindow) {
        let msg = msg.into();
        self.status_text = msg.clone();
        self.topbar_notice = msg;
        self.topbar_notice_until = Some(Instant::now() + Duration::from_secs(2));
        self.sync_project_to_ui(ui);
    }

    fn selected_item_layer(&self, id: u64, kind: TimelineBlockKind) -> Option<i32> {
        match kind {
            TimelineBlockKind::Video => self.project.clips.iter().find(|c| c.id == id).map(|c| c.layer),
            TimelineBlockKind::Effect => self.project.effects.iter().find(|e| e.id == id).map(|e| e.layer),
        }
    }

    pub fn toggle_layer_locked(&mut self, layer: i32, ui: &MainWindow) {
        self.undo_stack.push(self.project.clone());
        let entry = self.project.layers.entry(layer).or_default();
        entry.locked = !entry.locked;
        let locked = entry.locked;
        self.mark_dirty();
        self.status_text = if locked {
            format!("L{layer}: locked")
        } else {
            format!("L{layer}: unlocked")
        };
        self.sync_project_to_ui(ui);
        self.sync_canvas_to_ui(ui);
    }

    pub fn toggle_layer_hidden(&mut self, layer: i32, ui: &MainWindow) {
        self.undo_stack.push(self.project.clone());
        let entry = self.project.layers.entry(layer).or_default();
        entry.hidden = !entry.hidden;
        let hidden = entry.hidden;
        self.mark_dirty();
        self.status_text = if hidden {
            format!("L{layer}: hidden")
        } else {
            format!("L{layer}: visible")
        };
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn toggle_layer_muted(&mut self, layer: i32, ui: &MainWindow) {
        if !self.project.layer_has_media(layer) {
            return;
        }
        self.undo_stack.push(self.project.clone());
        let entry = self.project.layers.entry(layer).or_default();
        entry.muted = !entry.muted;
        let muted = entry.muted;
        self.mark_dirty();
        self.status_text = if muted {
            format!("L{layer}: muted")
        } else {
            format!("L{layer}: unmuted")
        };
        self.audio_engine.sync_project(&self.project);
        self.sync_project_to_ui(ui);
        self.sync_canvas_to_ui(ui);
    }

    fn to_slint_blocks(blocks: Vec<ProjectedBlock>) -> ModelRc<TimelineBlockItem> {
        let items: Vec<TimelineBlockItem> = blocks
            .into_iter()
            .map(|b| TimelineBlockItem {
                id: b.id as i32,
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
                label: SharedString::from(b.label),
                sublabel: SharedString::from(b.sublabel),
                enabled: b.enabled,
                locked: b.locked,
                selected: b.selected,
                effect_type: SharedString::from(b.effect_type),
                fade_in_px: b.fade_in_px,
                fade_out_px: b.fade_out_px,
                retime_badge: SharedString::from(b.retime_badge),
            })
            .collect();
        ModelRc::from(Rc::new(VecModel::from(items)))
    }

    pub fn ctrl_key_pressed(&mut self) {
        self.ctrl_other_key_pressed = false;
    }

    pub fn other_key_pressed(&mut self) {
        self.ctrl_other_key_pressed = true;
        self.ctrl_tap_count = 0;
        self.ctrl_last_release = None;
    }

    pub fn ctrl_key_released(&mut self) {
        if self.ctrl_other_key_pressed {
            self.ctrl_other_key_pressed = false;
            self.ctrl_tap_count = 0;
            self.ctrl_last_release = None;
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.ctrl_last_release {
            if now.duration_since(prev) <= Duration::from_millis(350) && self.ctrl_tap_count >= 1 {
                self.ctrl_tap_count = 0;
                self.ctrl_last_release = None;
                let (tx, ty) = self.camera.center_origin_target(self.viewport_w, self.viewport_h);
                self.camera_anim = Some((self.camera.offset_x, self.camera.offset_y, tx, ty, now));
                return;
            }
        }
        self.ctrl_tap_count = 1;
        self.ctrl_last_release = Some(now);
    }

    pub fn cancel_camera_anim(&mut self) {
        self.camera_anim = None;
    }

    pub fn tick_camera_anim(&mut self, ui: &MainWindow) {
        let Some((sx, sy, tx, ty, started)) = self.camera_anim else {
            return;
        };
        let elapsed = started.elapsed().as_secs_f32();
        let duration = 0.28_f32;
        if elapsed >= duration {
            self.camera.offset_x = tx;
            self.camera.offset_y = ty;
            self.camera_anim = None;
        } else {
            let t = (elapsed / duration).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            self.camera.offset_x = sx + (tx - sx) * ease;
            self.camera.offset_y = sy + (ty - sy) * ease;
        }
        self.sync_canvas_to_ui(ui);
    }

    pub fn scrub_to_frame(&mut self, frame: u64, ui: &MainWindow) {
        self.playhead_frame = frame;
        if !self.playback.is_playing {
            self.audio_engine.set_playing(false);
            self.audio_engine.seek_to_frame(frame);
        }
        if self.compiled_m4v.is_some() {
            let _ = self.worker.request_scrub(frame);
        }
        self.sync_canvas_to_ui(ui);
        self.sync_player_to_ui(ui);
    }

    pub fn scrub_to_screen_x(&mut self, screen_x: f32, ui: &MainWindow) {
        let (wx, _) = self.camera.screen_to_world(screen_x, 0.0);
        let frame = wx.round().max(0.0) as u64;
        self.scrub_to_frame(frame, ui);
    }

    fn hit_test_at(&self, sx: f32, sy: f32) -> Option<(u64, TimelineBlockKind, HitPart)> {
        let (videos, effects) =
            project_all_blocks(&self.project, &self.camera, self.selected_item);
        hit_test_blocks(&effects, sx, sy, TRIM_EDGE_PX)
            .or_else(|| hit_test_blocks(&videos, sx, sy, TRIM_EDGE_PX))
    }

    pub fn canvas_pointer_down(&mut self, sx: f32, sy: f32, ui: &MainWindow) {
        ui.set_ctx_open(false);
        if let Some((id, kind, part)) = self.hit_test_at(sx, sy) {
            self.selected_item = Some((id, kind));
            let block_layer = self.selected_item_layer(id, kind).unwrap_or(0);
            if self.project.is_layer_locked(block_layer) {
                self.active_drag = None;
                self.scrubbing_drag = false;
                self.show_notice(format!("Слой L{block_layer} заблокирован"), ui);
                self.sync_canvas_to_ui(ui);
                return;
            }
            let (orig_start, orig_duration, orig_source_in, orig_fade_in, orig_fade_out) =
                match kind {
                    TimelineBlockKind::Video => self
                        .project
                        .clips
                        .iter()
                        .find(|c| c.id == id)
                        .map(|c| (c.timeline_start_frame, c.duration_frames, c.source_in_frame, 0, 0))
                        .unwrap_or((0, 1, 0, 0, 0)),
                    TimelineBlockKind::Effect => self
                        .project
                        .effects
                        .iter()
                        .find(|e| e.id == id)
                        .map(|e| {
                            (
                                e.start_frame,
                                e.duration_frames,
                                0,
                                e.fade_in_frames,
                                e.fade_out_frames,
                            )
                        })
                        .unwrap_or((0, 1, 0, 0, 0)),
                };
            let orig_world_y = (block_layer as f32) * LAYER_HEIGHT;
            self.active_drag = Some(ActiveDrag {
                id,
                kind,
                part,
                start_screen_x: sx,
                start_screen_y: sy,
                orig_start,
                orig_duration,
                orig_source_in,
                orig_fade_in,
                orig_fade_out,
                orig_layer: block_layer,
                orig_world_y,
                preview_layer: matches!(part, HitPart::Body).then_some(block_layer),
                preview_world_y: matches!(part, HitPart::Body).then_some(orig_world_y),
                undo_pushed: false,
            });
            self.scrubbing_drag = false;
            self.sync_canvas_to_ui(ui);
        } else {
            self.selected_item = None;
            self.active_drag = None;
            self.scrubbing_drag = true;
            self.scrub_to_screen_x(sx, ui);
        }
    }

    pub fn canvas_hover(&mut self, sx: f32, sy: f32, ui: &MainWindow) {
        if self.active_drag.is_some() || self.scrubbing_drag {
            return;
        }
        let (videos, effects) =
            project_all_blocks(&self.project, &self.camera, self.selected_item);
        let mut all_blocks = videos;
        all_blocks.extend(effects);
        let hover_trim = matches!(
            hit_test_blocks(&all_blocks, sx, sy - TOPBAR_HEIGHT, TRIM_EDGE_PX),
            Some((_, _, HitPart::TrimLeft | HitPart::TrimRight))
        );
        if hover_trim != self.hover_trim_edge {
            self.hover_trim_edge = hover_trim;
            ui.set_hover_trim_edge(hover_trim);
        }
    }

    pub fn canvas_pointer_move(&mut self, sx: f32, sy: f32, ui: &MainWindow) {
        if self.scrubbing_drag {
            self.scrub_to_screen_x(sx, ui);
            return;
        }
        let Some((id, kind, part, start_screen_x, start_screen_y, orig_start, orig_dur, orig_in, orig_fade_in, orig_fade_out, orig_layer, orig_world_y, undo_pushed)) =
            self.active_drag.as_ref().map(|d| {
                (
                    d.id,
                    d.kind,
                    d.part,
                    d.start_screen_x,
                    d.start_screen_y,
                    d.orig_start,
                    d.orig_duration,
                    d.orig_source_in,
                    d.orig_fade_in,
                    d.orig_fade_out,
                    d.orig_layer,
                    d.orig_world_y,
                    d.undo_pushed,
                )
            })
        else {
            return;
        };

        let delta_frames = ((sx - start_screen_x) / self.camera.zoom_x.max(0.01)).round() as i64;
        let desired_world_y = if matches!(part, HitPart::Body) {
            orig_world_y + (sy - start_screen_y) / self.camera.zoom_y.max(0.01)
        } else {
            orig_world_y
        };
        let desired_layer = if matches!(part, HitPart::Body) {
            (desired_world_y / LAYER_HEIGHT).round() as i32
        } else {
            orig_layer
        };
        let (target_layer, preview_world_y) = if matches!(part, HitPart::Body) {
            if self.project.is_layer_locked(desired_layer) {
                let resolved = resolve_unlocked_target_layer(&self.project, desired_layer, orig_layer);
                (resolved, (resolved as f32) * LAYER_HEIGHT)
            } else {
                (desired_layer, desired_world_y)
            }
        } else {
            (orig_layer, orig_world_y)
        };

        if delta_frames == 0
            && (preview_world_y - orig_world_y).abs() < 0.5
            && target_layer == orig_layer
            && !undo_pushed
        {
            return;
        }
        if !undo_pushed {
            self.undo_stack.push(self.project.clone());
            if let Some(ref mut drag) = self.active_drag {
                drag.undo_pushed = true;
            }
        }
        if let Some(ref mut drag) = self.active_drag {
            drag.preview_layer = matches!(part, HitPart::Body).then_some(target_layer);
            drag.preview_world_y = matches!(part, HitPart::Body).then_some(preview_world_y);
        }

        let zoom_x = self.camera.zoom_x.max(0.01);
        let targets = collect_snap_targets(&self.project, id, kind);

        let mut snapped_world: Option<u64> = None;

        match kind {
            TimelineBlockKind::Video => {
                let others = other_video_intervals_on_layer(&self.project.clips, id, target_layer);

                if let Some(clip) = self.project.clips.iter_mut().find(|c| c.id == id) {
                    match part {
                        HitPart::Body | HitPart::FadeIn | HitPart::FadeOut => {
                            clip.layer = target_layer;
                            let raw_start = (orig_start as i64 + delta_frames).max(0) as u64;
                            let (s1, snap1) = snap_frame(raw_start, &targets, zoom_x);
                            let s = if let Some(w) = snap1 {
                                snapped_world = Some(w);
                                s1
                            } else {
                                let (e2, snap2) = snap_frame(raw_start + orig_dur, &targets, zoom_x);
                                if let Some(w) = snap2 {
                                    snapped_world = Some(w);
                                    e2.saturating_sub(orig_dur)
                                } else {
                                    raw_start
                                }
                            };
                            clip.timeline_start_frame =
                                clamp_move_non_overlapping(s, orig_dur, &others);
                        }
                        HitPart::TrimLeft => {
                            let max_shift = (orig_dur as i64 - 1).max(0);
                            let clamped = delta_frames.clamp(-(orig_start as i64), max_shift);
                            let raw_start = (orig_start as i64 + clamped) as u64;
                            let (s, snap) = snap_frame(raw_start, &targets, zoom_x);
                            snapped_world = snap;
                            let orig_end = orig_start + orig_dur;
                            let s = s.min(orig_end.saturating_sub(1));
                            let (final_start, final_dur) =
                                clamp_trim_left_non_overlapping(s, orig_end, &others);
                            let shift = final_start as i64 - orig_start as i64;
                            clip.timeline_start_frame = final_start;
                            clip.duration_frames = final_dur;
                            clip.source_in_frame = (orig_in as i64 + shift).max(0) as u64;
                        }
                        HitPart::TrimRight => {
                            let raw_dur = (orig_dur as i64 + delta_frames).max(1) as u64;
                            let raw_end = orig_start + raw_dur;
                            let (e, snap) = snap_frame(raw_end, &targets, zoom_x);
                            snapped_world = snap;
                            let desired_dur = e.saturating_sub(orig_start).max(1);
                            clip.duration_frames =
                                clamp_trim_right_non_overlapping(orig_start, desired_dur, &others);
                        }
                    }
                }
            }
            TimelineBlockKind::Effect => {
                let others = other_fx_intervals_on_layer(&self.project.effects, id, target_layer);

                if let Some(fx) = self.project.effects.iter_mut().find(|e| e.id == id) {
                    fx.layer = target_layer;
                    match part {
                        HitPart::Body => {
                            let raw_start = (orig_start as i64 + delta_frames).max(0) as u64;
                            let (s1, snap1) = snap_frame(raw_start, &targets, zoom_x);
                            let s = if let Some(w) = snap1 {
                                snapped_world = Some(w);
                                s1
                            } else {
                                let (e2, snap2) = snap_frame(raw_start + orig_dur, &targets, zoom_x);
                                if let Some(w) = snap2 {
                                    snapped_world = Some(w);
                                    e2.saturating_sub(orig_dur)
                                } else {
                                    raw_start
                                }
                            };
                            fx.start_frame = clamp_move_non_overlapping(s, orig_dur, &others);
                        }
                        HitPart::TrimLeft => {
                            let max_shift = (orig_dur as i64 - 1).max(0);
                            let clamped = delta_frames.clamp(-(orig_start as i64), max_shift);
                            let raw_start = (orig_start as i64 + clamped) as u64;
                            let (s, snap) = snap_frame(raw_start, &targets, zoom_x);
                            snapped_world = snap;
                            let orig_end = orig_start + orig_dur;
                            let s = s.min(orig_end.saturating_sub(1));
                            let (final_start, final_dur) =
                                clamp_trim_left_non_overlapping(s, orig_end, &others);
                            fx.start_frame = final_start;
                            fx.duration_frames = final_dur;
                            fx.clamp_fades();
                        }
                        HitPart::TrimRight => {
                            let raw_dur = (orig_dur as i64 + delta_frames).max(1) as u64;
                            let raw_end = orig_start + raw_dur;
                            let (e, snap) = snap_frame(raw_end, &targets, zoom_x);
                            snapped_world = snap;
                            let desired_dur = e.saturating_sub(orig_start).max(1);
                            fx.duration_frames =
                                clamp_trim_right_non_overlapping(orig_start, desired_dur, &others);
                            fx.clamp_fades();
                        }
                        HitPart::FadeIn => {
                            fx.fade_in_frames = (orig_fade_in as i64 + delta_frames).max(0) as u64;
                            fx.clamp_fades();
                        }
                        HitPart::FadeOut => {
                            fx.fade_out_frames = (orig_fade_out as i64 - delta_frames).max(0) as u64;
                            fx.clamp_fades();
                        }
                    }
                }
            }
        }
        self.snap_line_x = snapped_world.map(|w| self.camera.world_to_screen(w as f32, 0.0).0);
        self.mark_dirty();
        self.sync_project_to_ui(ui);
        self.sync_canvas_to_ui(ui);
    }

    pub fn canvas_pointer_up(&mut self, ui: &MainWindow) {
        self.scrubbing_drag = false;
        self.snap_line_x = None;
        ui.set_snap_line_visible(false);
        if let Some(drag) = self.active_drag.take() {
            if drag.undo_pushed {
                self.rebuild_and_load_m4v();
                self.sync_all_to_ui(ui);
            }
        }
    }

    pub fn canvas_double_click(&mut self, sx: f32, sy: f32, ui: &MainWindow) {
        if let Some((id, TimelineBlockKind::Effect, _)) = self.hit_test_at(sx, sy) {
            self.selected_item = Some((id, TimelineBlockKind::Effect));
            self.fx_popover_id = Some(id);
            ui.set_fx_pop_x(sx + 12.0);
            ui.set_fx_pop_y(sy + TOPBAR_HEIGHT + 12.0);
            self.sync_all_to_ui(ui);
        }
    }

    pub fn open_context_menu(&mut self, sx: f32, sy: f32, ui: &MainWindow) {
        let (wx, _) = self.camera.screen_to_world(sx, sy);
        self.context_world_frame = wx.round().max(0.0) as u64;
        self.context_layer = target_layer_for_screen_y(sy - TOPBAR_HEIGHT, &self.camera);

        if let Some((id, kind, _)) = self.hit_test_at(sx, sy) {
            self.selected_item = Some((id, kind));
            self.context_target = Some((id, kind));
            ui.set_ctx_has_target(true);
            ui.set_ctx_target_is_fx(kind == TimelineBlockKind::Effect);
        } else {
            self.context_target = None;
            ui.set_ctx_has_target(false);
            ui.set_ctx_target_is_fx(false);
        }

        ui.set_ctx_x(sx);
        ui.set_ctx_y(sy + TOPBAR_HEIGHT);
        ui.set_ctx_open(true);
        self.sync_canvas_to_ui(ui);
    }

    pub fn add_fx_at_context(&mut self, kind_key: &str, ui: &MainWindow) {
        if self.project.is_layer_locked(self.context_layer) {
            self.show_notice(format!("Слой L{} заблокирован", self.context_layer), ui);
            return;
        }
        let start = self.context_world_frame;
        let (name, kind) = match kind_key {
            "drop_i" => (
                "Drop I-Frame".to_string(),
                MoshEffectKind::DropIFrame {
                    include_first_in_stream: false,
                    preserve_frame_count: true,
                },
            ),
            "hold_p" => (
                "Hold P-Frame".to_string(),
                MoshEffectKind::HoldPFrame {
                    source_frame_offset: 0,
                    repeat_count: 8,
                },
            ),
            "mv_boost" => (
                "MV Boost".to_string(),
                MoshEffectKind::MotionVectorBoost {
                    gain: 1.75,
                    threshold: 32,
                },
            ),
            "motion_transfer" => (
                "Motion Transfer".to_string(),
                MoshEffectKind::MotionTransfer {
                    donor_clip_id: None,
                    intensity: 1.0,
                },
            ),
            _ => (
                "Byte Glitch".to_string(),
                MoshEffectKind::ByteGlitch {
                    seed: 1337,
                    intensity: 0.15,
                    preserve_headers: true,
                },
            ),
        };

        let dur = 24u64;
        let mut target_layer = self.context_layer;
        while self.project.is_layer_locked(target_layer)
            || self.project.effects.iter().any(|e| {
                e.layer == target_layer && start < e.end_frame() && (start + dur) > e.start_frame
            })
        {
            target_layer += 1;
        }

        self.undo_stack.push(self.project.clone());
        let id = self.project.add_effect(MoshEffectClip {
            id: 0,
            name,
            start_frame: start,
            duration_frames: dur,
            enabled: true,
            layer: target_layer,
            kind,
            fade_in_frames: 0,
            fade_out_frames: 0,
        });
        self.selected_item = Some((id, TimelineBlockKind::Effect));
        self.fx_popover_id = Some(id);
        self.mark_dirty();
        self.status_text = format!("Added FX at frame {start}");
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn split_at_playhead(&mut self, ui: &MainWindow) {
        let frame = self.playhead_frame;
        let target = self.selected_item.or_else(|| {
            self.project
                .clips
                .iter()
                .find(|c| frame > c.timeline_start_frame && frame < c.timeline_end_frame())
                .map(|c| (c.id, TimelineBlockKind::Video))
        });

        let Some((id, kind)) = target else {
            return;
        };

        if let Some(layer) = self.selected_item_layer(id, kind) {
            if self.project.is_layer_locked(layer) {
                self.show_notice(format!("Слой L{layer} заблокирован"), ui);
                return;
            }
        }

        match kind {
            TimelineBlockKind::Video => {
                let Some(idx) = self.project.clips.iter().position(|c| c.id == id) else {
                    return;
                };
                let orig = self.project.clips[idx].clone();
                if frame <= orig.timeline_start_frame || frame >= orig.timeline_end_frame() {
                    return;
                }
                self.undo_stack.push(self.project.clone());
                let left_dur = frame - orig.timeline_start_frame;
                let right_dur = orig.duration_frames - left_dur;

                self.project.clips[idx].duration_frames = left_dur;
                let new_id = self.project.alloc_id();
                if let Some(stream) = self.parsed_streams.get(&orig.id).cloned() {
                    self.parsed_streams.insert(new_id, stream);
                }
                self.project.add_clip(VideoClip {
                    id: new_id,
                    name: orig.name,
                    source_path: orig.source_path,
                    proxy_avi_path: orig.proxy_avi_path,
                    full_avi_path: orig.full_avi_path,
                    timeline_start_frame: frame,
                    source_in_frame: orig.source_in_frame + left_dur,
                    duration_frames: right_dur,
                    width: orig.width,
                    height: orig.height,
                    fps_num: orig.fps_num,
                    fps_den: orig.fps_den,
                    proxy_width: orig.proxy_width,
                    proxy_height: orig.proxy_height,
                    layer: orig.layer,
                    drop_leading_iframe: true,
                    audio_wav_path: orig.audio_wav_path,
                    hidden: orig.hidden,
                    reversed: orig.reversed,
                    speed: orig.speed,
                    retimed_proxy_avi_path: orig.retimed_proxy_avi_path,
                });
                self.mark_dirty();
                self.status_text = format!("Split clip at F {frame}");
                self.rebuild_and_load_m4v();
                self.sync_all_to_ui(ui);
            }
            TimelineBlockKind::Effect => {
                let Some(idx) = self.project.effects.iter().position(|e| e.id == id) else {
                    return;
                };
                let orig = self.project.effects[idx].clone();
                if frame <= orig.start_frame || frame >= orig.end_frame() {
                    return;
                }
                self.undo_stack.push(self.project.clone());
                let left_dur = frame - orig.start_frame;
                let right_dur = orig.duration_frames - left_dur;
                self.project.effects[idx].duration_frames = left_dur;
                self.project.effects[idx].clamp_fades();
                self.project.add_effect(MoshEffectClip {
                    id: 0,
                    name: orig.name,
                    start_frame: frame,
                    duration_frames: right_dur,
                    enabled: orig.enabled,
                    layer: orig.layer,
                    kind: orig.kind,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                });
                self.mark_dirty();
                self.status_text = format!("Split FX at F {frame}");
                self.rebuild_and_load_m4v();
                self.sync_all_to_ui(ui);
            }
        }
    }

    pub fn duplicate_selected(&mut self, ui: &MainWindow) {
        let Some((id, kind)) = self.selected_item else {
            return;
        };
        if let Some(layer) = self.selected_item_layer(id, kind) {
            if self.project.is_layer_locked(layer) {
                self.show_notice(format!("Слой L{layer} заблокирован"), ui);
                return;
            }
        }
        match kind {
            TimelineBlockKind::Video => {
                let Some(orig) = self.project.clips.iter().find(|c| c.id == id).cloned() else {
                    return;
                };
                self.undo_stack.push(self.project.clone());
                let new_id = self.project.alloc_id();
                if let Some(stream) = self.parsed_streams.get(&orig.id).cloned() {
                    self.parsed_streams.insert(new_id, stream);
                }
                let next_start = orig.timeline_end_frame();
                self.project.add_clip(VideoClip {
                    id: new_id,
                    timeline_start_frame: next_start,
                    ..orig
                });
                self.selected_item = Some((new_id, TimelineBlockKind::Video));
            }
            TimelineBlockKind::Effect => {
                let Some(orig) = self.project.effects.iter().find(|e| e.id == id).cloned() else {
                    return;
                };
                self.undo_stack.push(self.project.clone());
                let next_start = orig.end_frame();
                let new_id = self.project.add_effect(MoshEffectClip {
                    id: 0,
                    start_frame: next_start,
                    ..orig
                });
                self.selected_item = Some((new_id, TimelineBlockKind::Effect));
            }
        }
        self.mark_dirty();
        self.status_text = "Duplicated".to_string();
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn delete_selected(&mut self, ui: &MainWindow) {
        let Some((id, kind)) = self.selected_item else {
            return;
        };
        if let Some(layer) = self.selected_item_layer(id, kind) {
            if self.project.is_layer_locked(layer) {
                self.show_notice(format!("Слой L{layer} заблокирован"), ui);
                return;
            }
        }
        self.selected_item = None;
        self.undo_stack.push(self.project.clone());
        match kind {
            TimelineBlockKind::Video => {
                self.project.remove_clip(id);
                self.parsed_streams.remove(&id);
            }
            TimelineBlockKind::Effect => {
                self.project.remove_effect(id);
                if self.fx_popover_id == Some(id) {
                    self.fx_popover_id = None;
                }
            }
        }
        let became_empty = self.project.clips.is_empty();
        if became_empty {
            self.playhead_frame = 0;
            self.compiled_m4v = None;
            self.prerender_cancel.store(true, Ordering::SeqCst);
            self.prerender_status = "idle".to_string();
            self.prerender_dirty_at = None;
            let _ = self.worker.clear_cache();
            ui.set_has_frame(false);
        }
        self.mark_dirty();
        self.status_text = if self.is_ru() {
            "Удалено".to_string()
        } else {
            "Deleted".to_string()
        };
        if !became_empty {
            self.rebuild_and_load_m4v();
        }
        self.sync_all_to_ui(ui);
    }

    pub fn toggle_selected_enabled(&mut self, ui: &MainWindow) {
        let fx_id = self.fx_popover_id.or(match self.selected_item {
            Some((id, TimelineBlockKind::Effect)) => Some(id),
            _ => None,
        });
        let Some(id) = fx_id else {
            return;
        };
        if let Some(fx) = self.project.effects.iter_mut().find(|e| e.id == id) {
            let next_enabled = !fx.enabled;
            self.undo_stack.push(self.project.clone());
            if let Some(fx2) = self.project.effects.iter_mut().find(|e| e.id == id) {
                fx2.enabled = next_enabled;
            }
            self.mark_dirty();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn open_fx_popover_for_selected(&mut self, ui: &MainWindow) {
        if let Some((id, TimelineBlockKind::Effect)) = self.selected_item {
            self.fx_popover_id = Some(id);
            ui.set_fx_pop_x(ui.get_ctx_x());
            ui.set_fx_pop_y(ui.get_ctx_y());
            self.sync_fx_popover_to_ui(ui);
        }
    }

    pub fn update_fx_params(
        &mut self,
        param_a: f32,
        param_b: f32,
        flag_a: bool,
        flag_b: bool,
        ui: &MainWindow,
    ) {
        let Some(id) = self.fx_popover_id else {
            return;
        };
        if self.project.effects.iter().any(|e| e.id == id) {
            self.undo_stack.push(self.project.clone());
            if let Some(fx) = self.project.effects.iter_mut().find(|e| e.id == id) {
                fx.kind = match fx.kind {
                    MoshEffectKind::DropIFrame { .. } => MoshEffectKind::DropIFrame {
                        include_first_in_stream: flag_a,
                        preserve_frame_count: flag_b,
                    },
                    MoshEffectKind::HoldPFrame { .. } => MoshEffectKind::HoldPFrame {
                        source_frame_offset: param_a.max(0.0).round() as u64,
                        repeat_count: param_b.max(1.0).round() as u32,
                    },
                    MoshEffectKind::MotionVectorBoost { .. } => MoshEffectKind::MotionVectorBoost {
                        gain: param_a.clamp(0.1, 8.0),
                        threshold: param_b.clamp(0.0, 255.0).round() as u8,
                    },
                    MoshEffectKind::ByteGlitch { .. } => MoshEffectKind::ByteGlitch {
                        seed: param_b.max(0.0).round() as u64,
                        intensity: param_a.clamp(0.0, 1.0),
                        preserve_headers: flag_a,
                    },
                    MoshEffectKind::MotionTransfer { ref donor_clip_id, .. } => {
                        MoshEffectKind::MotionTransfer {
                            donor_clip_id: donor_clip_id.clone(),
                            intensity: param_a.clamp(0.5, 4.0),
                        }
                    }
                };
            }
            self.mark_dirty();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn cycle_donor_clip(&mut self, ui: &MainWindow) {
        let Some(id) = self.fx_popover_id else {
            return;
        };
        let clip_ids: Vec<String> = self
            .project
            .clips
            .iter()
            .filter(|c| !c.hidden)
            .map(|c| c.id.to_string())
            .collect();
        if self.project.effects.iter().any(|e| e.id == id) {
            self.undo_stack.push(self.project.clone());
            if let Some(fx) = self.project.effects.iter_mut().find(|e| e.id == id) {
                if let MoshEffectKind::MotionTransfer {
                    ref mut donor_clip_id,
                    ..
                } = fx.kind
                {
                    *donor_clip_id = match donor_clip_id {
                        None => clip_ids.first().cloned(),
                        Some(cur) => {
                            let pos = clip_ids.iter().position(|x| x == cur);
                            match pos {
                                Some(i) if i + 1 < clip_ids.len() => Some(clip_ids[i + 1].clone()),
                                _ => None,
                            }
                        }
                    };
                }
            }
            self.mark_dirty();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn bake_current_frame(&mut self, ui: &MainWindow) {
        let Some(ref compiled) = self.compiled_m4v else {
            return;
        };
        let frame = self.playhead_frame;
        if frame >= compiled.frame_count() as u64 {
            return;
        }
        let tf = self.project.effective_target_format();
        let (pw, ph) = self
            .project
            .clips
            .first()
            .map(|c| {
                if c.proxy_width > 0 && c.proxy_height > 0 {
                    (c.proxy_width, c.proxy_height)
                } else {
                    proxy_dimensions(&tf)
                }
            })
            .unwrap_or((960, 544));

        let m4v_bytes = compiled.to_bytes();
        let pool = BufferPool::new(4);
        let Ok(yuv_frame) = decode_single_frame_m4v(&m4v_bytes, frame, pw, ph, &pool) else {
            self.status_text = "Bake failed: decode error".to_string();
            return;
        };
        let Ok(ivop_bytes) = encode_yuv420p_to_ivop(&yuv_frame.data, pw, ph, tf.fps_num, tf.fps_den)
        else {
            self.status_text = "Bake failed: encode error".to_string();
            return;
        };

        let cache_dir = std::env::temp_dir().join("moshy_proxies");
        let _ = std::fs::create_dir_all(&cache_dir);
        let baked_id = format!("baked_{}_{}", frame, self.project.alloc_id());
        let proxy_ivop_path = cache_dir.join(format!("{baked_id}.m4v"));
        if std::fs::write(&proxy_ivop_path, &ivop_bytes).is_err() {
            return;
        }

        self.undo_stack.push(self.project.clone());
        self.project
            .baked_frames
            .retain(|b| b.timeline_frame != frame);
        self.project.baked_frames.push(BakedIFrame {
            id: baked_id,
            timeline_frame: frame,
            proxy_ivop_path,
            fullres_ivop_path: None,
        });
        self.mark_dirty();
        self.status_text = format!("Baked I-Frame at F {frame}");
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn delete_baked_frame(&mut self, ui: &MainWindow) {
        let frame = self.playhead_frame;
        if !self
            .project
            .baked_frames
            .iter()
            .any(|b| b.timeline_frame == frame)
        {
            return;
        }
        self.undo_stack.push(self.project.clone());
        self.project
            .baked_frames
            .retain(|b| b.timeline_frame != frame);
        self.mark_dirty();
        self.status_text = format!("Removed baked I-Frame at F {frame}");
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn sync_fx_popover_to_ui(&self, ui: &MainWindow) {
        let Some(id) = self.fx_popover_id else {
            ui.set_fx_pop_open(false);
            return;
        };
        let Some(fx) = self.project.effects.iter().find(|e| e.id == id) else {
            ui.set_fx_pop_open(false);
            return;
        };

        ui.set_fx_pop_open(true);
        ui.set_fx_pop_title(SharedString::from(&fx.name));
        ui.set_fx_pop_enabled(fx.enabled);
        ui.set_fx_pop_fade_in(fx.fade_in_frames as i32);
        ui.set_fx_pop_fade_out(fx.fade_out_frames as i32);

        match &fx.kind {
            MoshEffectKind::DropIFrame {
                include_first_in_stream,
                preserve_frame_count,
            } => {
                ui.set_fx_pop_kind(SharedString::from("drop_i"));
                ui.set_fx_pop_flag_a(*include_first_in_stream);
                ui.set_fx_pop_flag_b(*preserve_frame_count);
            }
            MoshEffectKind::HoldPFrame {
                source_frame_offset,
                repeat_count,
            } => {
                ui.set_fx_pop_kind(SharedString::from("hold_p"));
                ui.set_fx_pop_param_a(*source_frame_offset as f32);
                ui.set_fx_pop_param_b(*repeat_count as f32);
            }
            MoshEffectKind::MotionVectorBoost { gain, threshold } => {
                ui.set_fx_pop_kind(SharedString::from("mv_boost"));
                ui.set_fx_pop_param_a(*gain);
                ui.set_fx_pop_param_b(*threshold as f32);
            }
            MoshEffectKind::ByteGlitch {
                seed,
                intensity,
                preserve_headers,
            } => {
                ui.set_fx_pop_kind(SharedString::from("byte_glitch"));
                ui.set_fx_pop_param_a(*intensity);
                ui.set_fx_pop_param_b(*seed as f32);
                ui.set_fx_pop_flag_a(*preserve_headers);
            }
            MoshEffectKind::MotionTransfer {
                donor_clip_id,
                intensity,
            } => {
                ui.set_fx_pop_kind(SharedString::from("motion_transfer"));
                ui.set_fx_pop_param_a(*intensity);
                let label = match donor_clip_id {
                    None => "Авто (другой слой)".to_string(),
                    Some(id_str) => self
                        .project
                        .clips
                        .iter()
                        .find(|c| c.id.to_string() == *id_str)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "Авто (другой слой)".to_string()),
                };
                ui.set_fx_pop_donor_label(SharedString::from(label));
            }
        }
    }

    pub fn update_fx_fades(&mut self, fade_in: i32, fade_out: i32, ui: &MainWindow) {
        let Some(id) = self.fx_popover_id else {
            return;
        };
        if self.project.effects.iter().any(|e| e.id == id) {
            self.undo_stack.push(self.project.clone());
            if let Some(fx) = self.project.effects.iter_mut().find(|e| e.id == id) {
                fx.fade_in_frames = fade_in.max(0) as u64;
                fx.fade_out_frames = fade_out.max(0) as u64;
                fx.clamp_fades();
            }
            self.mark_dirty();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn sync_clip_popover_to_ui(&self, ui: &MainWindow) {
        let Some(id) = self.clip_popover_id else {
            ui.set_clip_pop_open(false);
            return;
        };
        let Some(clip) = self.project.clips.iter().find(|c| c.id == id) else {
            ui.set_clip_pop_open(false);
            return;
        };
        ui.set_clip_pop_open(true);
        ui.set_clip_pop_title(SharedString::from(&clip.name));
        ui.set_clip_pop_reversed(clip.reversed);
        ui.set_clip_pop_speed(clip.speed);
    }

    pub fn open_clip_popover_for_selected(&mut self, ui: &MainWindow) {
        if let Some((id, TimelineBlockKind::Video)) = self.selected_item {
            self.clip_popover_id = Some(id);
            ui.set_clip_pop_x(ui.get_ctx_x());
            ui.set_clip_pop_y(ui.get_ctx_y());
            self.sync_clip_popover_to_ui(ui);
        }
    }

    pub fn close_clip_popover(&mut self, ui: &MainWindow) {
        self.clip_popover_id = None;
        ui.set_clip_pop_open(false);
    }

    pub fn toggle_clip_reverse(&mut self, ui: &MainWindow) {
        let clip_id = self.clip_popover_id.or(match self.selected_item {
            Some((id, TimelineBlockKind::Video)) => Some(id),
            _ => None,
        });
        let Some(id) = clip_id else {
            return;
        };
        if let Some(clip) = self.project.clips.iter().find(|c| c.id == id) {
            let next_rev = !clip.reversed;
            let cur_speed = clip.speed;
            self.retime_clip(id, next_rev, cur_speed, ui);
        }
    }

    pub fn set_clip_speed(&mut self, speed: f32, ui: &MainWindow) {
        let clip_id = self.clip_popover_id.or(match self.selected_item {
            Some((id, TimelineBlockKind::Video)) => Some(id),
            _ => None,
        });
        let Some(id) = clip_id else {
            return;
        };
        if let Some(clip) = self.project.clips.iter().find(|c| c.id == id) {
            let cur_rev = clip.reversed;
            self.retime_clip(id, cur_rev, speed.clamp(0.25, 4.0), ui);
        }
    }

    fn retime_clip(&mut self, clip_id: u64, reversed: bool, speed: f32, ui: &MainWindow) {
        let Some(idx) = self.project.clips.iter().position(|c| c.id == clip_id) else {
            return;
        };
        self.undo_stack.push(self.project.clone());

        let tf = self.project.effective_target_format();
        let (pw, ph) = {
            let c = &self.project.clips[idx];
            if c.proxy_width > 0 && c.proxy_height > 0 {
                (c.proxy_width, c.proxy_height)
            } else {
                proxy_dimensions_for_quality(&tf, self.preview_quality)
            }
        };

        let base_duration = self.project.clips[idx]
            .proxy_avi_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| parse_avi_mpeg4(&b).ok())
            .map(|s| s.frames.len() as u64)
            .unwrap_or_else(|| {
                ((self.project.clips[idx].duration_frames as f32) * self.project.clips[idx].speed)
                    .round()
                    .max(1.0) as u64
            });

        let others: Vec<(u64, u64)> = self
            .project
            .clips
            .iter()
            .filter(|c| c.id != clip_id)
            .map(|c| (c.timeline_start_frame, c.timeline_end_frame()))
            .collect();

        let is_retimed = reversed || (speed - 1.0).abs() > 0.01;
        let cache_dir = std::env::temp_dir().join("moshy_proxies");
        let _ = std::fs::create_dir_all(&cache_dir);

        if is_retimed {
            let retimed_path = cache_dir.join(format!("retimed_proxy_{clip_id}.avi"));
            let src_path = self.project.clips[idx].source_path.clone();
            if transcode_retimed_to_avi(
                &src_path,
                &retimed_path,
                pw,
                ph,
                tf.fps_num,
                tf.fps_den,
                reversed,
                speed,
                4,
            )
            .is_ok()
            {
                if let Ok(bytes) = std::fs::read(&retimed_path) {
                    if let Ok(stream) = parse_avi_mpeg4(&bytes) {
                        self.parsed_streams.insert(clip_id, stream);
                    }
                }
                self.project.clips[idx].retimed_proxy_avi_path = Some(retimed_path);
            }
        } else {
            self.project.clips[idx].retimed_proxy_avi_path = None;
            if let Some(ref orig_proxy) = self.project.clips[idx].proxy_avi_path {
                if let Ok(bytes) = std::fs::read(orig_proxy) {
                    if let Ok(stream) = parse_avi_mpeg4(&bytes) {
                        self.parsed_streams.insert(clip_id, stream);
                    }
                }
            }
        }

        let desired_dur = ((base_duration as f32) / speed).round().max(1.0) as u64;
        let start = self.project.clips[idx].timeline_start_frame;
        self.project.clips[idx].reversed = reversed;
        self.project.clips[idx].speed = speed;
        self.project.clips[idx].duration_frames =
            clamp_trim_right_non_overlapping(start, desired_dur, &others);

        self.mark_dirty();
        self.status_text = format!(
            "Retimed clip: {} {:.2}x",
            if reversed { "REV" } else { "FWD" },
            speed
        );
        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn new_project(&mut self, ui: &MainWindow) {
        self.cleanup_audio_cache();
        self.clip_popover_id = None;
        self.project = MoshyProject::new("Untitled", None);
        self.project_path = None;
        self.undo_stack.clear();
        self.parsed_streams.clear();
        self.compiled_m4v = None;
        self.selected_item = None;
        self.fx_popover_id = None;
        self.dirty = false;
        self.last_modified_at = Instant::now();
        self.playhead_frame = 0;
        self.prerender_cancel.store(true, Ordering::SeqCst);
        self.prerender_status = "idle".to_string();
        self.prerender_dirty_at = None;
        self.status_text = "New project".to_string();
        let _ = self.worker.clear_cache();
        ui.set_has_frame(false);
        self.sync_all_to_ui(ui);
    }

    fn record_recent_project(&mut self, path: &Path) {
        let format_label = self.format_badge();
        self.recent_projects
            .record(self.project.name.clone(), path.to_path_buf(), format_label);
        let _ = self.recent_projects.save();
    }

    pub fn open_recent_project(&mut self, index: usize, ui: &MainWindow) {
        let Some(entry) = self.recent_projects.entries().get(index).cloned() else {
            return;
        };
        if !entry.path.exists() {
            self.recent_projects.remove_path(&entry.path);
            let _ = self.recent_projects.save();
            self.status_text = "Файл проекта не найден".to_string();
            self.topbar_notice = "Файл проекта не найден".to_string();
            self.topbar_notice_until = Some(Instant::now() + Duration::from_secs(3));
            self.sync_project_to_ui(ui);
            return;
        }
        self.open_project_from_path(entry.path, ui);
    }

    pub fn clear_recent_projects(&mut self, ui: &MainWindow) {
        self.recent_projects.clear();
        let _ = self.recent_projects.save();
        self.sync_project_to_ui(ui);
    }

    pub fn open_project_from_path(&mut self, path: PathBuf, ui: &MainWindow) {
        match MoshyProject::load(&path) {
            Ok(proj) => {
                self.cleanup_audio_cache();
                self.clip_popover_id = None;
                self.project = proj;
                self.project_path = Some(path.clone());
                self.undo_stack.clear();
                self.parsed_streams.clear();
                self.compiled_m4v = None;
                self.selected_item = None;
                self.fx_popover_id = None;
                self.dirty = false;
                self.last_modified_at = Instant::now();
                self.playhead_frame = 0;
                self.status_text = "Project loaded".to_string();
                self.record_recent_project(&path);
                ui.set_has_frame(false);
                self.rebuild_and_load_m4v();
                self.sync_all_to_ui(ui);
            }
            Err(e) => {
                self.status_text = format!("Open failed: {e}");
                self.sync_project_to_ui(ui);
            }
        }
    }

    pub fn save_project_existing(&mut self, ui: &MainWindow) -> bool {
        let Some(path) = self.project_path.clone() else {
            return false;
        };
        match self.project.save(&path) {
            Ok(()) => {
                self.dirty = false;
                self.last_modified_at = Instant::now();
                self.status_text = "Saved".to_string();
                self.record_recent_project(&path);
            }
            Err(e) => {
                self.status_text = format!("Save failed: {e}");
            }
        }
        self.sync_project_to_ui(ui);
        true
    }

    pub fn save_project_to_path(&mut self, path: PathBuf, ui: &MainWindow) {
        match self.project.save(&path) {
            Ok(()) => {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    self.project.name = stem.to_string();
                }
                self.project_path = Some(path.clone());
                self.dirty = false;
                self.last_modified_at = Instant::now();
                self.status_text = "Saved".to_string();
                self.record_recent_project(&path);
            }
            Err(e) => {
                self.status_text = format!("Save failed: {e}");
            }
        }
        self.sync_project_to_ui(ui);
    }

    /// Atomically autosaves ONLY when `project_path` is `Some(_)`, `dirty` is true,
    /// no pointer drag/export is active, and at least 45s have elapsed since last change.
    pub fn maybe_autosave_at(&mut self, now: Instant) -> bool {
        if !self.settings.autosave_enabled {
            return false;
        }
        let Some(ref target_path) = self.project_path else {
            return false;
        };
        if !self.dirty || self.active_drag.is_some() || self.scrubbing_drag || self.exporting {
            return false;
        }
        if now.duration_since(self.last_modified_at) < self.settings.autosave_interval() {
            return false;
        }

        let Ok(json) = serde_json::to_string_pretty(&self.project) else {
            return false;
        };

        let mut tmp_os = target_path.as_os_str().to_os_string();
        tmp_os.push(".autosave.tmp");
        let tmp_path = PathBuf::from(tmp_os);

        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp_path)?;
            f.write_all(json.as_bytes())?;
            f.flush()?;
            std::fs::rename(&tmp_path, target_path)?;
            Ok(())
        })();

        match write_res {
            Ok(()) => {
                self.dirty = false;
                self.last_modified_at = now;
                self.topbar_notice = if self.is_ru() {
                    "Автосохранено".to_string()
                } else {
                    "Autosaved".to_string()
                };
                self.topbar_notice_until = Some(now + Duration::from_secs(3));
                true
            }
            Err(_) => {
                let _ = std::fs::remove_file(&tmp_path);
                self.last_modified_at = now;
                false
            }
        }
    }

    pub fn tick_autosave(&mut self, ui: &MainWindow) {
        let now = Instant::now();
        let mut changed = self.maybe_autosave_at(now);
        if let Some(until) = self.topbar_notice_until {
            if now >= until {
                self.topbar_notice.clear();
                self.topbar_notice_until = None;
                changed = true;
            }
        }
        if changed {
            self.sync_project_to_ui(ui);
        }
    }

    pub fn paste_video_from_clipboard(&mut self, ui: &MainWindow) {
        let paths = read_clipboard_video_files();
        if paths.is_empty() {
            self.status_text = "No video files in clipboard".to_string();
            self.sync_project_to_ui(ui);
            return;
        }
        self.import_video_paths(&paths, ui);
    }

    pub fn import_video_paths(&mut self, paths: &[PathBuf], ui: &MainWindow) {
        self.import_video_paths_at(paths, None, None, ui);
    }

    pub fn import_video_paths_at(
        &mut self,
        paths: &[PathBuf],
        drop_frame: Option<u64>,
        drop_layer: Option<i32>,
        ui: &MainWindow,
    ) {
        if paths.is_empty() {
            return;
        }
        if self.media_loading {
            let msg = if self.is_ru() {
                "Дождитесь завершения текущей загрузки"
            } else {
                "Please wait for the current import to finish"
            };
            self.show_notice(msg, ui);
            return;
        }

        let cache_dir = std::env::temp_dir().join("moshy_proxies");
        let _ = std::fs::create_dir_all(&cache_dir);

        // Allocate clip IDs upfront on the UI thread so background work needs no lock.
        let jobs: Vec<(u64, PathBuf)> = paths
            .iter()
            .cloned()
            .map(|p| (self.project.alloc_id(), p))
            .collect();
        let target_format = self.project.target_format;
        let preview_quality = self.preview_quality;
        let tx = self.job_tx.clone();

        self.media_loading = true;
        self.media_load_progress = 0.0;
        let analyzing = if self.is_ru() {
            "Анализ видео..."
        } else {
            "Analyzing video..."
        };
        self.media_load_label = analyzing.to_string();
        self.media_load_large_warning = false;
        self.status_text = analyzing.to_string();
        self.sync_project_to_ui(ui);

        let total_files = jobs.len() as f32;
        thread::spawn(move || {
            let mut imported_count = 0usize;
            let mut last_err: Option<String> = None;

            for (idx, (clip_id, path)) in jobs.into_iter().enumerate() {
                let base_progress = (idx as f32) / total_files;
                let file_span = 1.0 / total_files;

                let _ = tx.send(BackgroundJobEvent::ImportProgress {
                    progress: base_progress,
                    label: "Анализ видео...".to_string(),
                    is_large_file: false,
                });

                let meta = match probe_media(&path) {
                    Ok(m) => m,
                    Err(e) => {
                        last_err = Some(format!("Probe failed: {e}"));
                        continue;
                    }
                };

                let file_size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let mut is_large_file = is_large_media_import(
                    meta.duration_secs,
                    meta.width,
                    meta.height,
                    file_size_bytes,
                );

                let target_for_proxy = target_format.unwrap_or_else(|| {
                    TargetFormat::new(meta.width, meta.height, meta.fps_num, meta.fps_den)
                });
                let (pw, ph) = proxy_dimensions_for_quality(&target_for_proxy, preview_quality);
                let proxy_profile = TranscodeProfile::Proxy540p {
                    width: pw,
                    height: ph,
                    gop_size: 999_999,
                    qscale: 4,
                };
                let proxy_path =
                    cache_dir.join(format!("clip_{clip_id}_q{}.avi", preview_quality.to_index()));

                let initial_label = if is_large_file {
                    "Большой файл · >2 мин · 0%".to_string()
                } else {
                    "Загрузка 0%".to_string()
                };
                let _ = tx.send(BackgroundJobEvent::ImportProgress {
                    progress: base_progress + 0.02 * file_span,
                    label: initial_label,
                    is_large_file,
                });

                let started = Instant::now();
                let tx_prog = tx.clone();
                let transcode_res = transcode_to_avi_with_progress(
                    &path,
                    &proxy_path,
                    &proxy_profile,
                    meta.duration_secs,
                    |pct| {
                        let elapsed = started.elapsed().as_secs_f64();
                        if !is_large_file && pct > 0.03 {
                            let eta = elapsed / (pct as f64) * (1.0 - pct as f64);
                            if eta > 120.0 {
                                is_large_file = true;
                            }
                        }
                        let mapped = base_progress + (0.02 + pct * 0.86) * file_span;
                        let percent_int = (mapped * 100.0).round().clamp(0.0, 99.0) as u32;
                        let label = if is_large_file {
                            format!("Большой файл · >2 мин · {percent_int}%")
                        } else {
                            format!("Загрузка {percent_int}%")
                        };
                        let _ = tx_prog.send(BackgroundJobEvent::ImportProgress {
                            progress: mapped,
                            label,
                            is_large_file,
                        });
                    },
                );

                if let Err(e) = transcode_res {
                    last_err = Some(format!("Transcode failed: {e}"));
                    continue;
                }

                let proxy_meta = probe_media(&proxy_path).ok();
                let actual_pw = proxy_meta.as_ref().map(|m| m.width).unwrap_or(pw);
                let actual_ph = proxy_meta.as_ref().map(|m| m.height).unwrap_or(ph);

                let stream = match std::fs::read(&proxy_path).and_then(|b| {
                    parse_avi_mpeg4(&b)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                }) {
                    Ok(s) => s,
                    Err(e) => {
                        last_err = Some(format!("AVI parse failed: {e}"));
                        continue;
                    }
                };

                let audio_wav_path = if meta.has_audio {
                    let _ = tx.send(BackgroundJobEvent::ImportProgress {
                        progress: base_progress + 0.92 * file_span,
                        label: if is_large_file {
                            "Большой файл · Аудио...".to_string()
                        } else {
                            "Аудио...".to_string()
                        },
                        is_large_file,
                    });
                    let wav_path = cache_dir.join(format!("audio_{clip_id}.wav"));
                    if extract_audio_wav(&path, &wav_path).is_ok() {
                        Some(wav_path)
                    } else {
                        None
                    }
                } else {
                    None
                };

                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clip")
                    .to_string();
                let duration_frames = stream.frames.len() as u64;

                let clip = VideoClip {
                    id: clip_id,
                    name,
                    source_path: path,
                    proxy_avi_path: Some(proxy_path),
                    full_avi_path: None,
                    timeline_start_frame: 0,
                    source_in_frame: 0,
                    duration_frames,
                    width: meta.width,
                    height: meta.height,
                    fps_num: meta.fps_num,
                    fps_den: meta.fps_den,
                    proxy_width: actual_pw,
                    proxy_height: actual_ph,
                    layer: 0,
                    drop_leading_iframe: false,
                    audio_wav_path,
                    hidden: false,
                    reversed: false,
                    speed: 1.0,
                    retimed_proxy_avi_path: None,
                };

                let _ = tx.send(BackgroundJobEvent::ImportClipReady {
                    clip: Box::new(clip),
                    stream,
                    drop_frame,
                    drop_layer,
                });
                imported_count += 1;
            }

            let _ = tx.send(BackgroundJobEvent::ImportDone {
                imported_count,
                error: last_err,
            });
        });
    }

    pub fn prepare_export_name(&mut self, ui: &MainWindow) -> Option<String> {
        if self.exporting {
            return None;
        }
        if self.project.clips.is_empty() {
            self.status_text = "Nothing to export".to_string();
            self.sync_project_to_ui(ui);
            return None;
        }
        Some(self.project.name.clone())
    }

    pub fn export_mp4_to_path(&mut self, out_path: PathBuf, ui: &MainWindow) {
        if self.exporting || self.project.clips.is_empty() {
            return;
        }
        if let Some(parent) = out_path.parent() {
            self.settings.last_export_dir = Some(parent.to_path_buf());
            self.save_settings_quietly();
        }

        let encoder = self.encoder;
        let project_clone = self.project.clone();
        let fallback_bytes = self.compiled_m4v.as_ref().map(|c| c.to_bytes());
        let tx = self.job_tx.clone();
        self.exporting = true;
        self.export_status = format!("Экспорт ({})...", self.encoder_badge());
        self.status_text = self.export_status.clone();
        self.sync_project_to_ui(ui);

        thread::spawn(move || {
            let cache_dir = std::env::temp_dir().join("moshy_proxies");
            let _ = std::fs::create_dir_all(&cache_dir);
            let tf = project_clone.effective_target_format();

            let mut full_streams: HashMap<u64, Mpeg4Stream> = HashMap::new();
            let mut full_res_ok = true;

            for clip in &project_clone.clips {
                let full_path = if clip.is_retimed() {
                    let p = cache_dir.join(format!("retimed_fullres_{}.avi", clip.id));
                    if transcode_retimed_to_avi(
                        &clip.source_path,
                        &p,
                        tf.width,
                        tf.height,
                        tf.fps_num,
                        tf.fps_den,
                        clip.reversed,
                        clip.speed,
                        2,
                    )
                    .is_err()
                    {
                        full_res_ok = false;
                        break;
                    }
                    p
                } else {
                    let p = clip
                        .full_avi_path
                        .clone()
                        .unwrap_or_else(|| cache_dir.join(format!("clip_{}_full.avi", clip.id)));
                    if !p.exists() {
                        let profile = TranscodeProfile::FullResAvi {
                            width: tf.width,
                            height: tf.height,
                            fps_num: tf.fps_num,
                            fps_den: tf.fps_den,
                            gop_size: 999_999,
                            qscale: 2,
                        };
                        if transcode_to_avi(&clip.source_path, &p, &profile).is_err() {
                            full_res_ok = false;
                            break;
                        }
                    }
                    p
                };

                match std::fs::read(&full_path).and_then(|b| {
                    parse_avi_mpeg4(&b)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                }) {
                    Ok(s) => {
                        full_streams.insert(clip.id, s);
                    }
                    Err(_) => {
                        full_res_ok = false;
                        break;
                    }
                }
            }

            let m4v_bytes = if full_res_ok {
                let mut project_for_export = project_clone.clone();
                if let Some(ref proxy_m4v) = fallback_bytes {
                    let (pw, ph) = project_for_export
                        .clips
                        .first()
                        .map(|c| {
                            if c.proxy_width > 0 && c.proxy_height > 0 {
                                (c.proxy_width, c.proxy_height)
                            } else {
                                proxy_dimensions(&tf)
                            }
                        })
                        .unwrap_or((960, 544));
                    let pool = BufferPool::new(4);
                    for baked in &mut project_for_export.baked_frames {
                        let needs_full = baked
                            .fullres_ivop_path
                            .as_ref()
                            .is_none_or(|p| !p.exists());
                        if needs_full {
                            if let Ok(yuv) = decode_single_frame_m4v(
                                proxy_m4v,
                                baked.timeline_frame,
                                pw,
                                ph,
                                &pool,
                            ) {
                                if let Ok(full_ivop) = scale_yuv420p_to_ivop(
                                    &yuv.data,
                                    pw,
                                    ph,
                                    tf.width,
                                    tf.height,
                                    tf.fps_num,
                                    tf.fps_den,
                                ) {
                                    let full_path =
                                        cache_dir.join(format!("{}_fullres.m4v", baked.id));
                                    if std::fs::write(&full_path, &full_ivop).is_ok() {
                                        baked.fullres_ivop_path = Some(full_path);
                                    }
                                }
                            }
                        }
                    }
                }
                let refs: HashMap<u64, &Mpeg4Stream> =
                    full_streams.iter().map(|(&id, s)| (id, s)).collect();
                let black = generate_black_frame_packets(
                    tf.width,
                    tf.height,
                    tf.fps_num,
                    tf.fps_den,
                )
                .ok();
                compile_project_for_export(&project_for_export, &refs, black.as_ref())
                    .map(|c| c.to_bytes())
                    .ok()
                    .or(fallback_bytes)
            } else {
                fallback_bytes
            };

            let evt = match m4v_bytes {
                Some(bytes) => {
                    match export_mp4_with_audio(&bytes, &project_clone, &out_path, encoder, 18) {
                        Ok(()) => BackgroundJobEvent::ExportDone {
                            message: format!("Exported ({})", encoder.ffmpeg_name()),
                        },
                        Err(e) => BackgroundJobEvent::ExportDone {
                            message: format!("Export failed: {e}"),
                        },
                    }
                }
                None => BackgroundJobEvent::ExportDone {
                    message: "Export failed: no compiled stream".to_string(),
                },
            };
            let _ = tx.send(evt);
        });
    }

    pub fn trigger_prerender(&mut self, ui: &MainWindow) {
        self.prerender_dirty_at = None;
        let Some(ref compiled) = self.compiled_m4v else {
            self.status_text = "Nothing to prerender".to_string();
            self.sync_project_to_ui(ui);
            return;
        };

        // Cancel any previous in-flight prerender
        self.prerender_cancel.store(true, Ordering::SeqCst);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.prerender_cancel = Arc::clone(&cancel_flag);

        let gen_id = self.generation;
        let bytes = compiled.to_bytes();
        let cache_dir = std::env::temp_dir().join("moshy_proxies");
        let _ = std::fs::create_dir_all(&cache_dir);
        let out_path = cache_dir.join(format!("prerender_gen_{gen_id}.yuv"));
        let tx = self.job_tx.clone();

        self.prerender_status = "rendering".to_string();
        self.status_text = "Prerendering Raw YUV...".to_string();
        self.sync_project_to_ui(ui);
        self.sync_player_to_ui(ui);

        thread::spawn(move || {
            let evt = match prerender_raw_yuv_cancellable(&bytes, &out_path, &cancel_flag) {
                Ok(()) => BackgroundJobEvent::PrerenderDone {
                    generation: gen_id,
                    ok: true,
                    yuv_path: Some(out_path),
                    message: "Raw YUV prerender ready (<1ms seek)".to_string(),
                },
                Err(moshy_core::MoshyError::Cancelled) => return,
                Err(e) => BackgroundJobEvent::PrerenderDone {
                    generation: gen_id,
                    ok: false,
                    yuv_path: None,
                    message: format!("Prerender failed: {e}"),
                },
            };
            let _ = tx.send(evt);
        });
    }

    fn sync_audio_playback_state(&self) {
        let normal_play =
            self.playback.is_playing && (self.playback.speed - 1.0).abs() < 0.01;
        if normal_play {
            self.audio_engine.seek_to_frame(self.playhead_frame);
            self.audio_engine.set_playing(true);
        } else {
            self.audio_engine.set_playing(false);
            self.audio_engine.seek_to_frame(self.playhead_frame);
        }
    }

    pub fn toggle_play_pause(&mut self, ui: &MainWindow) {
        if self.prerender_status == "rendering" {
            return;
        }
        self.playback.toggle_play_pause();
        self.sync_audio_playback_state();
        self.sync_player_to_ui(ui);
    }

    pub fn shuttle_j(&mut self, ui: &MainWindow) {
        if self.prerender_status == "rendering" {
            return;
        }
        self.playback.shuttle_j();
        self.sync_audio_playback_state();
        self.sync_player_to_ui(ui);
    }

    pub fn shuttle_k(&mut self, ui: &MainWindow) {
        self.playback.shuttle_k();
        self.sync_audio_playback_state();
        self.sync_player_to_ui(ui);
    }

    pub fn shuttle_l(&mut self, ui: &MainWindow) {
        if self.prerender_status == "rendering" {
            return;
        }
        self.playback.shuttle_l();
        self.sync_audio_playback_state();
        self.sync_player_to_ui(ui);
    }

    pub fn step_seconds(&mut self, secs: i32, ui: &MainWindow) {
        let fps = self.project.effective_target_format().fps();
        let delta = (secs as f64 * fps).round() as i64;
        let total = self
            .compiled_m4v
            .as_ref()
            .map(|c| c.frame_count() as u64)
            .unwrap_or_else(|| self.project.total_duration_frames());
        let max_frame = total.saturating_sub(1);
        let target = (self.playhead_frame as i64 + delta).clamp(0, max_frame as i64) as u64;
        self.scrub_to_frame(target, ui);
    }

    pub fn select_preview_quality(&mut self, idx: i32, ui: &MainWindow) {
        let new_q = PreviewQuality::from_index(idx.max(0) as usize);
        if new_q == self.preview_quality {
            return;
        }
        self.preview_quality = new_q;
        self.playback.shuttle_k();

        let cache_dir = std::env::temp_dir().join("moshy_proxies");
        let _ = std::fs::create_dir_all(&cache_dir);
        let tf = self.project.effective_target_format();
        let (pw, ph) = proxy_dimensions_for_quality(&tf, new_q);

        for clip in &mut self.project.clips {
            let key = (clip.id, new_q);
            let proxy_path = if let Some(cached) = self.proxy_cache.get(&key) {
                if cached.exists() {
                    cached.clone()
                } else {
                    cache_dir.join(format!("clip_{}_q{}.avi", clip.id, new_q.to_index()))
                }
            } else {
                cache_dir.join(format!("clip_{}_q{}.avi", clip.id, new_q.to_index()))
            };

            if !proxy_path.exists() {
                let profile = TranscodeProfile::Proxy540p {
                    width: pw,
                    height: ph,
                    gop_size: 999_999,
                    qscale: 4,
                };
                if transcode_to_avi(&clip.source_path, &proxy_path, &profile).is_err() {
                    continue;
                }
            }

            self.proxy_cache.insert(key, proxy_path.clone());
            if let Ok(bytes) = std::fs::read(&proxy_path) {
                if let Ok(stream) = parse_avi_mpeg4(&bytes) {
                    self.parsed_streams.insert(clip.id, stream);
                }
            }
            let meta = probe_media(&proxy_path).ok();
            clip.proxy_width = meta.as_ref().map(|m| m.width).unwrap_or(pw);
            clip.proxy_height = meta.as_ref().map(|m| m.height).unwrap_or(ph);
            clip.proxy_avi_path = Some(proxy_path);
        }

        self.rebuild_and_load_m4v();
        self.sync_all_to_ui(ui);
    }

    pub fn toggle_loop(&mut self, ui: &MainWindow) {
        self.playback.loop_enabled = !self.playback.loop_enabled;
        self.sync_player_to_ui(ui);
    }

    pub fn toggle_motion_vectors(&mut self, ui: &MainWindow) {
        self.show_motion_vectors = !self.show_motion_vectors;
        self.sync_player_to_ui(ui);
    }

    pub fn jump_home(&mut self, ui: &MainWindow) {
        if let Some((start, _)) = self.project.timeline_bounds() {
            self.scrub_to_frame(start.max(0) as u64, ui);
        } else {
            self.scrub_to_frame(0, ui);
        }
    }

    pub fn jump_end(&mut self, ui: &MainWindow) {
        if let Some((_, end)) = self.project.timeline_bounds() {
            self.scrub_to_frame(end.saturating_sub(1).max(0) as u64, ui);
        } else {
            let total = self
                .compiled_m4v
                .as_ref()
                .map(|c| c.frame_count() as u64)
                .unwrap_or(0);
            self.scrub_to_frame(total.saturating_sub(1), ui);
        }
    }

    pub fn tick_playback(&mut self, dt_secs: f64, ui: &MainWindow) {
        if let Some(dirty_at) = self.prerender_dirty_at {
            if dirty_at.elapsed() >= Duration::from_millis(300) {
                self.trigger_prerender(ui);
            }
        }

        let Some((bounds_start, bounds_end)) = self.project.timeline_bounds() else {
            if self.playback.is_playing {
                self.playback.is_playing = false;
                self.audio_engine.set_playing(false);
                self.sync_player_to_ui(ui);
            }
            return;
        };
        let min_f = bounds_start.max(0) as u64;
        let max_f = bounds_end.max(0) as u64;
        let fps = self.project.effective_target_format().fps();
        let was_playing = self.playback.is_playing;
        let prev_frame = self.playhead_frame;
        if let Some(mut next_frame) = self.playback.tick(dt_secs, fps, self.playhead_frame, max_f) {
            if next_frame < min_f {
                next_frame = min_f;
            }
            if next_frame < prev_frame && self.playback.is_playing {
                self.audio_engine.seek_to_frame(next_frame);
            }
            self.scrub_to_frame(next_frame, ui);
        } else if was_playing && !self.playback.is_playing {
            self.audio_engine.set_playing(false);
            self.sync_player_to_ui(ui);
        }
    }

    pub fn undo(&mut self, ui: &MainWindow) {
        if let Some(prev) = self.undo_stack.undo(self.project.clone()) {
            self.project = prev;
            self.mark_dirty();
            self.status_text = "Undo".to_string();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn redo(&mut self, ui: &MainWindow) {
        if let Some(next) = self.undo_stack.redo(self.project.clone()) {
            self.project = next;
            self.mark_dirty();
            self.status_text = "Redo".to_string();
            self.rebuild_and_load_m4v();
            self.sync_all_to_ui(ui);
        }
    }

    pub fn rebuild_and_load_m4v(&mut self) {
        self.audio_engine.sync_project(&self.project);
        for clip in &self.project.clips {
            if let std::collections::hash_map::Entry::Vacant(e) = self.parsed_streams.entry(clip.id) {
                if let Some(proxy) = clip.effective_proxy_path() {
                    if let Ok(bytes) = std::fs::read(proxy) {
                        if let Ok(stream) = parse_avi_mpeg4(&bytes) {
                            e.insert(stream);
                        }
                    }
                }
            }
        }

        // Invalidate previous prerender file & cancel any active prerender job
        self.prerender_cancel.store(true, Ordering::SeqCst);
        let old_yuv = std::env::temp_dir()
            .join("moshy_proxies")
            .join(format!("prerender_gen_{}.yuv", self.generation));
        let _ = std::fs::remove_file(old_yuv);
        let _ = self.worker.clear_cache();

        if self.project.clips.is_empty() {
            self.compiled_m4v = None;
            self.prerender_status = "idle".to_string();
            self.prerender_dirty_at = None;
            return;
        }

        let tf = self.project.effective_target_format();
        let (w, h) = self
            .project
            .clips
            .first()
            .map(|c| {
                if c.proxy_width > 0 && c.proxy_height > 0 {
                    (c.proxy_width, c.proxy_height)
                } else {
                    proxy_dimensions(&tf)
                }
            })
            .unwrap_or((960, 544));

        let black_key = (w, h, tf.fps_num, tf.fps_den);
        if let std::collections::hash_map::Entry::Vacant(e) =
            self.black_packets_cache.entry(black_key)
        {
            if let Ok(bp) = generate_black_frame_packets(w, h, tf.fps_num, tf.fps_den) {
                e.insert(bp);
            }
        }
        let black = self.black_packets_cache.get(&black_key);

        let refs: HashMap<u64, &Mpeg4Stream> =
            self.parsed_streams.iter().map(|(&id, s)| (id, s)).collect();
        if let Ok(compiled) = compile_project_with_black(&self.project, &refs, black) {
            self.generation += 1;
            self.prerender_status = "idle".to_string();
            self.prerender_dirty_at = Some(Instant::now());

            let _ = self
                .worker
                .load_compiled(self.generation, compiled.clone(), w, h);
            self.compiled_m4v = Some(compiled);
            let _ = self.worker.request_scrub(self.playhead_frame);
        } else {
            self.compiled_m4v = None;
            self.prerender_status = "idle".to_string();
            self.prerender_dirty_at = None;
        }
    }

    pub fn poll_worker_events(&mut self, ui: &MainWindow) {
        while let Ok(evt) = self.worker_rx.try_recv() {
            match evt {
                WorkerEvent::FrameReady {
                    generation,
                    width,
                    height,
                    rgba,
                    ..
                } => {
                    if generation == self.generation {
                        let pixel_buf =
                            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
                        ui.set_frame_image(Image::from_rgba8(pixel_buf));
                        ui.set_has_frame(true);
                    }
                }
                WorkerEvent::Telemetry(t) => {
                    if !self.exporting {
                        let mb = t.cache_bytes as f64 / (1024.0 * 1024.0);
                        self.status_text = format!("Cache: {:.1} MB • {:.1} ms", mb, t.last_decode_ms);
                    }
                    let avail_mb = query_available_system_ram_mb();
                    let new_warn = if avail_mb > 0.0 && avail_mb < 1024.0 {
                        format!("⚠ Мало ОЗУ: {} МБ", avail_mb.round() as u64)
                    } else {
                        String::new()
                    };
                    if new_warn != self.low_ram_warning {
                        self.low_ram_warning = new_warn;
                        ui.set_low_ram_warning(SharedString::from(&self.low_ram_warning));
                    }
                }
                WorkerEvent::Error(err) => {
                    self.status_text = err;
                }
            }
        }

        while let Ok(job_evt) = self.job_rx.try_recv() {
            match job_evt {
                BackgroundJobEvent::PrerenderDone {
                    generation,
                    ok,
                    yuv_path,
                    message,
                } => {
                    if generation == self.generation {
                        self.prerender_status = if ok { "ready" } else { "idle" }.to_string();
                        self.status_text = message;
                        if ok {
                            if let Some(path) = yuv_path {
                                let _ = self.worker.set_prerender_yuv(generation, path);
                            }
                        }
                        self.sync_project_to_ui(ui);
                        self.sync_player_to_ui(ui);
                    }
                }
                BackgroundJobEvent::ImportProgress {
                    progress,
                    label,
                    is_large_file,
                } => {
                    self.media_loading = true;
                    self.media_load_progress = progress.clamp(0.0, 1.0);
                    self.media_load_label = label;
                    self.media_load_large_warning = is_large_file;
                    ui.set_media_loading(true);
                    ui.set_media_load_progress(self.media_load_progress);
                    ui.set_media_load_label(SharedString::from(&self.media_load_label));
                    ui.set_media_load_large_warning(self.media_load_large_warning);
                }
                BackgroundJobEvent::ImportClipReady {
                    mut clip,
                    stream,
                    drop_frame,
                    drop_layer,
                } => {
                    self.undo_stack.push(self.project.clone());
                    let start_frame = drop_frame.unwrap_or_else(|| self.project.total_duration_frames());
                    clip.timeline_start_frame = start_frame;
                    if let Some(layer) = drop_layer {
                        clip.layer = layer;
                    }
                    let clip_id = clip.id;
                    if let Some(ref proxy_path) = clip.proxy_avi_path {
                        self.proxy_cache
                            .insert((clip_id, self.preview_quality), proxy_path.clone());
                    }
                    self.project.add_clip(*clip);
                    self.parsed_streams.insert(clip_id, stream);
                    self.selected_item = Some((clip_id, TimelineBlockKind::Video));
                    self.mark_dirty();
                    self.rebuild_and_load_m4v();
                    self.sync_all_to_ui(ui);
                }
                BackgroundJobEvent::ImportDone {
                    imported_count,
                    error,
                } => {
                    self.media_loading = false;
                    self.media_load_progress = 0.0;
                    self.media_load_label.clear();
                    self.media_load_large_warning = false;
                    if imported_count > 0 {
                        self.status_text = format!("Imported {imported_count} clip(s)");
                    } else if let Some(err) = error {
                        self.status_text = err.clone();
                        self.show_notice(err, ui);
                    }
                    self.sync_all_to_ui(ui);
                }
                BackgroundJobEvent::ExportDone { message } => {
                    self.exporting = false;
                    self.export_status = String::new();
                    self.status_text = message;
                    self.sync_project_to_ui(ui);
                }
                BackgroundJobEvent::UpdateCheckDone { result, silent } => {
                    if !silent {
                        self.update_checking = false;
                    }
                    match result {
                        UpdateCheckResult::UpToDate { version } => {
                            if !silent {
                                self.update_available = false;
                                self.update_latest_version.clear();
                                self.update_release_url = None;
                                self.update_status = if self.is_ru() {
                                    format!("Установлена актуальная версия (v{version})")
                                } else {
                                    format!("You are up to date (v{version})")
                                };
                                self.sync_settings_to_ui(ui);
                            }
                        }
                        UpdateCheckResult::Available { latest, url } => {
                            self.update_available = true;
                            self.update_latest_version = latest.clone();
                            self.update_release_url = Some(url);
                            self.update_status = if self.is_ru() {
                                format!("Доступно обновление: v{latest}")
                            } else {
                                format!("Update available: v{latest}")
                            };
                            self.sync_settings_to_ui(ui);
                        }
                        UpdateCheckResult::Error(err) => {
                            if !silent {
                                self.update_available = false;
                                self.update_latest_version.clear();
                                self.update_release_url = None;
                                self.update_status = if self.is_ru() {
                                    format!("Ошибка проверки: {err}")
                                } else {
                                    format!("Update check failed: {err}")
                                };
                                self.sync_settings_to_ui(ui);
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.cleanup_audio_cache();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_autosave_skips_unsaved_and_saves_dirty_persisted_project() {
        let temp_dir = std::env::temp_dir().join(format!(
            "moshy_autosave_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let proj_path = temp_dir.join("test_proj.moshy");

        let mut st = AppState::new();
        st.project_path = None;
        st.dirty = true;
        let future = st.last_modified_at + AUTOSAVE_INTERVAL + Duration::from_secs(5);

        // 1) Unsaved project (Untitled*): autosave MUST NOT run.
        assert!(!st.maybe_autosave_at(future));
        assert!(st.dirty);
        assert!(!proj_path.exists());

        // 2) Saved project with no dirty flag: autosave MUST NOT run.
        st.project.save(&proj_path).unwrap();
        st.project_path = Some(proj_path.clone());
        st.dirty = false;
        assert!(!st.maybe_autosave_at(future));

        // 3) Saved project with dirty=true, before 45s elapsed: MUST NOT run.
        st.mark_dirty();
        assert!(!st.maybe_autosave_at(st.last_modified_at + Duration::from_secs(10)));
        assert!(st.dirty);

        // 4) Saved project with dirty=true, after 45s elapsed: atomically saves & clears dirty.
        st.project.name = "Updated Autosave".to_string();
        let after_45s = st.last_modified_at + AUTOSAVE_INTERVAL + Duration::from_secs(1);
        assert!(st.maybe_autosave_at(after_45s));
        assert!(!st.dirty);
        assert_eq!(st.topbar_notice, "Автосохранено");

        let reloaded = MoshyProject::load(&proj_path).unwrap();
        assert_eq!(reloaded.name, "Updated Autosave");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_empty_to_one_clip_context_transition_produces_single_aligned_row() {
        let mut st = AppState::new();
        assert!(compute_layer_rows(&st.project, &st.camera, None, None).is_empty());

        st.context_world_frame = 24;
        st.context_layer = -2;
        let cid = st.project.add_clip(VideoClip {
            id: 0,
            name: "first.mp4".into(),
            source_path: PathBuf::from("first.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: st.context_world_frame,
            source_in_frame: 0,
            duration_frames: 60,
            width: 1280,
            height: 720,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: st.context_layer,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        st.selected_item = Some((cid, TimelineBlockKind::Video));

        let rows = compute_layer_rows(&st.project, &st.camera, None, Some(st.context_layer));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].layer, -2);
        assert!(rows[0].has_media);
        assert!(rows[0].is_selected);

        let (videos, effects) = project_all_blocks(&st.project, &st.camera, st.selected_item);
        assert_eq!(videos.len(), 1);
        assert!(effects.is_empty());
        assert_eq!(rows[0].y, videos[0].y);
        assert_eq!(rows[0].height, videos[0].h);
    }
}
