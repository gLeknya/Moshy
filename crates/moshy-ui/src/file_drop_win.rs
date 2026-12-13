use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// Installs a Win32 `WM_DROPFILES` hook on the Slint window's `HWND` via `DragAcceptFiles`.
pub struct FileDropWatcher {
    #[cfg(windows)]
    hwnd_key: isize,
    rx: Receiver<Vec<PathBuf>>,
}

impl FileDropWatcher {
    pub fn attach(window: &slint::Window) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();

        #[cfg(windows)]
        let hwnd_key = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let key = window
                .window_handle()
                .window_handle()
                .ok()
                .and_then(|h| match h.as_raw() {
                    RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                    _ => None,
                })
                .unwrap_or(0);

            if key != 0 {
                win_impl::install(key, tx);
            }
            key
        };

        #[cfg(not(windows))]
        let _ = (window, tx);

        Self {
            #[cfg(windows)]
            hwnd_key,
            rx,
        }
    }

    pub fn try_recv(&self) -> Option<Vec<PathBuf>> {
        self.rx.try_recv().ok()
    }
}

impl Drop for FileDropWatcher {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.hwnd_key != 0 {
            win_impl::uninstall(self.hwnd_key);
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::mpsc::Sender;
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WM_DROPFILES, WM_NCDESTROY,
    };

    use crate::clipboard_win::is_supported_video_path;

    struct HookEntry {
        prev_proc: isize,
        tx: Sender<Vec<PathBuf>>,
    }

    fn registry() -> &'static Mutex<HashMap<isize, HookEntry>> {
        static REG: OnceLock<Mutex<HashMap<isize, HookEntry>>> = OnceLock::new();
        REG.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub fn install(hwnd_key: isize, tx: Sender<Vec<PathBuf>>) {
        let hwnd = hwnd_key as HWND;
        unsafe {
            DragAcceptFiles(hwnd, 1);
            let prev_proc = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, drop_wnd_proc as *const () as isize);
            if prev_proc != 0 {
                let mut reg = registry().lock().expect("FileDropWatcher registry poisoned");
                reg.insert(hwnd_key, HookEntry { prev_proc, tx });
            }
        }
    }

    pub fn uninstall(hwnd_key: isize) {
        let entry = {
            let mut reg = registry().lock().expect("FileDropWatcher registry poisoned");
            reg.remove(&hwnd_key)
        };
        if let Some(e) = entry {
            unsafe {
                let hwnd = hwnd_key as HWND;
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, e.prev_proc);
                DragAcceptFiles(hwnd, 0);
            }
        }
    }

    unsafe extern "system" fn drop_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let key = hwnd as isize;
        if msg == WM_DROPFILES {
            let hdrop = wparam as HDROP;
            let count = DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0);
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, ptr::null_mut(), 0);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                    if copied > 0 {
                        buf.truncate(copied as usize);
                        let p = PathBuf::from(OsString::from_wide(&buf));
                        if is_supported_video_path(&p) {
                            paths.push(p);
                        }
                    }
                }
            }
            DragFinish(hdrop);

            if !paths.is_empty() {
                if let Ok(reg) = registry().lock() {
                    if let Some(entry) = reg.get(&key) {
                        let _ = entry.tx.send(paths);
                    }
                }
            }
            return 0;
        }

        let prev_proc = {
            let mut reg = registry().lock().expect("FileDropWatcher registry poisoned");
            if msg == WM_NCDESTROY {
                reg.remove(&key).map(|e| e.prev_proc)
            } else {
                reg.get(&key).map(|e| e.prev_proc)
            }
        };

        if let Some(prev) = prev_proc {
            let proc_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                std::mem::transmute(prev);
            CallWindowProcW(Some(proc_fn), hwnd, msg, wparam, lparam)
        } else {
            0
        }
    }
}
