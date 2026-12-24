//! Runs yt-dlp for one link, reports its progress, and supports cancel.
//! Knows nothing about Tauri or HTTP: each app passes a callback for events.

use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;

/// Windows flag that stops a console window flashing up for child processes.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Video,
    Audio,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub url: String,
    pub format: Format,
    /// Max video height, None = best available.
    pub max_height: Option<u32>,
    pub output_dir: PathBuf,
    pub ytdlp: PathBuf,
    /// Folder holding ffmpeg and ffprobe, None = find them on PATH.
    pub ffmpeg_dir: Option<PathBuf>,
    /// Extra yt-dlp options. They come last, so they override the defaults.
    pub extra_args: Vec<String>,
    /// Base filename to save as, without extension. None = use the media's own
    /// title. Set this when the source has no useful title (e.g. a catalog
    /// stream whose manifest is named "index").
    pub output_name: Option<String>,
}

/// Make a caller-supplied name safe to drop into a yt-dlp output template as
/// literal text: no template syntax, no path separators, no control characters.
/// yt-dlp's `--windows-filenames` still sanitizes OS-reserved characters.
pub fn sanitize_output_name(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| match c {
            '%' => '_',              // '%' starts a yt-dlp template field
            '/' | '\\' => '-',       // never let a name create sub-paths
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c == '.' || c.is_whitespace());
    // Cap length on a char boundary; leave room for " [id].ext".
    let mut out = String::new();
    for c in trimmed.chars() {
        if out.len() + c.len_utf8() > 180 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "download".to_string()
    } else {
        out
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Progress {
    pub percent: Option<f64>,
    pub downloaded: Option<f64>,
    pub total: Option<f64>,
    /// bytes per second
    pub speed: Option<f64>,
    /// seconds
    pub eta: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum Event {
    Title(String),
    Progress(Progress),
    /// e.g. "Merging audio and video…"
    Stage(&'static str),
}

#[derive(Debug)]
pub enum Outcome {
    /// Path of the finished file, if yt-dlp reported one.
    Done(Option<PathBuf>),
    Cancelled,
    /// yt-dlp's own error text. See `friendly_error`.
    Failed(String),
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

/// Options every yt-dlp call needs. On Windows, `no-certifi` makes it trust the system
/// certificate store, so it works behind antivirus or company HTTPS scanning.
#[cfg(windows)]
pub const COMMON_ARGS: &[&str] = &["--compat-options", "no-certifi"];
#[cfg(not(windows))]
pub const COMMON_ARGS: &[&str] = &[];

/// The full yt-dlp command line for a job.
pub fn build_args(job: &Job) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(COMMON_ARGS);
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
    if let Some(dir) = &job.ffmpeg_dir {
        push(&["--ffmpeg-location", &dir.to_string_lossy()]);
    }
    let output_template = match &job.output_name {
        Some(name) => format!("{}.%(ext)s", sanitize_output_name(name)),
        None => OUTPUT_TEMPLATE.to_string(),
    };
    push(&["-P", &job.output_dir.to_string_lossy()]);
    push(&["-o", &output_template]);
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

    a.extend(job.extra_args.iter().cloned());

    // "--" stops a URL from ever being read as an option.
    a.extend(["--".to_string(), job.url.trim().to_string()]);
    a
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parse the part after "PROG|" from our progress template.
fn parse_progress(rest: &str) -> Option<Progress> {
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
    Some(Progress { percent, downloaded, total, speed: num(p[3]), eta: num(p[4]) })
}

/// Turn yt-dlp's error text into something a normal user understands.
pub fn friendly_error(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("unsupported url") || l.contains("no suitable extractor") {
        "This link isn't supported. Make sure it points to a single video post.".into()
    } else if l.contains("requested format is not available") {
        "That quality isn't available for this video. Try \"Best\".".into()
    } else if l.contains("http error 429") || l.contains("too many requests") || l.contains("rate-limit") {
        "The site is rate-limiting downloads. Wait a few minutes and try again.".into()
    } else if l.contains("not a bot") {
        // YouTube does this to addresses it distrusts, above all data centers.
        "YouTube is refusing downloads from this connection right now. Try again later.".into()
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

type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
struct Shared {
    last_error: Option<String>,
    file_path: Option<PathBuf>,
    tail: Vec<String>,
}

fn handle_line(line: &str, on_event: &OnEvent, shared: &Mutex<Shared>) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if let Some(rest) = line.strip_prefix("PROG|") {
        if let Some(p) = parse_progress(rest) {
            on_event(Event::Progress(p));
        }
    } else if let Some(rest) = line.strip_prefix("POST|") {
        let mut parts = rest.split('|');
        let pp = parts.next().unwrap_or("");
        let status = parts.next().unwrap_or("");
        if status == "started" {
            on_event(Event::Stage(match pp {
                "Merger" => "Merging audio and video…",
                "ExtractAudio" => "Converting to MP3…",
                "FFmpegVideoConvertor" | "FFmpegVideoRemuxer" => "Converting video…",
                "MoveFiles" => "Saving file…",
                _ => "Processing…",
            }));
        }
    } else if let Some(title) = line.strip_prefix("TITLE|") {
        on_event(Event::Title(title.to_string()));
    } else if let Some(path) = line.strip_prefix("FILE|") {
        shared.lock().unwrap().file_path = Some(PathBuf::from(path));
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

async fn pump<R: AsyncRead + Unpin>(reader: R, on_event: OnEvent, shared: Arc<Mutex<Shared>>) {
    let mut segments = BufReader::new(reader).split(b'\n');
    while let Ok(Some(raw)) = segments.next_segment().await {
        let text = String::from_utf8_lossy(&raw);
        for piece in text.split('\r') {
            handle_line(piece, &on_event, &shared);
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
            .creation_flags(CREATE_NO_WINDOW);
        let _ = c.status().await;
    }
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // `run` made the child a group leader, so this reaches ffmpeg too.
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
    let _ = child.kill().await;
}

/// Run a job to the end. If `cancel` completes first, everything is killed.
pub async fn run(
    job: &Job,
    on_event: impl Fn(Event) + Send + Sync + 'static,
    cancel: impl Future<Output = ()>,
) -> std::io::Result<Outcome> {
    let mut cmd = Command::new(&job.ytdlp);
    cmd.args(build_args(job))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    let shared = Arc::new(Mutex::new(Shared::default()));
    let on_event: OnEvent = Arc::new(on_event);

    let out = child.stdout.take().map(|r| tokio::spawn(pump(r, on_event.clone(), shared.clone())));
    let err = child.stderr.take().map(|r| tokio::spawn(pump(r, on_event.clone(), shared.clone())));

    let status = tokio::select! {
        s = child.wait() => Some(s?),
        _ = cancel => None,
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
        Ok(Outcome::Failed(
            s.last_error
                .clone()
                .or_else(|| s.tail.last().cloned())
                .unwrap_or_else(|| format!("yt-dlp exited with code {:?}", status.code())),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(format: Format, max_height: Option<u32>) -> Job {
        Job {
            url: " https://www.youtube.com/watch?v=abc ".into(),
            format,
            max_height,
            output_dir: PathBuf::from("/out"),
            ytdlp: PathBuf::from("/bin/yt-dlp"),
            ffmpeg_dir: Some(PathBuf::from("/bin")),
            extra_args: vec!["--extra".into()],
            output_name: None,
        }
    }

    #[test]
    fn progress_with_known_total() {
        let p = parse_progress("500|1000|NA|250.5|2").unwrap();
        assert_eq!(p.percent, Some(50.0));
        assert_eq!(p.speed, Some(250.5));
        assert_eq!(p.eta, Some(2.0));
    }

    #[test]
    fn progress_falls_back_to_estimate() {
        let p = parse_progress("250|NA|1000|NA|NA").unwrap();
        assert_eq!(p.percent, Some(25.0));
        assert_eq!(p.speed, None);
    }

    #[test]
    fn progress_unknown_total() {
        let p = parse_progress("250|NA|NA|NA|NA").unwrap();
        assert_eq!(p.percent, None);
        assert!(parse_progress("garbage").is_none());
    }

    #[test]
    fn video_args() {
        let a = build_args(&job(Format::Video, Some(720)));
        assert_eq!(a.last().unwrap(), "https://www.youtube.com/watch?v=abc");
        assert_eq!(a[a.len() - 2], "--");
        assert_eq!(a[a.len() - 3], "--extra");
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
    fn output_name_overrides_template() {
        let mut j = job(Format::Video, None);
        j.output_name = Some("The Matrix [Version française]".into());
        let a = build_args(&j);
        let o = a.iter().position(|s| s == "-o").unwrap();
        assert_eq!(a[o + 1], "The Matrix [Version française].%(ext)s");
    }

    #[test]
    fn sanitizes_unsafe_output_names() {
        assert_eq!(sanitize_output_name("a/b\\c"), "a-b-c");
        assert_eq!(sanitize_output_name("100% real\tshow"), "100_ real show");
        assert_eq!(sanitize_output_name("   ...  "), "download");
        assert!(sanitize_output_name(&"x".repeat(500)).len() <= 180);
    }

    #[test]
    fn default_output_uses_title_template() {
        let a = build_args(&job(Format::Video, None));
        let o = a.iter().position(|s| s == "-o").unwrap();
        assert_eq!(a[o + 1], OUTPUT_TEMPLATE);
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly_error("Unsupported URL: https://x").contains("isn't supported"));
        assert!(friendly_error("HTTP Error 429: Too Many Requests").contains("rate-limiting"));
        assert!(friendly_error("Sign in to confirm you’re not a bot. Use --cookies").contains("refusing"));
        assert!(friendly_error("Sign in to confirm your age").contains("logged-in"));
        assert_eq!(friendly_error("something odd"), "something odd");
    }
}
