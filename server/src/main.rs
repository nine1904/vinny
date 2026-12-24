//! Website version of the downloader: serves the page in `web/` and a small JSON API.
//!
//!   GET    /api/catalog/home         ranked browse feed for the home carousels
//!   POST   /api/downloads            { url, format, quality } -> { id }
//!   GET    /api/downloads/{id}       progress
//!   GET    /api/downloads/{id}/file  the finished file
//!   DELETE /api/downloads/{id}       cancel, or delete a finished file

mod config;
mod jobs;
mod links;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Json, Router};
use downloader_core::Format;
use moviebox_tui::providers::models::{ProviderError, ProviderKind, Release, ResolutionIntent};
use moviebox_tui::service::MovieBoxService;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use serde_json::json;
use tokio::process::Command;
use tower_http::services::ServeFile;

use config::Config;
use jobs::{Jobs, Refused};

struct AppState {
    jobs: Arc<Jobs>,
    catalog: MovieBoxService,
    catalog_requests: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    catalog_sources: Mutex<HashMap<String, (Instant, CatalogSource)>>,
}

struct CatalogSource {
    filename: String,
    kind: SourceKind,
}

enum SourceKind {
    /// A ready-to-download file URL (MovieBox, Dramachi).
    Direct {
        url: String,
        headers: Vec<(String, String)>,
    },
    /// A 4KHDHub release whose hoster link is resolved to a direct URL at download time.
    FourkDeferred(Box<Release>),
}

impl AppState {
    fn allow_catalog_request(&self, ip: IpAddr) -> bool {
        const WINDOW: Duration = Duration::from_secs(3600);
        const PER_HOUR: usize = 120;
        const MAX_VISITORS: usize = 20_000;
        let ip = match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let s = v6.segments();
                IpAddr::from([s[0], s[1], s[2], s[3], 0, 0, 0, 0])
            }
            v4 => v4,
        };
        let now = Instant::now();
        let mut requests = self.catalog_requests.lock().unwrap();
        requests.retain(|_, times| {
            times.retain(|time| now.duration_since(*time) < WINDOW);
            !times.is_empty()
        });
        if !requests.contains_key(&ip) && requests.len() >= MAX_VISITORS {
            return false;
        }
        let times = requests.entry(ip).or_default();
        if times.len() >= PER_HOUR {
            return false;
        }
        times.push(now);
        true
    }
}

type App = State<Arc<AppState>>;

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
    error(
        StatusCode::NOT_FOUND,
        "This download has expired. Start it again.",
    )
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
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<NewDownload>,
) -> Response {
    let jobs = &app.jobs;
    let url = match links::check(&req.url) {
        Ok(u) => u,
        Err(m) => return error(StatusCode::BAD_REQUEST, m),
    };
    let format = if req.format == "audio" {
        Format::Audio
    } else {
        Format::Video
    };
    let height = req.quality.parse().unwrap_or(1080).clamp(144, 2160);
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

async fn status(State(app): App, Path(id): Path<String>) -> Response {
    let jobs = &app.jobs;
    if let Some(r) = replay(&jobs, &id) {
        return r;
    }
    match jobs.view(&id) {
        Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
        None => not_found(),
    }
}

async fn remove(State(app): App, Path(id): Path<String>) -> Response {
    let jobs = &app.jobs;
    if let Some(r) = replay(&jobs, &id) {
        return r;
    }
    if jobs.remove(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        not_found()
    }
}

async fn file(State(app): App, Path(id): Path<String>, req: Request) -> Response {
    let jobs = &app.jobs;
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
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("percent-encoded"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    res.into_response()
}

#[derive(Deserialize)]
struct CatalogSearch {
    provider: String,
    q: String,
    page: Option<usize>,
}

#[derive(Deserialize)]
struct CatalogDetails {
    provider: String,
    id: String,
}

#[derive(Deserialize)]
struct CatalogReleases {
    provider: String,
    id: String,
    season: Option<usize>,
    episode: Option<usize>,
}

async fn catalog_releases(
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(req): Query<CatalogReleases>,
) -> Response {
    if !app.allow_catalog_request(client_ip(app.jobs.cfg.trust_proxy, &headers, peer)) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Catalog request limit reached. Try again later.",
        );
    }
    let Some(provider) = ProviderKind::parse(&req.provider) else {
        return error(StatusCode::BAD_REQUEST, "Unknown catalog provider.");
    };
    if req.id.trim().is_empty() || req.id.len() > 300 || req.id.chars().any(char::is_control) {
        return error(StatusCode::BAD_REQUEST, "The catalog item ID is invalid.");
    }
    if provider == ProviderKind::Addons {
        return error(
            StatusCode::BAD_REQUEST,
            "Addon catalogs are not configured on this server.",
        );
    }
    let season = req.season.unwrap_or(0).min(100);
    let episode = req.episode.unwrap_or(0).min(1000);
    let releases = match tokio::time::timeout(
        Duration::from_secs(25),
        app.catalog
            .episode_streams(provider, req.id.trim(), season, episode),
    )
    .await
    {
        Ok(Ok(releases)) => releases,
        Ok(Err(err)) => return provider_error(provider, err),
        Err(_) => {
            return error(
                StatusCode::GATEWAY_TIMEOUT,
                "The provider took too long to find download sources.",
            )
        }
    };

    let now = Instant::now();
    let mut sources = app.catalog_sources.lock().unwrap();
    sources.retain(|_, (created, _)| now.duration_since(*created) < Duration::from_secs(600));
    if sources.len() > 10_000 {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many temporary source links. Try again shortly.",
        );
    }
    let mut choices = Vec::new();
    // Drop duplicate (quality, codec, language) rows so the dropdown stays clean. The
    // provider serves one real file per resolution; we list exactly what it offers.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for release in releases {
        let quality = release.quality.clone().unwrap_or_default();
        let codec = release.codec.clone().unwrap_or_default();
        let lang = release.language.clone().unwrap_or_default();

        // MovieBox / Dramachi hand back a ready file URL; 4KHDHub hands back a hoster
        // link we resolve to a direct URL only when the download actually starts.
        let kind = if let Some(mirror) = release.mirrors.iter().find(|mirror| mirror.direct_file) {
            let Ok(url) = url::Url::parse(&mirror.resolver_url) else {
                continue;
            };
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                continue;
            }
            let headers: Vec<(String, String)> = mirror
                .headers
                .iter()
                .filter(|(name, value)| {
                    matches!(
                        name.to_ascii_lowercase().as_str(),
                        "user-agent" | "referer" | "origin" | "cookie" | "authorization"
                    ) && !value.chars().any(char::is_control)
                })
                .cloned()
                .collect();
            SourceKind::Direct {
                url: url.into(),
                headers,
            }
        } else if provider == ProviderKind::FourKHdHub && !release.mirrors.is_empty() {
            SourceKind::FourkDeferred(Box::new(release.clone()))
        } else {
            continue;
        };

        if !seen.insert(format!("{quality}|{codec}|{lang}")) {
            continue;
        }
        let source_id = uuid::Uuid::new_v4().simple().to_string();
        sources.insert(
            source_id.clone(),
            (
                now,
                CatalogSource {
                    filename: release.filename.clone(),
                    kind,
                },
            ),
        );
        choices.push(json!({
            "sourceId": source_id,
            "quality": release.quality,
            "codec": release.codec,
            "language": release.language,
            "sizeBytes": release.size_bytes,
            "filename": release.filename,
        }));
    }
    // Highest resolution first.
    choices.sort_by(|a, b| {
        let q = |v: &serde_json::Value| {
            v.get("quality")
                .and_then(|x| x.as_str())
                .and_then(|s| s.trim_end_matches(['p', 'P']).parse::<u32>().ok())
                .unwrap_or(0)
        };
        q(b).cmp(&q(a))
    });
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(choices),
    )
        .into_response()
}

#[derive(Deserialize)]
struct StartCatalogDownload {
    source_id: String,
    /// A clean title for the saved file (e.g. "The Matrix" or "Show S01E02").
    #[serde(default)]
    name: Option<String>,
}

async fn catalog_source(
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<StartCatalogDownload>,
) -> Response {
    let now = Instant::now();
    // Pull what we need out of the lock: we can't hold a std Mutex across an await.
    let (filename, direct, deferred) = {
        let sources = app.catalog_sources.lock().unwrap();
        let Some((created, source)) = sources.get(&req.source_id) else {
            return error(
                StatusCode::NOT_FOUND,
                "This download source expired. Load the quality options again.",
            );
        };
        if now.duration_since(*created) >= Duration::from_secs(600) {
            return error(
                StatusCode::NOT_FOUND,
                "This download source expired. Load the quality options again.",
            );
        }
        match &source.kind {
            SourceKind::Direct { url, headers } => {
                (source.filename.clone(), Some((url.clone(), headers.clone())), None)
            }
            SourceKind::FourkDeferred(release) => {
                (source.filename.clone(), None, Some(release.clone()))
            }
        }
    };

    // 4KHDHub: turn the hoster link into a direct, seekable URL now.
    let (url, req_headers) = match direct {
        Some(pair) => pair,
        None => {
            let release = deferred.expect("direct or deferred");
            match tokio::time::timeout(
                Duration::from_secs(30),
                app.catalog
                    .resolve_fourk_release(&release, ResolutionIntent::Download),
            )
            .await
            {
                Ok(Ok(src)) => (src.url, src.headers),
                Ok(Err(err)) => return provider_error(ProviderKind::FourKHdHub, err),
                Err(_) => {
                    return error(
                        StatusCode::GATEWAY_TIMEOUT,
                        "The source host took too long to prepare this download. Try again.",
                    )
                }
            }
        }
    };

    let ip = client_ip(app.jobs.cfg.trust_proxy, &headers, peer);
    // A caller-supplied title becomes the saved file's name; fall back to yt-dlp's title.
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(downloader_core::sanitize_output_name);
    match app.jobs.start_with_headers(
        ip,
        url,
        Format::Video,
        2160,
        req_headers,
        name,
    ) {
        Ok(id) => (
            StatusCode::ACCEPTED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"id": id, "filename": filename})),
        )
            .into_response(),
        Err(Refused::TooMany(m)) => error(StatusCode::TOO_MANY_REQUESTS, &m),
        Err(Refused::Busy) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The download service is busy. Try again shortly.",
        ),
    }
}

fn provider_error(provider: ProviderKind, err: ProviderError) -> Response {
    let status = match &err {
        ProviderError::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
        ProviderError::NotFound => StatusCode::NOT_FOUND,
        ProviderError::Network(_) | ProviderError::Parsing(_) => StatusCode::BAD_GATEWAY,
        ProviderError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    error(status, &err.user_message(provider))
}

async fn providers() -> Response {
    let list = [
        ProviderKind::MovieBox,
        ProviderKind::FourKHdHub,
        ProviderKind::Dramachi,
        ProviderKind::BdixCircleFtp,
        ProviderKind::BdixDhakaFlix,
    ];
    let providers: Vec<_> = list
        .into_iter()
        .map(|provider| json!({ "id": provider, "name": provider.label() }))
        .collect();
    (
        [(header::CACHE_CONTROL, "public, max-age=3600")],
        Json(providers),
    )
        .into_response()
}

#[derive(Deserialize)]
struct CatalogHome {
    page: Option<usize>,
}

/// Ranked browse feed for the cinematic home page. MovieBox only: it is the one
/// provider that exposes a shared homepage. The frontend arranges the ranked items
/// into carousels (trending, top rated, movies, series) using the returned metrics.
async fn catalog_home(
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(req): Query<CatalogHome>,
) -> Response {
    if !app.allow_catalog_request(client_ip(app.jobs.cfg.trust_proxy, &headers, peer)) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Catalog request limit reached. Try again later.",
        );
    }
    let page = req.page.unwrap_or(1).clamp(1, 20);
    match tokio::time::timeout(Duration::from_secs(20), app.catalog.homepage("2", page)).await {
        Ok(Ok((items, metrics))) => (
            [(header::CACHE_CONTROL, "private, max-age=120")],
            Json(json!({ "items": items, "metrics": metrics })),
        )
            .into_response(),
        Ok(Err(message)) => error(
            StatusCode::BAD_GATEWAY,
            &format!("The MovieBox homepage is unavailable right now. {message}"),
        ),
        Err(_) => error(
            StatusCode::GATEWAY_TIMEOUT,
            "The catalog homepage took too long to load.",
        ),
    }
}

async fn catalog_search(
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(req): Query<CatalogSearch>,
) -> Response {
    if !app.allow_catalog_request(client_ip(app.jobs.cfg.trust_proxy, &headers, peer)) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Catalog search limit reached. Try again later.",
        );
    }
    let Some(provider) = ProviderKind::parse(&req.provider) else {
        return error(StatusCode::BAD_REQUEST, "Unknown catalog provider.");
    };
    let query = req.q.trim();
    if query.is_empty() || query.len() > 160 {
        return error(
            StatusCode::BAD_REQUEST,
            "Search text must be between 1 and 160 bytes.",
        );
    }
    if provider == ProviderKind::Addons {
        return error(
            StatusCode::BAD_REQUEST,
            "Addon catalogs are not configured on this server.",
        );
    }
    let page = req.page.unwrap_or(1).clamp(1, 100);
    match tokio::time::timeout(
        Duration::from_secs(20),
        app.catalog.search_typed(provider, query, page),
    )
    .await
    {
        Ok(Ok(items)) => (
            [(header::CACHE_CONTROL, "private, max-age=60")],
            Json(items),
        )
            .into_response(),
        Ok(Err(err)) => provider_error(provider, err),
        Err(_) => error(
            StatusCode::GATEWAY_TIMEOUT,
            "The catalog provider took too long to respond.",
        ),
    }
}

async fn catalog_details(
    State(app): App,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(req): Query<CatalogDetails>,
) -> Response {
    if !app.allow_catalog_request(client_ip(app.jobs.cfg.trust_proxy, &headers, peer)) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Catalog request limit reached. Try again later.",
        );
    }
    let Some(provider) = ProviderKind::parse(&req.provider) else {
        return error(StatusCode::BAD_REQUEST, "Unknown catalog provider.");
    };
    if req.id.trim().is_empty() || req.id.len() > 300 || req.id.chars().any(char::is_control) {
        return error(StatusCode::BAD_REQUEST, "The catalog item ID is invalid.");
    }
    if provider == ProviderKind::Addons {
        return error(
            StatusCode::BAD_REQUEST,
            "Addon catalogs are not configured on this server.",
        );
    }
    match tokio::time::timeout(
        Duration::from_secs(20),
        app.catalog.details_typed(provider, req.id.trim()),
    )
    .await
    {
        Ok(Ok(details)) => (
            [(header::CACHE_CONTROL, "private, max-age=60")],
            Json(details),
        )
            .into_response(),
        Ok(Err(err)) => provider_error(provider, err),
        Err(_) => error(
            StatusCode::GATEWAY_TIMEOUT,
            "The catalog provider took too long to respond.",
        ),
    }
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'self'; img-src 'self' data: https:; media-src 'self' https: http:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    res
}

fn asset<S>(content_type: &'static str, body: &'static str) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    get(move || async move {
        (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
    })
}

/// Icons rarely change, so browsers may keep them for a day.
fn binary<S>(content_type: &'static str, body: &'static [u8]) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    get(move || async move {
        (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            body,
        )
    })
}

fn router(app: Arc<AppState>) -> Router {
    const CSS: &str = "text/css; charset=utf-8";
    Router::new()
        .route(
            "/",
            asset(
                "text/html; charset=utf-8",
                include_str!("../../web/index.html"),
            ),
        )
        .route(
            "/main.js",
            asset(
                "text/javascript; charset=utf-8",
                include_str!("../../web/main.js"),
            ),
        )
        .route(
            "/style.css",
            asset(CSS, include_str!("../../web/style.css")),
        )
        .route("/web.css", asset(CSS, include_str!("../../web/web.css")))
        .route(
            "/favicon.svg",
            binary("image/svg+xml", include_bytes!("../../web/favicon.svg")),
        )
        .route(
            "/favicon.ico",
            binary("image/x-icon", include_bytes!("../../web/favicon.ico")),
        )
        .route(
            "/apple-touch-icon.png",
            binary(
                "image/png",
                include_bytes!("../../web/apple-touch-icon.png"),
            ),
        )
        .route(
            "/download/windows",
            get(|State(app): App| async move { Redirect::to(&app.jobs.cfg.desktop_download_url) }),
        )
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/providers", get(providers))
        .route("/api/catalog/home", get(catalog_home))
        .route("/api/catalog/search", get(catalog_search))
        .route("/api/catalog/details", get(catalog_details))
        .route("/api/catalog/releases", get(catalog_releases))
        .route("/api/catalog/source", post(catalog_source))
        .route("/api/downloads", post(create))
        .route("/api/downloads/{id}", get(status).delete(remove))
        .route("/api/downloads/{id}/file", get(file))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(app)
}

/// Fail at startup, not on the first visitor, if a tool is missing.
async fn require(program: &std::path::Path, arg: &str) {
    let out = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            println!(
                "{}: {}",
                program.display(),
                text.lines().next().unwrap_or("").trim()
            );
        }
        Ok(o) => panic!(
            "{} failed: {}",
            program.display(),
            String::from_utf8_lossy(&o.stderr)
        ),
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
    // Observability: respects RUST_LOG (e.g. RUST_LOG=moviebox_tui=debug). Quiet by default.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cfg = Config::from_env();
    require(&cfg.ytdlp, "--version").await;
    let ffmpeg = cfg
        .ffmpeg_dir
        .as_ref()
        .map_or_else(|| "ffmpeg".into(), |d| d.join("ffmpeg"));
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

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .expect("cannot open the port");
    println!("Listening on http://{bind}");
    let state = Arc::new(AppState {
        jobs,
        catalog: MovieBoxService::new(),
        catalog_requests: Mutex::default(),
        catalog_sources: Mutex::default(),
    });
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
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
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, 1.2.3.4"),
        );
        assert_eq!(client_ip(true, &h, peer).to_string(), "1.2.3.4");
        assert_eq!(client_ip(false, &h, peer).to_string(), "10.0.0.1");
        assert_eq!(
            client_ip(true, &HeaderMap::new(), peer).to_string(),
            "10.0.0.1"
        );
    }
}
