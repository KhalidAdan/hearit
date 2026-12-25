//! Where hearit's companions live — resolved at RUNTIME, so the same exe
//! works from the repo, from a CI artifact, or from an installer. Nothing
//! is compiled in. There are two:
//!
//! - `caramel\` — the voice's server and its setup script. Small, and it
//!   ships with every hearit: next to hearit.exe, or in the repo.
//! - `sidecar\caramel\` — the voice itself: a private Python, PyTorch, and
//!   the weights. Gigabytes, installed once (docs/sidecar.md).
//!
//! Both are found by walking up from the exe (target\debug and
//! target\release are inside the repo), and everything is passed to the
//! sidecar explicitly, so nothing depends on the working directory.

use std::path::{Path, PathBuf};

/// The app config dir, made if it's missing: settings.json, engine.log and
/// dead-air-log.csv live here, so the whole story sits in one folder.
pub fn config_dir() -> Option<PathBuf> {
    let dir = dirs::config_dir()?.join("dev.khalid.hearit");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Walk from `start` up through its ancestors to the first that has `name`.
fn find_from(start: &Path, name: &str) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(name))
        .find(|found| found.exists())
}

fn exe_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

/// One of the files that ship in `caramel\`.
pub fn shipped(file: &str) -> Result<PathBuf, String> {
    exe_dir()
        .and_then(|dir| find_from(&dir, "caramel"))
        .map(|dir| dir.join(file))
        .filter(|path| path.exists())
        .ok_or_else(|| format!("caramel\\{file} is missing — install hearit again"))
}

/// The installed voice.
pub struct Voice {
    pub python: PathBuf,
    pub weights: PathBuf,
}

pub fn voice() -> Result<Voice, String> {
    let home = voice_home();
    let voice = Voice {
        python: home.join("python").join("python.exe"),
        weights: home.join("weights"),
    };
    // Setup writes this file last, so a half-finished install doesn't count.
    let installed = voice.python.exists() && voice.weights.join("model.safetensors").exists();
    installed
        .then_some(voice)
        .ok_or_else(|| "the voice isn't installed — right-click here to install it".into())
}

/// Where the voice is, or where setup should put it: HEARIT_VOICE if it is
/// set, else in the `sidecar` folder next to hearit.exe or above it. A
/// hearit installed where only an administrator can write keeps its voice
/// in the user's own app data instead.
pub fn voice_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HEARIT_VOICE") {
        return home.into();
    }
    let exe_dir = exe_dir().unwrap_or_default();
    let sidecar = find_from(&exe_dir, "sidecar").unwrap_or_else(|| exe_dir.join("sidecar"));
    let home = sidecar.join("caramel");
    if std::fs::create_dir_all(&home).is_ok() {
        return home;
    }
    dirs::data_local_dir()
        .unwrap_or_default()
        .join("hearit")
        .join("sidecar")
        .join("caramel")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_companion_in_an_ancestor() {
        let root = std::env::temp_dir().join("hearit-paths-test");
        let deep = root.join("target").join("release");
        std::fs::create_dir_all(root.join("stuff")).unwrap();
        std::fs::create_dir_all(&deep).unwrap();

        assert_eq!(find_from(&deep, "stuff"), Some(root.join("stuff")));
        assert_eq!(find_from(&deep, "definitely-not-real"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_voice_server_ships_from_the_repo() {
        assert!(shipped("server.py").is_ok());
        assert!(shipped("setup.ps1").is_ok());
        assert!(shipped("nothing.txt").is_err());
    }
}
