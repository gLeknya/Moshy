use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use crate::error::{MoshyError, Result};

/// Windows creation flag to prevent spawning a visible console window for child CLI tools.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Application directory layout rooted at `app_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    pub base_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub recent_projects_file: PathBuf,
}

/// Returns true if `exe_dir` ends with `target\debug` or `target\release`.
pub fn is_dev_target_dir(exe_dir: &Path) -> bool {
    let mut comps = exe_dir.components().rev();
    let Some(last) = comps.next() else {
        return false;
    };
    let Some(prev) = comps.next() else {
        return false;
    };
    let last_s = last.as_os_str().to_string_lossy().to_ascii_lowercase();
    let prev_s = prev.as_os_str().to_string_lossy().to_ascii_lowercase();
    prev_s == "target" && (last_s == "debug" || last_s == "release")
}

/// Default per-user installation folder (`%LOCALAPPDATA%\Programs\Moshy`).
pub fn default_installed_app_dir() -> PathBuf {
    let local_app_data = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    local_app_data.join("Programs").join("Moshy")
}

/// Resolves the autonomous application root directory:
/// - Installed exe -> directory containing `Moshy.exe`
/// - Dev build (`target\debug` or `target\release`) -> `%LOCALAPPDATA%\Programs\Moshy`
pub fn resolve_app_base_dir() -> PathBuf {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            if !is_dev_target_dir(exe_dir) {
                return exe_dir.to_path_buf();
            }
        }
    }
    default_installed_app_dir()
}

/// Creates `bin/`, `Projects/`, and `Cache/` inside `base_dir` and returns `AppDirs`.
pub fn ensure_app_dirs_at(base_dir: PathBuf) -> io::Result<AppDirs> {
    let bin_dir = base_dir.join("bin");
    let projects_dir = base_dir.join("Projects");
    let cache_dir = base_dir.join("Cache");
    let recent_projects_file = base_dir.join("recent_projects.json");
    std::fs::create_dir_all(&base_dir)?;
    std::fs::create_dir_all(&bin_dir)?;
    std::fs::create_dir_all(&projects_dir)?;
    std::fs::create_dir_all(&cache_dir)?;
    Ok(AppDirs {
        base_dir,
        bin_dir,
        projects_dir,
        cache_dir,
        recent_projects_file,
    })
}

/// Ensures the standard `AppDirs` exist under `resolve_app_base_dir()`.
pub fn ensure_app_dirs() -> io::Result<AppDirs> {
    ensure_app_dirs_at(resolve_app_base_dir())
}

/// Resolves a CLI tool (`ffmpeg` or `ffprobe`) strictly in priority order:
/// 1) `<exe_dir>\bin\<tool>.exe`
/// 2) `<exe_dir>\<tool>.exe`
/// 3) `<app_dir>\bin\<tool>.exe`
/// 4) System `PATH` (`<tool>`)
pub fn resolve_tool_binary(
    tool_name: &str,
    exe_dir: Option<&Path>,
    app_dir: Option<&Path>,
) -> PathBuf {
    let file_name = if cfg!(windows) && !tool_name.to_ascii_lowercase().ends_with(".exe") {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_string()
    };

    if let Some(dir) = exe_dir {
        let p1 = dir.join("bin").join(&file_name);
        if p1.is_file() {
            return p1;
        }
        let p2 = dir.join(&file_name);
        if p2.is_file() {
            return p2;
        }
    }
    if let Some(dir) = app_dir {
        let p3 = dir.join("bin").join(&file_name);
        if p3.is_file() {
            return p3;
        }
    }
    PathBuf::from(tool_name)
}

use std::sync::{OnceLock, RwLock};

fn ffmpeg_override() -> &'static RwLock<Option<PathBuf>> {
    static LOCK: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
    LOCK.get_or_init(|| RwLock::new(None))
}

fn ffprobe_override() -> &'static RwLock<Option<PathBuf>> {
    static LOCK: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
    LOCK.get_or_init(|| RwLock::new(None))
}

/// Sets or clears a user-configured override path for `ffmpeg`.
pub fn set_ffmpeg_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = ffmpeg_override().write() {
        *guard = path;
    }
}

/// Sets or clears a user-configured override path for `ffprobe`.
pub fn set_ffprobe_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = ffprobe_override().write() {
        *guard = path;
    }
}

pub fn resolve_ffmpeg_bin() -> String {
    if let Ok(guard) = ffmpeg_override().read() {
        if let Some(ref p) = *guard {
            if !p.as_os_str().is_empty() && p.is_file() {
                return p.to_string_lossy().into_owned();
            }
        }
    }
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(|p| p.parent());
    let app_dir = resolve_app_base_dir();
    resolve_tool_binary("ffmpeg", exe_dir, Some(&app_dir))
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_ffprobe_bin() -> String {
    if let Ok(guard) = ffprobe_override().read() {
        if let Some(ref p) = *guard {
            if !p.as_os_str().is_empty() && p.is_file() {
                return p.to_string_lossy().into_owned();
            }
        }
    }
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(|p| p.parent());
    let app_dir = resolve_app_base_dir();
    resolve_tool_binary("ffprobe", exe_dir, Some(&app_dir))
        .to_string_lossy()
        .into_owned()
}

/// Configures a `Command` so it never flashes a console window on Windows.
pub fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// RAII guard around `std::process::Child` that guarantees `kill()` + `wait()` on drop,
/// preventing zombie processes if an operation is aborted or returns early.
pub struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    /// Wraps a spawned `Child`.
    pub fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    /// Spawns a `Command` after applying `CREATE_NO_WINDOW`.
    pub fn spawn(mut cmd: Command) -> Result<Self> {
        configure_no_window(&mut cmd);
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                MoshyError::ExecutableNotFound(cmd.get_program().to_string_lossy().into_owned())
            } else {
                MoshyError::Io(e)
            }
        })?;
        Ok(Self::new(child))
    }

    /// Returns a mutable reference to the inner `Child`, if still owned.
    pub fn as_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    /// Releases ownership of the inner `Child` without killing it.
    pub fn take(&mut self) -> Option<Child> {
        self.child.take()
    }

    /// Waits for the child process to exit and returns its `ExitStatus`.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(c) => c.wait(),
            None => Err(io::Error::other(
                "ChildGuard already consumed",
            )),
        }
    }

    /// Consumes the guard and waits for the child process with collected stdout/stderr.
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        match self.child.take() {
            Some(c) => c.wait_with_output(),
            None => Err(io::Error::other(
                "ChildGuard already consumed",
            )),
        }
    }

    /// Explicitly terminates the child process and reaps it.
    pub fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// Supported H.264 encoders for final MP4 export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareEncoder {
    Nvenc,
    Libx264,
}

impl HardwareEncoder {
    /// Returns the FFmpeg `-c:v` encoder name.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Libx264 => "libx264",
        }
    }
}

/// Runs a command with `CREATE_NO_WINDOW` and `ChildGuard`, returning its `Output` on success
/// or `MoshyError::ProcessFailed` on non-zero exit.
pub fn run_command_capture(program: &str, args: &[&str]) -> Result<Output> {
    let resolved = match program {
        "ffmpeg" => resolve_ffmpeg_bin(),
        "ffprobe" => resolve_ffprobe_bin(),
        other => other.to_string(),
    };
    let mut cmd = Command::new(&resolved);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let guard = ChildGuard::spawn(cmd)?;
    let output = guard.wait_with_output()?;
    if !output.status.success() {
        return Err(MoshyError::ProcessFailed {
            program: resolved,
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(output)
}

/// Auto-detects whether `h264_nvenc` is both compiled into FFmpeg and usable on this machine.
/// Falls back to `HardwareEncoder::Libx264` if NVENC is absent or fails a tiny probe encode.
pub fn detect_h264_encoder(ffmpeg_bin: &str) -> HardwareEncoder {
    let Ok(encoders_out) = run_command_capture(ffmpeg_bin, &["-hide_banner", "-encoders"]) else {
        return HardwareEncoder::Libx264;
    };

    let stdout = String::from_utf8_lossy(&encoders_out.stdout);
    if !stdout.contains("h264_nvenc") {
        return HardwareEncoder::Libx264;
    }

    // Verify NVENC actually initializes on the current GPU/driver.
    let probe = run_command_capture(
        ffmpeg_bin,
        &[
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "nullsrc=s=128x128:d=0.05",
            "-frames:v",
            "1",
            "-c:v",
            "h264_nvenc",
            "-f",
            "null",
            "-",
        ],
    );

    if probe.is_ok() {
        HardwareEncoder::Nvenc
    } else {
        HardwareEncoder::Libx264
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_guard_kills_running_process_on_drop() {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "ping -n 10 127.0.0.1 >nul"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sleep");
            c.arg("10");
            c
        };

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let guard = ChildGuard::spawn(cmd).expect("spawn sleep/ping");
        let start = std::time::Instant::now();
        drop(guard);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn detect_h264_encoder_returns_valid_variant() {
        let enc = detect_h264_encoder("ffmpeg");
        assert!(matches!(
            enc,
            HardwareEncoder::Nvenc | HardwareEncoder::Libx264
        ));
    }

    #[test]
    fn missing_executable_returns_not_found_error() {
        let err = run_command_capture("moshy_nonexistent_binary_12345", &[])
            .expect_err("expected ExecutableNotFound");
        assert!(matches!(err, MoshyError::ExecutableNotFound(_)));
    }

    #[test]
    fn resolve_tool_binary_respects_priority_and_creates_app_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let exe_dir = tmp.path().join("exe");
        let app_dir = tmp.path().join("app");
        let dirs = ensure_app_dirs_at(app_dir.clone()).unwrap();
        assert!(dirs.bin_dir.is_dir());
        assert!(dirs.projects_dir.is_dir());
        assert!(dirs.cache_dir.is_dir());

        let exe_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

        // 4) Fallback to PATH when none exist
        assert_eq!(
            resolve_tool_binary("ffmpeg", Some(&exe_dir), Some(&app_dir)),
            PathBuf::from("ffmpeg")
        );

        // 3) <app_dir>/bin/ffmpeg.exe
        let app_bin = dirs.bin_dir.join(exe_name);
        std::fs::write(&app_bin, b"stub").unwrap();
        assert_eq!(
            resolve_tool_binary("ffmpeg", Some(&exe_dir), Some(&app_dir)),
            app_bin
        );

        // 2) <exe_dir>/ffmpeg.exe overrides <app_dir>/bin/ffmpeg.exe
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe_root = exe_dir.join(exe_name);
        std::fs::write(&exe_root, b"stub").unwrap();
        assert_eq!(
            resolve_tool_binary("ffmpeg", Some(&exe_dir), Some(&app_dir)),
            exe_root
        );

        // 1) <exe_dir>/bin/ffmpeg.exe has highest priority
        std::fs::create_dir_all(exe_dir.join("bin")).unwrap();
        let exe_bin = exe_dir.join("bin").join(exe_name);
        std::fs::write(&exe_bin, b"stub").unwrap();
        assert_eq!(
            resolve_tool_binary("ffmpeg", Some(&exe_dir), Some(&app_dir)),
            exe_bin
        );

        // Dev target dir detection
        assert!(is_dev_target_dir(Path::new(r"C:\proj\target\debug")));
        assert!(is_dev_target_dir(Path::new(r"C:\proj\target\release")));
        assert!(!is_dev_target_dir(Path::new(
            r"C:\Users\me\AppData\Local\Programs\Moshy"
        )));
    }
}
