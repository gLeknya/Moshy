use thiserror::Error;

/// Unified error type for `moshy-core`.
#[derive(Debug, Error)]
pub enum MoshyError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("External process '{program}' failed (exit code: {code:?}): {stderr}")]
    ProcessFailed {
        program: String,
        code: Option<i32>,
        stderr: String,
    },

    #[error("Executable not found: {0}")]
    ExecutableNotFound(String),

    #[error("Invalid media metadata: {0}")]
    InvalidMedia(String),

    #[error("Invalid AVI container: {0}")]
    InvalidAvi(String),

    #[error("Invalid MPEG-4 Part 2 stream: {0}")]
    InvalidMpeg4(String),

    #[error("Invalid project data: {0}")]
    InvalidProject(String),

    #[error("Unsupported project version: {0} (expected 1)")]
    UnsupportedVersion(u32),

    #[error("Invalid frame dimensions: {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("Worker thread disconnected")]
    WorkerDisconnected,

    #[error("Operation cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, MoshyError>;
