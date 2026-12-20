// No console window in release builds
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod discord;
mod icon;
mod platform;
mod presence;
mod scrobbler;
mod worker;

use std::fs::File;
use std::sync::mpsc;

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use worker::{Command, Status, Worker};

enum UserEvent {
    Menu(MenuEvent),
    Status(Status),
}

struct Tray {
    _icon: TrayIcon,
    status: MenuItem,
    pause: CheckMenuItem,
    edit: MenuItem,
    reload: MenuItem,
    log: MenuItem,
    autostart: Option<CheckMenuItem>,
    quit: MenuItem,
}

fn main() {
    let _instance = match platform::SingleInstance::acquire() {
        Some(guard) => guard,
        None => return, // already running
    };

    let _ = std::fs::create_dir_all(config::config_dir());
    init_logging();
    log::info!("ScrobbleRPC {} starting", env!("CARGO_PKG_VERSION"));

    match config::ensure_exists() {
        Ok(true) => {
            log::info!("Created default settings at {}", config::config_path().display());
            platform::open_in_editor(&config::config_path());
        }
        Ok(false) => {}
        Err(e) => log::error!("{e:#}"),
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));

    let (tx, rx) = mpsc::channel();
    let proxy = event_loop.create_proxy();
    let worker = std::thread::spawn(move || {
        Worker::new(move |status| {
            let _ = proxy.send_event(UserEvent::Status(status));
        })
        .run(rx);
    });
    let mut worker = Some(worker);

    let mut tray: Option<Tray> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => match build_tray() {
                Ok(t) => tray = Some(t),
                Err(e) => {
                    log::error!("Couldn't create the tray icon: {e:#}");
                    *control_flow = ControlFlow::Exit;
                }
            },
            Event::UserEvent(UserEvent::Status(status)) => {
                if let Some(t) = &tray {
                    t.status.set_text(escape_menu_text(&status.line));
                    // Windows limits tooltips to 127 characters
                    let tooltip: String = status.tooltip.chars().take(127).collect();
                    let _ = t._icon.set_tooltip(Some(tooltip));
                }
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                let Some(t) = &tray else { return };
                let id = &e.id;
                if id == t.pause.id() {
                    let _ = tx.send(Command::SetPaused(t.pause.is_checked()));
                } else if id == t.edit.id() {
                    let _ = config::ensure_exists();
                    platform::open_in_editor(&config::config_path());
                } else if id == t.reload.id() {
                    let _ = tx.send(Command::Reload);
                } else if id == t.log.id() {
                    platform::open_in_editor(&config::log_path());
                } else if t.autostart.as_ref().is_some_and(|a| id == a.id()) {
                    let item = t.autostart.as_ref().unwrap();
                    if let Err(e) = platform::set_autostart(item.is_checked()) {
                        log::error!("Couldn't change autostart: {e:#}");
                        item.set_checked(platform::autostart_enabled());
                    }
                } else if id == t.quit.id() {
                    let _ = tx.send(Command::Quit);
                    // let the worker clear the presence before exiting
                    if let Some(w) = worker.take() {
                        let _ = w.join();
                    }
                    tray = None;
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

fn build_tray() -> anyhow::Result<Tray> {
    let status = MenuItem::new("Starting…", false, None);
    let pause = CheckMenuItem::new("Pause presence", true, false, None);
    let edit = MenuItem::new("Edit settings…", true, None);
    let reload = MenuItem::new("Reload settings", true, None);
    let log = MenuItem::new("Open log", true, None);
    let autostart = platform::AUTOSTART_SUPPORTED
        .then(|| CheckMenuItem::new("Start with Windows", true, platform::autostart_enabled(), None));
    let quit = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append_items(&[&status, &PredefinedMenuItem::separator(), &pause, &edit, &reload, &log])?;
    if let Some(a) = &autostart {
        menu.append(a)?;
    }
    menu.append_items(&[&PredefinedMenuItem::separator(), &quit])?;

    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("ScrobbleRPC")
        .with_icon(icon::tray_icon())
        .build()?;

    Ok(Tray { _icon: icon, status, pause, edit, reload, log, autostart, quit })
}

/// `&` marks a keyboard mnemonic in menu text
fn escape_menu_text(s: &str) -> String {
    let s = s.replace('&', "&&");
    if s.chars().count() > 60 { format!("{}…", s.chars().take(59).collect::<String>()) } else { s }
}

fn init_logging() {
    use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};

    let level = if std::env::var_os("SCROBBLERPC_DEBUG").is_some() { LevelFilter::Debug } else { LevelFilter::Info };
    let config = ConfigBuilder::new()
        .add_filter_allow_str("scrobblerpc")
        .set_time_offset_to_local()
        .unwrap_or_else(|b| b)
        .build();

    match File::create(config::log_path()) {
        Ok(file) => {
            let mut loggers: Vec<Box<dyn simplelog::SharedLogger>> = vec![WriteLogger::new(level, config.clone(), file)];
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
