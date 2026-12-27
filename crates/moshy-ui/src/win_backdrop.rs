use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Windows 11 system backdrop material.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackdropKind {
    Acrylic,
    Mica,
    Tabbed,
}

#[cfg(windows)]
fn extract_hwnd(window: &slint::Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    let handle = window.window_handle();
    let raw = handle.window_handle().ok()?.as_raw();
    match raw {
        RawWindowHandle::Win32(win32) => {
            Some(win32.hwnd.get() as windows_sys::Win32::Foundation::HWND)
        }
        _ => None,
    }
}

/// Applies Windows 11 DWM dark mode and rounded corners to the frameless HWND (keeping window opaque).
pub fn apply_win11_backdrop(window: &slint::Window, _kind: BackdropKind) {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        };

        let Some(hwnd) = extract_hwnd(window) else {
            return;
        };

        unsafe {
            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const dark_mode).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            );

            let corner_pref: i32 = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corner_pref).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            );

            // COLORREF (0x00BBGGRR) matching #ffffff1f composited over #0D0F14 (#2B2C31).
            let border_color: u32 = 0x0031_2C2B;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR as u32,
                (&raw const border_color).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
    }
}

/// Extracts the raw Win32 `HWND` as `isize` for async event-loop dispatch.
pub fn extract_hwnd_isize(window: &slint::Window) -> Option<isize> {
    #[cfg(windows)]
    {
        extract_hwnd(window).map(|h| h as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// Initiates native OS window dragging from a frameless topbar.
/// Must be called outside Slint's synchronous `pointer-event` stack (via `invoke_from_event_loop`).
pub fn start_native_drag(hwnd: isize) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HWND, POINT};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, ReleaseCapture, VK_LBUTTON,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetCursorPos, PostMessageW, SendMessageW, HTCAPTION, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
        };

        if hwnd == 0 {
            return;
        }

        unsafe {
            // Only enter modal move loop if physical left button is still pressed.
            if (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) == 0 {
                return;
            }

            let _ = ReleaseCapture();

            let mut pt = POINT { x: 0, y: 0 };
            let _ = GetCursorPos(&mut pt);
            let lparam: isize = ((pt.y as isize) << 16) | ((pt.x as isize) & 0xFFFF);

            SendMessageW(hwnd as HWND, WM_NCLBUTTONDOWN, HTCAPTION as usize, lparam);

            // Windows modal move loop consumes WM_LBUTTONUP; post a synthetic WM_LBUTTONUP
            // so winit/Slint immediately clear their internal pressed/grabbed state.
            let _ = PostMessageW(hwnd as HWND, WM_LBUTTONUP, 0, lparam);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
    }
}

/// Minimizes the window using native Win32 ShowWindow.
pub fn minimize_window(window: &slint::Window) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MINIMIZE};
        if let Some(hwnd) = extract_hwnd(window) {
            unsafe {
                ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }
    #[cfg(not(windows))]
    {
        window.set_minimized(true);
    }
}

/// Returns whether the window is currently maximized using Win32 `IsZoomed`.
pub fn is_window_maximized(window: &slint::Window) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed;
        if let Some(hwnd) = extract_hwnd(window) {
            return unsafe { IsZoomed(hwnd) != 0 };
        }
    }
    window.is_maximized()
}

/// Toggles maximize/restore on the window using Win32 `IsZoomed` and `ShowWindow`.
pub fn toggle_maximize(window: &slint::Window) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsZoomed, ShowWindow, SW_MAXIMIZE, SW_RESTORE,
        };
        if let Some(hwnd) = extract_hwnd(window) {
            unsafe {
                let cmd = if IsZoomed(hwnd) != 0 {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                ShowWindow(hwnd, cmd);
            }
            return;
        }
    }
    window.set_maximized(!window.is_maximized());
}
