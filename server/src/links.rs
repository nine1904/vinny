//! Decides which links the site accepts. A public server must never fetch an address
//! just because a visitor typed it, so only the supported sites get through.

use url::Url;

const SITES: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "tiktok.com",
    "instagram.com",
    "facebook.com",
    "fb.watch",
    "x.com",
    "twitter.com",
];

/// The only yt-dlp extractors the site may use: single posts from the sites above.
/// Leaving out the generic one is a second barrier against fetching arbitrary pages,
/// and leaving out channels and playlists stops one link from queueing hundreds of videos.
pub const EXTRACTORS: &str = "youtube,youtube:clip,tiktok,vm\\.tiktok,instagram,instagramios,\
facebook,facebook:reel,twitter,twitter:amplify,twitter:card";

fn on_site(host: &str, site: &str) -> bool {
    host == site || host.strip_suffix(site).is_some_and(|rest| rest.ends_with('.'))
}

/// Check a visitor's link and return the cleaned-up version to download.
pub fn check(input: &str) -> Result<String, &'static str> {
    const NOT_A_LINK: &str = "That doesn't look like a link. It should start with https://";
    let input = input.trim();
    if input.is_empty() {
        return Err("Paste a video link first.");
    }
    if input.len() > 2000 || input.contains(char::is_whitespace) {
        return Err(NOT_A_LINK);
    }
    let mut url = Url::parse(input).map_err(|_| NOT_A_LINK)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(NOT_A_LINK);
    }
    let host = url.host_str().unwrap_or("").to_string();
    if !SITES.iter().any(|s| on_site(&host, s))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Only YouTube, TikTok, Instagram, Facebook and X links are supported.");
    }
    let _ = url.set_scheme("https");

    // A video opened from a playlist: keep the video, drop the playlist.
    if (on_site(&host, "youtube.com") || on_site(&host, "youtu.be")) && url.query().is_some() {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !matches!(k.as_ref(), "list" | "index" | "start_radio" | "pp"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        url.set_query(None);
        if !kept.is_empty() {
            url.query_pairs_mut().extend_pairs(kept);
        }
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_sites() {
        for ok in [
            "https://www.youtube.com/watch?v=abc",
            "https://youtu.be/abc",
            "https://vm.tiktok.com/xyz/",
            "https://www.instagram.com/reel/abc/",
            "https://m.facebook.com/watch/?v=1",
            "https://x.com/a/status/1",
            "HTTPS://X.COM/a/status/1",
        ] {
            assert!(check(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "",
            "youtube.com/watch?v=1",
            "http://localhost/",
            "http://127.0.0.1:8080/",
            "http://169.254.169.254/latest/meta-data/",
            "file:///etc/passwd",
            "https://evil.com/?u=youtube.com",
            "https://notyoutube.com/watch?v=1",
            "https://youtube.com.evil.com/",
            "https://youtube.com@evil.com/",
            "https://youtube.com:22/",
            "https://x.com/a --exec calc",
            "--exec=calc",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn drops_playlist_from_youtube_links() {
        assert_eq!(
            check("http://www.youtube.com/watch?v=abc&list=PL1&index=2&t=5").unwrap(),
            "https://www.youtube.com/watch?v=abc&t=5"
        );
        assert_eq!(check("https://youtu.be/abc?list=PL1").unwrap(), "https://youtu.be/abc");
    }
}
