//! Runs downloads for the desktop app and forwards their progress to the UI.
//! The yt-dlp work itself lives in the shared `downloader-core` crate.
//!
//! Events sent to the frontend (all carry the download `id`):
//!   download-info      { id, title }
//!   download-progress  { id, percent, downloaded, total, speed, eta }
//!   download-stage     { id, stage }            e.g. "Merging audio and video"
//!   download-done      { id, filePath }
//!   download-error     { id, message }
//!   download-cancelled { id }

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

pub use downloader_core::{Format, Job, COMMON_ARGS};
use downloader_core::{friendly_error, Event, Outcome, Progress};

use crate::error::AppError;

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

#[derive(Clone, Serialize)]
struct ProgressMsg<'a> {
    id: &'a str,
    #[serde(flatten)]
    progress: Progress,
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

fn forward(app: &AppHandle, id: &str, event: Event) {
    let mut m = IdMsg::new(id);
    let _ = match event {
        Event::Progress(progress) => app.emit("download-progress", ProgressMsg { id, progress }),
        Event::Stage(stage) => {
            m.stage = Some(stage);
            app.emit("download-stage", m)
        }
        Event::Title(title) => {
            m.title = Some(&title);
            app.emit("download-info", m)
        }
    };
}

/// Register the job and run it in the background. Returns immediately.
pub fn start(app: AppHandle, id: String, job: Job) -> Result<(), AppError> {
    let (tx, rx) = oneshot::channel::<()>();
    {
        let downloads = app.state::<Downloads>();
        let mut map = downloads.cancels.lock().unwrap();
        if map.contains_key(&id) {
            return Err(AppError::msg("A download with this id is already running"));
        }
        map.insert(id.clone(), tx);
    }

    tauri::async_runtime::spawn(async move {
        let (ev_app, ev_id) = (app.clone(), id.clone());
        let on_event = move |e| forward(&ev_app, &ev_id, e);
        let cancel = async {
            let _ = rx.await;
        };
        let result = downloader_core::run(&job, on_event, cancel).await;
        app.state::<Downloads>().cancels.lock().unwrap().remove(&id);

        let mut m = IdMsg::new(&id);
        match result {
            Ok(Outcome::Done(path)) => {
                let path = path.map(|p| p.to_string_lossy().into_owned());
                m.file_path = path.as_deref();
                let _ = app.emit("download-done", m);
            }
            Ok(Outcome::Cancelled) => {
                let _ = app.emit("download-cancelled", m);
            }
            Ok(Outcome::Failed(raw)) => {
                let text = friendly_error(&raw);
                m.message = Some(&text);
                let _ = app.emit("download-error", m);
            }
            Err(e) => {
                let text = AppError::from(e).to_string();
                m.message = Some(&text);
                let _ = app.emit("download-error", m);
            }
        }
    });
    Ok(())
}
