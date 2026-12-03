use thiserror::Error;

/// Unified error type for `mp4cutnjoin-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("FFmpeg/FFprobe binary not found or failed to spawn: {0}")]
    ProcessSpawn(#[from] std::io::Error),

    #[error("FFprobe failed: {0}")]
    ProbeFailed(String),

    #[error("FFmpeg failed (exit {code:?}): {message}")]
    FfmpegFailed { code: Option<i32>, message: String },

    #[error("Invalid JSON from ffprobe: {0}")]
    JsonParse(#[from] serde_json::Error),

    #[error("No video stream found in {0}")]
    NoVideoStream(String),

    #[error("Invalid edit operation: {0}")]
    InvalidEdit(String),

    #[error("Job cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, CoreError>;
