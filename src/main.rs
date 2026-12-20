// No console window in release builds
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(clippy::collapsible_if)]

mod config;
mod discord;
mod icon;
mod platform;
mod presence;
mod scrobbler;
mod ui;
mod worker;

use std::fs::File;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use config::Config;
use ui::{Kind, View};
use worker::{Command, Snapshot, Worker};

pub enum UserEvent {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    Snapshot(Box<Snapshot>),
    Ipc(Kind, Value),
    TestResult(Value),
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    open: MenuItem,
    settings: MenuItem,
    pause: CheckMenuItem,
    quit: MenuItem,
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    tx: mpsc::Sender<Command>,
    worker: Option<JoinHandle<()>>,
    tray: Option<Tray>,
    flyout: Option<View>,
    settings: Option<View>,
    snapshot: Option<Snapshot>,
    /// Where the tray icon was last clicked, to place the flyout
    anchor: Option<PhysicalPosition<f64>>,
    flyout_hidden_at: Option<Instant>,
    flyout_shown_at: Instant,
    /// The flyout has been the foreground window since it was shown
    flyout_had_focus: bool,
}

fn main() {
    let Some(_instance) = platform::SingleInstance::acquire() else {
        return; // already running
    };

    let _ = std::fs::create_dir_all(config::config_dir());
    init_logging();
    log::info!("ScrobbleRPC {} starting", env!("CARGO_PKG_VERSION"));

    let first_run = match config::ensure_exists() {
        Ok(created) => created,
        Err(e) => {
            log::error!("{e:#}");
            false
        }
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));
    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Tray(e));
    }));

    let (tx, rx) = mpsc::channel();
    let proxy = event_loop.create_proxy();
    let worker = std::thread::spawn(move || {
        Worker::new(move |snapshot| {
            let _ = proxy.send_event(UserEvent::Snapshot(Box::new(snapshot)));
        })
        .run(rx);
    });

    let mut app = App {
        proxy: event_loop.create_proxy(),
        tx,
        worker: Some(worker),
        tray: None,
        flyout: None,
        settings: None,
        snapshot: None,
        anchor: None,
        flyout_hidden_at: None,
        flyout_shown_at: Instant::now(),
        flyout_had_focus: false,
    };

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => match build_tray() {
                Ok(t) => {
                    app.tray = Some(t);
                    if first_run {
                        app.open_settings(target);
                    }
                }
                Err(e) => {
                    log::error!("Couldn't create the tray icon: {e:#}");
                    *control_flow = ControlFlow::Exit;
                }
            },
            Event::UserEvent(e) => app.on_user_event(e, target, control_flow),
            Event::WindowEvent {
                window_id, event, ..
            } => app.on_window_event(window_id, event),
            _ => {}
        }

        // While the flyout is open, check every so often whether the user clicked elsewhere.
        if let Some(f) = &app.flyout {
            if f.window.is_visible() && *control_flow != ControlFlow::Exit {
                match platform::is_foreground(&f.window) {
                    Some(true) => app.flyout_had_focus = true,
                    // Give Windows a moment to activate it after it's shown
                    Some(false)
                        if app.flyout_had_focus
                            || app.flyout_shown_at.elapsed() > Duration::from_secs(2) =>
                    {
                        app.hide_flyout();
                    }
                    _ => {}
                }
                if app.flyout.as_ref().is_some_and(|f| f.window.is_visible()) {
                    *control_flow =
                        ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(150));
                }
            }
        }
    });
}

impl App {
    fn on_user_event(
        &mut self,
        event: UserEvent,
        target: &EventLoopWindowTarget<UserEvent>,
        flow: &mut ControlFlow,
    ) {
        match event {
            UserEvent::Snapshot(s) => self.on_snapshot(*s),
            UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            }) => {
                self.anchor = Some(PhysicalPosition::new(
                    rect.position.x + rect.size.width as f64 / 2.0,
                    rect.position.y + rect.size.height as f64 / 2.0,
                ));
                self.toggle_flyout(target);
            }
            UserEvent::Tray(TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }) => {
                self.hide_flyout();
                self.open_settings(target);
            }
            UserEvent::Tray(_) => {}
            UserEvent::Menu(e) => {
                let Some(t) = &self.tray else { return };
                if e.id == *t.open.id() {
                    self.anchor = None;
                    self.show_flyout(target);
                } else if e.id == *t.settings.id() {
                    self.open_settings(target);
                } else if e.id == *t.pause.id() {
                    let _ = self.tx.send(Command::SetPaused(t.pause.is_checked()));
                } else if e.id == *t.quit.id() {
                    self.quit(flow);
                }
            }
            UserEvent::Ipc(kind, msg) => self.on_ipc(kind, msg, target, flow),
            UserEvent::TestResult(msg) => {
                if let Some(s) = &self.settings {
                    s.post(&msg);
                }
            }
        }
    }

    fn on_window_event(&mut self, id: tao::window::WindowId, event: WindowEvent) {
        let is_flyout = self.flyout.as_ref().is_some_and(|f| f.window.id() == id);
        let is_settings = self.settings.as_ref().is_some_and(|s| s.window.id() == id);
        match event {
            WindowEvent::CloseRequested if is_settings => {
                // Free the webview's memory; it's recreated when opened again.
                self.settings = None;
            }
            WindowEvent::CloseRequested if is_flyout => self.hide_flyout(),
            // Only reliable where we can't check the foreground window (see is_foreground)
            WindowEvent::Focused(false) if is_flyout && cfg!(not(windows)) => self.hide_flyout(),
            _ => {}
        }
    }

    fn on_snapshot(&mut self, s: Snapshot) {
        if let Some(t) = &self.tray {
            let line = s.line();
            t.status.set_text(escape_menu_text(&line));
            t.pause.set_checked(s.paused);
            // Windows limits tooltips to 127 characters
            let tooltip: String = format!("ScrobbleRPC\n{line}").chars().take(127).collect();
            let _ = t.icon.set_tooltip(Some(tooltip));
        }
        let msg = json!({ "type": "state", "state": s });
        for view in [&self.flyout, &self.settings].into_iter().flatten() {
            view.post(&msg);
        }
        self.snapshot = Some(s);
    }

    fn on_ipc(
        &mut self,
        kind: Kind,
        msg: Value,
        target: &EventLoopWindowTarget<UserEvent>,
        flow: &mut ControlFlow,
    ) {
        let cmd = msg["cmd"].as_str().unwrap_or_default();
        let view = match kind {
            Kind::Flyout => self.flyout.as_mut(),
            Kind::Settings => self.settings.as_mut(),
        };
        let Some(view) = view else { return };

        match cmd {
            "ready" => {
                view.ready = true;
                if kind == Kind::Settings {
                    let cfg = config::load().unwrap_or_default();
                    view.post(&json!({
                        "type": "config",
                        "config": cfg,
                        "autostart": platform::autostart_enabled(),
                        "autostart_supported": platform::AUTOSTART_SUPPORTED,
                    }));
                    view.window.set_visible(true);
                    view.window.set_focus();
                }
                if let Some(s) = &self.snapshot {
                    view.post(&json!({ "type": "state", "state": s }));
                }
            }
            "resize" => {
                if let Some(h) = msg["height"].as_f64() {
                    view.window
                        .set_inner_size(LogicalSize::new(ui::FLYOUT_WIDTH, h.clamp(200.0, 800.0)));
                    if view.window.is_visible() {
                        if let Some(anchor) = self.anchor {
                            ui::position_flyout(&view.window, anchor);
                        }
                    }
                }
            }
            "hide" => self.hide_flyout(),
            "refresh" => {
                let _ = self.tx.send(Command::Refresh);
            }
            "setPaused" => {
                let _ = self
                    .tx
                    .send(Command::SetPaused(msg["value"].as_bool().unwrap_or(false)));
            }
            "setHideWithSpotify" => {
                let value = msg["value"].as_bool().unwrap_or(true);
                let mut cfg = config::load().unwrap_or_default();
                cfg.hide_with_spotify = value;
                match config::save(&cfg) {
                    Ok(()) => {
                        let _ = self.tx.send(Command::Reload);
                    }
                    Err(e) => log::error!("{e:#}"),
                }
            }
            "openSettings" => {
                self.hide_flyout();
                self.open_settings(target);
            }
            "openUrl" => {
                if let Some(url) = msg["url"]
                    .as_str()
                    .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                {
                    self.hide_flyout();
                    platform::open(url);
                }
            }
            "openLog" => platform::open_in_editor(&config::log_path()),
            "openConfigFolder" => platform::open(config::config_dir()),
            "save" => {
                let result = save_settings(&msg);
                if result.is_ok() {
                    let _ = self.tx.send(Command::Reload);
                }
                let reply = match result {
                    Ok(()) => json!({ "type": "saved", "ok": true }),
                    Err(e) => json!({ "type": "saved", "ok": false, "error": format!("{e:#}") }),
                };
                if let Some(s) = &self.settings {
                    s.post(&reply);
                }
            }
            "test" => {
                let proxy = self.proxy.clone();
                let cfg = serde_json::from_value::<Config>(msg["config"].clone());
                std::thread::spawn(move || {
                    let _ = proxy.send_event(UserEvent::TestResult(test_connection(cfg)));
                });
            }
            "quit" => self.quit(flow),
            other => log::warn!("Unknown command from webview: {other}"),
        }
    }

    fn toggle_flyout(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        let visible = self.flyout.as_ref().is_some_and(|f| f.window.is_visible());
        // Clicking the tray icon takes focus from the flyout, which hides it just before this
        // click arrives. Don't immediately show it again.
        let just_hidden = self
            .flyout_hidden_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if visible {
            self.hide_flyout();
        } else if !just_hidden {
            self.show_flyout(target);
        }
    }

    fn show_flyout(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        if self.flyout.is_none() {
            match ui::create(Kind::Flyout, target, self.proxy.clone()) {
                Ok(v) => self.flyout = Some(v),
                Err(e) => {
                    log::error!("Couldn't create the flyout: {e:#}");
                    return;
                }
            }
        }
        let f = self.flyout.as_ref().unwrap();
        let anchor = self.anchor.unwrap_or_else(|| {
            // Opened from the menu: use the tray icon's position if known
            self.tray
                .as_ref()
                .and_then(|t| t.icon.rect())
                .map(|r| PhysicalPosition::new(r.position.x, r.position.y))
                .unwrap_or(PhysicalPosition::new(f64::MAX / 4.0, f64::MAX / 4.0))
        });
        self.anchor = Some(anchor);
        ui::position_flyout(&f.window, anchor);
        f.window.set_visible(true);
        f.window.set_focus();
        let _ = f.webview.focus();
        self.flyout_shown_at = Instant::now();
        self.flyout_had_focus = false;
        let _ = self.tx.send(Command::Refresh);
    }

    fn hide_flyout(&mut self) {
        if let Some(f) = &self.flyout {
            if f.window.is_visible() {
                f.window.set_visible(false);
                self.flyout_hidden_at = Some(Instant::now());
            }
        }
    }

    fn open_settings(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        if let Some(s) = &self.settings {
            s.window.set_visible(true);
            s.window.set_minimized(false);
            s.window.set_focus();
            return;
        }
        // Shown once the page has loaded, to avoid a blank flash
        match ui::create(Kind::Settings, target, self.proxy.clone()) {
            Ok(v) => self.settings = Some(v),
            Err(e) => {
                log::error!("Couldn't open settings: {e:#}");
                platform::open_in_editor(&config::config_path());
            }
        }
    }

    fn quit(&mut self, flow: &mut ControlFlow) {
        let _ = self.tx.send(Command::Quit);
        // Give the worker a moment to clear the presence, but never hang on it: once the
        // process exits, its Discord connection closes and Discord clears the presence anyway.
        if let Some(w) = self.worker.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !w.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            if !w.is_finished() {
                log::warn!("Worker didn't stop in time; exiting anyway");
            }
        }
        log::info!("Quitting");
        self.flyout = None;
        self.settings = None;
        self.tray = None;
        *flow = ControlFlow::Exit;
    }
}

fn save_settings(msg: &Value) -> anyhow::Result<()> {
    let cfg: Config = serde_json::from_value(msg["config"].clone())?;
    config::save(&cfg)?;
    if platform::AUTOSTART_SUPPORTED {
        if let Some(enabled) = msg["autostart"].as_bool() {
            if enabled != platform::autostart_enabled() {
                platform::set_autostart(enabled)?;
            }
        }
    }
    log::info!("Settings saved");
    Ok(())
}

/// Runs one fetch with unsaved settings, for the "Test connection" button.
fn test_connection(cfg: serde_json::Result<Config>) -> Value {
    let reply = |ok: bool, message: String| json!({ "type": "test", "ok": ok, "message": message });
    let cfg = match cfg {
        Ok(c) => c,
        Err(e) => return reply(false, format!("Invalid settings: {e}")),
    };
    if let Some(problem) = cfg.problem() {
        return reply(false, problem.to_owned());
    }
    let mut s = scrobbler::from_config(&cfg);
    match s.now_playing() {
        Ok(Some(np)) => reply(
            true,
            format!(
                "Connected to {}. Now playing: {} – {}",
                s.name(),
                np.track.artist,
                np.track.name
            ),
        ),
        Ok(None) => reply(
            true,
            format!("Connected to {}. Nothing playing right now.", s.name()),
        ),
        Err(e) => reply(
            false,
            format!("{} error: {}", s.name(), worker::short_error(&e)),
        ),
    }
}

fn build_tray() -> anyhow::Result<Tray> {
    let status = MenuItem::new("Starting…", false, None);
    let open = MenuItem::new("Open ScrobbleRPC", true, None);
    let settings = MenuItem::new("Settings…", true, None);
    let pause = CheckMenuItem::new("Pause presence", true, false, None);
    let quit = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append_items(&[
        &status,
        &PredefinedMenuItem::separator(),
        &open,
        &settings,
        &pause,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("ScrobbleRPC")
        .with_icon(icon::tray_icon())
        .build()?;

    Ok(Tray {
        icon,
        status,
        open,
        settings,
        pause,
        quit,
    })
}

/// `&` marks a keyboard mnemonic in menu text
fn escape_menu_text(s: &str) -> String {
    let s = s.replace('&', "&&");
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(59).collect::<String>())
    } else {
        s
    }
}

fn init_logging() {
    use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};

    let level = if std::env::var_os("SCROBBLERPC_DEBUG").is_some() {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    let config = ConfigBuilder::new()
        .add_filter_allow_str("scrobblerpc")
        .set_time_offset_to_local()
        .unwrap_or_else(|b| b)
        .build();

    // Keep the previous session's log, so a problem can still be looked at after a restart.
    let log = config::log_path();
    let _ = std::fs::rename(&log, log.with_extension("previous.log"));
    match File::create(&log) {
        Ok(file) => {
            let mut loggers: Vec<Box<dyn simplelog::SharedLogger>> =
                vec![WriteLogger::new(level, config.clone(), file)];
            if cfg!(debug_assertions) {
                loggers.push(simplelog::TermLogger::new(
                    level,
                    config,
                    simplelog::TerminalMode::Stderr,
                    simplelog::ColorChoice::Auto,
                ));
            }
            let _ = simplelog::CombinedLogger::init(loggers);
        }
        Err(_) => {
            let _ = simplelog::SimpleLogger::init(level, config);
        }
    }
}
