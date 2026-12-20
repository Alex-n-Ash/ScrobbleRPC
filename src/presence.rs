//! Turns a [`TrackData`] into a Discord activity payload for `SET_ACTIVITY`.

use serde_json::{Map, Value, json};

use crate::config::{Config, MissingArt, StatusDisplay};
use crate::scrobbler::{Scrobbler, TrackData};

/// Last.fm's "no album art" star image
const LASTFM_PLACEHOLDER_IMAGE_HASH: &str = "2a96cbd8b46e442fc41c2b86b821562f";

const ACTIVITY_PLAYING: u8 = 0;
const ACTIVITY_LISTENING: u8 = 2;

const DISPLAY_NAME: u8 = 0;
const DISPLAY_STATE: u8 = 1;
const DISPLAY_DETAILS: u8 = 2;

pub fn build_activity(cfg: &Config, scrobbler: &dyn Scrobbler, track: &TrackData) -> Value {
    let mut activity = Map::new();
    activity.insert(
        "type".into(),
        json!(if cfg.use_listening_status {
            ACTIVITY_LISTENING
        } else {
            ACTIVITY_PLAYING
        }),
    );
    activity.insert(
        "status_display_type".into(),
        json!(match cfg.status_display {
            StatusDisplay::Off => DISPLAY_NAME,
            StatusDisplay::Artist => DISPLAY_STATE,
            StatusDisplay::Track => DISPLAY_DETAILS,
        }),
    );
    put_text(&mut activity, "details", &track.name);
    put_text(&mut activity, "state", &track.artist);

    let mut assets = Map::new();
    let large_image = large_image(cfg, track);
    match &large_image {
        Some(image) => {
            assets.insert("large_image".into(), json!(image));
            if cfg.show_logo {
                assets.insert(
                    "small_image".into(),
                    json!(format!("{}-small", scrobbler.id())),
                );
                assets.insert("small_text".into(), json!(scrobbler.name()));
            }
        }
        None => {
            assets.insert(
                "large_image".into(),
                json!(format!("{}-large", scrobbler.id())),
            );
        }
    }
    put_text(&mut assets, "large_text", &track.album);

    if cfg.clickable_links {
        put_url(&mut activity, "details_url", track.track_url.as_deref());
        put_url(&mut activity, "state_url", track.artist_url.as_deref());
        if !track.album.is_empty() {
            put_url(&mut assets, "large_url", track.album_url.as_deref());
        }
    }
    activity.insert("assets".into(), Value::Object(assets));

    if cfg.share_username {
        let url = scrobbler.user_url();
        if valid_url(&url) {
            activity.insert(
                "buttons".into(),
                json!([{ "label": truncate(&format!("{} Profile", scrobbler.name()), 32), "url": url }]),
            );
        }
    }

    Value::Object(activity)
}

fn large_image(cfg: &Config, track: &TrackData) -> Option<String> {
    if cfg.show_album_cover {
        if let Some(url) = &track.image_url {
            if valid_url(url) && !url.contains(LASTFM_PLACEHOLDER_IMAGE_HASH) {
                return Some(url.clone());
            }
        }
    }
    (cfg.missing_art == MissingArt::Placeholder).then(|| "placeholder".to_owned())
}

/// Discord requires activity strings to be 2–128 characters.
fn put_text(map: &mut Map<String, Value>, key: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let mut text = truncate(text, 128);
    if text.chars().count() < 2 {
        text.push('\u{200B}'); // zero width space
    }
    map.insert(key.into(), json!(text));
}

/// Discord rejects the whole activity if a URL is invalid, so leave out anything questionable.
fn put_url(map: &mut Map<String, Value>, key: &str, url: Option<&str>) {
    if let Some(url) = url.filter(|u| valid_url(u)) {
        map.insert(key.into(), json!(url));
    }
}

fn valid_url(url: &str) -> bool {
    url.len() <= 256 && (url.starts_with("https://") || url.starts_with("http://"))
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrobbler::LastFm;

    fn track() -> TrackData {
        TrackData {
            name: "One More Time".into(),
            artist: "Daft Punk".into(),
            album: "Discovery".into(),
            track_url: Some("https://www.last.fm/music/Daft+Punk/_/One+More+Time".into()),
            artist_url: Some("https://www.last.fm/music/Daft+Punk".into()),
            album_url: Some("https://www.last.fm/music/Daft+Punk/Discovery".into()),
            image_url: Some("https://lastfm.freetls.fastly.net/i/u/174s/abc.jpg".into()),
            service_name: None,
        }
    }

    #[test]
    fn full_activity() {
        let cfg = Config {
            username: "bob".into(),
            share_username: true,
            ..Default::default()
        };
        let a = build_activity(&cfg, &LastFm::new(&cfg), &track());
        assert_eq!(a["details"], "One More Time");
        assert_eq!(a["state"], "Daft Punk");
        assert_eq!(a["type"], 0);
        assert_eq!(a["status_display_type"], 1);
        assert_eq!(
            a["assets"]["large_image"],
            "https://lastfm.freetls.fastly.net/i/u/174s/abc.jpg"
        );
        assert_eq!(a["assets"]["small_image"], "lastfm-small");
        assert_eq!(
            a["assets"]["large_url"],
            "https://www.last.fm/music/Daft+Punk/Discovery"
        );
        assert_eq!(a["buttons"][0]["url"], "https://www.last.fm/user/bob");
    }

    #[test]
    fn missing_art_and_no_links() {
        let cfg = Config {
            clickable_links: false,
            ..Default::default()
        };
        let t = TrackData {
            image_url: None,
            album: "".into(),
            name: "x".into(),
            ..track()
        };
        let a = build_activity(&cfg, &LastFm::new(&cfg), &t);
        assert_eq!(a["assets"]["large_image"], "lastfm-large");
        assert!(a["assets"].get("small_image").is_none());
        assert!(a["assets"].get("large_text").is_none());
        assert!(a.get("details_url").is_none());
        assert_eq!(a["details"].as_str().unwrap().chars().count(), 2);
    }

    #[test]
    fn long_text_is_truncated() {
        let t = TrackData {
            name: "a".repeat(300),
            ..track()
        };
        let cfg = Config::default();
        let a = build_activity(&cfg, &LastFm::new(&cfg), &t);
        assert_eq!(a["details"].as_str().unwrap().chars().count(), 128);
    }
}
