//! Background thread: polls the scrobbler and keeps the Discord presence in sync.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use serde_json::Value;

use crate::config::{self, Config};
use crate::discord::{self, DiscordIpc};
use crate::presence::build_activity;
use crate::scrobbler::{self, Scrobbler, TrackData};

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

        match self.scrobbler.now_playing() {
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
