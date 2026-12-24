//! Settings, all read from environment variables. See the table in README.md.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

pub struct Config {
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    pub ytdlp: PathBuf,
    /// Folder holding ffmpeg and ffprobe, None = find them on PATH.
    pub ffmpeg_dir: Option<PathBuf>,
    /// Read the visitor's address from X-Forwarded-For. Only safe behind our own proxy.
    pub trust_proxy: bool,
    pub auto_update: bool,
    pub max_running: usize,
    pub max_queued: usize,
    pub max_active_per_ip: usize,
    pub max_hourly_per_ip: usize,
    /// Per-file size cap. None = unlimited (the default).
    pub max_file_bytes: Option<u64>,
    pub max_storage_bytes: u64,
    /// Max video duration in seconds. None = unlimited (the default).
    pub max_video_secs: Option<u64>,
    pub job_timeout: Duration,
    /// How long a finished file stays available.
    pub keep_for: Duration,
    /// Set on Fly.io, which can run several copies of the app. Each one keeps its own jobs.
    pub machine_id: Option<String>,
    /// Where the "Windows app" button leads.
    pub desktop_download_url: String,
}

fn var<T: FromStr>(name: &str, default: T) -> T {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{name} has an invalid value: {v:?}")),
        _ => default,
    }
}

fn path_var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// A limit from env that defaults to "no limit": unset or `0` means `None`;
/// a positive value is multiplied by `unit` (e.g. MB -> bytes, minutes -> secs).
fn limit_var(name: &str, unit: u64) -> Option<u64> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => {
            let n: u64 = v
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("{name} has an invalid value: {v:?}"));
            (n > 0).then(|| n * unit)
        }
        _ => None,
    }
}

/// On a developer's Windows PC, reuse the engine the desktop app already downloaded.
fn desktop_engine_dir() -> Option<PathBuf> {
    let dir = path_var("APPDATA")?.join("com.videodownloader.app").join("bin");
    dir.join("yt-dlp.exe").exists().then_some(dir)
}

impl Config {
    pub fn from_env() -> Self {
        const MB: u64 = 1024 * 1024;
        let desktop = desktop_engine_dir();
        Self {
            bind: var("BIND", SocketAddr::from(([127, 0, 0, 1], 8080))),
            data_dir: path_var("DATA_DIR").unwrap_or_else(|| "data".into()),
            ytdlp: path_var("YTDLP_PATH")
                .or_else(|| desktop.as_ref().map(|d| d.join("yt-dlp.exe")))
                .unwrap_or_else(|| "yt-dlp".into()),
            ffmpeg_dir: path_var("FFMPEG_DIR").or(desktop),
            trust_proxy: var("TRUST_PROXY", false),
            auto_update: var("AUTO_UPDATE", false),
            max_running: var("MAX_RUNNING", 3).max(1),
            max_queued: var("MAX_QUEUED", 30),
            max_active_per_ip: var("MAX_ACTIVE_PER_IP", 2),
            max_hourly_per_ip: var("MAX_HOURLY_PER_IP", 20),
            // Default to no per-file size or duration cap. Set MAX_FILE_MB /
            // MAX_VIDEO_MINUTES (to a positive value) to re-impose limits, e.g.
            // on a shared public deployment.
            max_file_bytes: limit_var("MAX_FILE_MB", MB),
            max_storage_bytes: var("MAX_STORAGE_MB", 50 * 1024) * MB,
            max_video_secs: limit_var("MAX_VIDEO_MINUTES", 60),
            job_timeout: Duration::from_secs(var("JOB_TIMEOUT_MINUTES", 720) * 60),
            keep_for: Duration::from_secs(var("KEEP_MINUTES", 30) * 60),
            desktop_download_url: var(
                "DESKTOP_DOWNLOAD_URL",
                "https://github.com/nine1904/vinny/raw/main/setup/nsis/Vinny%27cius_0.2.0_x64-setup.exe".to_string(),
            ),
            machine_id: std::env::var("FLY_MACHINE_ID")
                .ok()
                .filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric())),
        }
    }
}
