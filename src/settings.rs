//! Persistence for the key's few switches. A hand-rolled settings.json in
//! the app config dir: a few fields don't need a plugin, and every line of
//! this is explainable. Load never fails (absent or corrupt file =
//! defaults); save never panics (a failed write costs one preference, not
//! a crash).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The shelf of voices. Caramel-2 has these two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Voice {
    #[default]
    Female,
    Male,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub voice: Voice,
    /// Listening speed, applied to every sentence. Pitch survives
    /// (stretch.rs): this is "speed under your thumb", not chipmunk mode.
    /// North star: speed is to listening what font size is to reading.
    pub speed: f32,
    /// Minutes of idle before the engine sleeps and its VRAM comes home.
    /// Edit settings.json to change it; 0 disables auto-sleep entirely.
    /// Kept small on purpose — an idle engine squatting on VRAM overnight
    /// starves every other GPU workload on the machine (the 2026-08-02
    /// incident).
    pub idle_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            voice: Voice::default(),
            speed: 1.0,
            idle_minutes: 5,
        }
    }
}

fn path() -> Option<PathBuf> {
    crate::paths::config_dir().map(|dir| dir.join("settings.json"))
}

pub fn load() -> Settings {
    path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| parse(&text))
        .unwrap_or_default()
}

/// Hand-edited files (idle_minutes lives here) may carry a UTF-8 BOM, which
/// serde_json rejects — and a silent fall-back to defaults would look like
/// the edit was ignored.
fn parse(text: &str) -> Option<Settings> {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// Change something and remember it. Starts from the file, so a hand edit
/// made while hearit runs survives. Returns what now holds.
pub fn update(change: impl FnOnce(&mut Settings)) -> Settings {
    let mut settings = load();
    change(&mut settings);
    if let (Some(path), Ok(json)) = (path(), serde_json::to_string_pretty(&settings)) {
        let _ = std::fs::write(path, json);
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_from_before_the_voices_keeps_its_choices() {
        let saved = parse(r#"{"speed": 1.5, "idle_minutes": 20}"#).unwrap();
        assert_eq!((saved.speed, saved.idle_minutes), (1.5, 20));
        assert_eq!(saved.voice, Voice::Female);
    }

    #[test]
    fn missing_fields_and_a_bom_are_fine() {
        let saved = parse("\u{feff}{\"voice\": \"male\"}").unwrap();
        assert_eq!(saved.voice, Voice::Male);
        assert_eq!((saved.speed, saved.idle_minutes), (1.0, 5));
    }
}
