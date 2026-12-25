//! hearit — the key that speaks.
//!
//! sayit's pipeline run backwards: where sayit ends by injecting text at
//! your cursor, hearit begins by lifting text from your selection. One
//! process, no web view. Rust modules own the four pipeline stages (hotkey,
//! grab, synth, speak) because that's where the OS is; coordinator.rs owns
//! the state machine and decides what happens next; the sidecar thinks.
//! This file holds what they share and carries out the coordinator's
//! decisions.

// Prevents an additional console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod coordinator;
mod diag;
mod gap;
mod grab;
mod hotkey;
mod normalize;
mod numbers;
mod paths;
mod pill;
mod sentences;
mod settings;
mod setup;
mod sidecar;
mod speak;
mod stretch;
mod synth;
mod tray;
mod update;
mod windows;

use coordinator::{Coordinator, Effect, Event};
use rune::{AppSpec, ColorScheme};
use std::process::Child;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use stretch::Stretch;
use tokio::task::JoinHandle;

/// Everything hearit owns. There is one of these, shared by every thread.
struct Hearit {
    /// The coordinator's inbox. Use `tell`.
    events: Sender<Event>,
    /// The hidden window that hosts the event loop.
    window: rune::AppHandle<()>,
    pill: rune::OverlayHandle<pill::Pill>,
    tray: Mutex<Option<rune::Tray>>,
    settings: Mutex<settings::Settings>,
    speaker: speak::Speaker,
    /// The take being made. Aborting it hangs up on the engine.
    making: Mutex<Option<JoinHandle<()>>>,
    engine: Mutex<Option<Child>>,
    /// Seconds of voice the engine makes per second on this machine.
    pace: Mutex<f32>,
    update: Mutex<Option<update::Update>>,
}

type App = Arc<Hearit>;

impl Hearit {
    /// Tell the coordinator something happened. Never waits.
    fn tell(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn tray_says(&self, text: &str) {
        if let Some(tray) = self.tray.lock().unwrap().as_ref() {
            tray.set_tooltip(text);
        }
    }
}

/// Runs the few async jobs (they are all HTTP).
static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Runtime::new().expect("cannot start the async runtime"));

fn main() {
    if windows::already_running() {
        eprintln!("[hearit] another hearit is already running — not starting a second engine");
        return;
    }
    // The first line of every boot, durably: version and exe path. When an
    // installer-launched instance misbehaves (2026-08-04: one booted,
    // slept, and couldn't wake its engine), engine.log shows which binary
    // booted, when, and what the engine did next.
    let exe = std::env::current_exe().map_or("?".into(), |exe| exe.display().to_string());
    diag::log(&format!("boot — v{} from {exe}", env!("CARGO_PKG_VERSION")));
    if let Err(e) = run() {
        diag::log(&e);
    }
}

fn run() -> Result<(), String> {
    let (speaker, heard) = speak::open()?;
    let settings = settings::load();
    let coordinator = Coordinator::new(settings.idle_minutes);
    let (events, inbox) = channel();

    // Nobody ever sees this window: hearit lives in the tray, and only the
    // pill comes out.
    let spec = AppSpec::without_init("hearit", (1.0, 1.0), |(), _| rune::el());
    let mut host = rune::App::new(spec)
        .app_id("dev.khalid.hearit")
        .color_scheme(ColorScheme::Dark)
        .windowless();
    let app = Arc::new(Hearit {
        window: host.handle(),
        pill: pill::attach(&mut host, events.clone()),
        events,
        tray: Mutex::default(),
        settings: Mutex::new(settings),
        speaker,
        making: Mutex::default(),
        engine: Mutex::default(),
        pace: Mutex::default(),
        update: Mutex::default(),
    });
    *app.tray.lock().unwrap() = Some(tray::build(&app)?);
    speak::monitor(app.clone(), heard);
    std::thread::spawn({
        let app = app.clone();
        move || coordinate(&app, coordinator, &inbox)
    });
    // The rest of the boot waits for the event loop, because claiming a
    // global key needs it running, and then stays off it.
    app.window.update_if({
        let app = app.clone();
        move |_, _| {
            std::thread::spawn(move || finish_boot(&app));
            false
        }
    });

    host.init(|| ()).run();

    // One durable line per clean exit: in engine.log it separates "the app
    // quit" from "the app vanished" when reading a timeline after the fact.
    diag::log("exiting");
    sidecar::stop(&app);
    // Last, because the installer replaces what is running here.
    update::install_if_staged(&app);
    Ok(())
}

fn finish_boot(app: &App) {
    // The update check starts BEFORE the sidecar: a broken sidecar must
    // never be able to block the update that fixes it.
    RUNTIME.spawn(update::check_and_stage(app.clone()));
    match hotkey::claim(app) {
        Ok(()) => println!("[hearit] speak key on {}", hotkey::SPEAK_KEY),
        Err(e) => {
            diag::log(&e);
            app.tray_says(&format!("hearit — {e}"));
        }
    }
    // A previous hearit that died uncleanly may have left its engine
    // behind, still holding VRAM and the port. Clear it before starting
    // ours, or we'd run two.
    sidecar::reap_stale();
    // A missing voice is a visible condition, not a boot failure: the tray
    // says so, and the next press tries again.
    sidecar::start(app);
}

/// The coordinator's thread: take one event (or reach a deadline), decide,
/// do. Decisions happen one at a time, in order.
fn coordinate(app: &App, mut coordinator: Coordinator, inbox: &Receiver<Event>) {
    loop {
        let event = match coordinator.next_deadline() {
            Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let effects = match event {
            Ok(event) => coordinator.event(event, Instant::now()),
            Err(RecvTimeoutError::Timeout) => coordinator.tick(Instant::now()),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for effect in effects {
            perform(app, effect);
        }
    }
}

/// Carry out one decision. What takes a while runs elsewhere and reports
/// back as an event.
fn perform(app: &App, effect: Effect) {
    match effect {
        Effect::Grab { pressed_ms } => {
            let app = app.clone();
            std::thread::spawn(move || {
                app.tell(Event::Grabbed {
                    pressed_ms,
                    result: grab::grab(),
                });
            });
        }
        Effect::Speak { take, sentences } => {
            hush(app);
            app.speaker.begin(take);
            let job = {
                let app = app.clone();
                async move {
                    match speak_all(&app, take, &sentences).await {
                        Ok(()) => app.speaker.complete(take),
                        Err(why) => app.tell(Event::Failed { take, why }),
                    }
                }
            };
            *app.making.lock().unwrap() = Some(RUNTIME.spawn(job));
        }
        Effect::Silence => hush(app),
        Effect::Pill(visible) => pill::show(app, visible),
        Effect::StartEngine => sidecar::start(app),
        Effect::SleepEngine => sidecar::sleep(app),
        Effect::LogGap(gap) => gap.log(),
    }
}

/// Silence, now: what is playing, and what is still being made.
fn hush(app: &App) {
    app.speaker.stop();
    if let Some(job) = app.making.lock().unwrap().take() {
        job.abort();
    }
}

/// How long a press waits for an engine that is still waking up.
const PATIENCE: Duration = Duration::from_secs(90);

/// Make a take's sentences one after another, each queued behind the last.
async fn speak_all(app: &App, take: u64, sentences: &[String]) -> Result<(), String> {
    let mut started = false;
    for (index, sentence) in sentences.iter().enumerate() {
        let (voice, speed) = {
            let settings = app.settings.lock().unwrap();
            (settings.voice, settings.speed)
        };
        let mut play = |mut samples: Vec<f32>| {
            if !started {
                // The voice breathes in before it speaks. Between sentences
                // that is a pause; before the first it is dead air.
                samples.drain(..speak::silence_before(&samples));
            }
            if app.speaker.add(take, samples) && !started {
                started = true;
                let at_ms = hotkey::now_ms();
                app.tell(Event::Started { take, at_ms });
            }
        };
        let mut stretch = Stretch::new(speed);
        let mut held = Vec::new();
        let mut enough = head_start(sentence, *app.pace.lock().unwrap(), speed);
        let spoken = synth::speak(sentence, voice, PATIENCE, |samples| {
            held.extend(stretch.push(&samples));
            if held.len() >= enough {
                enough = 0;
                play(std::mem::take(&mut held));
            }
        })
        .await?;
        held.extend(stretch.finish());
        play(held);
        println!(
            "[timing] sentence {}: wait {}ms · first sound {}ms · done {}ms → {:.1}s of audio for {} chars",
            index + 1,
            spoken.engine_wait_ms,
            spoken.first_sound_ms,
            spoken.total_ms,
            spoken.audio_ms as f32 / 1000.0,
            sentence.len(),
        );
        if index == 0 {
            app.tell(Event::FirstSentence { take, spoken });
        }
    }
    Ok(())
}

/// How many samples of a sentence to have in hand before playing it, so
/// that the listener never catches up with the engine. A voice that stops
/// to breathe mid-word is worse than one that starts a moment later. An
/// engine well ahead of the listener needs none; one of unknown pace needs
/// the lot.
fn head_start(sentence: &str, pace: f32, speed: f32) -> usize {
    // A slow talker's guess at its length, so as not to guess short.
    let heard_seconds = sentence.chars().count() as f32 / 12.0 / speed;
    // Count on four fifths of the pace: the card has other work to do.
    let kept_up = (0.8 * pace / speed).min(1.0);
    (heard_seconds * (1.0 - kept_up) * speak::SAMPLE_RATE as f32) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fast_engine_plays_at_once_and_a_slow_one_gets_a_head_start() {
        // 24 characters: two seconds, spoken slowly.
        let sentence = "Two seconds, more or so.";
        let seconds =
            |pace, speed| head_start(sentence, pace, speed) as f32 / speak::SAMPLE_RATE as f32;
        let about = |seconds: f32, expected: f32| assert!((seconds - expected).abs() < 0.001);
        about(seconds(2.0, 1.0), 0.0);
        about(seconds(1.0, 1.0), 0.4);
        // Listening faster uses it up faster.
        about(seconds(2.0, 2.0), 0.2);
        // Not measured yet.
        about(seconds(0.0, 1.0), 2.0);
    }
}
