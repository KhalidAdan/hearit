//! The tray: hearit's only permanent visible presence. The key's few
//! switches live here — voice and listening speed (adjusted live,
//! remembered forever) and startup residence — plus free the GPU and quit.
//! Still no settings screen; these are the key's physical switches, not a
//! config. Voice and speed take effect with the next sentence made, which
//! is never more than a few seconds ahead of the one you hear.

use crate::settings::{self, Settings, Voice};
use crate::{autostart, hotkey, paths, setup, sidecar, App};
use rune::{TrayEvent, TrayIcon, TrayItem, TraySpec};

const ICON: &[u8] = include_bytes!("../icons/32x32.png");

/// The shelf of speeds: "careful read" to "double time". Change the list,
/// nothing else knows.
const SPEEDS: [f32; 6] = [0.8, 1.0, 1.25, 1.5, 1.75, 2.0];
const VOICES: [(Voice, &str); 2] = [(Voice::Female, "Female"), (Voice::Male, "Male")];

/// What the tooltip says when nothing is wrong.
pub fn hint() -> String {
    format!(
        "hearit v{} — select text, press {}",
        env!("CARGO_PKG_VERSION"),
        hotkey::SPEAK_KEY
    )
}

pub fn build(app: &App) -> Result<rune::Tray, String> {
    let icon = TrayIcon::from_png(ICON).map_err(|e| e.to_string())?;
    let spec = TraySpec::new("hearit", "hearit", icon)
        .tooltip(hint())
        .menu_on_primary_click(true);
    let tray = rune::Tray::new(spec, {
        let app = app.clone();
        move |event| {
            if let TrayEvent::Menu(id) = event {
                chosen(&app, &id);
            }
        }
    })
    .map_err(|e| e.to_string())?;
    tray.set_menu(menu(&app.settings.lock().unwrap()));
    Ok(tray)
}

/// Draw the menu again, whole, from the truth: no item can drift from what
/// it stands for.
pub fn redraw(app: &App) {
    let menu = menu(&app.settings.lock().unwrap());
    if let Some(tray) = app.tray.lock().unwrap().as_ref() {
        tray.set_menu(menu);
    }
}

fn menu(settings: &Settings) -> Vec<TrayItem> {
    let voices = VOICES.map(|(voice, name)| {
        TrayItem::check(format!("voice:{name}"), name, voice == settings.voice)
    });
    let speeds = SPEEDS.map(|speed| {
        TrayItem::check(
            format!("speed:{speed}"),
            format!("{speed}×"),
            speed == settings.speed,
        )
    });
    let mut menu = Vec::new();
    if paths::voice().is_err() {
        menu.push(TrayItem::action(
            "install",
            "Install the voice… (5 GB download)",
        ));
        menu.push(TrayItem::Separator);
    }
    menu.extend([
        TrayItem::submenu("Voice", voices),
        TrayItem::submenu("Speed", speeds),
        TrayItem::check("autostart", "Start with Windows", autostart::is_enabled()),
        TrayItem::Separator,
        TrayItem::action("free-vram", "Free VRAM — engine wakes on next press"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit hearit"),
    ]);
    menu
}

/// A menu item was clicked. Runs on the tray's own thread.
fn chosen(app: &App, id: &str) {
    match id {
        "quit" => app.window.quit(),
        "free-vram" => sidecar::sleep(app),
        "install" => setup::run(app),
        "autostart" => {
            autostart::toggle();
        }
        _ => {
            if let Some((voice, _)) = VOICES
                .iter()
                .find(|(_, name)| id.strip_prefix("voice:") == Some(name))
            {
                change(app, |settings| settings.voice = *voice);
            } else if let Some(Ok(speed)) = id.strip_prefix("speed:").map(str::parse) {
                change(app, |settings| settings.speed = speed);
            }
        }
    }
    redraw(app);
}

/// Live for the next sentence, and remembered for the next boot.
fn change(app: &App, change: impl FnOnce(&mut Settings)) {
    *app.settings.lock().unwrap() = settings::update(change);
}
