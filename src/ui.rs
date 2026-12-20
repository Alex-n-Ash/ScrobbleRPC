//! The tray flyout and settings window: HTML pages from `ui/` shown in system webviews
//! (WebView2 on Windows). Pages talk to Rust with `window.ipc.postMessage(json)`, and
//! Rust answers by calling `window.app.receive(message)`.

use anyhow::Result;
use base64::Engine;
use serde_json::Value;
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

use crate::UserEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Flyout,
    Settings,
}

pub const FLYOUT_WIDTH: f64 = 380.0;

pub struct View {
    pub window: Window,
    pub webview: WebView,
    /// The page has loaded and asked for its data
    pub ready: bool,
}

impl View {
    /// Delivers a message to the page's `window.app.receive`.
    pub fn post(&self, msg: &Value) {
        if !self.ready {
            return;
        }
        let js = format!("window.app && window.app.receive({msg})");
        if let Err(e) = self.webview.evaluate_script(&js) {
            log::warn!("Couldn't post to webview: {e}");
        }
    }
}

macro_rules! asset {
    ($name:literal) => {
        ($name, include_bytes!(concat!("../ui/", $name)).as_slice())
    };
}

const FONTS: &[(&str, &[u8])] = &[
    asset!("fonts/instrument-sans-latin-400-normal.woff2"),
    asset!("fonts/instrument-sans-latin-600-normal.woff2"),
    asset!("fonts/red-hat-text-latin-600-normal.woff2"),
    asset!("fonts/red-hat-text-latin-700-normal.woff2"),
    asset!("fonts/spline-sans-mono-latin-500-normal.woff2"),
];

/// Builds a self contained page: the shared CSS, fonts and scripts are inlined so the
/// files in `ui/` can also be opened directly in a browser while working on them.
pub fn page(kind: Kind) -> String {
    let html = match kind {
        Kind::Flyout => include_str!("../ui/flyout.html"),
        Kind::Settings => include_str!("../ui/settings.html"),
    };
    let mut css = include_str!("../ui/common.css").to_owned();
    for (name, bytes) in FONTS {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        css = css.replace(
            &format!("url(\"{name}\")"),
            &format!("url(\"data:font/woff2;base64,{data}\")"),
        );
    }
    html.replace(
        r#"<link rel="stylesheet" href="common.css">"#,
        &format!("<style>{css}</style>"),
    )
    .replace(
        r#"<script src="icons.js"></script>"#,
        &format!("<script>{}</script>", include_str!("../ui/icons.js")),
    )
    .replace(
        r#"<script src="common.js"></script>"#,
        &format!("<script>{}</script>", include_str!("../ui/common.js")),
    )
}

pub fn create(
    kind: Kind,
    target: &EventLoopWindowTarget<UserEvent>,
    proxy: EventLoopProxy<UserEvent>,
) -> Result<View> {
    let mut builder = WindowBuilder::new()
        .with_visible(false)
        .with_window_icon(Some(crate::icon::window_icon()));
    builder = match kind {
        Kind::Flyout => builder
            .with_title("ScrobbleRPC")
            .with_inner_size(LogicalSize::new(FLYOUT_WIDTH, 420.0))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top(true),
        Kind::Settings => builder
            .with_title("ScrobbleRPC Settings")
            .with_inner_size(LogicalSize::new(800.0, 600.0))
            .with_min_inner_size(LogicalSize::new(660.0, 480.0))
            .with_theme(Some(tao::window::Theme::Dark)),
    };
    #[cfg(windows)]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        if kind == Kind::Flyout {
            builder = builder
                .with_skip_taskbar(true)
                .with_undecorated_shadow(true);
        }
    }
    let window = builder.build(target)?;
    if kind == Kind::Flyout {
        crate::platform::round_corners(&window);
    }

    let webview_builder = WebViewBuilder::new()
        .with_html(page(kind))
        .with_background_color((0x1e, 0x1e, 0x2e, 0xff))
        .with_devtools(cfg!(debug_assertions))
        .with_ipc_handler(move |req| match serde_json::from_str::<Value>(req.body()) {
            Ok(msg) => {
                let _ = proxy.send_event(UserEvent::Ipc(kind, msg));
            }
            Err(e) => log::warn!("Bad message from webview: {e}"),
        })
        // Links are opened in the browser via IPC; never navigate the webview itself.
        .with_navigation_handler(|url| !(url.starts_with("http://") || url.starts_with("https://")))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny);

    #[cfg(not(target_os = "linux"))]
    let webview = webview_builder.build(&window)?;
    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        webview_builder.build_gtk(window.default_vbox().expect("tao window has a vbox"))?
    };

    Ok(View {
        window,
        webview,
        ready: false,
    })
}

/// Puts the flyout in the corner of the screen nearest the tray icon, inside the work area
/// (so above a bottom taskbar, beside a side one, etc.).
pub fn position_flyout(window: &Window, anchor: PhysicalPosition<f64>) {
    let size = window.outer_size();
    let (w, h) = (size.width as i32, size.height as i32);
    let margin = (12.0 * window.scale_factor()) as i32;

    let area = crate::platform::work_area(anchor.x as i32, anchor.y as i32).or_else(|| {
        let m = window
            .monitor_from_point(anchor.x, anchor.y)
            .or_else(|| window.primary_monitor())?;
        let (p, s) = (m.position(), m.size());
        Some((p.x, p.y, p.x + s.width as i32, p.y + s.height as i32))
    });
    let Some((left, top, right, bottom)) = area else {
        return;
    };

    let ax = anchor.x as i32;
    let ay = anchor.y as i32;
    let x = if ax >= (left + right) / 2 {
        right - w - margin
    } else {
        left + margin
    };
    let y = if ay >= (top + bottom) / 2 {
        bottom - h - margin
    } else {
        top + margin
    };
    window.set_outer_position(PhysicalPosition::new(x.max(left), y.max(top)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_self_contained() {
        for kind in [Kind::Flyout, Kind::Settings] {
            let html = page(kind);
            assert!(!html.contains(r#"href="common.css""#));
            assert!(!html.contains(r#"src="common.js""#));
            assert!(!html.contains(r#"src="icons.js""#));
            assert!(!html.contains(r#"url("fonts/"#));
            assert!(html.contains("data:font/woff2;base64,"));
            assert!(html.contains("const ICONS"));
        }
    }
}
