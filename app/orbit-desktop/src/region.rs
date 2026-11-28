//! Sharing only part of a screen: the picker over a still of the monitor.

use orbit_capture::SourceId;
use orbit_core::Crop;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};

use crate::Orbit;
use crate::app::{App, post};

/// Size of the still shown in the picker.
const STILL: (u32, u32) = (1600, 900);

/// The selected source changed: offer the region row for screens only.
pub fn source_changed(app: &mut App) {
    let ui = app.ui();
    let selected = app.lists.selected_source(&ui).cloned();
    let monitor = selected.as_ref().is_some_and(|s| matches!(s.id, SourceId::Monitor(_)));
    let label = match (&app.lists.crop, &selected) {
        (Some((key, c)), Some(s)) if *key == s.key => {
            let (_, _, w, h) = c.pixels(s.width, s.height);
            format!("{w} × {h}")
        }
        _ => String::new(),
    };
    let o = ui.global::<Orbit>();
    o.set_region_available(monitor);
    o.set_region_label(label.into());
}

pub fn pick(app: &mut App) {
    let ui = app.ui();
    let Some(source) = app.lists.selected_source(&ui).cloned() else { return };
    if !matches!(source.id, SourceId::Monitor(_)) {
        return;
    }
    let Ok(gpu) = app.gpu() else { return };
    let start = match &app.lists.crop {
        Some((key, c)) if *key == source.key => *c,
        _ => Crop { x: 0.0, y: 0.0, w: 1.0, h: 1.0 },
    };
    let o = ui.global::<Orbit>();
    o.set_region_x(start.x);
    o.set_region_y(start.y);
    o.set_region_w(start.w);
    o.set_region_h(start.h);
    o.set_region_source_w(source.width as i32);
    o.set_region_source_h(source.height as i32);
    o.set_region_image(Image::default());
    o.set_region_busy(true);
    o.set_region_open(true);
    let id = source.id;
    let _ = std::thread::Builder::new().name("orbit-region".into()).spawn(move || {
        orbit_capture::init_thread();
        let still = orbit_capture::snapshot(&gpu, id, STILL).ok();
        post(move |app| {
            app.orbit_set(|o| {
                if let Some((w, h, rgba)) = still {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                    o.set_region_image(Image::from_rgba8(buf));
                }
                o.set_region_busy(false);
            });
        });
    });
}

pub fn apply(app: &mut App) {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let crop = Crop { x: o.get_region_x(), y: o.get_region_y(), w: o.get_region_w(), h: o.get_region_h() };
    o.set_region_open(false);
    o.set_region_image(Image::default());
    let Some(source) = app.lists.selected_source(&ui).cloned() else { return };
    // Practically the whole screen: no crop at all.
    app.lists.crop = (crop.valid() && (crop.w < 0.99 || crop.h < 0.99)).then(|| (source.key.clone(), crop));
    source_changed(app);
}

pub fn cancel(app: &mut App) {
    app.orbit_set(|o| {
        o.set_region_open(false);
        o.set_region_image(Image::default());
    });
}

pub fn clear(app: &mut App) {
    app.lists.crop = None;
    source_changed(app);
    app.orbit_set(|o| o.set_region_label(SharedString::new()));
}
