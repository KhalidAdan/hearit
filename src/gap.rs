//! Dead air, measured, not vibed: key press to first audible sample, one
//! row per take in dead-air-log.csv in the app config dir, so tuning has a
//! dataset.

use crate::diag::unix_seconds;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

const HEADER: &str =
    "unix_ts,dead_air_ms,chars,sentences,grab_ms,engine_wait_ms,first_synth_ms,first_audio_ms";

/// One take's breakdown. All milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    /// Key press → first audible sample. THE number (north star).
    pub dead_air_ms: u64,
    pub chars: usize,
    pub sentences: usize,
    pub grab_ms: u64,
    pub engine_wait_ms: u64,
    /// The first sentence, asked for → its first sound ready to play.
    pub first_synth_ms: u64,
    /// Length of the first sentence's audio — context, not latency.
    pub first_audio_ms: u64,
}

impl Gap {
    pub fn log(&self) {
        let plumbing = self
            .dead_air_ms
            .saturating_sub(self.grab_ms + self.engine_wait_ms + self.first_synth_ms);
        println!(
            "[dead-air] ━━ {}ms from key to voice · {} chars in {} sentence(s)",
            self.dead_air_ms, self.chars, self.sentences
        );
        println!(
            "[dead-air]   grab {}ms · engine wait {}ms · first synth {}ms · plumbing {plumbing}ms",
            self.grab_ms, self.engine_wait_ms, self.first_synth_ms
        );
        println!(
            "[dead-air]   (first sentence carries {:.1}s of audio)",
            self.first_audio_ms as f32 / 1000.0
        );
        if let Some(dir) = crate::paths::config_dir() {
            if let Err(e) = self.append(&dir) {
                eprintln!("[hearit] dead-air-log: row skipped ({e})");
            }
        }
    }

    /// A file with a foreign header gets shelved, never appended to.
    fn append(&self, dir: &Path) -> std::io::Result<()> {
        let csv = dir.join("dead-air-log.csv");
        let stamp = unix_seconds();
        if let Ok(existing) = File::open(&csv) {
            let first = BufReader::new(existing).lines().next();
            if !first.is_some_and(|line| line.is_ok_and(|line| line.trim() == HEADER)) {
                fs::rename(&csv, dir.join(format!("dead-air-log-old-{stamp}.csv")))?;
            }
        }
        let new = !csv.exists();
        let mut file = OpenOptions::new().create(true).append(true).open(csv)?;
        if new {
            writeln!(file, "{HEADER}")?;
        }
        writeln!(
            file,
            "{stamp},{},{},{},{},{},{},{}",
            self.dead_air_ms,
            self.chars,
            self.sentences,
            self.grab_ms,
            self.engine_wait_ms,
            self.first_synth_ms,
            self.first_audio_ms
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_append_and_a_foreign_file_is_shelved() {
        let dir = std::env::temp_dir().join("hearit-gap-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("dead-air-log.csv");
        fs::write(&csv, "some,older,schema\n1,2,3\n").unwrap();

        let gap = Gap {
            dead_air_ms: 980,
            chars: 33,
            sentences: 1,
            grab_ms: 60,
            engine_wait_ms: 120,
            first_synth_ms: 350,
            first_audio_ms: 4200,
        };
        gap.append(&dir).unwrap();
        gap.append(&dir).unwrap();

        let text = fs::read_to_string(&csv).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], HEADER);
        assert!(lines[1].ends_with(",980,33,1,60,120,350,4200"));
        let shelved = fs::read_dir(&dir).unwrap().flatten().any(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with("dead-air-log-old-")
        });
        assert!(shelved);
        let _ = fs::remove_dir_all(&dir);
    }
}
