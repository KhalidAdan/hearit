//! The engine's keeper: the Caramel-2 sidecar's lifecycle. Started at boot,
//! put to sleep when the coordinator says so (idle timer) or the tray asks,
//! woken by the next press, killed at exit — and, via a Windows job object,
//! killed by the OS itself if hearit dies any less politely. Sleeping gives
//! back ~3GB of VRAM; waking costs seconds, absorbed by the patience in
//! synth.rs. The user never manages any of this — the key always works.

use crate::coordinator::Event;
use crate::{diag, paths, synth, windows, App};
use std::fs::File;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A first start reads gigabytes from a cold disk. After this long, it's
/// not slow, it's stuck.
const WAKE_LIMIT: Duration = Duration::from_secs(180);

/// What the sidecar slot actually holds, as the OS tells it — not as we
/// hope. v0.2.4 collapsed Alive and Dead into `is_some()`, and that
/// collapse was the 2026-08-04 wake failure: an engine that died outside
/// sleep()'s control left its corpse in the slot, and every wake press
/// no-opped against it until the whole app was restarted. Classification
/// is its own function so the tests can hold a real corpse up to it.
#[derive(Debug)]
enum ChildState {
    /// Nothing held — spawn freely.
    Absent,
    /// Running right now (it may of course die right after answering).
    Alive,
    /// Held but exited: the corpse. The status says how it died.
    Dead(ExitStatus),
    /// try_wait failed; the handle can't be trusted.
    Unknown(String),
}

fn child_state(slot: &mut Option<Child>) -> ChildState {
    match slot.as_mut().map(Child::try_wait) {
        None => ChildState::Absent,
        Some(Ok(None)) => ChildState::Alive,
        Some(Ok(Some(status))) => ChildState::Dead(status),
        Some(Err(e)) => ChildState::Unknown(e.to_string()),
    }
}

/// Kill any engine left over from a previous hearit that died without
/// cleaning up. Called once at boot, before the first start.
pub fn reap_stale() {
    let Ok(voice) = paths::voice() else { return };
    for pid in windows::reap(&voice.python) {
        diag::log(&format!(
            "reaped a stale engine (pid {pid}) from a previous run"
        ));
    }
}

/// Start the engine. Idempotent: a running engine is left alone, so every
/// press can call this without thinking. Failures land in engine.log and on
/// the tray tooltip, because for an installer-launched instance those are
/// the only surfaces that exist.
pub fn start(app: &App) {
    if let Err(e) = try_start(app) {
        fail(app, &e);
    }
}

fn fail(app: &App, why: &str) {
    diag::log(&format!("engine failed: {why}"));
    app.tray_says(&format!("hearit — {why}"));
    app.tell(Event::EngineFailed);
}

fn try_start(app: &App) -> Result<(), String> {
    let mut slot = app.engine.lock().unwrap();
    match child_state(&mut slot) {
        ChildState::Absent => {}
        ChildState::Alive => return Ok(()),
        ChildState::Dead(status) => diag::log(&format!(
            "engine died unnoticed ({status}) — starting another; voice.log has its last words"
        )),
        ChildState::Unknown(e) => {
            diag::log(&format!("engine state unknowable ({e}) — starting another"));
        }
    }
    // Whatever we held is dead or unknowable: reap it and start fresh.
    kill(slot.take());

    let voice = paths::voice()?;
    let mut command = Command::new(&voice.python);
    // -E -s: nobody else's Python settings or packages. -B: leave no
    // __pycache__ next to an installed hearit.
    command
        .args(["-E", "-s", "-B"])
        .arg(paths::shipped("server.py")?)
        .arg("--weights")
        .arg(&voice.weights)
        .args(["--port", &synth::PORT.to_string()]);
    // The engine's own words, kept: a CUDA failure prints in the moments
    // before the process is gone, and an installed instance has no console.
    // A fresh file per start — always the LAST engine's story.
    let log = paths::config_dir().and_then(|dir| File::create(dir.join("voice.log")).ok());
    if let Some(log) = log {
        if let Ok(copy) = log.try_clone() {
            command.stdout(Stdio::from(copy));
        }
        command.stderr(Stdio::from(log));
    }
    let child = windows::hide_console(&mut command)
        .spawn()
        .map_err(|e| format!("the voice didn't start: {e}"))?;
    // Logged, not fatal: the engine still works, it's just back to trusting
    // the exit handler (and the next boot's reap).
    if let Err(e) = windows::dies_with_us(&child) {
        diag::log(e);
    }
    diag::log(&format!("engine waking (pid {})", child.id()));
    *slot = Some(child);
    crate::RUNTIME.spawn(warm_up(app.clone(), Instant::now()));
    Ok(())
}

/// Put the engine to sleep: kill the process, free the VRAM. The next press
/// wakes it.
pub fn sleep(app: &App) {
    let engine = app.engine.lock().unwrap().take();
    if engine.is_some() {
        kill(engine);
        diag::log("engine sleeping — VRAM freed");
        app.tell(Event::EngineAsleep);
    }
}

/// The polite version of the job object, for a clean exit.
pub fn stop(app: &App) {
    kill(app.engine.lock().unwrap().take());
}

fn kill(engine: Option<Child>) {
    if let Some(mut engine) = engine {
        let _ = engine.kill();
        // Wait it out, so "VRAM freed" is true, not hopeful.
        let _ = engine.wait();
    }
}

/// Warm the engine with a throwaway sentence, so the first real press of
/// the day speaks as fast as the hundredth. The port opens once the model is
/// loaded, so the first answer doubles as the readiness probe; the second is
/// the first at full speed, and says how fast that is on this machine.
async fn warm_up(app: App, started: Instant) {
    const PROBE: &str = "Select some text, press the key, and hear it read aloud.";
    let voice = app.settings.lock().unwrap().voice;
    let probe = || synth::speak(PROBE, voice, Duration::ZERO, drop);
    while started.elapsed() < WAKE_LIMIT {
        let state = child_state(&mut app.engine.lock().unwrap());
        match state {
            // Put to sleep, or the app is on its way out.
            ChildState::Absent => return,
            ChildState::Dead(status) => {
                // Take the corpse out, so the next press starts a new one.
                app.engine.lock().unwrap().take();
                return fail(
                    &app,
                    &format!("the voice died waking up ({status}) — see voice.log"),
                );
            }
            ChildState::Alive | ChildState::Unknown(_) => {}
        }
        if probe().await.is_ok() {
            let pace = probe().await.map_or(0.0, |spoken| spoken.pace());
            *app.pace.lock().unwrap() = pace;
            diag::log(&format!(
                "engine warm in {:.1}s — makes {pace:.1}s of voice per second",
                started.elapsed().as_secs_f32()
            ));
            app.tray_says(&crate::tray::hint());
            app.tell(Event::EngineReady);
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    fail(&app, "the voice never woke up — see voice.log");
}

// The 2026-08-04 regression, pinned with real processes: v0.2.4 decided
// "running" by `is_some()`, so an engine that died outside sleep()'s
// control left a corpse the wake press would no-op against forever.
// These tests hold actual corpses and actual live children up to
// child_state — the seam both try_start and warm_up now trust.
#[cfg(test)]
mod tests {
    use super::*;

    /// A just-spawned process needs a moment to die; poll until the OS
    /// calls it dead (10s is far beyond generous for `cmd /C exit`).
    fn classify_until_dead(slot: &mut Option<Child>) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match child_state(slot) {
                ChildState::Dead(status) => return status,
                _ if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                state => panic!("child never became a corpse: {state:?}"),
            }
        }
    }

    #[test]
    fn an_empty_slot_is_absent() {
        assert!(matches!(child_state(&mut None), ChildState::Absent));
    }

    #[test]
    fn a_corpse_is_not_a_running_engine() {
        // An engine that died moments after spawn, exit code and all —
        // the exact shape v0.2.4 mistook for "running" because the slot
        // was still Some.
        let child = Command::new("cmd").args(["/C", "exit", "7"]).spawn();
        let mut slot = Some(child.unwrap());
        let status = classify_until_dead(&mut slot);
        assert_eq!(status.code(), Some(7), "the corpse keeps its exit code");
        // Asking again still says Dead: classification is stable, so the
        // respawn path can log AND reap without racing itself.
        assert!(matches!(child_state(&mut slot), ChildState::Dead(_)));
    }

    #[test]
    fn a_live_engine_is_left_alone_and_a_killed_one_is_not() {
        // ~29s of life — plenty to observe Alive, nowhere near test-slow.
        let child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn();
        let mut slot = Some(child.unwrap());
        assert!(matches!(child_state(&mut slot), ChildState::Alive));
        // The same seam sees the death sleep() causes.
        let running = slot.as_mut().unwrap();
        running.kill().unwrap();
        let _ = running.wait();
        assert!(matches!(child_state(&mut slot), ChildState::Dead(_)));
    }
}
