//! Watches the clipboard. When a download link is copied (a file such as .zip or
//! .exe, or a video-site page), the UI offers to download it.

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::{settings, tasks};

#[derive(Clone, Serialize)]
struct LinkMsg {
    url: String,
}

/// The one link in `text`, if it is a single http(s) address worth downloading.
fn pick_link(text: &str) -> Option<String> {
    let t = text.trim();
    if t.contains(char::is_whitespace) || t.len() > 4000 {
        return None;
    }
    let url = tasks::check_url(t).ok()?;
    tasks::looks_downloadable(&url).then_some(url)
}

pub fn spawn(app: AppHandle) {
    std::thread::spawn(move || {
        let mut board = None;
        // Don't offer whatever was already copied before the app started.
        let mut last: Option<String> = None;
        let mut first = true;
        loop {
            std::thread::sleep(Duration::from_millis(900));
            if !settings::current(&app).watch_clipboard {
                first = true;
                continue;
            }
            if board.is_none() {
                board = arboard::Clipboard::new().ok();
            }
            let Some(b) = board.as_mut() else { continue };
            // Fails while another app holds the clipboard or it holds no text: just try again.
            let Ok(text) = b.get_text() else { continue };
            if last.as_deref() == Some(text.as_str()) {
                continue;
            }
            let link = pick_link(&text);
            last = Some(text);
            if std::mem::take(&mut first) {
                continue;
            }
            if let Some(url) = link {
                let _ = app.emit("clipboard-link", LinkMsg { url });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_single_download_links() {
        assert_eq!(pick_link(" https://a.com/f/setup.exe \n").as_deref(), Some("https://a.com/f/setup.exe"));
        assert_eq!(pick_link("see https://a.com/f.zip"), None);
        assert_eq!(pick_link("https://a.com/blog/post"), None);
        assert_eq!(pick_link("hello"), None);
    }
}
