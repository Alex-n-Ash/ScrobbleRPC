//! The tray icon, drawn at startup so the repo needs no binary assets:
//! a music note on a red disc.

pub const SIZE: u32 = 32;

/// Coverage (0..=1) of the shape at a point, in a 0..1 coordinate space.
fn shape(x: f32, y: f32) -> (f32, bool) {
    let (cx, cy) = (x - 0.5, y - 0.5);
    let in_disc = cx * cx + cy * cy <= 0.5 * 0.5;

    // Note: tilted elliptical head, a stem and a flag
    let (hx, hy) = (x - 0.40, y - 0.70);
    let (rx, ry) = (hx * 0.94 + hy * 0.34, -hx * 0.34 + hy * 0.94);
    let head = (rx / 0.15).powi(2) + (ry / 0.105).powi(2) <= 1.0;
    let stem = (0.505..=0.58).contains(&x) && (0.22..=0.70).contains(&y);
    let flag = (0.505..=0.75).contains(&x) && {
        let top = 0.22 + (x - 0.505) * 0.55;
        (top..=top + 0.12).contains(&y)
    };
    let in_note = head || stem || flag;
    (if in_disc { 1.0 } else { 0.0 }, in_note)
}

/// RGBA pixels, anti-aliased with 4x4 supersampling.
pub fn rgba() -> Vec<u8> {
    const SS: u32 = 4;
    let mut px = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for py in 0..SIZE {
        for pxl in 0..SIZE {
            let (mut disc, mut note) = (0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (pxl as f32 + (sx as f32 + 0.5) / SS as f32) / SIZE as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / SIZE as f32;
                    let (d, n) = shape(x, y);
                    disc += d;
                    if n && d > 0.0 {
                        note += 1.0;
                    }
                }
            }
            let n = (SS * SS) as f32;
            let (disc, note) = (disc / n, note / n.max(1.0));
            let note = if disc > 0.0 { note / disc } else { 0.0 };
            // red (#d51007, Last.fm red) blended with white for the note
            let mix = |bg: f32| (bg * (1.0 - note) + 255.0 * note).round() as u8;
            px.extend_from_slice(&[
                mix(213.0),
                mix(16.0),
                mix(7.0),
                (disc * 255.0).round() as u8,
            ]);
        }
    }
    px
}

pub fn tray_icon() -> tray_icon::Icon {
    tray_icon::Icon::from_rgba(rgba(), SIZE, SIZE).expect("valid icon")
}

pub fn window_icon() -> tao::window::Icon {
    tao::window::Icon::from_rgba(rgba(), SIZE, SIZE).expect("valid icon")
}
