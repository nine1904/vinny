// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod downloader;
mod engine;
mod error;
mod settings;

use std::sync::Mutex;

use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(downloader::Downloads::default())
        .manage(engine::Engine::default())
        .setup(|app| {
            let handle = app.handle().clone();
            let loaded = settings::load(&handle);
            app.manage(settings::SettingsState(Mutex::new(loaded)));
            // Download / verify yt-dlp + ffmpeg in the background.
            engine::spawn_bootstrap(handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::save_settings,
            commands::pick_folder,
            commands::get_engine_status,
            commands::retry_engine_setup,
            commands::update_engine,
            commands::start_download,
            commands::cancel_download,
            commands::reveal_path,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Vinny'cius");
}
