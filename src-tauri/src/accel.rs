//! Accelerated HTTP downloads: one file fetched over several connections at once,
//! with pause and resume.
//!
//! The file is split into segments. Each connection downloads one segment with a
//! `Range` request and writes it at its offset in the temp file. When a connection
//! runs out of work, it takes the second half of the biggest segment still running
//! (dynamic segmentation), so all connections stay busy until the very end.
//!
//! The segment list is the whole resume state: save it, and a later `run` with the
//! same list continues where it stopped. Knows nothing about Tauri.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderName, HeaderValue, ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::limiter::Limiter;

/// Never split a segment into pieces smaller than this.
pub const MIN_PIECE: u64 = 512 * 1024;
/// A connection gives up after this many failures in a row.
const MAX_RETRIES: u32 = 8;
/// A connection that receives nothing for this long is restarted.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A byte range of the file: `start..end`, of which `start..pos` is on disk.
/// `end` is `u64::MAX` when the size is unknown.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Seg {
    pub start: u64,
    pub end: u64,
    pub pos: u64,
    /// A connection is working on it right now.
    #[serde(skip)]
    pub busy: bool,
}

impl Seg {
    pub fn new(start: u64, end: u64) -> Self {
        Seg { start, end, pos: start, busy: false }
    }
    fn left(&self) -> u64 {
        self.end.saturating_sub(self.pos)
    }
}

pub fn downloaded(segs: &[Seg]) -> u64 {
    segs.iter().map(|s| s.pos - s.start).sum()
}

/// What the server told us about the file.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub total: Option<u64>,
    /// The server answers `Range` requests, so several connections and resume work.
    pub resumable: bool,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
}

#[derive(Clone)]
pub struct Source {
    pub client: reqwest::Client,
    pub url: String,
    /// Extra request headers: Cookie, Referer, User-Agent…
    pub headers: Vec<(String, String)>,
}

impl Source {
    fn get(&self, range: Option<(u64, Option<u64>)>) -> reqwest::RequestBuilder {
        let mut b = self.client.get(&self.url).header(ACCEPT_ENCODING, "identity");
        for (k, v) in &self.headers {
            if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                b = b.header(k, v);
            }
        }
        if let Some((s, e)) = range {
            let v = match e {
                Some(e) => format!("bytes={s}-{e}"),
                None => format!("bytes={s}-"),
            };
            b = b.header(RANGE, v);
        }
        b
    }
}

pub fn status_error(status: StatusCode) -> String {
    match status.as_u16() {
        401 | 403 => "The server refused the download (access denied). The link may have expired. Copy a fresh link and try again.".into(),
        404 | 410 => "The file was not found on the server. The link may be wrong or expired.".into(),
        416 => "The server rejected the requested range. Restart the download.".into(),
        429 => "The server is rate-limiting downloads. Try again later.".into(),
        s => format!("The server answered with an error (HTTP {s})."),
    }
}

pub fn net_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "The connection timed out.".into()
    } else if e.is_connect() {
        "Could not connect to the server. Check your internet connection.".into()
    } else {
        format!("Network error: {e}")
    }
}

/// Ask the server for the file's size, name and whether it supports ranges.
pub async fn probe(src: &Source) -> Result<Probe, String> {
    let resp = src.get(Some((0, None))).send().await.map_err(|e| net_error(&e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(status_error(status));
    }
    let h = resp.headers();
    let header = |name| h.get(name).and_then(|v: &HeaderValue| v.to_str().ok());

    let mut p = Probe {
        content_type: header(CONTENT_TYPE).map(|s| s.split(';').next().unwrap_or("").trim().to_lowercase()),
        file_name: header(CONTENT_DISPOSITION)
            .and_then(name_from_disposition)
            .or_else(|| name_from_url(resp.url().as_str())),
        ..Default::default()
    };
    if status == StatusCode::PARTIAL_CONTENT {
        p.total = header(CONTENT_RANGE).and_then(|v| v.rsplit('/').next()?.trim().parse().ok());
        p.resumable = p.total.is_some();
    } else {
        p.total = resp.content_length();
    }
    // An empty file needs no ranges.
    if p.total == Some(0) {
        p.resumable = false;
    }
    Ok(p)
}

pub enum End {
    Done,
    Paused,
}

struct Ctx {
    src: Source,
    resumable: bool,
    segs: Arc<Mutex<Vec<Seg>>>,
    limiter: Arc<Limiter>,
    path: std::path::PathBuf,
}

enum Stop {
    Cancelled,
    Retry(String),
    Fatal(String),
}

/// Download into `path`, continuing from `segs` if it holds earlier progress.
/// `segs` is updated live, so the caller can read progress and save it at any time.
pub async fn run(
    src: Source,
    path: &Path,
    total: Option<u64>,
    resumable: bool,
    connections: usize,
    segs: Arc<Mutex<Vec<Seg>>>,
    limiter: Arc<Limiter>,
    cancel: watch::Receiver<bool>,
) -> Result<End, String> {
    let resumable = resumable && total.is_some();
    let connections = if resumable { connections.clamp(1, 32) } else { 1 };
    {
        let mut s = segs.lock().unwrap();
        let fresh = s.is_empty() || !resumable;
        if fresh {
            *s = vec![Seg::new(0, total.unwrap_or(u64::MAX))];
        }
        for seg in s.iter_mut() {
            seg.busy = false;
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(!resumable)
        .open(path)
        .map_err(|e| format!("Could not create the file: {e}"))?;
    if let Some(t) = total.filter(|_| resumable) {
        make_sparse(&file);
        if file.metadata().map(|m| m.len()).unwrap_or(0) != t {
            file.set_len(t).map_err(|e| format!("Not enough disk space? {e}"))?;
        }
    }
    drop(file);

    let ctx = Arc::new(Ctx { src, resumable, segs: segs.clone(), limiter, path: path.to_path_buf() });
    let mut set = JoinSet::new();
    for _ in 0..connections {
        set.spawn(worker(ctx.clone(), cancel.clone()));
    }

    let mut failure = None;
    while let Some(r) = set.join_next().await {
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                failure = Some(e);
                set.abort_all();
            }
            Err(e) if e.is_cancelled() => {}
            Err(e) => {
                failure = Some(format!("Internal error: {e}"));
                set.abort_all();
            }
        }
    }

    let mut s = segs.lock().unwrap();
    for seg in s.iter_mut() {
        seg.busy = false;
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if *cancel.borrow() {
        return Ok(End::Paused);
    }
    if s.iter().any(|seg| seg.pos < seg.end) {
        return Err("The download stopped before the end of the file.".into());
    }
    // Size was unknown: cut off anything left over from an earlier, longer attempt.
    if total.is_none() {
        let len = s.iter().map(|seg| seg.pos).max().unwrap_or(0);
        if let Ok(f) = OpenOptions::new().write(true).open(path) {
            let _ = f.set_len(len);
        }
    }
    Ok(End::Done)
}

/// Pick work: a free unfinished segment, or else half of the biggest running one.
fn claim(ctx: &Ctx) -> Option<usize> {
    let mut segs = ctx.segs.lock().unwrap();
    if let Some(i) = segs.iter().position(|s| !s.busy && s.pos < s.end) {
        segs[i].busy = true;
        return Some(i);
    }
    if !ctx.resumable {
        return None;
    }
    let (i, left) = segs
        .iter()
        .enumerate()
        .filter(|(_, s)| s.busy)
        .map(|(i, s)| (i, s.left()))
        .max_by_key(|&(_, l)| l)?;
    if left < 2 * MIN_PIECE {
        return None;
    }
    let mid = segs[i].pos + left / 2;
    let end = segs[i].end;
    segs[i].end = mid;
    segs.push(Seg { start: mid, end, pos: mid, busy: true });
    Some(segs.len() - 1)
}

async fn worker(ctx: Arc<Ctx>, mut cancel: watch::Receiver<bool>) -> Result<(), String> {
    let file = OpenOptions::new()
        .write(true)
        .open(&ctx.path)
        .map_err(|e| format!("Could not open the file: {e}"))?;
    let mut failures = 0u32;
    loop {
        if *cancel.borrow() {
            return Ok(());
        }
        let Some(idx) = claim(&ctx) else { return Ok(()) };
        let result = fetch(&ctx, &file, idx, &mut cancel).await;
        ctx.segs.lock().unwrap()[idx].busy = false;
        match result {
            Ok(()) => failures = 0,
            Err(Stop::Cancelled) => return Ok(()),
            Err(Stop::Fatal(e)) => return Err(e),
            Err(Stop::Retry(e)) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    return Err(e);
                }
                let wait = Duration::from_millis(500 * 2u64.pow(failures.min(5)));
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = cancel.wait_for(|c| *c) => return Ok(()),
                }
            }
        }
    }
}

/// Download one segment until it is complete, cut short by a split, or fails.
async fn fetch(ctx: &Ctx, file: &File, idx: usize, cancel: &mut watch::Receiver<bool>) -> Result<(), Stop> {
    let (mut pos, end) = {
        let mut segs = ctx.segs.lock().unwrap();
        let s = &mut segs[idx];
        if !ctx.resumable && s.pos > 0 {
            // No ranges: a broken connection means starting over.
            s.pos = 0;
        }
        (s.pos, s.end)
    };
    if pos >= end {
        return Ok(());
    }

    let range = ctx.resumable.then(|| (pos, Some(end - 1)));
    let resp = tokio::select! {
        r = ctx.src.get(range).send() => r.map_err(|e| Stop::Retry(net_error(&e)))?,
        _ = cancel.wait_for(|c| *c) => return Err(Stop::Cancelled),
    };
    let status = resp.status();
    if !status.is_success() {
        let msg = status_error(status);
        return Err(if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            Stop::Retry(msg)
        } else {
            Stop::Fatal(msg)
        });
    }
    if ctx.resumable {
        let starts_at = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes ")?.split('-').next()?.trim().parse::<u64>().ok());
        if status != StatusCode::PARTIAL_CONTENT || starts_at != Some(pos) {
            return Err(Stop::Fatal(
                "The server no longer allows resuming this file. Delete it and download again.".into(),
            ));
        }
    }

    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            n = tokio::time::timeout(READ_TIMEOUT, stream.next()) => n,
            _ = cancel.wait_for(|c| *c) => return Err(Stop::Cancelled),
        };
        let chunk = match next {
            Err(_) => return Err(Stop::Retry("The connection stalled.".into())),
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(Stop::Retry(net_error(&e))),
            Ok(Some(Ok(c))) => c,
        };

        // Another connection may have taken the end of this segment.
        let end = ctx.segs.lock().unwrap()[idx].end;
        if pos >= end {
            return Ok(());
        }
        let n = (chunk.len() as u64).min(end - pos) as usize;
        write_at(file, &chunk[..n], pos).map_err(|e| Stop::Fatal(format!("Could not write the file: {e}")))?;
        pos += n as u64;
        {
            let mut segs = ctx.segs.lock().unwrap();
            let s = &mut segs[idx];
            s.pos = pos.min(s.end);
        }
        if n < chunk.len() {
            return Ok(());
        }
        let wait = ctx.limiter.book(n);
        if !wait.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = cancel.wait_for(|c| *c) => return Err(Stop::Cancelled),
            }
        }
    }

    let mut segs = ctx.segs.lock().unwrap();
    let s = &mut segs[idx];
    if s.end == u64::MAX {
        s.end = s.pos; // size unknown: the end of the stream is the end of the file
        Ok(())
    } else if s.pos < s.end {
        Err(Stop::Retry("The server closed the connection early.".into()))
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn write_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

/// On NTFS, writing far into a new file makes Windows fill everything before it with
/// zeros first, which stalls for a long time on big files. A sparse file skips that.
#[cfg(windows)]
fn make_sparse(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // Best effort: FAT32 and exFAT have no sparse files, and that's fine.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
fn make_sparse(_file: &File) {}

// ---------- file names ----------

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `attachment; filename*=UTF-8''na%20me.zip` or `attachment; filename="name.zip"`.
pub fn name_from_disposition(v: &str) -> Option<String> {
    let mut plain = None;
    for part in v.split(';').map(str::trim) {
        let Some((k, val)) = part.split_once('=') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let val = val.trim().trim_matches('"');
                let encoded = val.split_once("''").map(|(_, n)| n).unwrap_or(val);
                let n = sanitize(&percent_decode(encoded));
                if !n.is_empty() {
                    return Some(n);
                }
            }
            "filename" => plain = Some(sanitize(val.trim().trim_matches('"'))),
            _ => {}
        }
    }
    plain.filter(|n| !n.is_empty())
}

/// The last part of the URL's path, e.g. `setup.exe` from `https://a.com/dl/setup.exe?x=1`.
pub fn name_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let last = parsed.path_segments()?.filter(|s| !s.is_empty()).next_back()?;
    let n = sanitize(&percent_decode(last));
    (!n.is_empty()).then_some(n)
}

/// Make a name safe for Windows: no reserved characters or names, not too long.
pub fn sanitize(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.chars().count() > 180 {
        let (stem, ext) = split_ext(&s);
        let keep: String = stem.chars().take(170).collect();
        s = if ext.is_empty() { keep } else { format!("{keep}.{ext}") };
    }
    let stem = split_ext(&s).0.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    s
}

pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 && name.len() - i <= 10 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// An extension for a name that has none, from the server's content type.
pub fn ext_for_type(content_type: &str) -> Option<&'static str> {
    Some(match content_type {
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-rar-compressed" | "application/vnd.rar" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "application/x-msi" => "msi",
        "application/vnd.android.package-archive" => "apk",
        "application/x-iso9660-image" => "iso",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/flac" => "flac",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "text/plain" => "txt",
        "text/html" => "html",
        "application/json" => "json",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn names() {
        assert_eq!(name_from_disposition("attachment; filename=\"report.pdf\"").as_deref(), Some("report.pdf"));
        assert_eq!(
            name_from_disposition("attachment; filename=\"x.pdf\"; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf").as_deref(),
            Some("résumé.pdf")
        );
        assert_eq!(name_from_disposition("inline"), None);
        assert_eq!(name_from_url("https://a.com/dl/My%20Setup.exe?x=1").as_deref(), Some("My Setup.exe"));
        assert_eq!(name_from_url("https://a.com/"), None);
        assert_eq!(sanitize("a<b>:c?.txt"), "a_b__c_.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("file. . "), "file");
        assert_eq!(split_ext("archive.tar.gz"), ("archive.tar", "gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%2"), "a%2");
    }

    #[test]
    fn splits_biggest_running_segment() {
        let ctx = Ctx {
            src: Source { client: reqwest::Client::new(), url: String::new(), headers: vec![] },
            resumable: true,
            segs: Arc::new(Mutex::new(vec![Seg::new(0, 10 * MIN_PIECE)])),
            limiter: Arc::default(),
            path: Default::default(),
        };
        assert_eq!(claim(&ctx), Some(0));
        assert_eq!(claim(&ctx), Some(1));
        let s = ctx.segs.lock().unwrap().clone();
        assert_eq!(s[0].end, 5 * MIN_PIECE);
        assert_eq!((s[1].start, s[1].end), (5 * MIN_PIECE, 10 * MIN_PIECE));
        // Halving goes on while a piece is at least 2 * MIN_PIECE: 10 -> 5 -> 2.5 -> 1.25.
        let mut more = 0;
        while claim(&ctx).is_some() {
            more += 1;
        }
        assert_eq!(more, 6);
        let mut s = ctx.segs.lock().unwrap().clone();
        s.sort_by_key(|x| x.start);
        assert!(s.windows(2).all(|w| w[0].end == w[1].start), "segments must stay contiguous");
        assert_eq!((s[0].start, s.last().unwrap().end), (0, 10 * MIN_PIECE));
    }

    /// A tiny HTTP server for one file. `ranges` turns Range support on or off;
    /// `delay` slows every 16 KB sent, so a test can pause mid-download.
    async fn serve(data: Arc<Vec<u8>>, ranges: bool, delay_ms: u64) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let data = data.clone();
                h.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let req = String::from_utf8_lossy(&buf).to_lowercase();
                    let range = req
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .filter(|_| ranges)
                        .map(|r| {
                            let (a, b) = r.trim().split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b: usize = if b.is_empty() { data.len() - 1 } else { b.parse().unwrap() };
                            (a, b.min(data.len() - 1))
                        });
                    let (head, body) = match range {
                        Some((a, b)) => (
                            format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"test.bin\"\r\nConnection: close\r\n\r\n",
                                data.len(),
                                b - a + 1
                            ),
                            &data[a..=b],
                        ),
                        None => (
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len()),
                            &data[..],
                        ),
                    };
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    for c in body.chunks(16 * 1024) {
                        if sock.write_all(c).await.is_err() {
                            return;
                        }
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}/files/test.bin"), hits)
    }

    fn blob(len: usize) -> Arc<Vec<u8>> {
        Arc::new((0..len).map(|i| (i * 7 + i / 251) as u8).collect())
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("vc-accel-{}-{name}", std::process::id()))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn downloads_with_many_connections() {
        let data = blob(5 * 1024 * 1024 + 123);
        let (url, hits) = serve(data.clone(), true, 0).await;
        let src = Source { client: reqwest::Client::new(), url, headers: vec![] };
        let p = probe(&src).await.unwrap();
        assert_eq!(p.total, Some(data.len() as u64));
        assert!(p.resumable);
        assert_eq!(p.file_name.as_deref(), Some("test.bin"));

        let path = tmp("multi");
        let segs = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = watch::channel(false);
        let end = run(src, &path, p.total, true, 8, segs.clone(), Arc::default(), rx).await.unwrap();
        assert!(matches!(end, End::Done));
        let got = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(got == *data, "file content differs");
        assert!(hits.load(Ordering::SeqCst) > 2, "expected several connections");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pauses_and_resumes() {
        let data = blob(3 * 1024 * 1024);
        let (url, _) = serve(data.clone(), true, 5).await;
        let src = Source { client: reqwest::Client::new(), url, headers: vec![] };
        let path = tmp("resume");
        let segs = Arc::new(Mutex::new(Vec::new()));
        let total = Some(data.len() as u64);

        let (tx, rx) = watch::channel(false);
        let job = tokio::spawn(run(src.clone(), &*Box::leak(path.clone().into_boxed_path()), total, true, 4, segs.clone(), Arc::default(), rx));
        let t0 = std::time::Instant::now();
        while downloaded(&segs.lock().unwrap()) < 256 * 1024 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(t0.elapsed() < Duration::from_secs(20), "no progress");
        }
        tx.send(true).unwrap();
        assert!(matches!(job.await.unwrap().unwrap(), End::Paused));
        let saved = segs.lock().unwrap().clone();
        let part = downloaded(&saved);
        assert!(part > 0 && part < data.len() as u64, "paused mid-way, got {part}");

        // Resume from the saved segments, as after an app restart.
        let segs = Arc::new(Mutex::new(saved));
        let (_tx, rx) = watch::channel(false);
        let end = run(src, &path, total, true, 4, segs, Arc::default(), rx).await.unwrap();
        assert!(matches!(end, End::Done));
        let got = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(got == *data, "resumed file content differs");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn falls_back_to_one_connection_without_ranges() {
        let data = blob(2 * 1024 * 1024 + 5);
        let (url, hits) = serve(data.clone(), false, 0).await;
        let src = Source { client: reqwest::Client::new(), url, headers: vec![] };
        let p = probe(&src).await.unwrap();
        assert!(!p.resumable);
        let path = tmp("single");
        let (_tx, rx) = watch::channel(false);
        let segs = Arc::new(Mutex::new(Vec::new()));
        run(src, &path, p.total, p.resumable, 8, segs, Arc::default(), rx).await.unwrap();
        let got = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(got == *data);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "probe + one download connection");
    }
}
