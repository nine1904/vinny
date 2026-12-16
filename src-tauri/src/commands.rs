//! Functions the UI can call with `invoke("name", { ...args })`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;

use crate::downloader::{self, Downloads, Format, Job};
use crate::engine::{self, Engine, EngineStatus};
use crate::error::AppError;
use crate::settings::{self, Settings, SettingsState};

#[tauri::command]
pub fn get_settings(state: State<'_, SettingsState>) -> Settings {
    state.0.lock().unwrap().clone()
}

#[tauri::command]
pub fn save_settings(app: AppHandle, settings: Settings) -> Result<(), AppError> {
    settings::save(&app, &settings)?;
    *app.state::<SettingsState>().0.lock().unwrap() = settings;
    Ok(())
}

/// Opens the Windows folder picker. Returns the new folder, or None if cancelled.
#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Result<Option<String>, AppError> {
    let current = app.state::<SettingsState>().0.lock().unwrap().output_dir.clone();
    let (tx, rx) = oneshot::channel();
    let mut dialog = app.dialog().file().set_title("Choose where to save downloads");
    if !current.is_empty() {
        dialog = dialog.set_directory(&current);
    }
    dialog.pick_folder(move |picked| {
        let _ = tx.send(picked);
    });

    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    let folder = picked.to_string();

    let updated = {
        let state = app.state::<SettingsState>();
        let mut s = state.0.lock().unwrap();
        s.output_dir = folder.clone();
        s.clone()
    };
    settings::save(&app, &updated)?;
    Ok(Some(folder))
}

#[tauri::command]
pub fn get_engine_status(engine: State<'_, Engine>) -> EngineStatus {
    engine.status()
}

#[tauri::command]
pub fn retry_engine_setup(app: AppHandle) {
    engine::spawn_bootstrap(app);
}

/// Runs `yt-dlp -U`. Sites change often; updating fixes most sudden failures.
#[tauri::command]
pub async fn update_engine(engine: State<'_, Engine>) -> Result<String, AppError> {
    let paths = engine
        .paths()
        .ok_or_else(|| AppError::msg("The download engine isn't set up yet."))?;
    let mut cmd = tokio::process::Command::new(&paths.ytdlp);
    cmd.args(downloader::COMMON_ARGS).arg("-U").stdin(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(engine::CREATE_NO_WINDOW);
    let out = cmd.output().await?;

    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let last = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("Update finished")
        .to_string();
    if out.status.success() {
        Ok(last)
    } else {
        Err(AppError::msg(last))
    }
}

fn parse_format(format: &str) -> Format {
    if format == "audio" {
        Format::Audio
    } else {
        Format::Video
    }
}

fn parse_quality(quality: &str) -> Option<u32> {
    quality.parse::<u32>().ok().filter(|h| *h >= 144)
}

fn validate_url(url: &str) -> Result<String, AppError> {
    let url = url.trim();
    let lower = url.to_lowercase();
    if url.is_empty() {
        return Err(AppError::msg("Paste a video link first."));
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) || url.contains(char::is_whitespace) {
        return Err(AppError::msg(
            "That doesn't look like a link. It should start with https://",
        ));
    }
    Ok(url.to_string())
}

#[tauri::command]
pub fn start_download(
    app: AppHandle,
    id: String,
    url: String,
    format: String,
    quality: String,
) -> Result<(), AppError> {
    let url = validate_url(&url)?;
    let paths = app.state::<Engine>().paths().ok_or_else(|| {
        AppError::msg("The download engine is still being set up. Try again in a moment.")
    })?;
    let output_dir = PathBuf::from(app.state::<SettingsState>().0.lock().unwrap().output_dir.clone());
    std::fs::create_dir_all(&output_dir)?;

    downloader::start(
        app,
        id,
        Job {
            url,
            format: parse_format(&format),
            max_height: parse_quality(&quality),
            output_dir,
            ytdlp: paths.ytdlp,
            ffmpeg_dir: Some(paths.bin_dir),
            extra_args: Vec::new(),
        },
    )
}

#[tauri::command]
pub fn cancel_download(downloads: State<'_, Downloads>, id: String) -> bool {
    downloads.cancel(&id)
}

/// Find a download by the " [video id].ext" ending of its name. Older versions saved
/// mangled paths when the title had special characters, but the ending is always intact.
fn find_by_id_suffix(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let suffix = &name[name.rfind(" [")?..];
    if !suffix.contains("].") {
        return None;
    }
    std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(suffix))
        .map(|e| e.path())
}

/// Open a folder in Explorer, or highlight a file inside its folder.
#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), AppError> {
    let mut p = PathBuf::from(&path);
    if !p.exists() {
        p = find_by_id_suffix(&p)
            .ok_or_else(|| AppError::msg("That file or folder no longer exists."))?;
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("explorer");
        if p.is_file() {
            // Explorer needs exactly /select,"C:\path with spaces\file.mp4" — pass it raw.
            c.raw_arg(format!("/select,\"{}\"", p.display()));
        } else {
            c.arg(&p);
        }
        c.spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        if p.is_file() {
            c.arg("-R");
        }
        c.arg(&p).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if p.is_file() { p.parent().map(|x| x.to_path_buf()).unwrap_or(p) } else { p };
        std::process::Command::new("xdg-open").arg(target).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(validate_url("https://www.tiktok.com/@a/video/1").is_ok());
        assert_eq!(validate_url("  https://x.com/a/status/1 ").unwrap(), "https://x.com/a/status/1");
        assert!(validate_url("").is_err());
        assert!(validate_url("youtube.com/watch?v=1").is_err());
        assert!(validate_url("https://a.com/x --exec calc").is_err());
    }

    #[test]
    fn finds_file_when_saved_title_is_mangled() {
        let dir = std::env::temp_dir().join(format!("vd-reveal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("Energy’s Future ｜ 🔥 [abc123].mp4");
        std::fs::write(&real, b"x").unwrap();
        let found = find_by_id_suffix(&dir.join("Energy\u{FFFD}s Future   [abc123].mp4"));
        let other_id = find_by_id_suffix(&dir.join("Energy [zzz].mp4"));
        let no_id = find_by_id_suffix(&dir.join("Energy.mp4"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, Some(real));
        assert_eq!(other_id, None);
        assert_eq!(no_id, None);
    }

    #[test]
    fn quality() {
        assert_eq!(parse_quality("best"), None);
        assert_eq!(parse_quality("720"), Some(720));
        assert_eq!(parse_format("audio"), Format::Audio);
        assert_eq!(parse_format("anything"), Format::Video);
    }
}
