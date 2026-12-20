use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use super::{NowPlaying, Scrobbler, TrackData, TtlMap, encode_segment, http_agent};
use crate::config::{Backend, Config};

const CACHE_TTL: Duration = Duration::from_secs(15 * 60);

pub struct ListenBrainz {
    agent: ureq::Agent,
    username: String,
    base_url: String,
    api_base_url: String,
    cover_art_cache: TtlMap<String, Option<String>>,
    metadata_cache: TtlMap<String, TrackUrls>,
}

#[derive(Debug, Clone, Default)]
struct TrackUrls {
    image_url: Option<String>,
    track_url: Option<String>,
    album_url: Option<String>,
    artist_url: Option<String>,
    album: Option<String>,
}

impl ListenBrainz {
    pub fn new(cfg: &Config) -> Self {
        let custom = cfg.backend == Backend::ListenbrainzCompatible;
        Self {
            agent: http_agent(),
            username: cfg.username.clone(),
            base_url: if custom {
                cfg.instance_base_url.clone()
            } else {
                "https://listenbrainz.org".into()
            },
            api_base_url: if custom {
                cfg.instance_api_base_url.clone()
            } else {
                "https://api.listenbrainz.org".into()
            },
            cover_art_cache: TtlMap::new(CACHE_TTL),
            metadata_cache: TtlMap::new(CACHE_TTL),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn cover_art_archive(&mut self, id: &str, kind: &str) -> Option<String> {
        if id.is_empty() {
            return None;
        }
        if let Some(cached) = self.cover_art_cache.get(&id.to_owned()) {
            return cached;
        }
        let res: Result<Value> = self
            .agent
            .get(&format!("https://coverartarchive.org/{kind}/{id}"))
            .call()
            .map_err(Into::into)
            .and_then(|r| r.into_json().map_err(Into::into));
        let url = match res {
            Ok(json) => json["images"][0]["thumbnails"]["large"]
                .as_str()
                .map(|u| u.replacen("http://", "https://", 1)),
            Err(e) => {
                log::debug!("No cover art for {kind} {id}: {e}");
                None
            }
        };
        self.cover_art_cache.insert(id.to_owned(), url.clone());
        url
    }

    fn cover_art(
        &mut self,
        release: &str,
        release_group: &str,
        origin_url: Option<&str>,
    ) -> Option<String> {
        self.cover_art_archive(release, "release")
            .or_else(|| self.cover_art_archive(release_group, "release-group"))
            .or_else(|| origin_url.and_then(youtube_thumbnail))
    }

    fn musicbrainz_lookup(&self, query: &str) -> Result<Option<Value>> {
        let json: Value = self
            .agent
            .get("https://musicbrainz.org/ws/2/recording/")
            .query("fmt", "json")
            .query("limit", "1")
            .query("query", query)
            .call()?
            .into_json()?;
        Ok(json["recordings"].get(0).cloned())
    }

    fn urls(&mut self, info: &Value, track: &str, artist: &str, release: &str) -> TrackUrls {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let origin_url = info["origin_url"].as_str();

        // Well tagged music has MusicBrainz IDs which we can use directly.
        if let Some(recording) = info["recording_mbid"].as_str() {
            let release_mbid = s(&info["release_mbid"]);
            let group_mbid = s(&info["release_group_mbid"]);
            return TrackUrls {
                image_url: self.cover_art(&release_mbid, &group_mbid, origin_url),
                track_url: Some(self.url(&format!("/track/{recording}"))),
                album_url: if !release_mbid.is_empty() {
                    Some(self.url(&format!("/release/{release_mbid}")))
                } else if !group_mbid.is_empty() {
                    Some(self.url(&format!("/release-group/{group_mbid}")))
                } else {
                    None
                },
                artist_url: info["artist_mbids"][0]
                    .as_str()
                    .map(|a| self.url(&format!("/artist/{a}"))),
                album: None,
            };
        }

        // Otherwise search MusicBrainz: first by ISRC (if present), then by name.
        let mut name_query = format!(
            "artist:\"{}\" AND recording:\"{}\"",
            lucene_escape(artist),
            lucene_escape(track)
        );
        if !release.is_empty() {
            name_query += &format!(" AND release:\"{}\"", lucene_escape(release));
        }
        let mut queries = Vec::new();
        if let Some(isrc) = info["isrc"].as_str() {
            queries.push(format!("isrc:{}", lucene_escape(isrc)));
        }
        queries.push(name_query);

        for query in &queries {
            if let Some(cached) = self.metadata_cache.get(query) {
                return cached;
            }
            let metadata = match self.musicbrainz_lookup(query) {
                Ok(Some(m)) => m,
                Ok(None) => continue,
                Err(e) => {
                    log::debug!("MusicBrainz lookup failed: {e}");
                    continue;
                }
            };

            let releases = metadata["releases"].as_array().cloned().unwrap_or_default();
            let found = releases
                .iter()
                .find(|r| r["title"] == release)
                .or(releases.first());
            let release_id = found.map(|r| s(&r["id"])).unwrap_or_default();
            let group_id = found
                .map(|r| s(&r["release-group"]["id"]))
                .unwrap_or_default();

            let data = TrackUrls {
                image_url: self.cover_art(&release_id, &group_id, origin_url),
                track_url: metadata["id"]
                    .as_str()
                    .map(|id| self.url(&format!("/track/{id}/"))),
                album_url: if !release_id.is_empty() {
                    Some(self.url(&format!("/release/{release_id}/")))
                } else if !group_id.is_empty() {
                    Some(self.url(&format!("/release-group/{group_id}/")))
                } else {
                    None
                },
                artist_url: metadata["artist-credit"][0]["artist"]["id"]
                    .as_str()
                    .map(|id| self.url(&format!("/artist/{id}/"))),
                album: info["release_name"]
                    .as_str()
                    .or(found.and_then(|r| r["title"].as_str()))
                    .map(str::to_owned),
            };
            self.metadata_cache.insert(query.clone(), data.clone());
            return data;
        }

        let fallback = TrackUrls {
            image_url: origin_url.and_then(youtube_thumbnail),
            ..Default::default()
        };
        self.metadata_cache
            .insert(queries.pop().unwrap(), fallback.clone());
        fallback
    }
}

impl ListenBrainz {
    /// Time of the newest submitted listen, used to notice a stale "playing now".
    fn latest_listen_marker(&self) -> Option<String> {
        let url = format!(
            "{}/1/user/{}/listens",
            self.api_base_url,
            encode_segment(&self.username)
        );
        let json: Value = self
            .agent
            .get(&url)
            .query("count", "1")
            .call()
            .ok()?
            .into_json()
            .ok()?;
        let at = &json["payload"]["listens"][0]["listened_at"];
        at.as_i64().map(|t| t.to_string())
    }
}

/// Track length from a listen's additional_info (`duration_ms`, or `duration` in seconds).
fn listen_duration(info: &Value) -> Option<Duration> {
    let d = info["duration_ms"]
        .as_u64()
        .map(Duration::from_millis)
        .or_else(|| info["duration"].as_u64().map(Duration::from_secs))?;
    (!d.is_zero()).then_some(d)
}

impl Scrobbler for ListenBrainz {
    fn name(&self) -> &'static str {
        "ListenBrainz"
    }

    fn id(&self) -> &'static str {
        "listenbrainz"
    }

    fn now_playing(&mut self) -> Result<Option<NowPlaying>> {
        let url = format!(
            "{}/1/user/{}/playing-now",
            self.api_base_url,
            encode_segment(&self.username)
        );
        let json: Value = self
            .agent
            .get(&url)
            .call()
            .context("querying ListenBrainz")?
            .into_json()?;

        let listen = &json["payload"]["listens"][0];
        let meta = &listen["track_metadata"];
        if listen["playing_now"] != true || meta.is_null() {
            return Ok(None);
        }

        let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let (track, artist, release) = (
            s(&meta["track_name"]),
            s(&meta["artist_name"]),
            s(&meta["release_name"]),
        );
        let info = &meta["additional_info"];
        let urls = self.urls(info, &track, &artist, &release);

        let album = if !release.is_empty() {
            release
        } else {
            urls.album.unwrap_or_else(|| "Unknown".into())
        };
        let track = TrackData {
            name: if track.is_empty() {
                "Unknown".into()
            } else {
                track
            },
            artist,
            album,
            service_name: info["music_service_name"]
                .as_str()
                .or(info["submission_client"].as_str())
                .map(str::to_owned),
            track_url: urls.track_url,
            artist_url: urls.artist_url,
            album_url: urls.album_url,
            image_url: urls.image_url,
        };
        Ok(Some(NowPlaying {
            track,
            duration: listen_duration(info),
            scrobble_marker: self.latest_listen_marker(),
        }))
    }

    fn user_url(&self) -> String {
        self.url(&format!("/user/{}", encode_segment(&self.username)))
    }
}

/// Escapes Lucene query syntax characters for the MusicBrainz search API.
fn lucene_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if r#"+-&|!(){}[]^"~*?:\/"#.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Thumbnail for a YouTube video URL, used when a track has no cover art.
fn youtube_thumbnail(origin: &str) -> Option<String> {
    let with_scheme = if origin.contains("://") {
        origin.to_owned()
    } else {
        format!("https://{}", origin.trim_start_matches("//"))
    };
    let u = url::Url::parse(&with_scheme).ok()?;
    let host = u
        .host_str()?
        .trim_start_matches("www.")
        .trim_start_matches("m.");
    let mut segs = u.path_segments()?.filter(|s| !s.is_empty());

    let id = match host {
        "youtu.be" => segs.next()?.to_owned(),
        "youtube.com" | "music.youtube.com" | "youtube-nocookie.com" => match segs.next()? {
            "watch" => u.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            "embed" | "live" | "v" | "shorts" => segs.next()?.to_owned(),
            _ => return None,
        },
        _ => return None,
    };
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some(format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube() {
        let t = |u| youtube_thumbnail(u);
        assert_eq!(
            t("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg")
        );
        assert_eq!(
            t("https://youtu.be/dQw4w9WgXcQ?t=1").as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg")
        );
        assert_eq!(
            t("music.youtube.com/watch?v=abc_-1").as_deref(),
            Some("https://i.ytimg.com/vi/abc_-1/maxresdefault.jpg")
        );
        assert!(t("https://open.spotify.com/track/123").is_none());
    }

    #[test]
    fn listen_durations() {
        assert_eq!(
            listen_duration(&serde_json::json!({"duration_ms": 215000})),
            Some(Duration::from_secs(215))
        );
        assert_eq!(
            listen_duration(&serde_json::json!({"duration": 215})),
            Some(Duration::from_secs(215))
        );
        assert_eq!(
            listen_duration(&serde_json::json!({"duration_ms": 0})),
            None
        );
        assert_eq!(listen_duration(&Value::Null), None);
    }

    #[test]
    fn escapes_lucene() {
        assert_eq!(lucene_escape(r#"AC/DC "Live!""#), r#"AC\/DC \"Live\!\""#);
    }
}
