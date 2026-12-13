use std::path::{Path, PathBuf};

const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "webm", "m4v", "mpg", "mpeg", "wmv", "flv", "ts",
];

/// Returns true if `path` has a supported video file extension (case-insensitive).
pub fn is_supported_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    VIDEO_EXTENSIONS.contains(&lower.as_str())
}

/// Filters a list of paths, keeping only supported video files.
#[allow(dead_code)]
pub fn filter_video_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| is_supported_video_path(p))
        .collect()
}

/// Reads file paths from the Windows clipboard (`CF_HDROP`) and filters for video files.
pub fn read_clipboard_video_files() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::ptr;
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, OpenClipboard,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};

        const CF_HDROP: u32 = 15;

        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return Vec::new();
            }

            let mut out = Vec::new();
            let handle = GetClipboardData(CF_HDROP);
            if !handle.is_null() {
                let locked = GlobalLock(handle);
                if !locked.is_null() {
                    let hdrop = locked as HDROP;
                    let count = DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0);
                    for i in 0..count {
                        let len = DragQueryFileW(hdrop, i, ptr::null_mut(), 0);
                        if len > 0 {
                            let mut buf = vec![0u16; (len + 1) as usize];
                            let copied = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                            if copied > 0 {
                                buf.truncate(copied as usize);
                                let path = PathBuf::from(OsString::from_wide(&buf));
                                if is_supported_video_path(&path) {
                                    out.push(path);
                                }
                            }
                        }
                    }
                    let _ = GlobalUnlock(handle);
                }
            }

            let _ = CloseClipboard();
            out
        }
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_extension_filter_accepts_video_and_rejects_other_files() {
        assert!(is_supported_video_path(Path::new("C:\\clips\\test.MP4")));
        assert!(is_supported_video_path(Path::new("clip.mov")));
        assert!(is_supported_video_path(Path::new("raw.avi")));
        assert!(!is_supported_video_path(Path::new("project.moshy")));
        assert!(!is_supported_video_path(Path::new("readme.txt")));
        assert!(!is_supported_video_path(Path::new("no_ext")));

        let filtered = filter_video_paths(vec![
            PathBuf::from("a.mp4"),
            PathBuf::from("b.png"),
            PathBuf::from("c.mkv"),
        ]);
        assert_eq!(
            filtered,
            vec![PathBuf::from("a.mp4"), PathBuf::from("c.mkv")]
        );
    }
}
