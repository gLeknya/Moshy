#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_state;
mod canvas;
mod clipboard_win;
mod file_drop_win;
mod playback;
mod recent_projects;
mod timeline_items;
mod updater;
mod win_backdrop;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use crate::app_state::AppState;
use crate::file_drop_win::FileDropWatcher;
use crate::win_backdrop::{
    apply_win11_backdrop, extract_hwnd_isize, is_window_maximized, minimize_window,
    start_native_drag, toggle_maximize, BackdropKind,
};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    apply_win11_backdrop(ui.window(), BackdropKind::Acrylic);
    let drop_watcher = FileDropWatcher::attach(ui.window());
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
                state.borrow_mut().open_project(&ui);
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
                state.borrow_mut().save_project(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_save_project_as(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().save_project_as(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_import_video(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().import_video(&ui);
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
                state.borrow_mut().export_mp4(&ui);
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
    {
        let state = Rc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_reset_zoom(move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().reset_zoom(&ui);
            }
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
                let mut st = state.borrow_mut();
                st.tick_playback(dt, &ui);
                st.tick_camera_anim(&ui);
                st.poll_worker_events(&ui);
                st.tick_autosave(&ui);
                if st.prerender_status == "rendering" {
                    let next = (ui.get_spinner_angle() + 12.0) % 360.0;
                    ui.set_spinner_angle(next);
                }
                if let Some(dropped_paths) = drop_watcher.try_recv() {
                    st.import_video_paths(&dropped_paths, &ui);
                }
            }
        });
    }

    ui.run()
}
