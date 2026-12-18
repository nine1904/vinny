//! A tiny HTTP endpoint on 127.0.0.1 for the browser extension.
//!
//!   GET  /ping   -> {"app":"vinnycius","version":"…","enabled":true}
//!   POST /add    {"items":[{"url":…, "fileName":…, "referrer":…, "cookies":…, "userAgent":…, "kind":…}]}
//!
//! Safety: it listens on loopback only, checks the Host header (blocks DNS rebinding),
//! and only accepts requests from browser extensions, never from web pages, whose
//! browser-set Origin header can't be faked. Links go to the UI, which asks the user
//! before downloading unless they turned that off.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::settings;
use crate::tasks::NewTask;

pub const PORT: u16 = 47321;
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_ITEMS: usize = 500;

#[derive(Deserialize)]
struct AddBody {
    #[serde(default)]
    items: Vec<NewTask>,
}

#[derive(Clone, Serialize)]
pub struct BrowserLinks {
    pub items: Vec<BrowserItem>,
}

/// What the UI sees. Cookies stay in the backend until the user confirms.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserItem {
    pub url: String,
    pub file_name: String,
    pub kind: String,
    pub token: String,
}

/// Browser items waiting for the user to confirm, with their private headers.
#[derive(Default)]
pub struct Pending(pub std::sync::Mutex<std::collections::HashMap<String, NewTask>>);

pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::bind(("127.0.0.1", PORT)).await {
            Ok(l) => l,
            Err(e) => {
                let _ = app.emit("bridge-error", format!("Browser integration is off: port {PORT} is busy ({e})."));
                return;
            }
        };
        loop {
            let Ok((sock, _)) = listener.accept().await else { continue };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(15), handle(app, sock)).await;
            });
        }
    });
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

async fn read_request(sock: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Some(Request { method, path, headers, body })
}

async fn respond(sock: &mut TcpStream, status: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(msg.as_bytes()).await;
}

/// Requests must come from an extension, addressed to this port on loopback.
fn allowed(req: &Request) -> bool {
    let host_ok = req
        .header("host")
        .is_some_and(|h| h == format!("127.0.0.1:{PORT}") || h == format!("localhost:{PORT}"));
    let origin_ok = match req.header("origin") {
        Some(o) => ["chrome-extension://", "moz-extension://", "extension://", "safari-web-extension://"]
            .iter()
            .any(|p| o.starts_with(p)),
        // Firefox sometimes sends no Origin from extension pages; web pages always do for POST.
        None => req.method == "GET" || req.header("sec-fetch-site").is_none_or(|s| s == "none"),
    };
    host_ok && origin_ok
}

pub fn focus_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

async fn handle(app: AppHandle, mut sock: TcpStream) {
    let Some(req) = read_request(&mut sock).await else { return };
    if !allowed(&req) {
        return respond(&mut sock, "403 Forbidden", r#"{"ok":false,"error":"forbidden"}"#).await;
    }
    let enabled = settings::current(&app).browser_integration;
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/ping") => {
            let body = format!(
                r#"{{"app":"vinnycius","version":"{}","enabled":{enabled}}}"#,
                env!("CARGO_PKG_VERSION")
            );
            respond(&mut sock, "200 OK", &body).await
        }
        ("POST", "/add") => {
            if !enabled {
                return respond(&mut sock, "503 Service Unavailable", r#"{"ok":false,"error":"disabled"}"#).await;
            }
            let Ok(parsed) = serde_json::from_slice::<AddBody>(&req.body) else {
                return respond(&mut sock, "400 Bad Request", r#"{"ok":false,"error":"bad json"}"#).await;
            };
            let items: Vec<NewTask> = parsed
                .items
                .into_iter()
                .filter(|i| crate::tasks::check_url(&i.url).is_ok())
                .take(MAX_ITEMS)
                .collect();
            if items.is_empty() {
                return respond(&mut sock, "400 Bad Request", r#"{"ok":false,"error":"no valid links"}"#).await;
            }
            accept(&app, items);
            respond(&mut sock, "200 OK", r#"{"ok":true}"#).await
        }
        _ => respond(&mut sock, "404 Not Found", r#"{"ok":false}"#).await,
    }
}

/// Hand links to the user: either start them, or ask first.
pub fn accept(app: &AppHandle, items: Vec<NewTask>) {
    if !settings::current(app).confirm_new {
        let _ = app.state::<crate::tasks::Manager>().add(app, items, true);
        let _ = app.emit("scheduler", "Download added from the browser");
        return;
    }
    let pending = app.state::<Pending>();
    let mut map = pending.0.lock().unwrap();
    let mut out = Vec::new();
    for item in items {
        let token = format!("{:x}{:x}", std::process::id(), rand_u64());
        out.push(BrowserItem {
            url: item.url.clone(),
            file_name: item.file_name.clone(),
            kind: item.kind.clone(),
            token: token.clone(),
        });
        map.insert(token, item);
    }
    drop(map);
    focus_main(app);
    let _ = app.emit("browser-links", BrowserLinks { items: out });
}

fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: method.into(),
            path: "/add".into(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: vec![],
        }
    }

    #[test]
    fn only_extensions_on_loopback() {
        let host = format!("127.0.0.1:{PORT}");
        assert!(allowed(&req("POST", &[("Host", &host), ("Origin", "chrome-extension://abc")])));
        assert!(allowed(&req("POST", &[("Host", &host), ("Origin", "moz-extension://abc")])));
        assert!(!allowed(&req("POST", &[("Host", &host), ("Origin", "https://evil.example")])));
        assert!(!allowed(&req("POST", &[("Host", "evil.example:47321"), ("Origin", "chrome-extension://abc")])));
        assert!(!allowed(&req("POST", &[("Host", &host), ("Sec-Fetch-Site", "cross-site")])));
        assert!(allowed(&req("GET", &[("Host", &host)])));
    }
}
