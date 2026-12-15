//! Makes sure the download engine (yt-dlp + ffmpeg) is present.
//! On first launch it downloads them into %APPDATA%\com.videodownloader.app\bin\
//! and reports progress to the UI through the "engine-status" event.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures_util::StreamExt;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::AsyncWriteExt;

use crate::error::AppError;

#[cfg(windows)]
const YTDLP_NAME: &str = "yt-dlp.exe";
#[cfg(not(windows))]
const YTDLP_NAME: &str = "yt-dlp";

#[cfg(windows)]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(target_os = "macos")]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos";
#[cfg(all(unix, not(target_os = "macos")))]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";

/// Static ffmpeg build maintained by the yt-dlp project, tested to work with it.
#[cfg(windows)]
const FFMPEG_ZIP_URL: &str =
    "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

/// Windows flag that stops a console window flashing up for child processes.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub ready: bool,
    pub busy: bool,
    pub message: String,
    pub percent: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct EnginePaths {
    pub ytdlp: PathBuf,
    pub bin_dir: PathBuf,
}

#[derive(Default)]
pub struct Engine {
    status: Mutex<EngineStatus>,
    paths: Mutex<Option<EnginePaths>>,
}

impl Engine {
    pub fn status(&self) -> EngineStatus {
        self.status.lock().unwrap().clone()
    }
    pub fn paths(&self) -> Option<EnginePaths> {
        self.paths.lock().unwrap().clone()
    }
}

fn set_status(app: &AppHandle, status: EngineStatus) {
    *app.state::<Engine>().status.lock().unwrap() = status.clone();
    let _ = app.emit("engine-status", status);
}

fn busy(app: &AppHandle, message: &str, percent: Option<f64>) {
    set_status(
        app,
        EngineStatus {
            ready: false,
            busy: true,
            message: message.to_string(),
            percent,
        },
    );
}

/// Start (or retry) engine setup in the background. Does nothing if setup is already running.
pub fn spawn_bootstrap(app: AppHandle) {
    {
        let engine = app.state::<Engine>();
        let mut status = engine.status.lock().unwrap();
        if status.busy {
            return;
        }
        status.busy = true;
    }
    tauri::async_runtime::spawn(async move {
        match ensure(&app).await {
            Ok(paths) => {
                *app.state::<Engine>().paths.lock().unwrap() = Some(paths);
                set_status(
                    &app,
                    EngineStatus {
                        ready: true,
                        busy: false,
                        message: "Ready".into(),
                        percent: None,
                    },
                );
            }
            Err(e) => set_status(
                &app,
                EngineStatus {
                    ready: false,
                    busy: false,
                    message: format!("Setup failed: {e}"),
                    percent: None,
                },
            ),
        }
    });
}

async fn ensure(app: &AppHandle) -> Result<EnginePaths, AppError> {
    busy(app, "Checking download engine…", None);
    let bin_dir = app.path().app_data_dir()?.join("bin");
    tokio::fs::create_dir_all(&bin_dir).await?;

    let ytdlp = bin_dir.join(YTDLP_NAME);
    if !ytdlp.exists() {
        download_file(app, YTDLP_URL, &ytdlp, "Downloading yt-dlp engine (first run only)").await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755))?;
        }
    }

    ensure_ffmpeg(app, &bin_dir).await?;
    Ok(EnginePaths { ytdlp, bin_dir })
}

#[cfg(windows)]
async fn ensure_ffmpeg(app: &AppHandle, bin_dir: &Path) -> Result<(), AppError> {
    if bin_dir.join("ffmpeg.exe").exists() && bin_dir.join("ffprobe.exe").exists() {
        return Ok(());
    }
    let zip_path = bin_dir.join("ffmpeg-download.zip");
    download_file(
        app,
        FFMPEG_ZIP_URL,
        &zip_path,
        "Downloading ffmpeg (first run only, about 100 MB)",
    )
    .await?;

    busy(app, "Unpacking ffmpeg…", None);
    let (zp, bd) = (zip_path.clone(), bin_dir.to_path_buf());
    tauri::async_runtime::spawn_blocking(move || extract_ffmpeg(&zp, &bd))
        .await
        .map_err(|e| AppError::msg(e.to_string()))??;
    let _ = tokio::fs::remove_file(&zip_path).await;
    Ok(())
}

/// On macOS/Linux we rely on a system ffmpeg (brew / apt). The app targets Windows,
/// so this path only matters for development builds.
#[cfg(not(windows))]
async fn ensure_ffmpeg(_app: &AppHandle, _bin_dir: &Path) -> Result<(), AppError> {
    Ok(())
}

/// Pull ffmpeg.exe and ffprobe.exe out of the downloaded zip into `bin_dir`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn extract_ffmpeg(zip_path: &Path, bin_dir: &Path) -> Result<(), AppError> {
    let file = std::fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut found_ffmpeg = false;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().replace('\\', "/");
        let target = if name.ends_with("/bin/ffmpeg.exe") {
            "ffmpeg.exe"
        } else if name.ends_with("/bin/ffprobe.exe") {
            "ffprobe.exe"
        } else {
            continue;
        };
        let tmp = bin_dir.join(format!("{target}.part"));
        {
            let mut out = std::fs::File::create(&tmp)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        std::fs::rename(&tmp, bin_dir.join(target))?;
        if target == "ffmpeg.exe" {
            found_ffmpeg = true;
        }
    }

    if !found_ffmpeg {
        return Err(AppError::msg("ffmpeg.exe was not found in the downloaded archive"));
    }
    Ok(())
}

/// Stream a file to disk with progress, writing to a temp name first so a
/// half-finished download is never mistaken for a working binary.
async fn download_file(app: &AppHandle, url: &str, dest: &Path, label: &str) -> Result<(), AppError> {
    busy(app, label, Some(0.0));
    let client = reqwest::Client::builder()
        .user_agent(concat!("video-downloader/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let resp = client.get(url).send().await?.error_for_status()?;
    let total = resp.content_length();

    let tmp = dest.with_extension("download");
    let mut file = tokio::fs::File::create(&tmp).await?;
    let mut stream = resp.bytes_stream();
    let mut done: u64 = 0;
    let mut last_pct = -1.0_f64;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if let Some(t) = total.filter(|t| *t > 0) {
            let pct = (done as f64 / t as f64 * 100.0).floor();
            if pct > last_pct {
                last_pct = pct;
                busy(app, label, Some(pct));
            }
        }
    }
    file.flush().await?;
    drop(file);
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}
