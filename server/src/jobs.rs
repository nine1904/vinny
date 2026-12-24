//! The download queue: limits, running yt-dlp, and deleting files afterwards.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use downloader_core::{friendly_error, Event, Format, Outcome, Progress};
use serde::Serialize;
use tokio::sync::{oneshot, Semaphore};

use crate::config::Config;
use crate::links;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Starting,
    Downloading,
    Processing,
    Done,
    Error,
    Cancelled,
}

impl Status {
    fn active(self) -> bool {
        !matches!(self, Status::Done | Status::Error | Status::Cancelled)
    }
}

/// What the browser sees when it asks about a download.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub status: Status,
    pub title: Option<String>,
    #[serde(flatten)]
    pub progress: Progress,
    pub stage: Option<&'static str>,
    pub message: Option<String>,
    pub file_name: Option<String>,
    pub size: Option<u64>,
}

struct Entry {
    view: View,
    ip: IpAddr,
    cancel: Option<oneshot::Sender<()>>,
    file: Option<PathBuf>,
    finished: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, Entry>,
    /// Start times in the last hour, per visitor.
    recent: HashMap<IpAddr, Vec<Instant>>,
}

pub struct Jobs {
    pub cfg: Config,
    inner: Mutex<Inner>,
    slots: Arc<Semaphore>,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// This visitor has reached a limit.
    TooMany(String),
    /// The whole server is at capacity.
    Busy,
}

const HOUR: Duration = Duration::from_secs(3600);

/// One home or office usually owns a whole IPv6 /64, so count it as one visitor.
fn visitor(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::from([s[0], s[1], s[2], s[3], 0, 0, 0, 0])
        }
        v4 => v4,
    }
}

fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

/// Hide technical details from visitors. They go to the server log instead.
fn public_error(raw: &str) -> String {
    let text = friendly_error(raw);
    if text.starts_with("This video needs a logged-in account") {
        "This video is private, age-restricted or only visible when logged in.".into()
    } else if text == raw.trim() {
        "The download failed. Check that the link opens a public video, then try again.".into()
    } else {
        text
    }
}

impl Jobs {
    pub fn new(cfg: Config) -> std::io::Result<Arc<Self>> {
        // Jobs live in memory, so files from a previous run are orphans.
        let dir = cfg.data_dir.join("jobs");
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        let slots = Arc::new(Semaphore::new(cfg.max_running));
        Ok(Arc::new(Self {
            cfg,
            inner: Mutex::default(),
            slots,
        }))
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.cfg.data_dir.join("jobs").join(id)
    }

    /// Check every limit, then register the job.
    fn admit(&self, ip: IpAddr) -> Result<(String, oneshot::Receiver<()>), Refused> {
        let cfg = &self.cfg;
        let ip = visitor(ip);
        let mut inner = self.inner.lock().unwrap();

        let mine = inner
            .jobs
            .values()
            .filter(|j| j.ip == ip && j.view.status.active())
            .count();
        if mine >= cfg.max_active_per_ip {
            return Err(Refused::TooMany(format!(
                "You already have {mine} downloads in progress. Wait for one to finish."
            )));
        }
        let recent = inner.recent.entry(ip).or_default();
        recent.retain(|t| t.elapsed() < HOUR);
        if recent.len() >= cfg.max_hourly_per_ip {
            return Err(Refused::TooMany(
                "You've reached the hourly limit. Try again later.".into(),
            ));
        }

        let active = inner
            .jobs
            .values()
            .filter(|j| j.view.status.active())
            .count();
        let stored: u64 = inner.jobs.values().filter_map(|j| j.view.size).sum();
        // Merging briefly needs the parts and the result on disk together. With no
        // per-file cap we can't reserve a known amount, so reserve nothing.
        let reserved = cfg
            .max_file_bytes
            .map_or(0, |b| (active.min(cfg.max_running) as u64 + 1) * b * 2);
        if active >= cfg.max_running + cfg.max_queued || stored + reserved > cfg.max_storage_bytes {
            return Err(Refused::Busy);
        }

        inner.recent.entry(ip).or_default().push(Instant::now());
        let mut id = uuid::Uuid::new_v4().simple().to_string();
        if let Some(machine) = &cfg.machine_id {
            // Lets any copy of the app tell which one owns this job. See `owner_elsewhere`.
            id = format!("{machine}-{id}");
        }
        let (tx, rx) = oneshot::channel();
        inner.jobs.insert(
            id.clone(),
            Entry {
                view: View {
                    status: Status::Queued,
                    title: None,
                    progress: Progress::default(),
                    stage: None,
                    message: None,
                    file_name: None,
                    size: None,
                },
                ip,
                cancel: Some(tx),
                file: None,
                finished: None,
            },
        );
        Ok((id, rx))
    }

    pub fn start(
        self: &Arc<Self>,
        ip: IpAddr,
        url: String,
        format: Format,
        height: u32,
    ) -> Result<String, Refused> {
        self.start_with_headers(ip, url, format, height, Vec::new(), None)
    }

    pub fn start_with_headers(
        self: &Arc<Self>,
        ip: IpAddr,
        url: String,
        format: Format,
        height: u32,
        headers: Vec<(String, String)>,
        name: Option<String>,
    ) -> Result<String, Refused> {
        let (id, rx) = self.admit(ip)?;
        let (jobs, job_id) = (self.clone(), id.clone());
        tokio::spawn(async move { jobs.work(job_id, url, format, height, headers, name, rx).await });
        Ok(id)
    }

    fn edit(&self, id: &str, f: impl FnOnce(&mut Entry)) {
        if let Some(e) = self.inner.lock().unwrap().jobs.get_mut(id) {
            f(e);
        }
    }

    fn finish(&self, id: &str, status: Status, message: Option<String>) {
        self.edit(id, |e| {
            e.view.status = status;
            e.view.message = message;
            e.cancel = None;
            e.finished = Some(Instant::now());
        });
    }

    async fn work(
        &self,
        id: String,
        url: String,
        format: Format,
        height: u32,
        headers: Vec<(String, String)>,
        name: Option<String>,
        mut user_cancel: oneshot::Receiver<()>,
    ) {
        let _slot = tokio::select! {
            s = self.slots.clone().acquire_owned() => s.expect("semaphore is never closed"),
            _ = &mut user_cancel => return self.finish(&id, Status::Cancelled, None),
        };
        self.edit(&id, |e| e.view.status = Status::Starting);
        // A caller-supplied name is the real title: show it right away and keep it,
        // even if yt-dlp later reports a junk title (e.g. "index" for a stream manifest).
        if let Some(n) = &name {
            self.edit(&id, |e| e.view.title = Some(n.clone()));
        }

        let dir = self.dir(&id);
        // Holds the reason when it was us, not the visitor, who stopped the job.
        let stopped = Mutex::new(None);
        let result = self
            .download(
                &id,
                &dir,
                &url,
                format,
                height,
                headers,
                name,
                user_cancel,
                &stopped,
            )
            .await;

        let failure = match result {
            Ok(Outcome::Done(Some(path))) => match std::fs::metadata(&path) {
                Ok(m) if self.cfg.max_file_bytes.map_or(true, |b| m.len() <= b) => {
                    self.edit(&id, |e| {
                        e.view.file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                        e.view.size = Some(m.len());
                        e.file = Some(path);
                    });
                    return self.finish(&id, Status::Done, None);
                }
                Ok(_) => Some(self.too_big()),
                Err(e) => {
                    eprintln!("job {id}: finished file is missing: {e}");
                    Some("The download failed on our side. Try again.".into())
                }
            },
            // yt-dlp exits normally without a file when a filter skipped the video.
            Ok(Outcome::Done(None)) => Some(self.skipped_message()),
            Ok(Outcome::Cancelled) => stopped.into_inner().unwrap(),
            Ok(Outcome::Failed(raw)) => {
                eprintln!("job {id}: {raw}");
                Some(public_error(&raw))
            }
            Err(e) => {
                eprintln!("job {id}: could not run yt-dlp: {e}");
                Some("The download failed on our side. Try again.".into())
            }
        };
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("job {id}: could not delete its folder: {e}");
        }
        let status = if failure.is_some() {
            Status::Error
        } else {
            Status::Cancelled
        };
        self.finish(&id, status, failure);
    }

    fn too_big(&self) -> String {
        match self.cfg.max_file_bytes {
            Some(b) => format!(
                "This video is larger than {} MB. Try a lower quality.",
                b / 1024 / 1024
            ),
            None => "This video is too large to save.".into(),
        }
    }

    /// Shown when yt-dlp skips a video because a match-filter rejected it.
    fn skipped_message(&self) -> String {
        match (self.cfg.max_video_secs, self.cfg.max_file_bytes) {
            (Some(secs), Some(bytes)) => format!(
                "This video can't be downloaded here: it's live, longer than {} minutes, or larger than {} MB.",
                secs / 60,
                bytes / 1024 / 1024,
            ),
            (Some(secs), None) => format!(
                "This video can't be downloaded here: it's live or longer than {} minutes.",
                secs / 60,
            ),
            (None, Some(bytes)) => format!(
                "This video can't be downloaded here: it's live or larger than {} MB.",
                bytes / 1024 / 1024,
            ),
            (None, None) => "This video can't be downloaded here: live videos aren't supported.".into(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn download(
        &self,
        id: &str,
        dir: &Path,
        url: &str,
        format: Format,
        height: u32,
        headers: Vec<(String, String)>,
        name: Option<String>,
        user_cancel: oneshot::Receiver<()>,
        stopped: &Mutex<Option<String>>,
    ) -> std::io::Result<Outcome> {
        std::fs::create_dir_all(dir)?;
        let cfg = &self.cfg;
        let keep_title = name.is_some();
        let mut extra: Vec<String> = vec![
            "--ignore-config".into(),
            "--use-extractors".into(),
            format!("{},generic", links::EXTRACTORS),
            // A post can hold several videos: take the first.
            "--playlist-items".into(),
            "1".into(),
            "--socket-timeout".into(),
            "20".into(),
            "--match-filters".into(),
            match cfg.max_video_secs {
                Some(secs) => format!("!is_live & duration<=?{secs}"),
                None => "!is_live".into(),
            },
            "--cache-dir".into(),
            cfg.data_dir.join("cache").to_string_lossy().into_owned(),
        ];
        if let Some(bytes) = cfg.max_file_bytes {
            extra.extend(["--max-filesize".into(), bytes.to_string()]);
        }
        for (name, value) in headers {
            extra.extend(["--add-headers".into(), format!("{name}: {value}")]);
        }
        if format == Format::Video {
            // "res" is the smaller side, so 1080 also means 1080x1920 for vertical videos.
            // H.264 + AAC plays on every phone.
            extra.extend(["-S".into(), format!("res:{height},vcodec:h264,acodec:aac")]);
        }
        let job = downloader_core::Job {
            url: url.into(),
            format,
            max_height: None,
            output_dir: std::path::absolute(dir)?,
            ytdlp: cfg.ytdlp.clone(),
            ffmpeg_dir: cfg.ffmpeg_dir.clone(),
            extra_args: extra,
            output_name: name,
        };

        let too_big = async {
            // Sites don't always announce a size, so watch what really lands on disk.
            let Some(limit) = cfg.max_file_bytes else {
                return std::future::pending::<()>().await;
            };
            while dir_size(dir) <= limit * 2 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        let cancel = async {
            let reason = tokio::select! {
                _ = user_cancel => None,
                _ = tokio::time::sleep(cfg.job_timeout) =>
                    Some("This download took too long and was stopped.".to_string()),
                _ = too_big => Some(self.too_big()),
            };
            *stopped.lock().unwrap() = reason;
        };

        // The callback must be 'static, so events come back over a channel.
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let running = downloader_core::run(&job, move |e| drop(tx.send(e)), cancel);
        tokio::pin!(running);
        loop {
            tokio::select! {
                result = &mut running => return result,
                Some(event) = events.recv() => self.edit(id, |e| match event {
                    Event::Title(t) => if !keep_title { e.view.title = Some(t) },
                    Event::Progress(p) => {
                        e.view.status = Status::Downloading;
                        e.view.progress = p;
                    }
                    Event::Stage(s) => {
                        e.view.status = Status::Processing;
                        e.view.stage = Some(s);
                    }
                }),
            }
        }
    }

    /// On Fly.io: the machine that owns this job, if it isn't this one.
    pub fn owner_elsewhere<'a>(&self, id: &'a str) -> Option<&'a str> {
        let mine = self.cfg.machine_id.as_deref()?;
        let (owner, _) = id.split_once('-')?;
        (owner != mine && !owner.is_empty() && owner.chars().all(|c| c.is_ascii_alphanumeric()))
            .then_some(owner)
    }

    pub fn view(&self, id: &str) -> Option<View> {
        self.inner
            .lock()
            .unwrap()
            .jobs
            .get(id)
            .map(|e| e.view.clone())
    }

    /// Path and display name of a finished file.
    pub fn file(&self, id: &str) -> Option<(PathBuf, String)> {
        let inner = self.inner.lock().unwrap();
        let e = inner.jobs.get(id)?;
        Some((e.file.clone()?, e.view.file_name.clone()?))
    }

    /// Stop a running job, or delete a finished one. False if there is no such job.
    pub fn remove(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(e) = inner.jobs.get_mut(id) else {
            return false;
        };
        if let Some(cancel) = e.cancel.take() {
            let _ = cancel.send(());
        } else if e.finished.is_some() {
            self.forget(&mut inner, id);
        }
        true
    }

    /// Delete a job and its folder. If the folder can't go yet, keep the job for the next sweep.
    fn forget(&self, inner: &mut Inner, id: &str) {
        let dir = self.dir(id);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if dir.exists() => eprintln!("job {id}: could not delete its folder yet: {e}"),
            _ => drop(inner.jobs.remove(id)),
        }
    }

    /// Delete everything past its time. Runs every minute.
    pub fn sweep(&self) {
        let mut inner = self.inner.lock().unwrap();
        let expired: Vec<String> = inner
            .jobs
            .iter()
            .filter(|(_, e)| e.finished.is_some_and(|t| t.elapsed() >= self.cfg.keep_for))
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.forget(&mut inner, &id);
        }
        inner.recent.retain(|_, times| {
            times.retain(|t| t.elapsed() < HOUR);
            !times.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jobs(name: &str, edit: impl FnOnce(&mut Config)) -> Arc<Jobs> {
        let mut cfg = Config::from_env();
        cfg.data_dir =
            std::env::temp_dir().join(format!("vinny-test-{name}-{}", std::process::id()));
        edit(&mut cfg);
        Jobs::new(cfg).unwrap()
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn limits_each_visitor() {
        let j = jobs("visitor", |c| {
            c.max_active_per_ip = 2;
            c.max_hourly_per_ip = 3;
        });
        let (a, _ra) = j.admit(ip("1.1.1.1")).unwrap();
        let (_b, _rb) = j.admit(ip("1.1.1.1")).unwrap();
        assert!(matches!(j.admit(ip("1.1.1.1")), Err(Refused::TooMany(_))));
        assert!(j.admit(ip("2.2.2.2")).is_ok(), "others are not affected");

        j.finish(&a, Status::Done, None);
        let (c, _rc) = j.admit(ip("1.1.1.1")).unwrap();
        j.finish(&c, Status::Done, None);
        assert!(
            matches!(j.admit(ip("1.1.1.1")), Err(Refused::TooMany(_))),
            "hourly limit"
        );
    }

    #[test]
    fn limits_the_whole_server() {
        let j = jobs("server", |c| {
            c.max_running = 1;
            c.max_queued = 1;
        });
        let _a = j.admit(ip("1.1.1.1")).unwrap();
        let _b = j.admit(ip("2.2.2.2")).unwrap();
        assert_eq!(j.admit(ip("3.3.3.3")).unwrap_err(), Refused::Busy);
    }

    #[test]
    fn refuses_when_storage_is_full() {
        let j = jobs("storage", |c| {
            c.max_file_bytes = Some(10);
            c.max_storage_bytes = 50;
        });
        let (a, _r) = j.admit(ip("1.1.1.1")).unwrap();
        j.edit(&a, |e| e.view.size = Some(40));
        j.finish(&a, Status::Done, None);
        assert_eq!(j.admit(ip("2.2.2.2")).unwrap_err(), Refused::Busy);
    }

    #[test]
    fn sweep_deletes_expired_files() {
        let j = jobs("sweep", |c| c.keep_for = Duration::ZERO);
        let (done, _r1) = j.admit(ip("1.1.1.1")).unwrap();
        let (active, _r2) = j.admit(ip("1.1.1.1")).unwrap();
        std::fs::create_dir_all(j.dir(&done)).unwrap();
        std::fs::write(j.dir(&done).join("a.mp4"), b"x").unwrap();
        j.finish(&done, Status::Done, None);
        j.sweep();
        assert!(j.view(&done).is_none() && !j.dir(&done).exists());
        assert!(j.view(&active).is_some(), "running jobs stay");
    }

    #[test]
    fn fly_jobs_are_sent_to_their_machine() {
        let j = jobs("fly", |c| c.machine_id = Some("abc123".into()));
        let (id, _r) = j.admit(ip("1.1.1.1")).unwrap();
        assert!(id.starts_with("abc123-"));
        assert_eq!(j.owner_elsewhere(&id), None, "own job");
        assert_eq!(j.owner_elsewhere("def456-0f0f"), Some("def456"));
        assert_eq!(j.owner_elsewhere("bad\r\nx-0f"), None);
        assert_eq!(j.owner_elsewhere("0f0f0f"), None, "old ids stay local");
        let local = jobs("local", |c| c.machine_id = None);
        assert_eq!(local.owner_elsewhere("def456-0f0f"), None);
    }

    #[test]
    fn one_ipv6_network_is_one_visitor() {
        assert_eq!(
            visitor(ip("2001:db8:1:2::1")),
            visitor(ip("2001:db8:1:2:ffff::9"))
        );
        assert_ne!(
            visitor(ip("2001:db8:1:2::1")),
            visitor(ip("2001:db8:1:3::1"))
        );
        assert_eq!(visitor(ip("::ffff:1.2.3.4")), ip("1.2.3.4"));
    }

    #[test]
    fn visitors_never_see_raw_errors() {
        assert!(!public_error("[x] boom at /data/jobs/1").contains("/data"));
        assert!(!public_error("Private video. Use --cookies").contains("--cookies"));
    }
}
