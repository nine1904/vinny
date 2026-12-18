//! Website version of the downloader: serves the page in `web/` and a small JSON API.
//!
//!   POST   /api/downloads            { url, format, quality } -> { id }
//!   GET    /api/downloads/{id}       progress
//!   GET    /api/downloads/{id}/file  the finished file
//!   DELETE /api/downloads/{id}       cancel, or delete a finished file

mod config;
mod jobs;
mod links;

use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Json, Router};
use downloader_core::Format;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use serde_json::json;
use tokio::process::Command;
use tower_http::services::ServeFile;

use config::Config;
use jobs::{Jobs, Refused};

type App = State<Arc<Jobs>>;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// On Fly.io, ask its proxy to send the request to the machine that owns the job.
fn replay(jobs: &Jobs, id: &str) -> Option<Response> {
    let owner = jobs.owner_elsewhere(id)?;
    let value = HeaderValue::from_str(&format!("instance={owner}")).ok()?;
    Some((StatusCode::CONFLICT, [("fly-replay", value)]).into_response())
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "This download has expired. Start it again.")
}

/// The visitor's address. Our proxy appends the real one last; anything before it can be forged.
fn client_ip(trust_proxy: bool, headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    if !trust_proxy {
        return peer.ip();
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(peer.ip())
}

#[derive(Deserialize)]
struct NewDownload {
    url: String,
    format: String,
    quality: String,
}

async fn create(
    State(jobs): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<NewDownload>,
) -> Response {
    let url = match links::check(&req.url) {
        Ok(u) => u,
        Err(m) => return error(StatusCode::BAD_REQUEST, m),
    };
    let format = if req.format == "audio" { Format::Audio } else { Format::Video };
    let height = req.quality.parse().unwrap_or(1080).clamp(144, 1080);
    let ip = client_ip(jobs.cfg.trust_proxy, &headers, peer);

    match jobs.start(ip, url, format, height) {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({ "id": id }))).into_response(),
        Err(Refused::TooMany(m)) => error(StatusCode::TOO_MANY_REQUESTS, &m),
        Err(Refused::Busy) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The site is very busy right now. Try again in a few minutes.",
        ),
    }
}

async fn status(State(jobs): App, Path(id): Path<String>) -> Response {
    if let Some(r) = replay(&jobs, &id) {
        return r;
    }
    match jobs.view(&id) {
        Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
        None => not_found(),
    }
}

async fn remove(State(jobs): App, Path(id): Path<String>) -> Response {
    if let Some(r) = replay(&jobs, &id) {
        return r;
    }
    if jobs.remove(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        not_found()
    }
}

async fn file(State(jobs): App, Path(id): Path<String>, req: Request) -> Response {
    if let Some(r) = replay(&jobs, &id) {
        return r;
    }
    let Some((path, name)) = jobs.file(&id) else {
        return not_found();
    };
    // ServeFile handles Range requests, so interrupted downloads can resume.
    let Ok(mut res) = ServeFile::new(path).try_call(req).await else {
        return not_found();
    };
    let disposition =
        format!("attachment; filename*=UTF-8''{}", utf8_percent_encode(&name, NON_ALPHANUMERIC));
    let h = res.headers_mut();
    h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&disposition).expect("percent-encoded"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    res.into_response()
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    res
}

fn asset(content_type: &'static str, body: &'static str) -> MethodRouter<Arc<Jobs>> {
    get(move || async move {
        ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-cache")], body)
    })
}

/// Icons rarely change, so browsers may keep them for a day.
fn binary(content_type: &'static str, body: &'static [u8]) -> MethodRouter<Arc<Jobs>> {
    get(move || async move {
        ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "public, max-age=86400")], body)
    })
}

fn router(jobs: Arc<Jobs>) -> Router {
    const CSS: &str = "text/css; charset=utf-8";
    Router::new()
        .route("/", asset("text/html; charset=utf-8", include_str!("../../web/index.html")))
        .route("/main.js", asset("text/javascript; charset=utf-8", include_str!("../../web/main.js")))
        .route("/style.css", asset(CSS, include_str!("../../web/style.css")))
        .route("/web.css", asset(CSS, include_str!("../../web/web.css")))
        .route("/favicon.svg", binary("image/svg+xml", include_bytes!("../../web/favicon.svg")))
        .route("/favicon.ico", binary("image/x-icon", include_bytes!("../../web/favicon.ico")))
        .route("/apple-touch-icon.png", binary("image/png", include_bytes!("../../web/apple-touch-icon.png")))
        .route("/download/windows", get(|State(jobs): App| async move { Redirect::to(&jobs.cfg.desktop_download_url) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/downloads", post(create))
        .route("/api/downloads/{id}", get(status).delete(remove))
        .route("/api/downloads/{id}/file", get(file))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(jobs)
}

/// Fail at startup, not on the first visitor, if a tool is missing.
async fn require(program: &std::path::Path, arg: &str) {
    let out = Command::new(program).arg(arg).stdin(Stdio::null()).output().await;
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            println!("{}: {}", program.display(), text.lines().next().unwrap_or("").trim());
        }
        Ok(o) => panic!("{} failed: {}", program.display(), String::from_utf8_lossy(&o.stderr)),
        Err(e) => panic!("cannot run {}: {e}", program.display()),
    }
}

/// Sites change often; a current yt-dlp fixes most sudden failures.
async fn update_ytdlp(cfg: &Config) {
    let out = Command::new(&cfg.ytdlp)
        .args(downloader_core::COMMON_ARGS)
        .arg("-U")
        .stdin(Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) => println!(
            "yt-dlp update: {} {}",
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("yt-dlp update failed: {e}"),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    require(&cfg.ytdlp, "--version").await;
    let ffmpeg = cfg.ffmpeg_dir.as_ref().map_or_else(|| "ffmpeg".into(), |d| d.join("ffmpeg"));
    require(&ffmpeg, "-version").await;

    let bind = cfg.bind;
    let jobs = Jobs::new(cfg).expect("cannot prepare the data folder");

    let sweeper = jobs.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(60));
        loop {
            every.tick().await;
            sweeper.sweep();
        }
    });
    if jobs.cfg.auto_update {
        let jobs = jobs.clone();
        tokio::spawn(async move {
            let mut daily = tokio::time::interval(Duration::from_secs(24 * 3600));
            loop {
                daily.tick().await;
                update_ytdlp(&jobs.cfg).await;
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(bind).await.expect("cannot open the port");
    println!("Listening on http://{bind}");
    let app = router(jobs).into_make_service_with_connect_info::<SocketAddr>();
    tokio::select! {
        r = axum::serve(listener, app) => r.expect("server stopped"),
        _ = shutdown_signal() => println!("Stopping"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forged_forwarded_addresses_are_ignored() {
        let peer: SocketAddr = "10.0.0.1:1".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("6.6.6.6, 1.2.3.4"));
        assert_eq!(client_ip(true, &h, peer).to_string(), "1.2.3.4");
        assert_eq!(client_ip(false, &h, peer).to_string(), "10.0.0.1");
        assert_eq!(client_ip(true, &HeaderMap::new(), peer).to_string(), "10.0.0.1");
    }
}
