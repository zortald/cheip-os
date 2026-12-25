//! The outer screen of a foldable: closing the phone moves the interface to
//! its second panel, opening it brings it back, with every app as it was.
//! Settings > Display & touch > Outer screen says what it shows:
//! "mini" (a small page of its own), "full" (the whole interface) or "off".
//!
//! Nothing here knows the phone: a second built-in panel (the display backend
//! finds it) and a lid switch (SW_LID) are all it takes.

use crate::controller::{remember, shared, ui_handle};
use crate::{AppWindow, Cover, ScreenId, Shell};
use slint::ComponentHandle;
use std::sync::atomic::{AtomicBool, Ordering};

static CLOSED: AtomicBool = AtomicBool::new(false);

/// The interface is on the outer screen, or dark because the phone is closed
pub fn closed() -> bool {
    CLOSED.load(Ordering::Relaxed)
}

fn panel() -> Option<(u32, u32)> {
    #[cfg(feature = "device")]
    return i_slint_backend_linuxkms::second_panel();
    #[cfg(not(feature = "device"))]
    None
}

fn mode() -> String {
    shared()
        .and_then(|st| st.try_borrow().ok().and_then(|s| s.store.data.prefs.get("cover_mode").cloned()))
        .filter(|m| ["mini", "full", "off"].contains(&m.as_str()))
        .unwrap_or_else(|| "mini".into())
}

fn index(m: &str) -> i32 {
    match m {
        "full" => 1,
        "off" => 2,
        _ => 0,
    }
}

/// How the panel sits in the lid (device setting), degrees
fn rotation() -> u32 {
    std::env::var("CHEIP_COVER_ROTATION").ok().and_then(|v| v.parse().ok()).filter(|d| d % 90 == 0 && *d < 360).unwrap_or(0)
}

/// The mini page is drawn for 260 points on the short side, the whole
/// interface for 360
fn scale(mode: &str, (w, h): (u32, u32)) -> f32 {
    w.min(h) as f32 / if mode == "full" { 360.0 } else { 260.0 }
}

pub fn init(ui: &AppWindow) {
    let g = ui.global::<Cover>();
    g.set_available(panel().is_some());
    g.set_mode(index(&mode()));
    g.on_set_mode(|i| {
        remember("cover_mode", ["mini", "full", "off"][i.clamp(0, 2) as usize].into());
        if let Some(ui) = ui_handle() {
            ui.global::<Cover>().set_mode(i.clamp(0, 2));
        }
    });
    g.on_open_full(|| {
        if let (Some(ui), Some(p)) = (ui_handle(), panel()) {
            show(&ui, "full", p);
        }
    });
}

/// The power key while the whole interface is on the outer screen, opened from
/// the mini page: back to the mini page, locked again. False when the key has
/// its usual work to do (screen off, a ringing phone, "Full" chosen in Settings)
pub fn power_to_mini() -> bool {
    let (Some(ui), Some(size)) = (ui_handle(), panel()) else { return false };
    let ringing = shared().and_then(|st| st.try_borrow().ok().map(|s| s.ring_timer.is_some())).unwrap_or(true);
    let sh = ui.global::<Shell>();
    if !closed() || ringing || sh.get_screen_off() || ui.global::<Cover>().get_mini() || mode() != "mini" {
        return false;
    }
    crate::keys::touch_activity();
    sh.set_controls_open(false);
    sh.set_power_menu(false);
    sh.set_screen(ScreenId::Lock);
    show(&ui, "mini", size);
    true
}

fn show(ui: &AppWindow, mode: &str, size: (u32, u32)) {
    let _ = (mode, size);
    #[cfg(feature = "device")]
    i_slint_backend_linuxkms::use_second_panel(true, scale(mode, size));
    ui.global::<Cover>().set_page(0);
    ui.global::<Cover>().set_mini(mode != "full");
    crate::ctl_rotate::hold(ui, Some(rotation()));
    ui.window().request_redraw();
}

/// The lid switch moved (or was read at the start)
pub fn on_lid(is_closed: bool) {
    let (Some(ui), Some(size)) = (ui_handle(), panel()) else { return };
    if CLOSED.swap(is_closed, Ordering::Relaxed) == is_closed {
        return;
    }
    let sh = ui.global::<Shell>();
    crate::keys::touch_activity();
    if is_closed {
        let m = mode();
        sh.set_controls_open(false);
        sh.set_power_menu(false);
        if m == "off" {
            if !sh.get_screen_off() {
                crate::controller::on_key(crate::keys::Key::Power);
            }
            return;
        }
        // closing locks; the app that was open waits behind the lock screen
        sh.set_screen(ScreenId::Lock);
        crate::system::use_second_backlight(true);
        show(&ui, &m, size);
    } else {
        crate::system::use_second_backlight(false);
        #[cfg(feature = "device")]
        {
            let main = std::env::var("SLINT_SCALE_FACTOR").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
            i_slint_backend_linuxkms::use_second_panel(false, main);
        }
        ui.global::<Cover>().set_mini(false);
        crate::ctl_rotate::hold(&ui, None);
        ui.window().request_redraw();
    }
    // both ways the panel now in front lights up
    if sh.get_screen_off() {
        crate::controller::wake_screen();
    } else {
        crate::system::set_screen(true);
        crate::ctl_bright::screen_on();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scales_fit_the_short_side() {
        assert_eq!(scale("mini", (260, 512)), 1.0);
        assert!((scale("full", (260, 512)) - 0.7222).abs() < 0.001);
        assert_eq!(scale("full", (1080, 2640)), 3.0);
    }
    #[test]
    fn modes_have_places() {
        assert_eq!((index("mini"), index("full"), index("off"), index("?")), (0, 1, 2, 0));
    }
}
