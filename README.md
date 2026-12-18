# Vinny'cius (Rust + Tauri 2)

A Windows desktop app: paste a link from YouTube, TikTok, Instagram, Facebook or X (Twitter), pick Video (MP4) or Audio (MP3), and download.

The heavy lifting is done by [yt-dlp](https://github.com/yt-dlp/yt-dlp) and ffmpeg. The app downloads both automatically on first launch into `%APPDATA%\com.videodownloader.app\bin\`, so the installer stays small.

This repository also contains a **website version** of the same app. See [Website version](#website-version).

## Features

A download manager in the style of Internet Download Manager:

- **Any file, faster**: http(s) files are split into parts and downloaded over several
  connections at once (1–32, default 8). When a connection finishes, it takes over half of
  the biggest part still running, so all connections stay busy until the end.
- **Pause and resume**, even after closing the app or a crash, when the server supports it.
  The details pane says whether a download can resume, and shows which parts are done.
- **Queue**: set how many downloads run at once; the rest wait. "Add to queue" adds without starting.
- **Scheduler**: start all unfinished downloads at a set time and days, and optionally stop them later.
- **Speed limit** for all downloads together.
- **Categories**: files are sorted into Video, Music, Documents, Compressed, Programs, Images
  or General subfolders, with a sidebar to filter them.
- **Clipboard watching**: copy a link to a file or a video page and the app offers to download it.
- **Browser integration** (Chrome / Edge extension in `browser-extension/`): right-click
  "Download with Vinny'cius" on links, videos and pages, "Download all files linked on this page",
  and optionally catch every browser download. Cookies and referrer are passed along, so
  downloads that need a login work.
- **Video sites** (YouTube, TikTok, Instagram, Facebook, X, Vimeo…): downloaded as MP4 or MP3
  through yt-dlp and ffmpeg. "Update engine" runs `yt-dlp -U`, which fixes most sudden failures.
- Batch add (one link per line), "Change address" for expired links, "Download again", search,
  multi-select (Ctrl/Shift-click, Ctrl+A), Delete key, Ctrl+V to paste links, Ctrl+N to add.

### Browser extension

1. Open `chrome://extensions` (or `edge://extensions`) and turn on **Developer mode**.
2. **Load unpacked** → pick the `browser-extension` folder. The installed app has a copy:
   *Options → How to install the browser extension → Open that folder*.
3. The extension talks to the app on `127.0.0.1:47321`. The app only accepts requests
   from browser extensions there, never from web pages, and asks before starting a
   download unless you turn that off in Options.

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

- `src-tauri\target\release\bundle\nsis\Vinny'cius_0.2.0_x64-setup.exe`
- `src-tauri\target\release\bundle\msi\Vinny'cius_0.2.0_x64_en-US.msi`

Without code signing, Windows SmartScreen shows a warning the first time ("More info → Run anyway"). That's normal for unsigned apps.

## 4. Run the tests

```powershell
cd src-tauri
cargo test
```

## Project structure

```
├── core/        # Shared Rust code: runs yt-dlp, parses progress, cancel, friendly errors
├── src-tauri/   # Desktop app (Rust + Tauri)
│   └── src/
│       ├── main.rs        # app entry, registers commands and state
│       ├── commands.rs    # functions the UI can call (start/cancel download, pick folder…)
│       ├── downloader.rs  # runs jobs through core and forwards events to the UI
│       ├── engine.rs      # first-run download of yt-dlp.exe + ffmpeg.exe
│       ├── settings.rs    # save folder / format / quality (JSON in %APPDATA%)
│       └── error.rs       # error type sent to the UI as readable text
├── ui/          # Desktop frontend. style.css is also used by the website
├── server/      # Website backend (Rust + axum)
│   └── src/
│       ├── main.rs        # pages, API, security headers
│       ├── jobs.rs        # queue, limits, file cleanup
│       ├── links.rs       # which links are accepted
│       └── config.rs      # settings from environment variables
├── web/         # Website frontend
├── Dockerfile   # Website image
└── compose.yaml # Website + HTTPS (Caddy)
```

## How it works

1. The UI calls `start_download(id, url, format, quality)`.
2. Rust starts `yt-dlp.exe` hidden (no console window), with a custom progress template so every progress line is machine-readable: `PROG|downloaded|total|estimate|speed|eta`.
3. Rust reads yt-dlp's output and sends events to the UI: `download-info`, `download-progress`, `download-stage`, `download-done`, `download-error`, `download-cancelled`.
4. Cancel kills the whole process tree (`taskkill /T /F`), so ffmpeg stops too.

## Website version

Visitors paste a link, the server downloads and converts the video, and the browser saves the finished file. Files are deleted from the server after 30 minutes.

### Try it on your PC

Run the desktop app once first, so yt-dlp and ffmpeg are installed. Then:

```powershell
cd server
cargo run
```

Open http://127.0.0.1:8080. Tests: `cargo test` in `core` and in `server`.

### Put it online

You need a Linux server with Docker, and a domain whose DNS points to it (ports 80 and 443 open).

```bash
echo "DOMAIN=videos.example.com" > .env
docker compose up -d --build
```

Caddy gets the HTTPS certificate automatically, and yt-dlp updates itself daily. Logs: `docker compose logs -f app`.

### Or on Fly.io

`fly.toml` is ready: deploy the repository from the Fly dashboard, or run `fly deploy`. Fly provides HTTPS, so Caddy isn't used. If Fly starts several machines, each request about a download is forwarded to the machine doing it. Files are kept on the machine's small built-in disk, so `fly.toml` sets lower limits (400 MB per file).

### Settings

Set these under `environment:` in `compose.yaml`.

| Variable | Default | Meaning |
|---|---|---|
| `MAX_RUNNING` | 3 | Downloads running at the same time |
| `MAX_QUEUED` | 30 | Downloads waiting before the site says it's busy |
| `MAX_ACTIVE_PER_IP` | 2 | Downloads at once per visitor |
| `MAX_HOURLY_PER_IP` | 20 | Downloads per hour per visitor |
| `MAX_FILE_MB` | 1024 | Largest file |
| `MAX_VIDEO_MINUTES` | 120 | Longest video |
| `MAX_STORAGE_MB` | 20480 | Disk space for all files. Must be under the server's free space, and more than 2 × `MAX_FILE_MB` |
| `KEEP_MINUTES` | 30 | How long a finished file stays available |
| `JOB_TIMEOUT_MINUTES` | 30 | Stop a download after this long |
| `TRUST_PROXY` | false | Read visitor addresses from `X-Forwarded-For`. Only with one proxy in front, as in `compose.yaml` |
| `DESKTOP_DOWNLOAD_URL` | the installer in `setup/nsis` on GitHub | Where the **Windows app** button leads |
| `AUTO_UPDATE` | false (Docker: true) | Update yt-dlp daily |

### Before you open it to the public

- **YouTube often blocks data-center addresses** ("confirm you're not a bot"). Test on your real server before announcing the site. Updating yt-dlp doesn't reliably fix this.
- **You are the operator.** Downloading can break platform terms and copyright law, and complaints go to you and your host. Get legal advice for your country, and publish terms of use and a contact for takedown requests.
- **Bandwidth is used twice** per video: site → server → visitor. Check your host's traffic limits.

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
