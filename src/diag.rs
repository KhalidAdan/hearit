//! The durable ledger for a console-less app. An installer-launched
//! hearit has no stdout: when the 2026-08-04 instance couldn't wake its
//! engine after the idle sleep, nothing anywhere recorded why — the only
//! surfaces were the tray tooltip and the pill's silence. Engine
//! lifecycle events now also land in engine.log, next to the dead-air
//! CSV, so the next silent failure leaves evidence instead of a mystery.
//! The console echo stays: dev runs read the same story live.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Lifecycle events are a handful of lines per boot; 256KB is years.
/// Shelve rather than truncate — the tail being investigated may be in
/// the file that just filled up.
const MAX_BYTES: u64 = 256 * 1024;

pub fn log(line: &str) {
    println!("[hearit] {line}");
    if let Some(dir) = crate::paths::config_dir() {
        append(&dir, line);
    }
}

/// Unix seconds: the clock engine.log and the dead-air CSV share, so the
/// two ledgers correlate by subtraction.
pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The file half of log(), split out so the rotation contract — shelve,
/// never truncate — is testable.
fn append(dir: &Path, line: &str) {
    let path = dir.join("engine.log");
    if fs::metadata(&path).is_ok_and(|file| file.len() > MAX_BYTES) {
        let _ = fs::rename(&path, dir.join("engine-old.log"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} {line}", unix_seconds());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_ledger_is_shelved_not_truncated() {
        let dir = std::env::temp_dir().join("hearit-diag-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let over = (MAX_BYTES + 1) as usize;
        // An older shelf must not stop the rename.
        fs::write(dir.join("engine-old.log"), "older").unwrap();
        fs::write(dir.join("engine.log"), vec![b'x'; over]).unwrap();

        append(&dir, "boot");

        // Every old byte survived, on the shelf — the tail being
        // investigated must never be the rotation's casualty.
        let old = fs::read(dir.join("engine-old.log")).unwrap();
        assert_eq!(old.len(), over);
        // And the fresh ledger starts over with just the new line.
        let new = fs::read_to_string(dir.join("engine.log")).unwrap();
        assert!(new.trim_end().ends_with(" boot"));
        assert_eq!(new.lines().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
