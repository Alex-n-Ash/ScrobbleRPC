//! Scrobbler backends that report what the user is currently listening to.

mod lastfm;
mod listenbrainz;

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::{Backend, Config};

pub use lastfm::LastFm;
pub use listenbrainz::ListenBrainz;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct TrackData {
    pub name: String,
    pub album: String,
    pub artist: String,
    pub track_url: Option<String>,
    pub artist_url: Option<String>,
    pub album_url: Option<String>,
    pub image_url: Option<String>,
    pub service_name: Option<String>,
}

/// What a backend reports while something is playing.
#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub track: TrackData,
    /// Track length, if the service knows it
    pub duration: Option<Duration>,
    /// Anything that changes when a new scrobble is recorded (e.g. the time of the
    /// latest scrobble). Used to notice a "now playing" that has gone stale.
    pub scrobble_marker: Option<String>,
}

pub trait Scrobbler: Send {
    /// Display name, e.g. "Last.FM"
    fn name(&self) -> &'static str;
    /// Short id used for the Discord art asset names, e.g. "lastfm"
    fn id(&self) -> &'static str;
    /// The currently playing track, or `None` if nothing is playing.
    fn now_playing(&mut self) -> Result<Option<NowPlaying>>;
    fn user_url(&self) -> String;
}

pub fn from_config(cfg: &Config) -> Box<dyn Scrobbler> {
    match cfg.backend {
        Backend::Lastfm => Box::new(LastFm::new(cfg)),
        Backend::Listenbrainz | Backend::ListenbrainzCompatible => Box::new(ListenBrainz::new(cfg)),
    }
}

pub const USER_AGENT: &str = concat!(
    "ScrobbleRPC/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/Alex-n-Ash/ScrobbleRPC )"
);

pub fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()
}

/// A tiny map whose entries expire after a fixed time.
pub struct TtlMap<K, V> {
    ttl: Duration,
    map: HashMap<K, (Instant, V)>,
}

impl<K: Eq + Hash, V: Clone> TtlMap<K, V> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            map: HashMap::new(),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<V> {
        let ttl = self.ttl;
        self.map.retain(|_, (t, _)| t.elapsed() < ttl);
        self.map.get(key).map(|(_, v)| v.clone())
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.map.insert(key, (Instant::now(), value));
    }
}

/// Percent-encodes one URL path segment.
pub fn encode_segment(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
