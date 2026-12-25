//! Stage 1: the key. Collapses the OS shortcut into one logical signal —
//! a press, stamped with wall-clock ms so dead air is measured from the OS
//! event itself. Tap, not hold: sayit's key listens while held; hearit's
//! key acts on the press, and the release is nothing. Knows nothing about
//! clipboards, models, or app state.
//!
//! Earlier versions carried a repair here for a key that went dead: they
//! had to track whether F10 was held, and the release that cleared it could
//! go missing (v0.2.4). RUNE asks Windows for presses only, with
//! auto-repeat turned off, so there is no held state left to get stuck.

use crate::coordinator::Event;
use crate::App;
use rune::{Shortcut, ShortcutError};
use std::time::{SystemTime, UNIX_EPOCH};

/// The speak key. One line to change, per the north star.
/// F9 belongs to sayit — the siblings must not fight over a key.
pub const SPEAK_KEY: &str = "F10";

/// Wall-clock ms. Every stamp in a take reads this same clock, so their
/// differences are honest to within a millisecond.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// Waits for the event loop, which owns the keys: never call it from there.
pub fn claim(app: &App) -> Result<(), String> {
    let shortcut: Shortcut = SPEAK_KEY.parse().map_err(|e| describe(&e))?;
    let teller = app.clone();
    app.window
        .register_shortcut(shortcut, move |_, _| {
            teller.tell(Event::Pressed { at_ms: now_ms() });
        })
        .map_err(|e| describe(&e))?;
    Ok(())
}

fn describe(error: &ShortcutError) -> String {
    match error {
        ShortcutError::Conflict => format!("{SPEAK_KEY} is busy in another app"),
        other => format!("couldn't claim {SPEAK_KEY}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speak_key_is_one_rune_can_claim() {
        assert!(SPEAK_KEY.parse::<Shortcut>().is_ok());
    }
}
