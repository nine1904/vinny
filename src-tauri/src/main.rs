// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accel;
mod bridge;
mod clipboard;
mod commands;
mod engine;
mod error;
mod limiter;
mod settings;
mod tasks;

use std::sync::Mutex;

use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(tasks::Manager::default())
        .manage(engine::Engine::default())
        .manage(bridge::Pending::default())
        .setup(|app| {
            let handle = app.handle().clone();
            let loaded = settings::load(&handle);
            let manager = handle.state::<tasks::Manager>();
            manager.limiter.set(loaded.speed_limit_kbps * 1024);
            app.manage(settings::SettingsState(Mutex::new(loaded)));
            manager.load(&handle);

            // Download / verify yt-dlp + ffmpeg in the background.
            engine::spawn_bootstrap(handle.clone());
            tasks::spawn_background(handle.clone());
            clipboard::spawn(handle.clone());
            bridge::spawn(handle.clone());
            tasks::pump(&handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Keep unfinished progress when the window closes.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle().clone();
                let m = app.state::<tasks::Manager>();
                if !m.has_running() {
                    m.save_if_dirty(&app);
                    return;
                }
                // Let running downloads stop and record exactly where they are, then quit.
                api.prevent_close();
                m.pause(&app, None);
                tauri::async_runtime::spawn(async move {
                    let m = app.state::<tasks::Manager>();
                    for _ in 0..30 {
                        if !m.has_running() {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    m.save_if_dirty(&app);
                    app.exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::save_settings,
            commands::pick_folder,
            commands::get_engine_status,
            commands::retry_engine_setup,
            commands::update_engine,
            commands::list_tasks,
            commands::add_tasks,
            commands::add_browser_tasks,
            commands::discard_browser_tasks,
            commands::start_tasks,
            commands::pause_tasks,
            commands::remove_tasks,
            commands::redownload_task,
            commands::set_task_url,
            commands::probe_link,
            commands::open_file,
            commands::reveal_path,
            commands::open_extension_folder,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Vinny'cius");
}
