use serde::{Serialize, Serializer};

/// Every error the backend can return to the UI. Serialized as a plain
/// readable string so the frontend can show it directly.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Msg(String),
    #[error("File error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("App error: {0}")]
    Tauri(#[from] tauri::Error),
    #[error("Could not unpack ffmpeg: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("Settings error: {0}")]
    Json(#[from] serde_json::Error),
}

impl AppError {
    pub fn msg(s: impl Into<String>) -> Self {
        AppError::Msg(s.into())
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}
