use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// A dropped batch of video files together with physical client coordinates
/// relative to the root application window.
#[derive(Debug, Clone)]
pub struct FileDropEvent {
    pub paths: Vec<PathBuf>,
    pub phys_x: i32,
    pub phys_y: i32,
}

/// Installs a Win32 `WM_DROPFILES` hook via `SetWindowSubclass`, `DragAcceptFiles`,
/// and `ChangeWindowMessageFilterEx` on the root `HWND` and any child `HWND`s.
pub struct FileDropWatcher {
    #[cfg(windows)]
    hwnds: Vec<isize>,
    rx: Receiver<FileDropEvent>,
}

impl FileDropWatcher {
    pub fn attach(window: &slint::Window) -> Self {
        let (tx, rx) = mpsc::channel::<FileDropEvent>();

        #[cfg(windows)]
        let hwnds = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let raw_key = window
                .window_handle()
                .window_handle()
                .ok()
                .and_then(|h| match h.as_raw() {
                    RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                    _ => None,
                })
                .unwrap_or(0);

            if raw_key != 0 {
                win_impl::install(raw_key, tx)
            } else {
                Vec::new()
            }
        };

        #[cfg(not(windows))]
        let _ = (window, tx);

        Self {
            #[cfg(windows)]
            hwnds,
            rx,
        }
    }

    pub fn try_recv(&self) -> Option<FileDropEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for FileDropWatcher {
    fn drop(&mut self) {
        #[cfg(windows)]
        for hwnd_key in self.hwnds.drain(..) {
            win_impl::uninstall(hwnd_key);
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

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint,
        RemoveWindowSubclass, SetWindowSubclass, HDROP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, EnumChildWindows, GetAncestor, GetWindowRect, GA_ROOT,
        MSGFLT_ALLOW, WM_COPYDATA, WM_DROPFILES, WM_NCDESTROY,
    };

    use super::FileDropEvent;
    use crate::clipboard_win::is_supported_video_path;

    const SUBCLASS_ID: usize = 0x4D4F_5348; // "MOSH"
    const WM_COPYGLOBALDATA: u32 = 0x0049;

    struct HookEntry {
        root_hwnd: isize,
        tx: Sender<FileDropEvent>,
    }

    fn registry() -> &'static Mutex<HashMap<isize, HookEntry>> {
        static REG: OnceLock<Mutex<HashMap<isize, HookEntry>>> = OnceLock::new();
        REG.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn allow_drop_messages(hwnd: HWND) {
        unsafe {
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, ptr::null_mut());
            let _ = ChangeWindowMessageFilterEx(
                hwnd,
                WM_COPYGLOBALDATA,
                MSGFLT_ALLOW,
                ptr::null_mut(),
            );
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, ptr::null_mut());
        }
    }

    fn install_on_single(hwnd: HWND, root_hwnd: isize, tx: Sender<FileDropEvent>) -> bool {
        let key = hwnd as isize;
        unsafe {
            allow_drop_messages(hwnd);
            DragAcceptFiles(hwnd, 1);
            let ok = SetWindowSubclass(hwnd, Some(drop_subclass_proc), SUBCLASS_ID, 0);
            if ok != 0 {
                let mut reg = registry().lock().expect("FileDropWatcher registry poisoned");
                reg.insert(key, HookEntry { root_hwnd, tx });
                true
            } else {
                false
            }
        }
    }

    struct EnumContext {
        root_hwnd: isize,
        tx: Sender<FileDropEvent>,
        installed: Vec<isize>,
    }

    unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut EnumContext);
        if install_on_single(hwnd, ctx.root_hwnd, ctx.tx.clone()) {
            ctx.installed.push(hwnd as isize);
        }
        1
    }

    pub fn install(raw_hwnd_key: isize, tx: Sender<FileDropEvent>) -> Vec<isize> {
        let raw_hwnd = raw_hwnd_key as HWND;
        let root_hwnd = unsafe {
            let anc = GetAncestor(raw_hwnd, GA_ROOT);
            if anc.is_null() {
                raw_hwnd
            } else {
                anc
            }
        };
        let root_key = root_hwnd as isize;
        let mut installed = Vec::new();

        if install_on_single(root_hwnd, root_key, tx.clone()) {
            installed.push(root_key);
        }

        let mut ctx = EnumContext {
            root_hwnd: root_key,
            tx,
            installed: Vec::new(),
        };
        unsafe {
            EnumChildWindows(
                root_hwnd,
                Some(enum_child_proc),
                (&mut ctx as *mut EnumContext) as LPARAM,
            );
        }
        installed.extend(ctx.installed);
        installed
    }

    pub fn uninstall(hwnd_key: isize) {
        let removed = {
            let mut reg = registry().lock().expect("FileDropWatcher registry poisoned");
            reg.remove(&hwnd_key)
        };
        if removed.is_some() {
            unsafe {
                let hwnd = hwnd_key as HWND;
                let _ = RemoveWindowSubclass(hwnd, Some(drop_subclass_proc), SUBCLASS_ID);
                DragAcceptFiles(hwnd, 0);
            }
        }
    }

    unsafe extern "system" fn drop_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uid_subclass: usize,
        _dw_ref_data: usize,
    ) -> LRESULT {
        let key = hwnd as isize;
        if msg == WM_DROPFILES {
            let hdrop = wparam as HDROP;
            let mut pt = POINT { x: 0, y: 0 };
            let _ = DragQueryPoint(hdrop, &mut pt);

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
                        let mut phys_x = pt.x;
                        let mut phys_y = pt.y;
                        if entry.root_hwnd != key {
                            let mut child_rc = RECT {
                                left: 0,
                                top: 0,
                                right: 0,
                                bottom: 0,
                            };
                            let mut root_rc = RECT {
                                left: 0,
                                top: 0,
                                right: 0,
                                bottom: 0,
                            };
                            if GetWindowRect(hwnd, &mut child_rc) != 0
                                && GetWindowRect(entry.root_hwnd as HWND, &mut root_rc) != 0
                            {
                                phys_x += child_rc.left - root_rc.left;
                                phys_y += child_rc.top - root_rc.top;
                            }
                        }
                        let _ = entry.tx.send(FileDropEvent {
                            paths,
                            phys_x,
                            phys_y,
                        });
                    }
                }
            }
            return 0;
        }

        if msg == WM_NCDESTROY {
            if let Ok(mut reg) = registry().lock() {
                reg.remove(&key);
            }
            let _ = RemoveWindowSubclass(hwnd, Some(drop_subclass_proc), SUBCLASS_ID);
        }

        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
