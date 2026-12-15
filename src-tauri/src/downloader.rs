//! Runs yt-dlp for one link, streams its progress to the UI, and supports cancel.
//!
//! Events sent to the frontend (all carry the download `id`):
//!   download-info      { id, title }
//!   download-progress  { id, percent, downloaded, total, speed, eta }
//!   download-stage     { id, stage }            e.g. "Merging audio and video"
//!   download-done      { id, filePath }
//!   download-error     { id, message }
//!   download-cancelled { id }

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Video,
    Audio,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub url: String,
    pub format: Format,
    /// Max video height, None = best available.
    pub max_height: Option<u32>,
    pub output_dir: PathBuf,
    pub ytdlp: PathBuf,
    pub bin_dir: PathBuf,
}

/// Cancel handles for running downloads, keyed by id.
#[derive(Default)]
pub struct Downloads {
    cancels: Mutex<HashMap<String, oneshot::Sender<()>>>,
}

impl Downloads {
    pub fn cancel(&self, id: &str) -> bool {
        match self.cancels.lock().unwrap().remove(id) {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub id: String,
    pub percent: Option<f64>,
    pub downloaded: Option<f64>,
    pub total: Option<f64>,
    /// bytes per second
    pub speed: Option<f64>,
    /// seconds
    pub eta: Option<f64>,
}

#[derive(Clone, Serialize)]
struct IdMsg<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'a str>,
    #[serde(rename = "filePath", skip_serializing_if = "Option::is_none")]
    file_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
}

impl<'a> IdMsg<'a> {
    fn new(id: &'a str) -> Self {
        Self { id, title: None, stage: None, file_path: None, message: None }
    }
}

const PROGRESS_TEMPLATE: &str = "download:PROG|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s";
const POSTPROCESS_TEMPLATE: &str = "postprocess:POST|%(progress.postprocessor)s|%(progress.status)s";
const OUTPUT_TEMPLATE: &str = "%(title).150B [%(id)s].%(ext)s";

fn video_selector(max_height: Option<u32>) -> String {
    // Prefer mp4/m4a so files play everywhere on Windows without re-encoding.
    match max_height {
        None => "bv*[ext=mp4]+ba[ext=m4a]/bv*+ba/b".to_string(),
        Some(h) => format!(
            "bv*[height<={h}][ext=mp4]+ba[ext=m4a]/bv*[height<={h}]+ba/b[height<={h}]/bv*+ba/b"
        ),
    }
}

/// Options every yt-dlp call needs. `no-certifi` makes it trust the system certificate
/// store, so it works behind antivirus or company HTTPS scanning.
pub const COMMON_ARGS: [&str; 2] = ["--compat-options", "no-certifi"];

/// The full yt-dlp command line for a job.
pub fn build_args(job: &Job) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&COMMON_ARGS);
    // The packaged yt-dlp.exe ignores PYTHONIOENCODING / PYTHONUTF8. Without this it prints
    // file paths in the Windows code page, which mangles emoji and other special characters.
    push(&["--encoding", "utf-8"]);
    push(&[
        "--newline",
        "--no-playlist",
        "--color",
        "never",
        "--progress",
        "--no-simulate",
        "--windows-filenames",
        "--no-mtime",
    ]);
    push(&["--ffmpeg-location", &job.bin_dir.to_string_lossy()]);
    push(&["-P", &job.output_dir.to_string_lossy(), "-o", OUTPUT_TEMPLATE]);
    push(&["--progress-template", PROGRESS_TEMPLATE]);
    push(&["--progress-template", POSTPROCESS_TEMPLATE]);
    push(&["--print", "before_dl:TITLE|%(title)s"]);
    push(&["--print", "after_move:FILE|%(filepath)s"]);

    match job.format {
        Format::Video => {
            let sel = video_selector(job.max_height);
            push(&["-f", &sel, "--merge-output-format", "mp4"]);
        }
        Format::Audio => {
            push(&["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"]);
        }
    }

    // "--" stops a URL from ever being read as an option.
    push(&["--", job.url.trim()]);
    a
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parse the part after "PROG|" from our progress template.
pub fn parse_progress(id: &str, rest: &str) -> Option<Progress> {
    let p: Vec<&str> = rest.split('|').collect();
    if p.len() < 5 {
        return None;
    }
    let downloaded = num(p[0]);
    let total = num(p[1]).or_else(|| num(p[2]));
    let percent = match (downloaded, total) {
        (Some(d), Some(t)) if t > 0.0 => Some((d / t * 100.0).clamp(0.0, 100.0)),
        _ => None,
    };
    Some(Progress {
        id: id.to_string(),
        percent,
        downloaded,
        total,
        speed: num(p[3]),
        eta: num(p[4]),
    })
}

/// Turn yt-dlp's error text into something a normal user understands.
pub fn friendly_error(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("unsupported url") {
        "This link isn't supported. Make sure it points to a single video post.".into()
    } else if l.contains("requested format is not available") {
        "That quality isn't available for this video. Try \"Best\".".into()
    } else if l.contains("http error 429") || l.contains("too many requests") || l.contains("rate-limit") {
        "The site is rate-limiting downloads. Wait a few minutes and try again.".into()
    } else if l.contains("private")
        || l.contains("login")
        || l.contains("log in")
        || l.contains("sign in")
        || l.contains("cookies")
    {
        format!("This video needs a logged-in account (private, age-restricted or login-only). Details: {raw}")
    } else if l.contains("getaddrinfo")
        || l.contains("timed out")
        || l.contains("unable to download webpage")
        || l.contains("connection")
    {
        "Couldn't reach the site. Check your internet connection and try again.".into()
    } else if raw.trim().is_empty() {
        "The download failed for an unknown reason.".into()
    } else {
        raw.trim().to_string()
    }
}

#[derive(Default)]
struct Shared {
    last_error: Option<String>,
    file_path: Option<String>,
    tail: Vec<String>,
}

fn handle_line(app: &AppHandle, id: &str, line: &str, shared: &Mutex<Shared>) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if let Some(rest) = line.strip_prefix("PROG|") {
        if let Some(p) = parse_progress(id, rest) {
            let _ = app.emit("download-progress", p);
        }
    } else if let Some(rest) = line.strip_prefix("POST|") {
        let mut parts = rest.split('|');
        let pp = parts.next().unwrap_or("");
        let status = parts.next().unwrap_or("");
        if status == "started" {
            let stage = match pp {
                "Merger" => "Merging audio and video…",
                "ExtractAudio" => "Converting to MP3…",
                "FFmpegVideoConvertor" | "FFmpegVideoRemuxer" => "Converting video…",
                "MoveFiles" => "Saving file…",
                _ => "Processing…",
            };
            let mut m = IdMsg::new(id);
            m.stage = Some(stage);
            let _ = app.emit("download-stage", m);
        }
    } else if let Some(title) = line.strip_prefix("TITLE|") {
        let mut m = IdMsg::new(id);
        m.title = Some(title);
        let _ = app.emit("download-info", m);
    } else if let Some(path) = line.strip_prefix("FILE|") {
        shared.lock().unwrap().file_path = Some(path.to_string());
    } else if let Some(err) = line.strip_prefix("ERROR:") {
        shared.lock().unwrap().last_error = Some(err.trim().to_string());
    } else {
        let mut s = shared.lock().unwrap();
        s.tail.push(line.to_string());
        if s.tail.len() > 5 {
            s.tail.remove(0);
        }
    }
}

async fn pump<R: AsyncRead + Unpin>(reader: R, app: AppHandle, id: String, shared: Arc<Mutex<Shared>>) {
    let mut segments = BufReader::new(reader).split(b'\n');
    while let Ok(Some(raw)) = segments.next_segment().await {
        let text = String::from_utf8_lossy(&raw);
        for piece in text.split('\r') {
            handle_line(&app, &id, piece, &shared);
        }
    }
}

/// Kill yt-dlp and anything it started (ffmpeg) so cancel is immediate.
async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(crate::engine::CREATE_NO_WINDOW);
        let _ = c.status().await;
    }
    let _ = child.kill().await;
}

enum Outcome {
    Done(Option<String>),
    Cancelled,
    Failed(String),
}

async fn run(app: &AppHandle, job: &Job, cancel_rx: oneshot::Receiver<()>) -> Result<Outcome, AppError> {
    let mut cmd = Command::new(&job.ytdlp);
    cmd.args(build_args(job))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(crate::engine::CREATE_NO_WINDOW);

    let mut child = cmd.spawn()?;
    let shared = Arc::new(Mutex::new(Shared::default()));

    let out = child.stdout.take().map(|r| {
        tauri::async_runtime::spawn(pump(r, app.clone(), job.id.clone(), shared.clone()))
    });
    let err = child.stderr.take().map(|r| {
        tauri::async_runtime::spawn(pump(r, app.clone(), job.id.clone(), shared.clone()))
    });

    let status = tokio::select! {
        s = child.wait() => Some(s?),
        _ = cancel_rx => None,
    };

    let Some(status) = status else {
        kill_tree(&mut child).await;
        return Ok(Outcome::Cancelled);
    };

    // Let the readers drain the last lines (file path, final error).
    for h in [out, err].into_iter().flatten() {
        let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
    }

    let s = shared.lock().unwrap();
    if status.success() {
        Ok(Outcome::Done(s.file_path.clone()))
    } else {
        let raw = s
            .last_error
            .clone()
            .or_else(|| s.tail.last().cloned())
            .unwrap_or_else(|| format!("yt-dlp exited with code {:?}", status.code()));
        Ok(Outcome::Failed(friendly_error(&raw)))
    }
}

/// Register the job and run it in the background. Returns immediately.
pub fn start(app: AppHandle, job: Job) -> Result<(), AppError> {
    let (tx, rx) = oneshot::channel();
    {
        let downloads = app.state::<Downloads>();
        let mut map = downloads.cancels.lock().unwrap();
        if map.contains_key(&job.id) {
            return Err(AppError::msg("A download with this id is already running"));
        }
        map.insert(job.id.clone(), tx);
    }

    tauri::async_runtime::spawn(async move {
        let result = run(&app, &job, rx).await;
        app.state::<Downloads>().cancels.lock().unwrap().remove(&job.id);

        let id = job.id.as_str();
        let mut m = IdMsg::new(id);
        match result {
            Ok(Outcome::Done(path)) => {
                m.file_path = path.as_deref();
                let _ = app.emit("download-done", m);
            }
            Ok(Outcome::Cancelled) => {
                let _ = app.emit("download-cancelled", m);
            }
            Ok(Outcome::Failed(msg)) => {
                m.message = Some(&msg);
                let _ = app.emit("download-error", m);
            }
            Err(e) => {
                let text = e.to_string();
                m.message = Some(&text);
                let _ = app.emit("download-error", m);
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(format: Format, max_height: Option<u32>) -> Job {
        Job {
            id: "1".into(),
            url: " https://www.youtube.com/watch?v=abc ".into(),
            format,
            max_height,
            output_dir: PathBuf::from("/out"),
            ytdlp: PathBuf::from("/bin/yt-dlp"),
            bin_dir: PathBuf::from("/bin"),
        }
    }

    #[test]
    fn progress_with_known_total() {
        let p = parse_progress("x", "500|1000|NA|250.5|2").unwrap();
        assert_eq!(p.percent, Some(50.0));
        assert_eq!(p.speed, Some(250.5));
        assert_eq!(p.eta, Some(2.0));
    }

    #[test]
    fn progress_falls_back_to_estimate() {
        let p = parse_progress("x", "250|NA|1000|NA|NA").unwrap();
        assert_eq!(p.percent, Some(25.0));
        assert_eq!(p.speed, None);
    }

    #[test]
    fn progress_unknown_total() {
        let p = parse_progress("x", "250|NA|NA|NA|NA").unwrap();
        assert_eq!(p.percent, None);
        assert!(parse_progress("x", "garbage").is_none());
    }

    #[test]
    fn video_args() {
        let a = build_args(&job(Format::Video, Some(720)));
        assert_eq!(a.last().unwrap(), "https://www.youtube.com/watch?v=abc");
        assert_eq!(a[a.len() - 2], "--");
        let f = a.iter().position(|s| s == "-f").unwrap();
        assert!(a[f + 1].contains("height<=720"));
        assert!(a.contains(&"--merge-output-format".to_string()));
        assert!(!a.contains(&"-x".to_string()));
        let e = a.iter().position(|s| s == "--encoding").unwrap();
        assert_eq!(a[e + 1], "utf-8");
    }

    #[test]
    fn audio_args() {
        let a = build_args(&job(Format::Audio, None));
        assert!(a.contains(&"-x".to_string()));
        assert!(a.contains(&"mp3".to_string()));
        assert!(!a.contains(&"--merge-output-format".to_string()));
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly_error("Unsupported URL: https://x").contains("isn't supported"));
        assert!(friendly_error("HTTP Error 429: Too Many Requests").contains("rate-limiting"));
        assert!(friendly_error("Sign in to confirm your age").contains("logged-in"));
        assert_eq!(friendly_error("something odd"), "something odd");
    }
}
