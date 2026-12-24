# Vinny'cius

Vinny'cius is a video downloader for Windows and the web. The desktop app supports queued, accelerated downloads with pause and resume, a scheduler, and browser integration. The web app accepts supported video links and offers an in-browser library for user-provided IPTV playlists.

Only download or stream media you own or are authorized to use.

## Features

### Desktop app

- Download supported video links as MP4 or audio as MP3.
- Queue, pause, resume, cancel, and retry downloads.
- Schedule downloads and choose the output folder.
- Use the included browser extension to send a link to the desktop app.

### Web app

- Download supported YouTube, TikTok, Instagram, Facebook, and X links.
- Choose video or audio and a maximum video resolution.
- View progress, cancel jobs, and save completed files.
- Import a local M3U playlist, search and filter channels, and play streams in the browser.
- Import a local XMLTV EPG file to show current programmes when channel IDs match.
- Keep IPTV favorites, recent channels, and playback resume position in the current browser.
- Search and browse MovieBox, 4KHDHub, Dramachi, CircleFTP, and DhakaFlix catalogs.

IPTV playlists and guides are read locally by the browser. The server does not retrieve or proxy their URLs. Playback depends on browser support and the source's availability; authenticated streams, custom request headers, and some HLS formats may not work.

## Run the website with Docker Compose

Docker Desktop (or Docker Engine with the Compose plugin) is required. From the repository root, create a `.env` file containing a hostname for the site:

```dotenv
DOMAIN=videos.example.com
```

Point that hostname at the server, allow inbound ports 80 and 443, then build and start the services:

```sh
docker compose up -d --build
```

Caddy obtains and renews the HTTPS certificate. Open `https://videos.example.com`.

For a local-only run, set `DOMAIN=localhost` in `.env`, then run the same Compose command. Caddy will use a local certificate, so the browser may ask you to trust it. The app is behind Caddy and is intentionally not published directly on port 8080.

Useful commands:

```sh
docker compose ps
docker compose logs -f app caddy
docker compose down
```

Compose stores app data and Caddy certificates in named Docker volumes. Stopping the stack does not remove those volumes. Download jobs are in memory and completed files are temporary; they expire after the configured retention period or when the server restarts.

## Run the website without Docker

Install Rust and make `yt-dlp` and `ffmpeg` available on `PATH`. `yt-dlp` also needs Deno for some YouTube extraction. From the repository root:

```sh
cargo run --manifest-path server/Cargo.toml
```

The server binds to `127.0.0.1:8080` by default. Open `http://127.0.0.1:8080`. For a local Windows installation that has the desktop app's bundled download tools, the server can use those automatically; otherwise configure `YTDLP_PATH` and `FFMPEG_DIR` or place the tools on `PATH`.

## Usage

### Desktop downloads

1. Start Vinny'cius and wait for the download engine status in the top-right to show that it is ready. If setup fails, choose **Retry setup**.
2. Choose **Add URL** (or press `Ctrl+N`). Paste one or more links, with one link per line.
3. For a direct file, leave **Type** as **Auto** or choose **File**. For a supported video page, choose **Video page**, then select MP4 or MP3 and the desired quality.
4. Choose the destination folder if needed. Select **Download now** to start immediately, or **Add to queue** to start it later.
5. Select a row to see its address, destination, progress, and resume support. Use **Pause** and **Resume** for selected items, or **Stop all** and **Start all** for the queue. Use **Delete** to remove selected items; choose whether completed files should also be deleted.
6. Open **Scheduler** to set the days and times when unfinished downloads should run. Keep the app open for the schedule to fire.

To add browser links, open **Options**, enable **Take downloads from the browser extension**, and optionally enable **Ask before starting links from the browser**. In Chrome or Edge, open the extensions page, turn on Developer mode, and load the repository's `browser-extension` directory as an unpacked extension. You can then use the extension's **Download with Vinny'cius** action on supported links.

### Website downloads

1. Open the website at the address where it is running.
2. Paste a supported video page URL into **Video link**. Use **Paste** if clipboard access is available.
3. Select **Video (MP4)** or **Audio (MP3)** and a quality, then choose **Download**.
4. Follow progress in the **Downloads** list. Choose **Cancel** to stop an active job. When it finishes, choose **Save file**; finished server files are temporary.

The website accepts individual links from YouTube, TikTok, Instagram, Facebook, and X. Playlists and arbitrary file hosts are not accepted by the video-page download API. For general direct-file downloads, use the desktop app.

### IPTV playlist playback

1. In the website's **Live TV & library** section, choose **Import M3U** and select a playlist file you are authorized to use (`.m3u` or `.m3u8`). Playlists stay in the current browser; no playlist URL is sent to the server.
2. Search by channel name or filter by category. Use the star to add or remove a favorite. **Favorites** filters the channel list; **Recently watched** shows recent channels and their saved playback positions.
3. Select a channel name to open the player. Use the browser's built-in controls for playback, volume, seeking, and fullscreen.
4. Optionally choose **Import EPG** and select an XMLTV XML file. Current programme titles appear when XMLTV channel IDs match the playlist's `tvg-id` values.

Favorites and playback positions are stored in this browser's local storage. The EPG is loaded for the current page session. Browser codec support, cross-origin settings, and provider authentication can prevent some streams from playing; the app does not bypass those restrictions.

## Build the Windows desktop app

Install Rust, the Microsoft C++ Build Tools, and WebView2. The UI is plain HTML, CSS, and JavaScript and does not require npm. From the repository root:

```sh
cargo run --manifest-path src-tauri/Cargo.toml
```

To build a release binary:

```sh
cargo build --release --manifest-path src-tauri/Cargo.toml
```

The desktop app downloads and manages its `yt-dlp` and FFmpeg tools. Tauri installer bundles are configured for NSIS and MSI in `src-tauri/tauri.conf.json`.

## Configuration

The web server reads these optional environment variables. Defaults are suitable for local development; configure limits for your deployment.

| Variable | Default | Purpose |
| --- | --- | --- |
| `BIND` | `127.0.0.1:8080` | Address and port for the HTTP server. |
| `DATA_DIR` | `data` | Temporary server data directory. |
| `YTDLP_PATH` | `yt-dlp` (or bundled Windows tool) | Path to the yt-dlp executable. |
| `FFMPEG_DIR` | `PATH` (or bundled Windows tools) | Directory containing FFmpeg and FFprobe. |
| `TRUST_PROXY` | `false` | Trust the proxy’s client IP forwarding. Enable only behind a proxy you control. |
| `AUTO_UPDATE` | `false` | Check for yt-dlp updates at startup and daily. |
| `MAX_RUNNING` | `3` | Maximum concurrent server downloads. |
| `MAX_QUEUED` | `30` | Maximum active and queued server jobs. |
| `MAX_ACTIVE_PER_IP` | `2` | Maximum simultaneous jobs per visitor. |
| `MAX_HOURLY_PER_IP` | `20` | Maximum job starts per visitor per hour. |
| `MAX_FILE_MB` | `1024` | Maximum output file size. |
| `MAX_STORAGE_MB` | `20480` | Maximum tracked download storage. |
| `MAX_VIDEO_MINUTES` | `120` | Maximum video duration. |
| `JOB_TIMEOUT_MINUTES` | `30` | Maximum job runtime. |
| `KEEP_MINUTES` | `30` | How long completed files remain available. |
| `DESKTOP_DOWNLOAD_URL` | Project release URL | Target of the website’s Windows app link. |

In the Compose deployment, set `DOMAIN` in `.env`; Compose passes `TRUST_PROXY=true` because only the Caddy service can reach the app container.

## HTTP API

The website uses these endpoints:

| Method and path | Description |
| --- | --- |
| `GET /healthz` | Health check. |
| `POST /api/downloads` | Start a download. JSON body: `{"url":"https://example.com/video","format":"video","quality":"1080"}`. Returns a job ID. |
| `GET /api/downloads/{id}` | Read job status and progress. |
| `GET /api/downloads/{id}/file` | Download a completed file. Supports byte ranges. |
| `DELETE /api/downloads/{id}` | Cancel a job or remove a completed job. |
| `GET /api/providers` | List enabled catalog providers. |
| `GET /api/catalog/search?provider=fourkhdhub&q=term&page=1` | Search a provider catalog. Pages are clamped to 1-100. |
| `GET /api/catalog/details?provider=fourkhdhub&id=provider-item-id` | Read title metadata, seasons, and episodes. |
| `GET /api/catalog/releases?provider=moviebox&id=provider-item-id&season=0&episode=0` | List available direct source qualities for a movie or selected series episode. |
| `POST /api/catalog/source` `{ "source_id": "..." }` | Queue a short-lived provider source through the app download worker. |

On a movie or series details card, choose a language and available quality, then select **Download**. Series require a season and episode selection. The app passes provider supplied request headers to yt-dlp so DASH sources and their media segments can be downloaded, then saves the completed file through the normal download queue.

The server only accepts links from its configured supported-site allowlist. It does not expose a general-purpose URL fetch or stream proxy.
Catalog search and detail requests are limited to 120 per visitor per hour. The API returns catalog metadata only; it does not resolve or proxy provider streams. Use providers only with the access they have authorized for you.

The server pins the MovieBox-TUI Git dependency to commit `bef419948018800e01ae7e09452185247f31ad3e`. This dependency requires Rust 1.90 or newer.

## Project layout

- `core/` — shared Rust download engine.
- `server/` — Axum web server and download API.
- `web/` — browser website, including the local IPTV library.
- `src-tauri/` — Tauri desktop application backend.
- `ui/` — desktop application interface.
- `browser-extension/` — browser extension source.
- `compose.yaml`, `Dockerfile` — website deployment.

## Troubleshooting

- **Compose asks for `DOMAIN`:** add `DOMAIN=your-hostname` to `.env` beside `compose.yaml`.
- **Caddy cannot issue a public certificate:** confirm DNS points to this host and ports 80 and 443 are reachable. Use `DOMAIN=localhost` for local use.
- **Server exits saying yt-dlp or FFmpeg is missing:** install the tools, add them to `PATH`, or set `YTDLP_PATH` and `FFMPEG_DIR`.
- **A stream will not play:** verify the playlist source is authorized and still available; the browser may not support its format or required authentication.
- **A download link is rejected:** only the sites in the server’s `server/src/links.rs` allowlist are accepted.

## License

See the repository’s license files and notices for the applicable project components.
