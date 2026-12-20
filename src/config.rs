//! User settings, stored as TOML in the platform config directory
//! (`%APPDATA%\ScrobbleRPC\config.toml` on Windows).

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Discord application used by the original MusicRichPresence plugin. It has the
/// `lastfm-small`, `lastfm-large`, `listenbrainz-small`, `listenbrainz-large` and
/// `placeholder` art assets uploaded.
pub const DEFAULT_DISCORD_APP_ID: &str = "1108588077900898414";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    Lastfm,
    Listenbrainz,
    ListenbrainzCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusDisplay {
    /// Show the application name ("Listening to <app name>")
    Off,
    Artist,
    Track,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MissingArt {
    Logo,
    Placeholder,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub backend: Backend,
    pub username: String,
    pub lastfm_api_key: String,
    pub instance_base_url: String,
    pub instance_api_base_url: String,
    pub share_username: bool,
    pub clickable_links: bool,
    pub hide_with_spotify: bool,
    pub status_display: StatusDisplay,
    pub use_listening_status: bool,
    pub missing_art: MissingArt,
    pub show_logo: bool,
    pub show_album_cover: bool,
    pub discord_app_id: String,
    pub poll_interval_secs: u64,
    /// Ignore a "now playing" track that hasn't changed and had no new scrobbles for this
    /// long, when the service doesn't know the track's length. 0 = never.
    pub stale_after_minutes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            backend: Backend::Lastfm,
            username: String::new(),
            lastfm_api_key: String::new(),
            instance_base_url: String::new(),
            instance_api_base_url: String::new(),
            share_username: false,
            clickable_links: true,
            hide_with_spotify: true,
            status_display: StatusDisplay::Artist,
            use_listening_status: false,
            missing_art: MissingArt::Logo,
            show_logo: true,
            show_album_cover: true,
            discord_app_id: DEFAULT_DISCORD_APP_ID.to_owned(),
            poll_interval_secs: 16,
            stale_after_minutes: 15,
        }
    }
}

const TEMPLATE: &str = r#"# ScrobbleRPC settings
# Save this file and the app picks the changes up automatically
# (or use "Reload settings" in the tray menu).

# Scrobbler backend: "lastfm", "listenbrainz" or "listenbrainz-compatible" (self-hosted)
backend = "lastfm"

# Your Last.fm / ListenBrainz username (required)
username = ""

# Last.fm API key (optional). Without one, ScrobbleRPC scrapes your public Last.fm
# profile instead, which is less reliable. Get a key at https://www.last.fm/api/account/create
# (set Application name and description to anything and leave the rest blank).
lastfm_api_key = ""

# Only for backend = "listenbrainz-compatible"
instance_base_url = ""        # e.g. "https://example.org"
instance_api_base_url = ""    # e.g. "https://api.example.org"

# Add a button linking to your scrobbler profile
share_username = false

# Make track, artist and album names clickable links
clickable_links = true

# Hide the presence while Spotify is running (Spotify shows its own)
hide_with_spotify = true

# What to show in the member list: "off" (app name), "artist" or "track"
status_display = "artist"

# Show "Listening to" instead of "Playing"
use_listening_status = false

# When album art is missing: "logo" (large scrobbler logo) or "placeholder"
missing_art = "logo"

# Show the scrobbler logo next to the album cover
show_logo = true

# Show album cover. Disable to always show a placeholder
show_album_cover = true

# Discord application ID. Its name is what Discord shows as "Playing <name>".
# To use your own name, create an application at https://discord.com/developers/applications
# and upload art assets named lastfm-small, lastfm-large, listenbrainz-small,
# listenbrainz-large and placeholder.
discord_app_id = "1108588077900898414"

# How often to check for the current track, in seconds (minimum 5)
poll_interval_secs = 16

# Last.fm and ListenBrainz can keep showing a track as "now playing" long after you pause
# or stop. ScrobbleRPC hides it once it has run past its length (when known), or after
# this many minutes with no new scrobbles. 0 = never hide.
stale_after_minutes = 15
"#;

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ScrobbleRPC")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn log_path() -> PathBuf {
    config_dir().join("scrobblerpc.log")
}

/// Writes the commented default config if none exists. Returns true if it was created.
pub fn ensure_exists() -> Result<bool> {
    let path = config_path();
    if path.exists() {
        return Ok(false);
    }
    fs::create_dir_all(config_dir()).context("creating config directory")?;
    fs::write(&path, TEMPLATE).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

pub fn load() -> Result<Config> {
    let path = config_path();
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: Config =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    cfg.username = cfg.username.trim().to_owned();
    cfg.lastfm_api_key = cfg.lastfm_api_key.trim().to_owned();
    cfg.instance_base_url = cfg
        .instance_base_url
        .trim()
        .trim_end_matches('/')
        .to_owned();
    cfg.instance_api_base_url = cfg
        .instance_api_base_url
        .trim()
        .trim_end_matches('/')
        .to_owned();
    cfg.poll_interval_secs = cfg.poll_interval_secs.max(5);
    if cfg.discord_app_id.trim().is_empty() {
        cfg.discord_app_id = DEFAULT_DISCORD_APP_ID.to_owned();
    }
    Ok(cfg)
}

/// Saves settings chosen in the settings window. Comments in a hand-edited file are not kept.
pub fn save(cfg: &Config) -> Result<()> {
    fs::create_dir_all(config_dir()).context("creating config directory")?;
    let body = toml::to_string(cfg).context("serializing settings")?;
    let text = format!(
        "# ScrobbleRPC settings. Edit them from the tray icon's Settings window,\n\
         # or here (changes are picked up automatically).\n\
         # backend: lastfm | listenbrainz | listenbrainz-compatible\n\
         # status_display: off | artist | track    missing_art: logo | placeholder\n\n{body}"
    );
    // Write to a temporary file first so a crash can't leave a half written config.
    let path = config_path();
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

pub fn modified_time() -> Option<SystemTime> {
    fs::metadata(config_path()).and_then(|m| m.modified()).ok()
}

impl Config {
    /// Returns a human readable reason if the config can't be used yet.
    pub fn problem(&self) -> Option<&'static str> {
        if self.username.is_empty() {
            return Some("Set your username in the settings");
        }
        if self.backend == Backend::ListenbrainzCompatible
            && (self.instance_base_url.is_empty() || self.instance_api_base_url.is_empty())
        {
            return Some("Set both instance URLs for your ListenBrainz instance");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_to_defaults() {
        let cfg: Config = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn saved_config_round_trips() {
        let cfg = Config {
            username: "bob".into(),
            backend: Backend::ListenbrainzCompatible,
            ..Default::default()
        };
        let text = toml::to_string(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), cfg);
    }

    #[test]
    fn parses_settings_window_json() {
        // Exactly what ui/settings.html sends when saving
        let json = r#"{"backend":"listenbrainz-compatible","username":"mocha_listener","lastfm_api_key":"",
            "instance_base_url":"https://lb.example.org","instance_api_base_url":"https://api.lb.example.org",
            "share_username":true,"clickable_links":true,"hide_with_spotify":true,"status_display":"artist",
            "use_listening_status":false,"missing_art":"logo","show_logo":true,"show_album_cover":true,
            "discord_app_id":"1108588077900898414","poll_interval_secs":16,"stale_after_minutes":15}"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.backend, Backend::ListenbrainzCompatible);
        assert_eq!(cfg.status_display, StatusDisplay::Artist);
        assert!(cfg.problem().is_none());
    }

    #[test]
    fn partial_config_uses_defaults() {
        let cfg: Config = toml::from_str("username = \"bob\"\nbackend = \"listenbrainz\"").unwrap();
        assert_eq!(cfg.backend, Backend::Listenbrainz);
        assert!(cfg.clickable_links);
    }
}
