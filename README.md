# Vinny'cius (Rust + Tauri 2)

A Windows desktop app: paste a link from YouTube, TikTok, Instagram, Facebook or X (Twitter), pick Video (MP4) or Audio (MP3), and download.

The heavy lifting is done by [yt-dlp](https://github.com/yt-dlp/yt-dlp) and ffmpeg. The app downloads both automatically on first launch into `%APPDATA%\com.videodownloader.app\bin\`, so the installer stays small.

## Features

- Paste a link → Download. Several downloads can run at once.
- Video (MP4, best / 1080p / 720p / 480p / 360p) or audio only (MP3).
- Live progress: percent, size, speed, time left; "Merging…" / "Converting…" stages.
- Cancel (kills yt-dlp and ffmpeg instantly), Retry, Show in folder.
- Remembers your save folder, format and quality.
- Clear error messages (unsupported link, private video, rate-limited, no internet…).
- "Update engine" button: runs `yt-dlp -U`. Sites change often; this fixes most sudden failures.

## 1. Install prerequisites (Windows, one time)

1. **Visual Studio Build Tools**: https://visualstudio.microsoft.com/visual-cpp-build-tools/
   In the installer, tick **"Desktop development with C++"**.
2. **Rust**: https://rustup.rs → run `rustup-init.exe`, accept the defaults (MSVC toolchain).
3. **WebView2**: already included in Windows 10 (recent updates) and Windows 11.
4. **Tauri CLI** (open a new terminal after installing Rust):
   ```powershell
   cargo install tauri-cli --version "^2" --locked
   ```

No Node.js is needed: the UI is plain HTML/CSS/JS.

## 2. Run in development

From the project folder (the one containing `src-tauri` and `ui`):

```powershell
cargo tauri dev
```

The first build takes a few minutes. On first launch the app downloads yt-dlp (~18 MB) and ffmpeg (~100 MB). The status pill at the top right shows progress, then turns green ("Engine ready").

## 3. Build the installer

```powershell
cargo tauri build
```

The installers are written to:

- `src-tauri\target\release\bundle\nsis\Vinny'cius_0.1.0_x64-setup.exe`
- `src-tauri\target\release\bundle\msi\Vinny'cius_0.1.0_x64_en-US.msi`

Without code signing, Windows SmartScreen shows a warning the first time ("More info → Run anyway"). That's normal for unsigned apps.

## 4. Run the tests

```powershell
cd src-tauri
cargo test
```

## Project structure

```
video-downloader-rs/
├── README.md
├── ui/                         # Frontend (shown in the WebView2 window)
│   ├── index.html
│   ├── style.css
│   └── main.js                 # calls Rust commands, listens to progress events
└── src-tauri/                  # Rust backend
    ├── Cargo.toml
    ├── build.rs
    ├── tauri.conf.json         # window, bundle (NSIS + MSI) settings
    ├── capabilities/default.json
    ├── icons/
    └── src/
        ├── main.rs             # app entry, registers commands and state
        ├── commands.rs         # functions the UI can call (start/cancel download, pick folder…)
        ├── downloader.rs       # runs yt-dlp, parses progress, cancel, friendly errors
        ├── engine.rs           # first-run download of yt-dlp.exe + ffmpeg.exe
        ├── settings.rs         # save folder / format / quality (JSON in %APPDATA%)
        └── error.rs            # error type sent to the UI as readable text
```

## How it works

1. The UI calls `start_download(id, url, format, quality)`.
2. Rust starts `yt-dlp.exe` hidden (no console window), with a custom progress template so every progress line is machine-readable: `PROG|downloaded|total|estimate|speed|eta`.
3. Rust reads yt-dlp's output and sends events to the UI: `download-info`, `download-progress`, `download-stage`, `download-done`, `download-error`, `download-cancelled`.
4. Cancel kills the whole process tree (`taskkill /T /F`), so ffmpeg stops too.

## Troubleshooting

| Problem | Fix |
|---|---|
| Downloads from one site suddenly fail | Click **Update engine** (top right). |
| "Setup failed" at startup | Check your internet connection and click **Retry setup**. |
| "Needs a logged-in account" | The video is private, age-restricted or login-only. Not supported yet (see roadmap). |
| Antivirus blocks `yt-dlp.exe` | It's a false positive that happens with yt-dlp. Allow it, or add `%APPDATA%\com.videodownloader.app\bin` to exclusions. |
| Want to reset everything | Delete `%APPDATA%\com.videodownloader.app` and restart the app. |

## Roadmap (next steps)

- [x] Scaffold, engine bootstrap, download command, UI, cancel, errors, installer config
- [ ] Use browser cookies for login-only videos (`--cookies-from-browser`)
- [ ] Playlist / multiple links at once (queue with max parallel downloads)
- [ ] Auto-detect a link in the clipboard when the window gets focus
- [ ] Automatic yt-dlp update check on startup
- [ ] Clean up `.part` files after cancel
- [ ] Code signing + auto-update of the app (Tauri updater plugin)

## Legal note

Only download content you own, have permission to download, or that the platform allows you to save. Downloading may break some platforms' terms of service, and copyright rules still apply to what you download.
# vinny
