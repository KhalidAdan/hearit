//! Stage 2: the borrowed copy. sayit's paste, mirrored — where sayit ends
//! by putting text ON the clipboard and synthesizing Ctrl+V, grab begins by
//! synthesizing Ctrl+C and lifting text OFF it. Same trick, same reason it
//! works: hearit never has focus, so the app the user is reading still owns
//! the selection, and the copy lands here.
//!
//! The clipboard is cleared first so an empty selection is distinguishable
//! from a slow one: "still empty after the wait" means nothing was
//! selected, which the coordinator reads as "the press means stop".

use arboard::Clipboard;
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long a slow app gets to answer the copy.
const PATIENCE: Duration = Duration::from_millis(400);

#[derive(Debug)]
pub struct Grab {
    /// The selection, or empty if nothing was selected. Empty is a signal,
    /// not an error — the grammar needs it.
    pub text: String,
    pub total_ms: u64,
}

/// Blocks for up to PATIENCE: never call it from the event loop.
pub fn grab() -> Result<Grab, String> {
    let start = Instant::now();
    let mut clipboard = Clipboard::new().map_err(|e| e.to_string())?;
    // Save what the user had. Text only; an image on the clipboard is lost
    // to the grab. A known limitation, on the friction list.
    let saved = clipboard.get_text().ok();
    let _ = clipboard.clear();
    let save_ms = start.elapsed().as_millis();

    press_ctrl_c().map_err(|e| e.to_string())?;
    let text = wait_for_copy(&mut clipboard);
    if let Some(saved) = saved {
        restore_soon(saved);
    }

    let total_ms = start.elapsed().as_millis() as u64;
    println!(
        "[timing] grab: save {save_ms}ms · total {total_ms}ms — {} chars",
        text.chars().count()
    );
    Ok(Grab { text, total_ms })
}

fn press_ctrl_c() -> Result<(), Box<dyn std::error::Error>> {
    let mut keyboard = Enigo::new(&Settings::default())?;
    keyboard.key(Key::Control, Direction::Press)?;
    let copied = keyboard.key(Key::Unicode('c'), Direction::Click);
    // Whatever happened, never leave Ctrl held down.
    keyboard.key(Key::Control, Direction::Release)?;
    Ok(copied?)
}

/// The source app writes the clipboard asynchronously. Poll instead of a
/// fixed sleep: a fast app costs ~20ms, a slow one gets PATIENCE before we
/// conclude nothing was selected.
fn wait_for_copy(clipboard: &mut Clipboard) -> String {
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        sleep(Duration::from_millis(20));
        if let Ok(text) = clipboard.get_text() {
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

/// Restore the user's clipboard on a detached thread: clipboard access can
/// block indefinitely when another process holds it, and a hung restore
/// must cost at worst the old contents, never the pipeline. The small grace
/// delay lets a slow source app finish writing its other clipboard formats
/// before we stomp them.
fn restore_soon(saved: String) {
    std::thread::spawn(move || {
        sleep(Duration::from_millis(150));
        if let Ok(mut clipboard) = Clipboard::new() {
            let _ = clipboard.set_text(saved);
        }
    });
}
