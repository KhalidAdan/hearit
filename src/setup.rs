//! Installing the voice, from the tray: runs the setup script that ships
//! with hearit (caramel\setup.ps1) in a window of its own, so its progress
//! is there to watch, and wakes the engine when it's done.

use crate::{diag, paths, sidecar, tray, windows, App};
use std::process::Command;

pub fn run(app: &App) {
    let app = app.clone();
    std::thread::spawn(move || {
        let home = paths::voice_home();
        diag::log(&format!("installing the voice into {}", home.display()));
        if let Err(e) = install(&home) {
            diag::log(&format!("the voice's setup didn't start: {e}"));
        }
        tray::redraw(&app);
        // Not installed after all? This says so, in the log and the tray.
        sidecar::start(&app);
    });
}

fn install(home: &std::path::Path) -> Result<(), String> {
    let script = paths::shipped("setup.ps1")?;
    let mut command = Command::new("powershell");
    command
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg("-To")
        .arg(home)
        .arg("-Pause");
    windows::own_console(&mut command)
        .status()
        .map(drop)
        .map_err(|e| e.to_string())
}
