//! The download list: every download is a task with a status. Tasks are saved to
//! %APPDATA%\com.videodownloader.app\tasks.json, so the list and unfinished
//! downloads survive a restart.
//!
//! Two kinds of task:
//!   file   any http(s) file, fetched by `accel` over several connections
//!   media  a video-site page (YouTube, TikTok…), fetched by yt-dlp
//!
//! Events sent to the frontend:
//!   task-updated   the full task (minus private headers)
//!   task-progress  { id, downloaded, total, speed, eta, percent?, segments? }
//!   task-removed   { id }

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::sync::watch;

use crate::accel::{self, Seg};
use crate::engine::Engine;
use crate::error::AppError;
use crate::limiter::Limiter;
use crate::settings;

pub const TEMP_EXT: &str = "vcpart";

/// Recent Chrome on Windows. Some servers refuse unknown clients.
pub const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    File,
    Media,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// In the list, not started. The queue or scheduler starts it.
    #[default]
    Waiting,
    /// Starts as soon as a slot is free.
    Queued,
    Connecting,
    Downloading,
    /// yt-dlp merging or converting.
    Processing,
    Paused,
    Done,
    Error,
}

impl Status {
    pub fn is_running(self) -> bool {
        matches!(self, Status::Connecting | Status::Downloading | Status::Processing)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub url: String,
    pub kind: Kind,
    pub file_name: String,
    /// Final path. Chosen when the download first starts.
    pub file_path: String,
    /// Folder chosen when adding; empty = the default folder (+ category).
    pub save_dir: String,
    pub category: String,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub resumable: bool,
    pub segments: Vec<Seg>,
    pub status: Status,
    pub message: String,
    /// Media only: "video" / "audio" and "best" / "1080"…
    pub format: String,
    pub quality: String,
    /// Cookie, Referer, User-Agent from the browser. Never sent to the UI.
    pub headers: Vec<(String, String)>,
    pub added_at: u64,
    pub finished_at: Option<u64>,
}

impl Task {
    /// What the UI gets: no cookies.
    fn public(&self) -> Task {
        Task { headers: Vec::new(), ..self.clone() }
    }
    fn temp_path(&self) -> PathBuf {
        PathBuf::from(format!("{}.{TEMP_EXT}", self.file_path))
    }
}

/// A download to add, from the UI, the browser extension or the clipboard.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NewTask {
    pub url: String,
    /// "auto", "file" or "media".
    pub kind: String,
    pub file_name: String,
    pub save_dir: String,
    pub format: String,
    pub quality: String,
    pub referrer: String,
    pub cookies: String,
    pub user_agent: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressMsg<'a> {
    id: &'a str,
    downloaded: u64,
    total: Option<u64>,
    speed: f64,
    eta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    percent: Option<f64>,
    /// [start, end, pos] of each segment, for the segment bar.
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<Vec<[u64; 3]>>,
}

#[derive(Clone, Serialize)]
struct IdMsg<'a> {
    id: &'a str,
}

pub struct Manager {
    tasks: Mutex<Vec<Task>>,
    /// Cancel switches of running downloads.
    running: Mutex<HashMap<String, watch::Sender<bool>>>,
    pub limiter: Arc<Limiter>,
    client: reqwest::Client,
    dirty: AtomicBool,
}

impl Default for Manager {
    fn default() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(BROWSER_UA)
            .connect_timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(0)
            .build()
            .expect("http client");
        Self {
            tasks: Mutex::default(),
            running: Mutex::default(),
            limiter: Arc::default(),
            client,
            dirty: AtomicBool::new(false),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn new_id() -> String {
    use std::sync::atomic::AtomicU32;
    static N: AtomicU32 = AtomicU32::new(0);
    format!("{:x}-{:x}", now_ms(), N.fetch_add(1, Ordering::Relaxed))
}

// ---------- categories & sites ----------

pub const CATEGORIES: &[(&str, &[&str])] = &[
    ("Compressed", &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab", "arj", "lz", "lzh"]),
    ("Documents", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf", "odt", "ods", "odp", "csv", "epub", "md"]),
    ("Music", &["mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "wma", "opus", "aif", "aiff", "mid"]),
    ("Programs", &["exe", "msi", "msix", "appx", "apk", "xapk", "dmg", "pkg", "deb", "rpm", "appimage", "jar"]),
    ("Video", &["mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp", "ts", "m2ts", "vob"]),
    ("Images", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "tif", "tiff", "heic", "psd", "raw"]),
];

pub fn category_of(file_name: &str) -> &'static str {
    let ext = accel::split_ext(file_name).1.to_ascii_lowercase();
    CATEGORIES
        .iter()
        .find(|(_, exts)| exts.contains(&ext.as_str()))
        .map(|(c, _)| *c)
        .unwrap_or("General")
}

/// Sites whose pages are handed to yt-dlp instead of being downloaded as files.
const MEDIA_SITES: &[&str] = &[
    "youtube.com", "youtu.be", "tiktok.com", "instagram.com", "facebook.com", "fb.watch",
    "x.com", "twitter.com", "vimeo.com", "dailymotion.com", "twitch.tv", "reddit.com",
    "soundcloud.com", "bilibili.com", "streamable.com",
];

pub fn is_media_site(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    MEDIA_SITES
        .iter()
        .any(|s| host == *s || host.strip_suffix(s).is_some_and(|r| r.ends_with('.')))
}

/// A link worth offering from the clipboard: a video site, or a path ending in a known file type.
pub fn looks_downloadable(url: &str) -> bool {
    if is_media_site(url) {
        return true;
    }
    accel::name_from_url(url).is_some_and(|n| category_of(&n) != "General")
}

pub fn check_url(url: &str) -> Result<String, AppError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(AppError::msg("Paste a link first."));
    }
    let ok = reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    if !ok || url.contains(char::is_whitespace) || url.len() > 8000 {
        return Err(AppError::msg("That doesn't look like a link. It should start with https://"));
    }
    Ok(url.to_string())
}

/// `name.ext`, or `name (2).ext` etc. if taken on disk or by another task.
fn unique_path(dir: &Path, name: &str, taken: &HashSet<String>) -> PathBuf {
    let (stem, ext) = accel::split_ext(name);
    for n in 1.. {
        let candidate = if n == 1 {
            name.to_string()
        } else if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let p = dir.join(&candidate);
        let temp = PathBuf::from(format!("{}.{TEMP_EXT}", p.display()));
        if !p.exists() && !temp.exists() && !taken.contains(&p.to_string_lossy().to_lowercase()) {
            return p;
        }
    }
    unreachable!()
}

// ---------- the manager ----------

fn mgr(app: &AppHandle) -> tauri::State<'_, Manager> {
    app.state::<Manager>()
}

impl Manager {
    pub fn list(&self) -> Vec<Task> {
        self.tasks.lock().unwrap().iter().map(Task::public).collect()
    }

    pub fn has_running(&self) -> bool {
        !self.running.lock().unwrap().is_empty()
    }

    fn get(&self, id: &str) -> Option<Task> {
        self.tasks.lock().unwrap().iter().find(|t| t.id == id).cloned()
    }

    /// Change a task and tell the UI. Returns false if the task is gone (removed).
    fn edit(&self, app: &AppHandle, id: &str, f: impl FnOnce(&mut Task)) -> bool {
        let snapshot = {
            let mut tasks = self.tasks.lock().unwrap();
            let Some(t) = tasks.iter_mut().find(|t| t.id == id) else { return false };
            f(t);
            t.public()
        };
        self.dirty.store(true, Ordering::Relaxed);
        let _ = app.emit("task-updated", snapshot);
        true
    }

    pub fn add(&self, app: &AppHandle, items: Vec<NewTask>, start: bool) -> Result<Vec<Task>, AppError> {
        let s = settings::current(app);
        let mut added = Vec::new();
        for n in items {
            let url = check_url(&n.url)?;
            let kind = match n.kind.as_str() {
                "file" => Kind::File,
                "media" => Kind::Media,
                _ if is_media_site(&url) => Kind::Media,
                _ => Kind::File,
            };
            let mut headers = Vec::new();
            for (k, v) in [("User-Agent", &n.user_agent), ("Referer", &n.referrer), ("Cookie", &n.cookies)] {
                if !v.trim().is_empty() && !v.contains(['\r', '\n']) {
                    headers.push((k.to_string(), v.trim().to_string()));
                }
            }
            let file_name = if !n.file_name.trim().is_empty() {
                accel::sanitize(&n.file_name)
            } else if kind == Kind::File {
                accel::name_from_url(&url).unwrap_or_default()
            } else {
                String::new()
            };
            let pick = |v: &str, d: &str| if v.is_empty() { d.to_string() } else { v.to_string() };
            let task = Task {
                id: new_id(),
                category: if kind == Kind::Media { String::new() } else { category_of(&file_name).to_string() },
                url,
                kind,
                file_name,
                save_dir: n.save_dir.trim().to_string(),
                status: if start { Status::Queued } else { Status::Waiting },
                format: pick(&n.format, &s.format),
                quality: pick(&n.quality, &s.quality),
                headers,
                added_at: now_ms(),
                ..Default::default()
            };
            added.push(task);
        }
        {
            let mut tasks = self.tasks.lock().unwrap();
            tasks.extend(added.iter().cloned());
        }
        self.dirty.store(true, Ordering::Relaxed);
        for t in &added {
            let _ = app.emit("task-updated", t.public());
        }
        pump(app);
        Ok(added.iter().map(Task::public).collect())
    }

    /// Queue the given tasks (or all unfinished ones) to start when a slot is free.
    pub fn start(&self, app: &AppHandle, ids: Option<&[String]>) {
        let picked: Vec<String> = self
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|t| ids.map_or(true, |ids| ids.contains(&t.id)))
            .filter(|t| matches!(t.status, Status::Waiting | Status::Paused | Status::Error))
            .map(|t| t.id.clone())
            .collect();
        for id in picked {
            self.edit(app, &id, |t| {
                t.status = Status::Queued;
                t.message.clear();
            });
        }
        pump(app);
    }

    /// Pause the given tasks, or all of them.
    pub fn pause(&self, app: &AppHandle, ids: Option<&[String]>) {
        let picked: Vec<(String, Status)> = self
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|t| ids.map_or(true, |ids| ids.contains(&t.id)))
            .map(|t| (t.id.clone(), t.status))
            .collect();
        for (id, status) in picked {
            if status.is_running() {
                if let Some(tx) = self.running.lock().unwrap().get(&id) {
                    tx.send_replace(true);
                }
            } else if status == Status::Queued {
                self.edit(app, &id, |t| t.status = Status::Paused);
            }
        }
    }

    pub fn remove(&self, app: &AppHandle, ids: &[String], delete_files: bool) {
        let removed: Vec<Task> = {
            let mut tasks = self.tasks.lock().unwrap();
            let (gone, kept) = std::mem::take(&mut *tasks).into_iter().partition(|t| ids.contains(&t.id));
            *tasks = kept;
            gone
        };
        for t in removed {
            if let Some(tx) = self.running.lock().unwrap().get(&t.id) {
                // The download's own cleanup deletes the temp file once it lets go of it.
                tx.send_replace(true);
            } else if t.kind == Kind::File && !t.file_path.is_empty() {
                let _ = std::fs::remove_file(t.temp_path());
            }
            if delete_files && t.status == Status::Done && !t.file_path.is_empty() {
                let _ = std::fs::remove_file(&t.file_path);
            }
            let _ = app.emit("task-removed", IdMsg { id: &t.id });
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Point a task at a new address, e.g. when a download link expired. Keeps progress.
    pub fn set_url(&self, app: &AppHandle, id: &str, url: &str) -> Result<(), AppError> {
        let url = check_url(url)?;
        if self.running.lock().unwrap().contains_key(id) {
            return Err(AppError::msg("Pause the download before changing its address."));
        }
        self.edit(app, id, |t| t.url = url);
        Ok(())
    }

    // ---------- saving ----------

    fn tasks_path(app: &AppHandle) -> Result<PathBuf, AppError> {
        Ok(app.path().app_config_dir()?.join("tasks.json"))
    }

    pub fn load(&self, app: &AppHandle) {
        let Ok(path) = Self::tasks_path(app) else { return };
        let Ok(text) = std::fs::read_to_string(path) else { return };
        let Ok(mut list) = serde_json::from_str::<Vec<Task>>(&text) else { return };
        for t in &mut list {
            // Downloads cut off by closing the app wait to be resumed.
            if t.status.is_running() {
                t.status = Status::Paused;
            }
        }
        *self.tasks.lock().unwrap() = list;
    }

    fn save(&self, app: &AppHandle) -> Result<(), AppError> {
        let path = Self::tasks_path(app)?;
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let json = serde_json::to_string(&*self.tasks.lock().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn save_if_dirty(&self, app: &AppHandle) {
        if self.dirty.swap(false, Ordering::Relaxed) && self.save(app).is_err() {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }
}

/// Start queued tasks while there are free slots.
pub fn pump(app: &AppHandle) {
    let m = mgr(app);
    let max = settings::current(app).max_concurrent as usize;
    loop {
        let id = {
            let mut tasks = m.tasks.lock().unwrap();
            let mut running = m.running.lock().unwrap();
            if running.len() >= max {
                return;
            }
            let Some(t) = tasks.iter_mut().find(|t| t.status == Status::Queued && !running.contains_key(&t.id)) else {
                return;
            };
            t.status = Status::Connecting;
            t.message.clear();
            let (tx, _) = watch::channel(false);
            running.insert(t.id.clone(), tx);
            t.id.clone()
        };
        if let Some(t) = m.get(&id) {
            let _ = app.emit("task-updated", t.public());
        }
        let app = app.clone();
        tauri::async_runtime::spawn(async move { run_task(app, id).await });
    }
}

enum Finish {
    Done,
    Paused,
    Failed(String),
}

async fn run_task(app: AppHandle, id: String) {
    let m = mgr(&app);
    let cancel = m.running.lock().unwrap().get(&id).map(|tx| tx.subscribe());
    let (Some(cancel), Some(task)) = (cancel, m.get(&id)) else {
        m.running.lock().unwrap().remove(&id);
        return;
    };

    let finish = match task.kind {
        Kind::File => run_file(&app, task, cancel).await,
        Kind::Media => run_media(&app, task, cancel).await,
    };

    m.running.lock().unwrap().remove(&id);
    m.edit(&app, &id, |t| match finish {
        Finish::Done => {
            t.status = Status::Done;
            t.finished_at = Some(now_ms());
            t.message.clear();
            t.segments.clear();
        }
        Finish::Paused => t.status = Status::Paused,
        Finish::Failed(ref e) => {
            t.status = Status::Error;
            t.message = e.clone();
        }
    });
    if matches!(finish, Finish::Done) {
        let _ = app.emit("task-finished", IdMsg { id: &id });
    }
    pump(&app);
}

/// Folder for a task: the one chosen when adding, or the default (+ category).
fn target_dir(app: &AppHandle, task: &Task, category: &str) -> PathBuf {
    if !task.save_dir.is_empty() {
        return PathBuf::from(&task.save_dir);
    }
    let s = settings::current(app);
    let base = PathBuf::from(&s.output_dir);
    if s.sort_by_category && !category.is_empty() {
        base.join(category)
    } else {
        base
    }
}

async fn run_file(app: &AppHandle, task: Task, mut cancel: watch::Receiver<bool>) -> Finish {
    let m = mgr(app);
    let id = task.id.clone();
    let src = accel::Source { client: m.client.clone(), url: task.url.clone(), headers: task.headers.clone() };

    let probe = tokio::select! {
        p = accel::probe(&src) => p,
        _ = cancel.wait_for(|c| *c) => return Finish::Paused,
    };
    let probe = match probe {
        Ok(p) => p,
        Err(e) => return Finish::Failed(e),
    };

    let temp_exists = !task.file_path.is_empty() && task.temp_path().exists();
    let can_resume = temp_exists
        && task.resumable
        && probe.resumable
        && probe.total == task.total
        && !task.segments.is_empty();
    if task.total.is_some() && probe.total != task.total && !task.segments.is_empty() {
        // The file on the server changed: what we have is useless.
        let _ = std::fs::remove_file(task.temp_path());
    }

    // Name and place the file the first time it starts.
    let mut file_path = task.file_path.clone();
    if file_path.is_empty() {
        let mut name = if task.file_name.is_empty() {
            probe.file_name.clone().unwrap_or_else(|| "download".into())
        } else {
            task.file_name.clone()
        };
        if accel::split_ext(&name).1.is_empty() {
            if let Some(ext) = probe.content_type.as_deref().and_then(accel::ext_for_type) {
                name = format!("{name}.{ext}");
            }
        }
        let category = category_of(&name);
        let dir = target_dir(app, &task, category);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return Finish::Failed(format!("Could not create the folder {}: {e}", dir.display()));
        }
        let taken: HashSet<String> = m
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.id != id && !t.file_path.is_empty())
            .map(|t| t.file_path.to_lowercase())
            .collect();
        file_path = unique_path(&dir, &name, &taken).to_string_lossy().into_owned();
        let final_name = Path::new(&file_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
        let fp = file_path.clone();
        m.edit(app, &id, |t| {
            t.file_path = fp;
            t.file_name = final_name;
            t.category = category.to_string();
        });
    } else if let Some(dir) = Path::new(&file_path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }

    let segs = Arc::new(Mutex::new(if can_resume { task.segments.clone() } else { Vec::new() }));
    m.edit(app, &id, |t| {
        t.total = probe.total;
        t.resumable = probe.resumable;
        t.status = Status::Downloading;
    });

    let temp = PathBuf::from(format!("{file_path}.{TEMP_EXT}"));
    let ticker = spawn_ticker(app.clone(), id.clone(), segs.clone(), probe.total);
    let connections = settings::current(app).connections as usize;
    let result = accel::run(src, &temp, probe.total, probe.resumable, connections, segs.clone(), m.limiter.clone(), cancel)
        .await;
    ticker.abort();

    let saved = segs.lock().unwrap().clone();
    let done = accel::downloaded(&saved);
    let listed = m.edit(app, &id, |t| {
        t.segments = saved;
        t.downloaded = done;
    });
    if !listed {
        let _ = std::fs::remove_file(&temp);
        return Finish::Paused;
    }

    match result {
        Ok(accel::End::Paused) => Finish::Paused,
        Err(e) => Finish::Failed(e),
        Ok(accel::End::Done) => {
            let mut dest = PathBuf::from(&file_path);
            if dest.exists() {
                // Something else took the name meanwhile.
                let dir = dest.parent().map(Path::to_path_buf).unwrap_or_default();
                let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                dest = unique_path(&dir, &name, &HashSet::new());
            }
            if let Err(e) = std::fs::rename(&temp, &dest) {
                return Finish::Failed(format!("Could not finish the file: {e}"));
            }
            let final_path = dest.to_string_lossy().into_owned();
            let final_name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let size = std::fs::metadata(&dest).map(|md| md.len()).ok();
            m.edit(app, &id, |t| {
                t.file_path = final_path;
                t.file_name = final_name;
                t.total = size.or(t.total);
                t.downloaded = size.unwrap_or(t.downloaded);
            });
            Finish::Done
        }
    }
}

/// Every half second: progress to the UI. Every few seconds: progress saved to disk.
fn spawn_ticker(app: AppHandle, id: String, segs: Arc<Mutex<Vec<Seg>>>, total: Option<u64>) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let mut last = (Instant::now(), accel::downloaded(&segs.lock().unwrap()));
        let mut speed = 0.0_f64;
        let mut tick = 0u32;
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            tick += 1;
            let snap = segs.lock().unwrap().clone();
            let done = accel::downloaded(&snap);
            let now = Instant::now();
            let dt = now.duration_since(last.0).as_secs_f64().max(0.001);
            let inst = done.saturating_sub(last.1) as f64 / dt;
            speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
            last = (now, done);
            let eta = total.filter(|_| speed > 1.0).map(|t| t.saturating_sub(done) as f64 / speed);
            let mut bars: Vec<[u64; 3]> = snap.iter().map(|s| [s.start, s.end, s.pos]).collect();
            bars.sort_unstable();
            let _ = app.emit(
                "task-progress",
                ProgressMsg { id: &id, downloaded: done, total, speed, eta, percent: None, segments: Some(bars) },
            );
            if tick % 6 == 0 {
                let m = mgr(&app);
                if let Some(t) = m.tasks.lock().unwrap().iter_mut().find(|t| t.id == id) {
                    t.segments = snap;
                    t.downloaded = done;
                }
                m.dirty.store(true, Ordering::Relaxed);
            }
        }
    })
}

async fn run_media(app: &AppHandle, task: Task, cancel: watch::Receiver<bool>) -> Finish {
    use downloader_core::{friendly_error, Event, Format, Job, Outcome};

    let Some(paths) = app.state::<Engine>().paths() else {
        return Finish::Failed("The video engine is still being set up. Try again in a moment.".into());
    };
    let format = if task.format == "audio" { Format::Audio } else { Format::Video };
    let category = if format == Format::Audio { "Music" } else { "Video" };
    let dir = target_dir(app, &task, category);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Finish::Failed(format!("Could not create the folder {}: {e}", dir.display()));
    }
    let id = task.id.clone();
    mgr(app).edit(app, &id, |t| {
        t.category = category.to_string();
        t.status = Status::Downloading;
    });

    let job = Job {
        url: task.url.clone(),
        format,
        max_height: task.quality.parse::<u32>().ok().filter(|h| *h >= 144),
        output_dir: dir,
        ytdlp: paths.ytdlp,
        ffmpeg_dir: Some(paths.bin_dir),
        extra_args: Vec::new(),
        output_name: None,
    };

    let (ev_app, ev_id) = (app.clone(), id.clone());
    let on_event = move |e: Event| {
        let m = mgr(&ev_app);
        match e {
            Event::Title(title) => {
                m.edit(&ev_app, &ev_id, |t| t.file_name = title);
            }
            Event::Stage(stage) => {
                m.edit(&ev_app, &ev_id, |t| {
                    t.status = Status::Processing;
                    t.message = stage.to_string();
                });
            }
            Event::Progress(p) => {
                let downloaded = p.downloaded.unwrap_or(0.0) as u64;
                let total = p.total.map(|t| t as u64);
                let _ = ev_app.emit(
                    "task-progress",
                    ProgressMsg {
                        id: &ev_id,
                        downloaded,
                        total,
                        speed: p.speed.unwrap_or(0.0),
                        eta: p.eta,
                        percent: p.percent,
                        segments: None,
                    },
                );
                let mut tasks = m.tasks.lock().unwrap();
                if let Some(t) = tasks.iter_mut().find(|t| t.id == ev_id) {
                    if t.status == Status::Processing {
                        t.status = Status::Downloading;
                        t.message.clear();
                        let _ = ev_app.emit("task-updated", t.public());
                    }
                    t.downloaded = downloaded;
                    t.total = total;
                }
            }
        }
    };
    let mut cancel = cancel;
    let stop = async move {
        let _ = cancel.wait_for(|c| *c).await;
    };

    match downloader_core::run(&job, on_event, stop).await {
        Ok(Outcome::Done(path)) => {
            if let Some(p) = path {
                let size = std::fs::metadata(&p).map(|md| md.len()).ok();
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let fp = p.to_string_lossy().into_owned();
                mgr(app).edit(app, &id, |t| {
                    t.file_path = fp;
                    t.file_name = name;
                    t.total = size;
                    t.downloaded = size.unwrap_or(0);
                });
            }
            Finish::Done
        }
        // yt-dlp keeps its .part files and continues them next time.
        Ok(Outcome::Cancelled) => Finish::Paused,
        Ok(Outcome::Failed(raw)) => Finish::Failed(friendly_error(&raw)),
        Err(e) => Finish::Failed(format!("Could not run the video engine: {e}")),
    }
}

// ---------- background loops ----------

/// Saves the list every couple of seconds when it changed, and runs the scheduler.
pub fn spawn_background(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_fired = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            mgr(&app).save_if_dirty(&app);
            scheduler_tick(&app, &mut last_fired);
        }
    });
}

fn scheduler_tick(app: &AppHandle, last_fired: &mut String) {
    use chrono::{Datelike, Local, Timelike};
    let sched = settings::current(app).schedule;
    if !sched.enabled {
        return;
    }
    let now = Local::now();
    let day = now.weekday().num_days_from_monday() as u8;
    if !sched.days.contains(&day) {
        return;
    }
    let hm = format!("{:02}:{:02}", now.hour(), now.minute());
    let key = format!("{}-{hm}", now.date_naive());
    if *last_fired == key {
        return;
    }
    let m = mgr(app);
    if hm == sched.start {
        *last_fired = key;
        m.start(app, None);
        let _ = app.emit("scheduler", "Scheduled downloads started");
    } else if !sched.stop.is_empty() && hm == sched.stop {
        *last_fired = key;
        m.pause(app, None);
        let _ = app.emit("scheduler", "Scheduled downloads stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories() {
        assert_eq!(category_of("setup.EXE"), "Programs");
        assert_eq!(category_of("a.tar.gz"), "Compressed");
        assert_eq!(category_of("song.flac"), "Music");
        assert_eq!(category_of("README"), "General");
    }

    #[test]
    fn media_sites() {
        assert!(is_media_site("https://www.youtube.com/watch?v=1"));
        assert!(is_media_site("https://m.tiktok.com/@a/video/1"));
        assert!(!is_media_site("https://notyoutube.com/x"));
        assert!(!is_media_site("https://example.com/file.zip"));
    }

    #[test]
    fn clipboard_filter() {
        assert!(looks_downloadable("https://example.com/a/b/setup.exe?token=1"));
        assert!(looks_downloadable("https://youtu.be/abc"));
        assert!(!looks_downloadable("https://example.com/page"));
        assert!(!looks_downloadable("https://example.com/index.html"));
    }

    #[test]
    fn urls() {
        assert!(check_url("https://a.com/x.zip").is_ok());
        assert_eq!(check_url("  https://a.com/x ").unwrap(), "https://a.com/x");
        assert!(check_url("").is_err());
        assert!(check_url("ftp://a.com/x").is_err());
        assert!(check_url("https://a.com/x --exec calc").is_err());
        assert!(check_url("a.com/x.zip").is_err());
    }

    #[test]
    fn unique_names() {
        let dir = std::env::temp_dir().join(format!("vc-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.zip"), b"x").unwrap();
        let mut taken = HashSet::new();
        taken.insert(dir.join("a (2).zip").to_string_lossy().to_lowercase());
        let p = unique_path(&dir, "a.zip", &taken);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(p.file_name().unwrap(), "a (3).zip");
    }
}
