//! Background thread: polls the scrobbler and keeps the Discord presence in sync.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::config::{self, Config};
use crate::discord::DiscordIpc;
use crate::presence::build_activity;
use crate::scrobbler::{self, Scrobbler};

pub enum Command {
    Reload,
    SetPaused(bool),
    Quit,
}

/// What the tray shows about the current state.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub line: String,
    pub tooltip: String,
}

impl Status {
    fn new(line: impl Into<String>) -> Self {
        let line = line.into();
        Self { tooltip: format!("ScrobbleRPC\n{line}"), line }
    }
}

pub struct Worker<F: Fn(Status)> {
    cfg: Config,
    cfg_load_error: Option<String>,
    cfg_mtime: Option<SystemTime>,
    scrobbler: Box<dyn Scrobbler>,
    ipc: Option<DiscordIpc>,
    /// The activity Discord currently shows (`None` = cleared)
    sent: Option<Value>,
    paused: bool,
    spotify: SpotifyDetector,
    report: F,
    last_status: Option<Status>,
}

impl<F: Fn(Status)> Worker<F> {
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
            report,
            last_status: None,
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
                let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(1));
                if wait.is_zero() {
                    break;
                }
                match rx.recv_timeout(wait) {
                    Ok(Command::Reload) => {
                        self.reload();
                        break;
                    }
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
                log::info!("Loaded settings: backend {:?}, user {:?}", self.cfg.backend, self.cfg.username);
            }
            Err(e) => {
                log::error!("{e:#}");
                self.cfg_load_error = Some(format!("Settings error: {}", root_cause(&e)));
            }
        }
    }

    fn tick(&mut self) {
        if let Some(err) = self.cfg_load_error.clone() {
            return self.finish(None, Status::new(err));
        }
        if let Some(problem) = self.cfg.problem() {
            return self.finish(None, Status::new(problem));
        }
        if self.paused {
            return self.finish(None, Status::new("Paused"));
        }

        if self.ipc.is_none() {
            match DiscordIpc::connect(&self.cfg.discord_app_id) {
                Ok(ipc) => {
                    self.ipc = Some(ipc);
                    self.sent = None;
                }
                Err(e) => {
                    log::debug!("Discord connect failed: {e:#}");
                    return self.report(Status::new("Waiting for Discord…"));
                }
            }
        }

        if self.cfg.hide_with_spotify && self.spotify.is_running() {
            return self.finish(None, Status::new("Hidden while Spotify is running"));
        }

        match self.scrobbler.now_playing() {
            Ok(Some(track)) => {
                let activity = build_activity(&self.cfg, self.scrobbler.as_ref(), &track);
                let line = format!("{} – {}", track.artist, track.name);
                self.finish(Some(activity), Status::new(line))
            }
            Ok(None) => self.finish(None, Status::new("Nothing playing")),
            Err(e) => {
                log::warn!("Fetching now playing from {} failed: {e:#}", self.scrobbler.name());
                self.finish(None, Status::new(format!("{} error: {}", self.scrobbler.name(), root_cause(&e))))
            }
        }
    }

    /// Sends the activity to Discord if it changed, then reports the status.
    fn finish(&mut self, activity: Option<Value>, status: Status) {
        if let Some(ipc) = &mut self.ipc {
            if activity != self.sent {
                match ipc.set_activity(activity.as_ref()) {
                    Ok(()) => self.sent = activity,
                    Err(e) => {
                        log::warn!("Lost connection to Discord: {e:#}");
                        self.disconnect();
                        return self.report(Status::new("Waiting for Discord…"));
                    }
                }
            }
        }
        self.report(status);
    }

    fn disconnect(&mut self) {
        self.ipc = None;
        self.sent = None;
    }

    fn report(&mut self, status: Status) {
        if self.last_status.as_ref() != Some(&status) {
            log::info!("Status: {}", status.line);
            (self.report)(status.clone());
            self.last_status = Some(status);
        }
    }
}

fn root_cause(e: &anyhow::Error) -> String {
    let s = e.root_cause().to_string();
    let s = s.lines().next().unwrap_or_default();
    if s.chars().count() > 80 { format!("{}…", s.chars().take(79).collect::<String>()) } else { s.to_owned() }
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
        let Some(system) = &mut self.system else { return false };
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        system.processes().values().any(|p| {
            let name = p.name().to_string_lossy().to_ascii_lowercase();
            name == "spotify.exe" || name == "spotify"
        })
    }
}
