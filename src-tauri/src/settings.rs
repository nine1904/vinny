use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::error::AppError;

/// User preferences, saved as JSON in %APPDATA%\com.videodownloader.app\settings.json
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Folder where finished files are saved.
    pub output_dir: String,
    /// "video" or "audio" (video-site links).
    pub format: String,
    /// "best", "1080", "720", "480" or "360" (video only).
    pub quality: String,
    /// Connections per file (1–32).
    pub connections: u32,
    /// Downloads running at the same time (1–10). The rest wait in the queue.
    pub max_concurrent: u32,
    /// Total speed limit in KB/s, 0 = unlimited.
    pub speed_limit_kbps: u64,
    /// Save each file in a subfolder by type: Video, Music, Documents…
    pub sort_by_category: bool,
    /// Offer to download links copied to the clipboard.
    pub watch_clipboard: bool,
    /// Accept downloads sent by the browser extension.
    pub browser_integration: bool,
    /// Show the "add download" window for links from the browser or clipboard,
    /// instead of starting them right away.
    pub confirm_new: bool,
    pub schedule: Schedule,
}

/// Start the queue at a set time, and optionally stop it later.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Schedule {
    pub enabled: bool,
    /// "HH:MM", local time.
    pub start: String,
    /// "HH:MM" or empty for no stop time.
    pub stop: String,
    /// Days it runs: 0 = Monday … 6 = Sunday.
    pub days: Vec<u8>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self { enabled: false, start: "02:00".into(), stop: "07:00".into(), days: (0..7).collect() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_dir: String::new(),
            format: "video".into(),
            quality: "best".into(),
            connections: 8,
            max_concurrent: 3,
            speed_limit_kbps: 0,
            sort_by_category: true,
            watch_clipboard: true,
            browser_integration: true,
            confirm_new: true,
            schedule: Schedule::default(),
        }
    }
}

impl Settings {
    /// Bring values from the UI or an edited file back into range.
    pub fn normalize(&mut self) {
        if self.format != "video" && self.format != "audio" {
            self.format = "video".into();
        }
        self.connections = self.connections.clamp(1, 32);
        self.max_concurrent = self.max_concurrent.clamp(1, 10);
        self.schedule.days.retain(|d| *d < 7);
        self.schedule.days.sort_unstable();
        self.schedule.days.dedup();
    }
}

pub struct SettingsState(pub Mutex<Settings>);

pub fn current(app: &AppHandle) -> Settings {
    app.state::<SettingsState>().0.lock().unwrap().clone()
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, AppError> {
    Ok(app.path().app_config_dir()?.join("settings.json"))
}

fn default_output_dir(app: &AppHandle) -> String {
    app.path()
        .download_dir()
        .or_else(|_| app.path().home_dir())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Load settings from disk, falling back to defaults for anything missing or broken.
pub fn load(app: &AppHandle) -> Settings {
    let mut settings = settings_path(app)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default();

    if settings.output_dir.trim().is_empty() {
        settings.output_dir = default_output_dir(app);
    }
    settings.normalize();
    settings
}

pub fn save(app: &AppHandle, settings: &Settings) -> Result<(), AppError> {
    let path = settings_path(app)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(settings)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_file_still_loads() {
        let s: Settings = serde_json::from_str(r#"{"outputDir":"C:\\D","format":"audio","quality":"720"}"#).unwrap();
        assert_eq!(s.format, "audio");
        assert_eq!(s.connections, 8);
        assert!(s.watch_clipboard);
    }

    #[test]
    fn normalize_clamps() {
        let mut s = Settings { connections: 99, max_concurrent: 0, format: "x".into(), ..Default::default() };
        s.schedule.days = vec![9, 3, 3, 1];
        s.normalize();
        assert_eq!((s.connections, s.max_concurrent, s.format.as_str()), (32, 1, "video"));
        assert_eq!(s.schedule.days, vec![1, 3]);
    }
}
