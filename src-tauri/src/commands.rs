//! Functions the UI can call with `invoke("name", { ...args })`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;

use crate::bridge::Pending;
use crate::engine::{self, Engine, EngineStatus};
use crate::error::AppError;
use crate::settings::{self, Settings, SettingsState};
use crate::tasks::{self, Manager, NewTask, Task};

#[tauri::command]
pub fn get_settings(state: State<'_, SettingsState>) -> Settings {
    state.0.lock().unwrap().clone()
}

#[tauri::command]
pub fn save_settings(app: AppHandle, mut settings: Settings) -> Result<Settings, AppError> {
    settings.normalize();
    settings::save(&app, &settings)?;
    app.state::<Manager>().limiter.set(settings.speed_limit_kbps * 1024);
    *app.state::<SettingsState>().0.lock().unwrap() = settings.clone();
    // More slots may be free now.
    tasks::pump(&app);
    Ok(settings)
}

/// Opens the Windows folder picker. Returns the new folder, or None if cancelled.
/// With `remember`, it becomes the default download folder.
#[tauri::command]
pub async fn pick_folder(app: AppHandle, start_in: Option<String>, remember: bool) -> Result<Option<String>, AppError> {
    let current = start_in
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| app.state::<SettingsState>().0.lock().unwrap().output_dir.clone());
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
    if !remember {
        return Ok(Some(folder));
    }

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
    cmd.args(downloader_core::COMMON_ARGS).arg("-U").stdin(Stdio::null());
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

#[tauri::command]
pub fn list_tasks(m: State<'_, Manager>) -> Vec<Task> {
    m.list()
}

#[tauri::command]
pub fn add_tasks(app: AppHandle, m: State<'_, Manager>, items: Vec<NewTask>, start: bool) -> Result<Vec<Task>, AppError> {
    if items.is_empty() {
        return Err(AppError::msg("Paste at least one link."));
    }
    m.add(&app, items, start)
}

/// Choices the user made in the "add download" window for a link from the browser.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserChoice {
    token: String,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    kind: String,
}

/// Add links that came from the browser extension, with their cookies and referrer.
#[tauri::command]
pub fn add_browser_tasks(
    app: AppHandle,
    m: State<'_, Manager>,
    pending: State<'_, Pending>,
    choices: Vec<BrowserChoice>,
    save_dir: String,
    format: String,
    quality: String,
    start: bool,
) -> Result<Vec<Task>, AppError> {
    let items: Vec<NewTask> = {
        let mut map = pending.0.lock().unwrap();
        choices
            .into_iter()
            .filter_map(|c| {
                let mut n = map.remove(&c.token)?;
                if !c.file_name.trim().is_empty() {
                    n.file_name = c.file_name;
                }
                if !c.kind.is_empty() {
                    n.kind = c.kind;
                }
                n.save_dir = save_dir.clone();
                n.format = format.clone();
                n.quality = quality.clone();
                Some(n)
            })
            .collect()
    };
    if items.is_empty() {
        return Err(AppError::msg("Those links are no longer available. Send them from the browser again."));
    }
    m.add(&app, items, start)
}

#[tauri::command]
pub fn discard_browser_tasks(pending: State<'_, Pending>, tokens: Vec<String>) {
    let mut map = pending.0.lock().unwrap();
    for t in tokens {
        map.remove(&t);
    }
}

/// Start (or resume) tasks. No ids = every unfinished task ("start queue").
#[tauri::command]
pub fn start_tasks(app: AppHandle, m: State<'_, Manager>, ids: Option<Vec<String>>) {
    m.start(&app, ids.as_deref());
}

/// Pause tasks. No ids = all.
#[tauri::command]
pub fn pause_tasks(app: AppHandle, m: State<'_, Manager>, ids: Option<Vec<String>>) {
    m.pause(&app, ids.as_deref());
}

#[tauri::command]
pub fn remove_tasks(app: AppHandle, m: State<'_, Manager>, ids: Vec<String>, delete_files: bool) {
    m.remove(&app, &ids, delete_files);
}

/// Restart a failed or finished task from the beginning.
#[tauri::command]
pub fn redownload_task(app: AppHandle, m: State<'_, Manager>, id: String) -> Result<Vec<Task>, AppError> {
    let t = m.list().into_iter().find(|t| t.id == id).ok_or_else(|| AppError::msg("That download is gone."))?;
    m.remove(&app, &[id], false);
    let kind = if t.kind == tasks::Kind::Media { "media" } else { "file" };
    m.add(
        &app,
        vec![NewTask { url: t.url, kind: kind.into(), save_dir: t.save_dir, format: t.format, quality: t.quality, ..Default::default() }],
        true,
    )
}

/// Give a download a fresh address (expired links), keeping what was downloaded.
#[tauri::command]
pub fn set_task_url(app: AppHandle, m: State<'_, Manager>, id: String, url: String) -> Result<(), AppError> {
    m.set_url(&app, &id, &url)
}

/// What the server says about a link, for the "add download" window.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkInfo {
    kind: &'static str,
    file_name: String,
    total: Option<u64>,
    resumable: bool,
    category: String,
}

#[tauri::command]
pub async fn probe_link(url: String) -> Result<LinkInfo, AppError> {
    let url = tasks::check_url(&url)?;
    if tasks::is_media_site(&url) {
        return Ok(LinkInfo { kind: "media", file_name: String::new(), total: None, resumable: true, category: "Video".into() });
    }
    let client = reqwest::Client::builder()
        .user_agent(tasks::BROWSER_UA)
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let src = crate::accel::Source { client, url: url.clone(), headers: Vec::new() };
    let p = crate::accel::probe(&src).await.map_err(AppError::msg)?;
    let mut name = p.file_name.unwrap_or_else(|| "download".into());
    if crate::accel::split_ext(&name).1.is_empty() {
        if let Some(ext) = p.content_type.as_deref().and_then(crate::accel::ext_for_type) {
            name = format!("{name}.{ext}");
        }
    }
    // A web page, not a file: probably a video page yt-dlp understands.
    let kind = if p.content_type.as_deref() == Some("text/html") { "media" } else { "file" };
    Ok(LinkInfo { kind, category: tasks::category_of(&name).into(), file_name: name, total: p.total, resumable: p.resumable })
}

/// Open a finished file with its default app.
#[tauri::command]
pub fn open_file(path: String) -> Result<(), AppError> {
    let p = PathBuf::from(&path);
    if !p.is_file() {
        return Err(AppError::msg("That file no longer exists."));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer").arg(&p).spawn()?;
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(&p).spawn()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open").arg(&p).spawn()?;
    Ok(())
}

/// Show the bundled browser extension folder, for "Load unpacked" in Chrome or Edge.
#[tauri::command]
pub fn open_extension_folder(app: AppHandle) -> Result<String, AppError> {
    let dir = app.path().resource_dir()?.join("browser-extension");
    if !dir.is_dir() {
        return Err(AppError::msg("The browser-extension folder is missing from the installation."));
    }
    let shown = dir.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    reveal_path(shown.clone())?;
    Ok(shown)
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
}
