//! Background thread: polls the scrobbler and keeps the Discord presence in sync.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use serde_json::Value;

use crate::config::{self, Config};
use crate::discord::{self, DiscordIpc};
use crate::presence::build_activity;
use crate::scrobbler::{self, NowPlaying, Scrobbler, TrackData};

pub enum Command {
    Reload,
    Refresh,
    SetPaused(bool),
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Settings are missing or invalid
    Setup,
    /// Discord isn't running
    Discord,
    Paused,
    /// Hidden because Spotify is running
    Hidden,
    /// Nothing playing
    Idle,
    Playing,
    Error,
}

/// Everything the tray UI shows. Sent to the UI whenever it changes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub status: State,
    pub message: String,
    pub track: Option<TrackData>,
    pub scrobbler: &'static str,
    pub username: String,
    pub discord_connected: bool,
    pub discord_user: Option<String>,
    pub app_name: Option<String>,
    pub paused: bool,
    pub hide_with_spotify: bool,
    pub poll_interval_secs: u64,
    pub version: &'static str,
}

impl Snapshot {
    /// One line for the tray tooltip and menu.
    pub fn line(&self) -> String {
        match (&self.status, &self.track) {
            (State::Playing, Some(t)) => format!("{} – {}", t.artist, t.name),
            _ => self.message.clone(),
        }
    }
}

pub struct Worker<F: Fn(Snapshot)> {
    cfg: Config,
    cfg_load_error: Option<String>,
    cfg_mtime: Option<SystemTime>,
    scrobbler: Box<dyn Scrobbler>,
    ipc: Option<DiscordIpc>,
    /// The activity Discord currently shows (`None` = cleared)
    sent: Option<Value>,
    paused: bool,
    spotify: SpotifyDetector,
    app_names: HashMap<String, Option<String>>,
    staleness: StaleTracker,
    report: F,
    last: Option<Snapshot>,
}

impl<F: Fn(Snapshot)> Worker<F> {
    pub fn new(report: F) -> Self {
        let cfg = Config::default();
        let scrobbler = scrobbler::from_config(&cfg);
        let mut w = Self {
            cfg,
            cfg_load_error: None,
            cfg_mtime: None,
            scrobbler,
            ipc: None,
            sent: None,
            paused: false,
            spotify: SpotifyDetector::new(),
            app_names: HashMap::new(),
            staleness: StaleTracker::default(),
            report,
            last: None,
        };
        w.reload();
        w
    }

    pub fn run(mut self, rx: Receiver<Command>) {
        loop {
            self.tick();

            let deadline = Instant::now() + Duration::from_secs(self.cfg.poll_interval_secs);
            // Wait for the next poll, waking early for commands or a changed settings file.
            loop {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1));
                if wait.is_zero() {
                    break;
                }
                match rx.recv_timeout(wait) {
                    Ok(Command::Reload) => {
                        self.reload();
                        break;
                    }
                    Ok(Command::Refresh) => break,
                    Ok(Command::SetPaused(p)) => {
                        self.paused = p;
                        break;
                    }
                    Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => {
                        if let Some(ipc) = &mut self.ipc {
                            let _ = ipc.set_activity(None);
                        }
                        return;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if config::modified_time() != self.cfg_mtime {
                            log::info!("Settings file changed, reloading");
                            self.reload();
                            break;
                        }
                    }
                }
            }
        }
    }

    fn reload(&mut self) {
        self.cfg_mtime = config::modified_time();
        match config::load() {
            Ok(cfg) => {
                self.cfg_load_error = None;
                if cfg.discord_app_id != self.cfg.discord_app_id {
                    self.disconnect();
                }
                self.scrobbler = scrobbler::from_config(&cfg);
                self.cfg = cfg;
                log::info!(
                    "Loaded settings: backend {:?}, user {:?}",
                    self.cfg.backend,
                    self.cfg.username
                );
            }
            Err(e) => {
                log::error!("{e:#}");
                self.cfg_load_error = Some(format!("Settings error: {}", short_error(&e)));
            }
        }
    }

    fn tick(&mut self) {
        if let Some(err) = self.cfg_load_error.clone() {
            return self.finish(None, State::Setup, err, None);
        }
        if let Some(problem) = self.cfg.problem() {
            return self.finish(None, State::Setup, problem.to_owned(), None);
        }
        if self.paused {
            return self.finish(None, State::Paused, "Paused".into(), None);
        }

        if self.ipc.is_none() {
            match DiscordIpc::connect(&self.cfg.discord_app_id) {
                Ok(ipc) => {
                    self.ipc = Some(ipc);
                    self.sent = None;
                    let id = self.cfg.discord_app_id.clone();
                    self.app_names
                        .entry(id.clone())
                        .or_insert_with(|| discord::application_name(&id));
                }
                Err(e) => {
                    log::debug!("Discord connect failed: {e:#}");
                    return self.report(State::Discord, "Waiting for Discord…".into(), None);
                }
            }
        }

        if self.cfg.hide_with_spotify && self.spotify.is_running() {
            return self.finish(
                None,
                State::Hidden,
                "Hidden while Spotify is running".into(),
                None,
            );
        }

        let now_playing = self.scrobbler.now_playing();
        let now_playing = match now_playing {
            Ok(Some(np)) => {
                let unchanged_for = self.staleness.observe(&np, Instant::now());
                match stale_limit(np.duration, self.cfg.stale_after_minutes) {
                    Some(limit) if unchanged_for > limit => {
                        let minutes = unchanged_for.as_secs() / 60;
                        log::info!(
                            "Ignoring \"{} – {}\": still \"now playing\" with no new scrobbles after {minutes} min",
                            np.track.artist,
                            np.track.name
                        );
                        return self.finish(
                            None,
                            State::Idle,
                            "Nothing playing (paused or stopped?)".into(),
                            None,
                        );
                    }
                    _ => Ok(Some(np.track)),
                }
            }
            other => {
                self.staleness.reset();
                other.map(|_| None)
            }
        };

        match now_playing {
            Ok(Some(track)) => {
                let activity = build_activity(&self.cfg, self.scrobbler.as_ref(), &track);
                self.finish(
                    Some(activity),
                    State::Playing,
                    "Scrobbling".into(),
                    Some(track),
                )
            }
            Ok(None) => self.finish(None, State::Idle, "Nothing playing".into(), None),
            Err(e) => {
                log::warn!(
                    "Fetching now playing from {} failed: {e:#}",
                    self.scrobbler.name()
                );
                let message = format!("{} error: {}", self.scrobbler.name(), short_error(&e));
                self.finish(None, State::Error, message, None)
            }
        }
    }

    /// Sends the activity to Discord if it changed, then reports the new state.
    fn finish(
        &mut self,
        activity: Option<Value>,
        status: State,
        message: String,
        track: Option<TrackData>,
    ) {
        if let Some(ipc) = &mut self.ipc {
            if activity != self.sent {
                match ipc.set_activity(activity.as_ref()) {
                    Ok(()) => self.sent = activity,
                    Err(e) => {
                        log::warn!("Lost connection to Discord: {e:#}");
                        self.disconnect();
                        return self.report(State::Discord, "Waiting for Discord…".into(), None);
                    }
                }
            }
        }
        self.report(status, message, track);
    }

    fn disconnect(&mut self) {
        self.ipc = None;
        self.sent = None;
    }

    fn report(&mut self, status: State, message: String, track: Option<TrackData>) {
        let snapshot = Snapshot {
            status,
            message,
            track,
            scrobbler: self.scrobbler.name(),
            username: self.cfg.username.clone(),
            discord_connected: self.ipc.is_some(),
            discord_user: self.ipc.as_ref().and_then(|i| i.user.clone()),
            app_name: self
                .app_names
                .get(&self.cfg.discord_app_id)
                .cloned()
                .flatten(),
            paused: self.paused,
            hide_with_spotify: self.cfg.hide_with_spotify,
            poll_interval_secs: self.cfg.poll_interval_secs,
            version: env!("CARGO_PKG_VERSION"),
        };
        if self.last.as_ref() != Some(&snapshot) {
            if self.last.as_ref().map(Snapshot::line) != Some(snapshot.line()) {
                log::info!("Status: {}", snapshot.line());
            }
            (self.report)(snapshot.clone());
            self.last = Some(snapshot);
        }
    }
}

/// Notices a "now playing" track that never goes away. Last.fm and ListenBrainz keep a
/// track marked as playing after the player pauses or stops, sometimes for hours.
#[derive(Default)]
struct StaleTracker {
    /// The track (and latest scrobble) last seen, and since when
    current: Option<(String, Option<String>, Instant)>,
}

impl StaleTracker {
    /// Records what's playing now and returns how long it has been unchanged: same track,
    /// and no new scrobble in the meantime (repeating a song scrobbles it again).
    fn observe(&mut self, np: &NowPlaying, now: Instant) -> Duration {
        let key = format!("{}\0{}\0{}", np.track.artist, np.track.name, np.track.album);
        match &self.current {
            Some((k, marker, since)) if *k == key && *marker == np.scrobble_marker => {
                now.saturating_duration_since(*since)
            }
            _ => {
                self.current = Some((key, np.scrobble_marker.clone(), now));
                Duration::ZERO
            }
        }
    }

    fn reset(&mut self) {
        self.current = None;
    }
}

/// How long a track may stay unchanged before it's treated as stale, or `None` for never.
/// Uses the track's length (plus some slack for buffering and skipping back) when the
/// service knows it, and the configured timeout otherwise.
fn stale_limit(duration: Option<Duration>, stale_after_minutes: u64) -> Option<Duration> {
    if stale_after_minutes == 0 {
        return None;
    }
    Some(match duration {
        Some(d) => d + Duration::from_secs(3 * 60),
        None => Duration::from_secs(stale_after_minutes * 60),
    })
}

/// The innermost cause of an error, on one short line.
pub fn short_error(e: &anyhow::Error) -> String {
    let s = e.root_cause().to_string();
    let s = s.lines().next().unwrap_or_default();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(79).collect::<String>())
    } else {
        s.to_owned()
    }
}

/// Discord can't tell outside programs about the user's other activities, so instead of
/// checking for a Spotify presence (like the plugin does), check for a running Spotify process.
struct SpotifyDetector {
    system: Option<sysinfo::System>,
}

impl SpotifyDetector {
    fn new() -> Self {
        let system = sysinfo::System::new()
            .inspect_err(|e| log::warn!("Can't list processes, Spotify detection disabled: {e}"))
            .ok();
        Self { system }
    }

    fn is_running(&mut self) -> bool {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        let Some(system) = &mut self.system else {
            return false;
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        system.processes().values().any(|p| {
            let name = p.name().to_string_lossy().to_ascii_lowercase();
            name == "spotify.exe" || name == "spotify"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn np(name: &str, marker: Option<&str>) -> NowPlaying {
        NowPlaying {
            track: TrackData {
                name: name.into(),
                artist: "Jonathan Coulton".into(),
                ..Default::default()
            },
            duration: None,
            scrobble_marker: marker.map(str::to_owned),
        }
    }

    #[test]
    fn same_track_without_new_scrobbles_ages() {
        let t0 = Instant::now();
        let mut s = StaleTracker::default();
        assert_eq!(
            s.observe(&np("Still Alive", Some("100")), t0),
            Duration::ZERO
        );
        let later = t0 + Duration::from_secs(4 * 60 * 60);
        assert_eq!(
            s.observe(&np("Still Alive", Some("100")), later),
            Duration::from_secs(4 * 60 * 60)
        );
    }

    #[test]
    fn new_track_or_new_scrobble_resets() {
        let t0 = Instant::now();
        let mut s = StaleTracker::default();
        s.observe(&np("Still Alive", Some("100")), t0);
        let t1 = t0 + Duration::from_secs(600);
        // On repeat: same track, but it was scrobbled again
        assert_eq!(
            s.observe(&np("Still Alive", Some("200")), t1),
            Duration::ZERO
        );
        assert_eq!(
            s.observe(
                &np("Code Monkey", Some("200")),
                t1 + Duration::from_secs(60)
            ),
            Duration::ZERO
        );
        s.reset();
        assert_eq!(
            s.observe(
                &np("Code Monkey", Some("200")),
                t1 + Duration::from_secs(120)
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn limits() {
        assert_eq!(stale_limit(None, 15), Some(Duration::from_secs(15 * 60)));
        assert_eq!(
            stale_limit(Some(Duration::from_secs(200)), 15),
            Some(Duration::from_secs(380))
        );
        assert_eq!(stale_limit(Some(Duration::from_secs(200)), 0), None);
        assert_eq!(stale_limit(None, 0), None);
    }
}
