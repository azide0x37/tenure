use std::io;

/// Errors carry the sentence shown to the user. Wording follows the workbench so existing
/// troubleshooting notes still apply.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("Truncated input at file offset {offset}")]
    Truncated { offset: u64 },
    /// The bytes are not what the reader expected. The message says what and where.
    #[error("{0}")]
    Format(String),
    #[error("Cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl CaptureError {
    pub fn format(message: impl Into<String>) -> Self {
        CaptureError::Format(message.into())
    }
}

pub type Result<T> = std::result::Result<T, CaptureError>;

/// `bail!("…{x}")` for `CaptureError::Format`.
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::CaptureError::Format(format!($($arg)*)))
    };
}
