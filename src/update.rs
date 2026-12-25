//! Self-update from GitHub Releases, the invisible way. On Windows,
//! installing runs the release's own installer, which requires the app to
//! close; install-at-boot therefore makes the app vanish seconds after
//! launch whenever a release shipped overnight (observed on this machine,
//! v0.1.x). So: DOWNLOAD at boot, INSTALL on the way out. "Never restart
//! out from under the user", kept to the letter. Nothing the release key
//! didn't sign is ever installed; the private key lives only in ~/.tauri
//! and GitHub secrets.

use crate::{diag, windows, App};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use std::collections::HashMap;
use std::path::Path;

/// Written by the release workflow, in the format every hearit since the
/// first updater reads: an older install finds this build in it, and this
/// build finds the next one.
const MANIFEST_URL: &str =
    "https://github.com/KhalidAdan/hearit/releases/latest/download/latest.json";
const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEM0NjREMzBGNTc3MDlDMzUKUldRMW5IQlhEOU5reEZzNG1sMzNubkpoblNBQjRtbGc0S1hIendRbXNCQ1kxNGY4TTZXSFJFY3YK";

#[derive(serde::Deserialize)]
struct Manifest {
    version: String,
    /// Keyed by target, e.g. "windows-x86_64-nsis".
    platforms: HashMap<String, Download>,
}

#[derive(serde::Deserialize)]
struct Download {
    url: String,
    signature: String,
}

/// A newer hearit, downloaded and verified, waiting for this one to quit.
pub struct Update {
    version: String,
    installer: Vec<u8>,
}

pub async fn check_and_stage(app: App) {
    let Some(update) = fetch(targets()).await else {
        return;
    };
    diag::log(&format!(
        "[update] v{} downloaded — installs on quit",
        update.version
    ));
    *app.update.lock().unwrap() = Some(update);
}

/// The release entries that fit this install, best first. An update must
/// come from the same kind of installer as the install it replaces; the
/// setup exe leaves its uninstaller beside us and the msi doesn't.
fn targets() -> &'static [&'static str] {
    let by_setup_exe =
        std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").exists());
    if by_setup_exe {
        &["windows-x86_64-nsis", "windows-x86_64"]
    } else {
        &["windows-x86_64-msi", "windows-x86_64"]
    }
}

/// The last thing hearit ever does: the app is already on its way down, so
/// the installer's close-the-app requirement is satisfied for free.
pub fn install_if_staged(app: &App) {
    if let Some(update) = app.update.lock().unwrap().take() {
        // Durable on purpose: in engine.log this line is the boundary
        // between "the old instance" and "the installer-launched one" —
        // the exact seam the 2026-08-04 wake failure lived behind.
        diag::log(&format!("[update] installing v{} on exit", update.version));
        if let Err(e) = install(&update) {
            diag::log(&format!("[update] install failed: {e}"));
        }
    }
}

fn install(update: &Update) -> Result<(), String> {
    let name = format!("hearit-{}-{}", update.version, std::process::id());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // An exe starts with "MZ". The msi has to be opened by msiexec.
    let is_exe = update.installer.starts_with(b"MZ");
    let installer = dir.join(if is_exe { "hearit.exe" } else { "hearit.msi" });
    std::fs::write(&installer, &update.installer).map_err(|e| e.to_string())?;

    if is_exe {
        // Show progress only (/P), start hearit again after (/R).
        return windows::open(&installer, "/P /R /UPDATE /ARGS");
    }
    let system = std::env::var_os("SYSTEMROOT").unwrap_or_else(|| r"C:\Windows".into());
    let msiexec = Path::new(&system).join(r"System32\msiexec.exe");
    let arguments = format!(
        r#"/i "{}" /passive /promptrestart AUTOLAUNCHAPP=True LAUNCHAPPARGS="""#,
        installer.display()
    );
    windows::open(&msiexec, &arguments)
}

/// Fetch what's newer than this build, if anything is. `targets` names the
/// manifest entries this install can use, best first.
async fn fetch(targets: &[&str]) -> Option<Update> {
    let (version, download) = match check(targets).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            println!("[update] up to date");
            return None;
        }
        Err(e) => {
            eprintln!("[update] check failed (offline is fine): {e}");
            return None;
        }
    };
    diag::log(&format!("[update] v{version} available — downloading"));
    match get(&download).await {
        Ok(installer) => Some(Update { version, installer }),
        Err(e) => {
            diag::log(&format!("[update] download failed: {e}"));
            None
        }
    }
}

async fn check(targets: &[&str]) -> Result<Option<(String, Download)>, String> {
    let manifest = request(MANIFEST_URL)
        .await?
        .json::<Manifest>()
        .await
        .map_err(|e| e.to_string())?;
    pick(manifest, env!("CARGO_PKG_VERSION"), targets)
}

fn pick(
    mut manifest: Manifest,
    current: &str,
    targets: &[&str],
) -> Result<Option<(String, Download)>, String> {
    let version = manifest.version.trim_start_matches('v').to_string();
    let newest = Version::parse(&version).map_err(|e| e.to_string())?;
    let current = Version::parse(current).map_err(|e| e.to_string())?;
    if newest <= current {
        return Ok(None);
    }
    targets
        .iter()
        .find_map(|target| manifest.platforms.remove(*target))
        .map(|download| Some((version, download)))
        .ok_or_else(|| format!("the release has none of {targets:?}"))
}

async fn get(download: &Download) -> Result<Vec<u8>, String> {
    let bytes = request(&download.url)
        .await?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    verify(&bytes, &download.signature)?;
    Ok(bytes.into())
}

async fn request(url: &str) -> Result<reqwest::Response, String> {
    reqwest::Client::builder()
        .user_agent(concat!("hearit/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())
}

/// Is `data` signed by the release key? Both the key and the signature
/// travel as base64 around minisign's own text format.
fn verify(data: &[u8], signature: &str) -> Result<(), String> {
    let text = |encoded: &str| {
        let bytes = BASE64_STANDARD
            .decode(encoded.trim())
            .map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    };
    let key = PublicKey::decode(&text(PUBLIC_KEY)?).map_err(|e| e.to_string())?;
    let signature = Signature::decode(&text(signature)?).map_err(|e| e.to_string())?;
    key.verify(data, &signature, true)
        .map_err(|e| format!("signature check failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_is_signed_with_the_key_this_build_trusts() {
        assert!(include_str!("../tauri.conf.json").contains(PUBLIC_KEY));
    }

    /// The shape of the real manifests.
    fn manifest(version: &str) -> Manifest {
        serde_json::from_str(&format!(
            r#"{{
                "version": "{version}",
                "notes": "",
                "pub_date": "2026-01-01T00:00:00Z",
                "platforms": {{
                    "windows-x86_64": {{ "url": "https://x/any.msi", "signature": "a" }},
                    "windows-x86_64-nsis": {{ "url": "https://x/setup.exe", "signature": "b" }}
                }}
            }}"#
        ))
        .unwrap()
    }

    fn picked(version: &str, targets: &[&str]) -> Option<String> {
        pick(manifest(version), "0.7.0", targets)
            .unwrap()
            .map(|(_, download)| download.url)
    }

    #[test]
    fn only_a_newer_version_is_an_update() {
        let targets = ["windows-x86_64"];
        assert_eq!(picked("0.7.0", &targets), None);
        assert_eq!(picked("0.6.9", &targets), None);
        assert!(picked("0.7.1", &targets).is_some());
        assert!(picked("v0.10.0", &targets).is_some());
    }

    #[test]
    fn the_best_target_wins_and_the_plain_one_is_the_fallback() {
        let url = picked("1.0.0", &["windows-x86_64-nsis", "windows-x86_64"]);
        assert_eq!(url.as_deref(), Some("https://x/setup.exe"));
        let url = picked("1.0.0", &["windows-x86_64-msi", "windows-x86_64"]);
        assert_eq!(url.as_deref(), Some("https://x/any.msi"));
    }

    #[test]
    fn a_release_without_our_target_is_an_error() {
        assert!(pick(manifest("1.0.0"), "0.7.0", &["linux-x86_64"]).is_err());
    }

    #[test]
    fn the_key_parses_and_garbage_is_refused() {
        // A well-formed signature by someone else's key: right shape, wrong key.
        let stranger = "untrusted comment: signature from minisign secret key\n\
            RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
            trusted comment: timestamp:1555779966\tfile:test\n\
            QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";
        let refused = verify(b"test", &BASE64_STANDARD.encode(stranger)).unwrap_err();
        assert!(refused.starts_with("signature check failed"), "{refused}");
        assert!(verify(b"test", "not base64!").is_err());
    }
}
