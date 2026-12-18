# Website image. Build from the project root: docker compose up -d --build

FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY core core
COPY server server
COPY ui/style.css ui/style.css
COPY web web
RUN cargo build --release --locked --manifest-path server/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl ffmpeg \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 app \
 && install -d -o app -g app /data /opt/yt-dlp
# yt-dlp needs a JavaScript runtime for YouTube.
COPY --from=denoland/deno:bin /deno /usr/local/bin/deno
USER app
# Owned by "app" so the daily update can replace it.
RUN case "$(uname -m)" in aarch64) f=yt-dlp_linux_aarch64 ;; *) f=yt-dlp_linux ;; esac \
 && cd /tmp \
 && curl -fsSLO "https://github.com/yt-dlp/yt-dlp/releases/latest/download/$f" \
 && curl -fsSLO "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS" \
 && grep " $f\$" SHA2-256SUMS | sha256sum -c - \
 && install -m 755 "$f" /opt/yt-dlp/yt-dlp \
 && rm -f "$f" SHA2-256SUMS
COPY --from=build /src/server/target/release/vinny-server /usr/local/bin/vinny-server
ENV BIND=0.0.0.0:8080 DATA_DIR=/data YTDLP_PATH=/opt/yt-dlp/yt-dlp AUTO_UPDATE=true HOME=/tmp
VOLUME /data
EXPOSE 8080
HEALTHCHECK --start-period=60s --start-interval=2s CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1
CMD ["vinny-server"]
