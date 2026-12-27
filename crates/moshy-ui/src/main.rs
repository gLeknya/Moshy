#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_state;
mod canvas;
mod clipboard_win;
mod file_drop_win;
mod playback;
mod recent_projects;
mod settings;
mod timeline_items;
mod updater;
mod win_backdrop;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use crate::app_state::AppState;
use crate::file_drop_win::FileDropWatcher;
use crate::settings::StartupBehavior;
use crate::timeline_items::target_layer_for_screen_y;
use crate::win_backdrop::{
    apply_win11_backdrop, extract_hwnd_isize, is_window_maximized, minimize_window,
    start_native_drag, toggle_maximize, BackdropKind,
};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    apply_win11_backdrop(ui.window(), BackdropKind::Acrylic);
    ui.set_app_version(slint::SharedString::from(format!(
        "Moshy v{}",
        env!("CARGO_PKG_VERSION")
    )));

    let state = Rc::new(RefCell::new(AppState::new()));
    state.borrow().sync_all_to_ui(&ui);
    if let Some(startup_proj) = updater::find_startup_moshy_file(std::env::args().skip(1)) {
        state
            .borrow_mut()
            .open_project_from_path(startup_proj, &ui);
    } else {
        let maybe_last = {
            let st = state.borrow();
            if st.settings.startup_behavior == StartupBehavior::OpenLastProject {
                st.recent_projects
                    .entries()
                    .iter()
                    .find(|e| e.path.is_file())
                    .map(|e| e.path.clone())
            } else {
                None
            }
        };
        if let Some(last_proj) = maybe_last {
            state.borrow_mut().open_project_from_path(last_proj, &ui);
        }
    }

    // Window controls
    {
        let ui_weak = ui.as_weak();
        ui.on_request_window_drag(move || {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(hwnd) = extract_hwnd_isize(ui.window()) {
                    let ui_weak2 = ui.as_weak();
                    let _ = slint::invoke_from_event_loop(move || {
                        start_native_drag(hwnd);
                        if let Some(ui) = ui_weak2.upgrade() {
                            ui.set_window_maximized(is_window_maximized(ui.window()));
                            ui.invoke_focus_root();
                        }
                    });
                }
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_minimize_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                minimize_window(ui.window());
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_maximize(move || {
            if let Some(ui) = ui_weak.upgrade() {
                toggle_maximize(ui.window());
                ui.set_window_maximized(is_window_maximized(ui.window()));
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.hide();
            }
        });
    }

    // Project / Import / Export / Edit menu actions
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_new_project(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().new_project(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_project(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_ctx_open(false);
                ui.invoke_focus_root();
                let state = Rc::clone(&state);
                let ui_weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let Some(path) = rfd::FileDialog::new()
                        .add_filter("Moshy Project", &["moshy"])
                        .pick_file()
                    else {
                        return;
                    };
                    if let Some(ui) = ui_weak.upgrade() {
                        state.borrow_mut().open_project_from_path(path, &ui);
                    }
                });
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_recent_project(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                if idx >= 0 {
                    state.borrow_mut().open_recent_project(idx as usize, &ui);
                }
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_clear_recent_projects(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().clear_recent_projects(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_save_project(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let saved = state.borrow_mut().save_project_existing(&ui);
                if saved {
                    return;
                }
                let (projects_dir, proj_name) = {
                    let st = state.borrow();
                    (
                        st.settings
                            .effective_projects_dir(&st.app_dirs.projects_dir),
                        st.project.name.clone(),
                    )
                };
                let state = Rc::clone(&state);
                let ui_weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let Some(path) = rfd::FileDialog::new()
                        .add_filter("Moshy Project", &["moshy"])
                        .set_directory(&projects_dir)
                        .set_file_name(format!("{proj_name}.moshy"))
                        .save_file()
                    else {
                        return;
                    };
                    if let Some(ui) = ui_weak.upgrade() {
                        state.borrow_mut().save_project_to_path(path, &ui);
                    }
                });
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_save_project_as(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let (projects_dir, proj_name) = {
                    let st = state.borrow();
                    (
                        st.settings
                            .effective_projects_dir(&st.app_dirs.projects_dir),
                        st.project.name.clone(),
                    )
                };
                let state = Rc::clone(&state);
                let ui_weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let Some(path) = rfd::FileDialog::new()
                        .add_filter("Moshy Project", &["moshy"])
                        .set_directory(&projects_dir)
                        .set_file_name(format!("{proj_name}.moshy"))
                        .save_file()
                    else {
                        return;
                    };
                    if let Some(ui) = ui_weak.upgrade() {
                        state.borrow_mut().save_project_to_path(path, &ui);
                    }
                });
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_import_video(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_ctx_open(false);
                ui.invoke_focus_root();
                let state = Rc::clone(&state);
                let ui_weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let Some(paths) = rfd::FileDialog::new()
                        .add_filter("Video Files", &["mp4", "mov", "mkv", "avi", "webm", "m4v"])
                        .pick_files()
                    else {
                        return;
                    };
                    if let Some(ui) = ui_weak.upgrade() {
                        state.borrow_mut().import_video_paths(&paths, &ui);
                    }
                });
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_paste_video(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().paste_video_from_clipboard(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_export_mp4(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let Some(proj_name) = state.borrow_mut().prepare_export_name(&ui) else {
                    return;
                };
                let export_dir = {
                    let st = state.borrow();
                    let fallback = st
                        .settings
                        .effective_projects_dir(&st.app_dirs.projects_dir);
                    st.settings
                        .effective_export_dir(st.project_path.as_deref(), &fallback)
                };
                let state = Rc::clone(&state);
                let ui_weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    let Some(out_path) = rfd::FileDialog::new()
                        .add_filter("MP4 Video", &["mp4"])
                        .set_directory(&export_dir)
                        .set_file_name(format!("{proj_name}.mp4"))
                        .save_file()
                    else {
                        return;
                    };
                    if let Some(ui) = ui_weak.upgrade() {
                        state.borrow_mut().export_mp4_to_path(out_path, &ui);
                    }
                });
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_undo(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().undo(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_redo(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().redo(&ui);
            }
        });
    }

    // Canvas navigation & pointer editing
    {
        let state = Rc::clone(&state);
        ui.on_ctrl_key_pressed(move || {
            state.borrow_mut().ctrl_key_pressed();
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_ctrl_key_released(move || {
            state.borrow_mut().ctrl_key_released();
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_other_key_pressed(move || {
            state.borrow_mut().other_key_pressed();
        });
    }
    // Settings modal callbacks (all rfd dialogs deferred outside RefCell::borrow_mut)
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().open_settings(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_close_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().close_settings(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_language(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_language(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_pick_projects_dir(move || {
            let current = {
                let st = state.borrow();
                st.settings
                    .effective_projects_dir(&st.app_dirs.projects_dir)
            };
            let state = Rc::clone(&state);
            let ui_weak = ui_weak.clone();
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                let Some(dir) = rfd::FileDialog::new().set_directory(&current).pick_folder() else {
                    return;
                };
                if let Some(ui) = ui_weak.upgrade() {
                    state.borrow_mut().settings_set_projects_dir(dir, &ui);
                }
            });
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_settings_open_projects_dir(move || {
            state.borrow().settings_open_projects_dir();
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_toggle_autosave(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_toggle_autosave(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_autosave_interval(move |secs| {
            if let Some(ui) = ui_weak.upgrade() {
                state
                    .borrow_mut()
                    .settings_set_autosave_interval(secs, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_startup_behavior(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_startup_behavior(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_default_preview_quality(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state
                    .borrow_mut()
                    .settings_set_default_preview_quality(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_ram_cache_index(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_ram_cache_index(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_clear_disk_cache(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_clear_disk_cache(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_toggle_show_frame_badge(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_toggle_show_frame_badge(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_pick_ffmpeg_path(move || {
            let state = Rc::clone(&state);
            let ui_weak = ui_weak.clone();
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                let Some(path) = rfd::FileDialog::new()
                    .add_filter("Executable", &["exe"])
                    .pick_file()
                else {
                    return;
                };
                if let Some(ui) = ui_weak.upgrade() {
                    state
                        .borrow_mut()
                        .settings_set_ffmpeg_path(Some(path), &ui);
                }
            });
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_reset_ffmpeg_path(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_ffmpeg_path(None, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_pick_ffprobe_path(move || {
            let state = Rc::clone(&state);
            let ui_weak = ui_weak.clone();
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                let Some(path) = rfd::FileDialog::new()
                    .add_filter("Executable", &["exe"])
                    .pick_file()
                else {
                    return;
                };
                if let Some(ui) = ui_weak.upgrade() {
                    state
                        .borrow_mut()
                        .settings_set_ffprobe_path(Some(path), &ui);
                }
            });
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_reset_ffprobe_path(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_ffprobe_path(None, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_preferred_encoder(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_preferred_encoder(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_set_export_dir_mode(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_set_export_dir_mode(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_pick_export_custom_dir(move || {
            let state = Rc::clone(&state);
            let ui_weak = ui_weak.clone();
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                    return;
                };
                if let Some(ui) = ui_weak.upgrade() {
                    state
                        .borrow_mut()
                        .settings_set_export_custom_dir(dir, &ui);
                }
            });
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_settings_open_github(move || {
            state.borrow().settings_open_github();
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_settings_check_updates(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().settings_check_updates(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_settings_open_update_release(move || {
            state.borrow().settings_open_update_release();
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_pan(move |dx, dy| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.cancel_camera_anim();
                st.camera.pan_by(dx, dy);
                st.sync_canvas_to_ui(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_zoom(move |cx, cy, delta, ctrl| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.camera.handle_wheel(cx, cy, delta, ctrl);
                st.sync_canvas_to_ui(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_pointer_down(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().canvas_pointer_down(sx, sy, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_pointer_move(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().canvas_pointer_move(sx, sy, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_hover(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().canvas_hover(sx, sy, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_step_seconds(move |secs| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().step_seconds(secs, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_select_preview_quality(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().select_preview_quality(idx, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_pointer_up(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().canvas_pointer_up(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_canvas_double_click(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().canvas_double_click(sx, sy, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_context_menu(move |sx, sy| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().open_context_menu(sx, sy, &ui);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_context_menu(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_ctx_open(false);
            }
        });
    }

    // Timeline / FX editing callbacks
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_add_fx_from_menu(move |kind| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().add_fx_at_context(kind.as_str(), &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_split_at_playhead(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().split_at_playhead(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_duplicate_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().duplicate_selected(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_edit_fx_params(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().open_fx_popover_for_selected(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_bake_current_frame(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().bake_current_frame(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_delete_baked_frame(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().delete_baked_frame(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_cycle_donor_clip(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().cycle_donor_clip(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_selected_enabled(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_selected_enabled(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_delete_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().delete_selected(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_close_fx_popover(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().fx_popover_id = None;
                ui.set_fx_pop_open(false);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_update_fx_params(move |pa, pb, fa, fb| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().update_fx_params(pa, pb, fa, fb, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_update_fx_fades(move |fi, fo| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().update_fx_fades(fi, fo, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_clip_reverse(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_clip_reverse(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_clip_popover(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().open_clip_popover_for_selected(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_close_clip_popover(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().close_clip_popover(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_set_clip_speed(move |sp| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().set_clip_speed(sp, &ui);
            }
        });
    }

    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_step_frame(move |delta| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let next = if delta < 0 {
                    st.playhead_frame.saturating_sub((-delta) as u64)
                } else {
                    st.playhead_frame.saturating_add(delta as u64)
                };
                st.scrub_to_frame(next, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_viewport_resized(move |w, h| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.viewport_w = w;
                st.viewport_h = h;
                st.sync_canvas_to_ui(&ui);
            }
        });
    }

    // Stage 4: Playback, J-K-L shuttle, Prerender & Navigation
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_play(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_play_pause(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_shuttle_j(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().shuttle_j(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_shuttle_k(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().shuttle_k(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_shuttle_l(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().shuttle_l(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_loop(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_loop(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_motion_vectors(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_motion_vectors(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_trigger_prerender(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().trigger_prerender(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_jump_home(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().jump_home(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_jump_end(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().jump_end(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_layer_locked(move |layer| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_layer_locked(layer, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_layer_hidden(move |layer| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_layer_hidden(layer, &ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_layer_muted(move |layer| {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().toggle_layer_muted(layer, &ui);
            }
        });
    }

    ui.show()?;
    apply_win11_backdrop(ui.window(), BackdropKind::Acrylic);
    let drop_watcher = FileDropWatcher::attach(ui.window());
    state.borrow().start_silent_update_check();

    // Poll MoshWorker events, playback tick, background jobs, and Windows Explorer file drops at ~60Hz
    let poll_timer = Timer::default();
    let last_tick = Rc::new(RefCell::new(Instant::now()));
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        let last_tick = Rc::clone(&last_tick);
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let now = Instant::now();
            let dt = {
                let mut prev = last_tick.borrow_mut();
                let d = now.duration_since(*prev).as_secs_f64();
                *prev = now;
                d
            };
            if let Some(ui) = ui_weak.upgrade() {
                let Ok(mut st) = state.try_borrow_mut() else {
                    return;
                };
                st.tick_playback(dt, &ui);
                st.tick_camera_anim(&ui);
                st.poll_worker_events(&ui);
                st.tick_autosave(&ui);
                if st.prerender_status == "rendering" {
                    let next = (ui.get_spinner_angle() + 12.0) % 360.0;
                    ui.set_spinner_angle(next);
                }
                if let Some(drop_evt) = drop_watcher.try_recv() {
                    let scale = ui.window().scale_factor().max(0.1);
                    let sx = drop_evt.phys_x as f32 / scale;
                    let sy = drop_evt.phys_y as f32 / scale;
                    let (wx, _) = st.camera.screen_to_world(sx, sy);
                    let frame = wx.round().max(0.0) as u64;
                    let layer = target_layer_for_screen_y(sy, &st.camera);
                    st.import_video_paths_at(&drop_evt.paths, Some(frame), Some(layer), &ui);
                }
            }
        });
    }

    ui.run()
}
