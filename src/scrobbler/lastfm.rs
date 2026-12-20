use anyhow::{Context, Result, anyhow, bail};
use scraper::{Html, Selector};
use serde_json::Value;

use std::time::Duration;

use super::{NowPlaying, Scrobbler, TrackData, TtlMap, encode_segment, http_agent};
use crate::config::Config;

/// Last.fm error code: the user has their recent listening set to private
const ERROR_LOGIN_REQUIRED: i64 = 17;

pub struct LastFm {
    agent: ureq::Agent,
    username: String,
    api_key: String,
    /// Set once the API key turns out to be rate limited or invalid, after which we scrape instead.
    api_key_unusable: bool,
    /// Track lengths from track.getInfo, keyed by "artist\0track"
    durations: TtlMap<String, Option<Duration>>,
}

impl LastFm {
    pub fn new(cfg: &Config) -> Self {
        Self {
            agent: http_agent(),
            username: cfg.username.clone(),
            api_key: cfg.lastfm_api_key.clone(),
            api_key_unusable: false,
            durations: TtlMap::new(Duration::from_secs(6 * 60 * 60)),
        }
    }

    fn fetch_from_api(&mut self) -> Result<Option<Option<NowPlaying>>> {
        let res = self
            .agent
            .get("https://ws.audioscrobbler.com/2.0/")
            .query("method", "user.getrecenttracks")
            .query("api_key", &self.api_key)
            .query("user", &self.username)
            .query("limit", "1")
            .query("format", "json")
            .call();

        let json: Value = match res {
            Ok(res) => res.into_json()?,
            Err(ureq::Error::Status(429, _)) => return Ok(None),
            Err(ureq::Error::Status(403, res)) => {
                let json: Value = res.into_json().unwrap_or_default();
                if json["error"].as_i64() != Some(ERROR_LOGIN_REQUIRED) {
                    return Ok(None); // bad key
                }
                json
            }
            Err(e) => return Err(e.into()),
        };
        let mut now = parse_api_response(&json)?;
        if let Some(np) = &mut now {
            np.duration = self.duration(&np.track);
        }
        Ok(Some(now))
    }

    /// Track length from track.getInfo. Last.fm often doesn't know it (reports 0).
    fn duration(&mut self, track: &TrackData) -> Option<Duration> {
        let key = format!("{}\0{}", track.artist, track.name);
        if let Some(cached) = self.durations.get(&key) {
            return cached;
        }
        let json: Option<Value> = self
            .agent
            .get("https://ws.audioscrobbler.com/2.0/")
            .query("method", "track.getInfo")
            .query("api_key", &self.api_key)
            .query("artist", &track.artist)
            .query("track", &track.name)
            .query("autocorrect", "0")
            .query("format", "json")
            .call()
            .ok()
            .and_then(|r| r.into_json().ok());
        let duration = json.and_then(|j| parse_duration_ms(&j["track"]["duration"]));
        self.durations.insert(key, duration);
        duration
    }

    fn scrape(&self) -> Result<Option<NowPlaying>> {
        if !is_valid_username(&self.username) {
            bail!("Invalid Last.fm username");
        }
        let url = format!(
            "https://www.last.fm/user/{}/partial/recenttracks",
            encode_segment(&self.username)
        );

        // Last.fm's anti-spam serves an error page (with HTTP status 600) about half the time.
        // Sending these browser cookies (even without a logged in session) avoids it.
        let html = self
            .agent
            .get(&url)
            .set("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8")
            .set("accept-language", "en-US,en;q=0.9")
            .set("cache-control", "no-cache")
            .set("pragma", "no-cache")
            .set("upgrade-insecure-requests", "1")
            .set("user-agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36")
            .set("sec-ch-ua", r#""Chromium";v="158", "Not.A/Brand";v="24", "Google Chrome";v="158""#)
            .set("sec-ch-ua-mobile", "?0")
            .set("sec-ch-ua-platform", r#""Windows""#)
            .set("sec-fetch-dest", "document")
            .set("sec-fetch-mode", "navigate")
            .set("sec-fetch-site", "none")
            .set("sec-fetch-user", "?1")
            .set("cookie", "lfmjs=1; X-UA-Device-Type=desktop; X-UA-Country-Code=US; lpfrmo=0; lfmanon=0; not_first_visit=1")
            .call()
            .context("fetching Last.fm recent tracks page")?
            .into_string()?;

        parse_recent_tracks_html(&html)
    }
}

impl Scrobbler for LastFm {
    fn name(&self) -> &'static str {
        "Last.FM"
    }

    fn id(&self) -> &'static str {
        "lastfm"
    }

    fn now_playing(&mut self) -> Result<Option<NowPlaying>> {
        if !self.api_key.is_empty() && !self.api_key_unusable {
            match self.fetch_from_api()? {
                Some(track) => return Ok(track),
                None => {
                    log::warn!("Last.fm API key is unusable, falling back to scraping");
                    self.api_key_unusable = true;
                }
            }
        }
        self.scrape()
    }

    fn user_url(&self) -> String {
        format!(
            "https://www.last.fm/user/{}",
            encode_segment(&self.username)
        )
    }
}

fn is_valid_username(name: &str) -> bool {
    (2..=15).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn music_url(path: &[&str]) -> String {
    let segs: Vec<String> = path.iter().map(|s| encode_segment(s)).collect();
    format!("https://www.last.fm/music/{}", segs.join("/"))
}

/// A duration in milliseconds, given as a number or a string; 0 means unknown.
fn parse_duration_ms(v: &Value) -> Option<Duration> {
    let ms = v.as_u64().or_else(|| v.as_str()?.parse().ok())?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn parse_api_response(json: &Value) -> Result<Option<NowPlaying>> {
    if let Some(code) = json.get("error") {
        bail!("Last.fm API error {code}: {}", json["message"]);
    }
    let tracks = &json["recenttracks"]["track"];
    // a single track may come as an object instead of an array
    let track = if tracks.is_array() {
        &tracks[0]
    } else {
        tracks
    };

    if track["@attr"]["nowplaying"] != "true" {
        return Ok(None);
    }
    // The newest real scrobble (the now playing entry has no date)
    let scrobble_marker = tracks
        .as_array()
        .and_then(|ts| ts.iter().find_map(|t| t["date"]["uts"].as_str()))
        .map(str::to_owned);

    let text = |v: &Value| v["#text"].as_str().unwrap_or_default().to_owned();
    let name = track["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown")
        .to_owned();
    let artist = text(&track["artist"]);
    let album = text(&track["album"]);
    let image_url = track["image"]
        .as_array()
        .and_then(|imgs| imgs.iter().find(|i| i["size"] == "large"))
        .map(text)
        .filter(|s| !s.is_empty());

    let track = TrackData {
        track_url: track["url"].as_str().map(str::to_owned),
        artist_url: (!artist.is_empty()).then(|| music_url(&[&artist])),
        album_url: (!album.is_empty()).then(|| music_url(&[&artist, &album])),
        artist: if artist.is_empty() {
            "Unknown".to_owned()
        } else {
            artist
        },
        name,
        album,
        image_url,
        service_name: None,
    };
    Ok(Some(NowPlaying {
        track,
        duration: None,
        scrobble_marker,
    }))
}

fn parse_recent_tracks_html(html: &str) -> Result<Option<NowPlaying>> {
    let sel = |s: &str| Selector::parse(s).unwrap();
    let doc = Html::parse_fragment(html);

    let chartlist = doc.select(&sel(".chartlist")).next().ok_or_else(|| {
        anyhow!("didn't find the chartlist on the Last.fm page (profile private or rate limited?)")
    })?;
    let Some(current) = chartlist
        .select(&sel(".chartlist-row--now-scrobbling"))
        .next()
    else {
        return Ok(None);
    };

    let absolute = |href: Option<&str>| {
        href.and_then(|h| url::Url::parse("https://www.last.fm").ok()?.join(h).ok())
            .map(|u| u.to_string())
    };

    let cover = current.select(&sel(".cover-art")).next();
    let img = current.select(&sel(".cover-art img")).next();
    let artist = current.select(&sel(".chartlist-artist a")).next();
    let name = current.select(&sel(".chartlist-name a")).next();

    let attr = |el: Option<scraper::ElementRef>, a: &str| {
        el.and_then(|e| e.attr(a)).unwrap_or_default().to_owned()
    };

    // Last.fm image sizes: 34s, 64s, 174s, 300x300. Larger ones may make Discord time out.
    let image_url = img.and_then(|i| i.attr("src")).and_then(|src| {
        let mut u = url::Url::parse(src).ok()?;
        let file = u.path_segments()?.next_back()?.to_owned();
        if !file.is_empty() {
            u.set_path(&format!("/i/u/174s/{file}"));
        }
        Some(u.to_string())
    });

    // The newest scrobble's absolute time, e.g. "Sunday 20 Dec 2026, 1:03am". Only used to
    // notice that a new scrobble happened, so the format doesn't matter.
    let scrobble_marker = chartlist
        .select(&sel(
            ".chartlist-row:not(.chartlist-row--now-scrobbling) .chartlist-timestamp [title]",
        ))
        .next()
        .and_then(|e| e.attr("title"))
        .map(str::to_owned);

    let track = TrackData {
        name: attr(name, "title"),
        album: attr(img, "alt"),
        artist: attr(artist, "title"),
        track_url: absolute(name.and_then(|e| e.attr("href"))),
        album_url: absolute(cover.and_then(|e| e.attr("href"))),
        artist_url: absolute(artist.and_then(|e| e.attr("href"))),
        image_url,
        service_name: None,
    };
    Ok(Some(NowPlaying {
        track,
        duration: None,
        scrobble_marker,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_now_playing_html() {
        let html = r#"
        <section><table class="chartlist"><tbody>
          <tr class="chartlist-row chartlist-row--now-scrobbling">
            <td class="chartlist-image">
              <a href="/music/Daft+Punk/Discovery" class="cover-art">
                <img src="https://lastfm.freetls.fastly.net/i/u/64s/abc123.jpg" alt="Discovery">
              </a>
            </td>
            <td class="chartlist-name"><a href="/music/Daft+Punk/_/One+More+Time" title="One More Time">One More Time</a></td>
            <td class="chartlist-artist"><a href="/music/Daft+Punk" title="Daft Punk">Daft Punk</a></td>
          </tr>
          <tr class="chartlist-row">
            <td class="chartlist-name"><a href="/music/Daft+Punk/_/Aerodynamic" title="Aerodynamic">Aerodynamic</a></td>
            <td class="chartlist-timestamp"><span title="Sunday 20 Dec 2026, 1:03am">5 minutes ago</span></td>
          </tr>
        </tbody></table></section>"#;

        let np = parse_recent_tracks_html(html).unwrap().unwrap();
        assert_eq!(
            np.scrobble_marker.as_deref(),
            Some("Sunday 20 Dec 2026, 1:03am")
        );
        let t = np.track;
        assert_eq!(t.name, "One More Time");
        assert_eq!(t.artist, "Daft Punk");
        assert_eq!(t.album, "Discovery");
        assert_eq!(
            t.track_url.as_deref(),
            Some("https://www.last.fm/music/Daft+Punk/_/One+More+Time")
        );
        assert_eq!(
            t.album_url.as_deref(),
            Some("https://www.last.fm/music/Daft+Punk/Discovery")
        );
        assert_eq!(
            t.image_url.as_deref(),
            Some("https://lastfm.freetls.fastly.net/i/u/174s/abc123.jpg")
        );
    }

    #[test]
    fn html_without_now_playing() {
        let html = r#"<table class="chartlist"><tr class="chartlist-row"></tr></table>"#;
        assert!(parse_recent_tracks_html(html).unwrap().is_none());
        assert!(parse_recent_tracks_html("<p>error</p>").is_err());
    }

    #[test]
    fn parses_api_response() {
        let json: Value = serde_json::from_str(
            r##"{"recenttracks":{"track":[{
            "artist":{"#text":"AC/DC"},"name":"Thunderstruck","album":{"#text":"The Razors Edge"},
            "url":"https://www.last.fm/music/AC%2FDC/_/Thunderstruck",
            "image":[{"size":"small","#text":"s.png"},{"size":"large","#text":"l.png"}],
            "@attr":{"nowplaying":"true"}},
            {"artist":{"#text":"AC/DC"},"name":"Hells Bells","date":{"uts":"1766192580"}}]}}"##,
        )
        .unwrap();
        let np = parse_api_response(&json).unwrap().unwrap();
        assert_eq!(np.scrobble_marker.as_deref(), Some("1766192580"));
        let t = np.track;
        assert_eq!(
            t.artist_url.as_deref(),
            Some("https://www.last.fm/music/AC%2FDC")
        );
        assert_eq!(
            t.album_url.as_deref(),
            Some("https://www.last.fm/music/AC%2FDC/The%20Razors%20Edge")
        );
        assert_eq!(t.image_url.as_deref(), Some("l.png"));

        let json: Value =
            serde_json::from_str(r#"{"recenttracks":{"track":{"name":"x"}}}"#).unwrap();
        assert!(parse_api_response(&json).unwrap().is_none());
    }

    #[test]
    fn durations() {
        assert_eq!(
            parse_duration_ms(&serde_json::json!("215000")),
            Some(Duration::from_secs(215))
        );
        assert_eq!(
            parse_duration_ms(&serde_json::json!(215000)),
            Some(Duration::from_secs(215))
        );
        assert_eq!(parse_duration_ms(&serde_json::json!("0")), None);
        assert_eq!(parse_duration_ms(&Value::Null), None);
    }

    #[test]
    fn usernames() {
        assert!(is_valid_username("some_user-1"));
        assert!(!is_valid_username("a"));
        assert!(!is_valid_username("../etc"));
    }
}
