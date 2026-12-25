//! Stage 4: the voice out loud. Everyone else adds to a queue or empties
//! it, so "silence on demand" is clearing a list. One thread plays it, and
//! holds the audio device only while there is something to say: an open
//! device costs CPU, keeps the PC awake, and is stuck with whichever
//! speaker was there when it opened.
//!
//! The pill's honesty also lives here: every sample that leaves for the
//! speaker is also sent to a monitor thread, which runs a small FFT over
//! the newest slice ~30 times a second — the pill draws what is actually
//! playing, not an animation that looks alive.

use crate::coordinator::Event;
use crate::pill::{self, Heights, BANDS, ROWS};
use crate::App;
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Caramel-2's native output rate. Playback, the speed control and the
/// pill's band math all assume it.
pub const SAMPLE_RATE: u32 = 48_000;

/// How much the audio thread takes from the queue at a time: ~5ms, which is
/// also how long a stopped voice can linger.
const BATCH: usize = 256;

/// ~30Hz. Anything faster is invisible at 6 rows of resolution.
const FRAME: Duration = Duration::from_millis(33);

/// Consecutive silent frames before playback counts as over — ~330ms of
/// grace, so a hiccup between sentences doesn't flicker the pill.
const DONE_FRAMES: u32 = 10;

// ---- the queue ---------------------------------------------------------

/// The take when there is none. The coordinator counts from 1.
const NOBODY: u64 = 0;

#[derive(Default)]
struct Queue {
    /// The take being spoken. Audio made for any other is refused, which is
    /// what makes "the new selection wins, instantly" true even when an old
    /// sentence is still being made.
    take: u64,
    samples: VecDeque<f32>,
    /// The take's last sample is in: when the queue runs dry, it's over.
    complete: bool,
}

#[derive(Clone, Default)]
pub struct Speaker(Arc<Shared>);

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    take_changed: Condvar,
}

impl Speaker {
    /// Silence whatever is playing and make room for `take`.
    pub fn begin(&self, take: u64) {
        *self.queue() = Queue {
            take,
            ..Queue::default()
        };
        self.0.take_changed.notify_all();
    }

    /// Silence on demand. Nothing can speak up for nobody.
    pub fn stop(&self) {
        self.begin(NOBODY);
    }

    /// Queue some of `take`'s audio. False if there was nothing to queue, or
    /// that take has been stopped.
    pub fn add(&self, take: u64, samples: Vec<f32>) -> bool {
        let mut queue = self.queue();
        let wanted = queue.take == take && !samples.is_empty();
        if wanted {
            queue.samples.extend(samples);
        }
        wanted
    }

    /// `take` has nothing more to say.
    pub fn complete(&self, take: u64) {
        let mut queue = self.queue();
        queue.complete = queue.take == take;
    }

    /// The take that just played to its end, reported once.
    fn finished(&self) -> Option<u64> {
        let mut queue = self.queue();
        let over = queue.complete && queue.samples.is_empty();
        over.then(|| {
            self.0.take_changed.notify_all();
            std::mem::take(&mut *queue).take
        })
    }

    /// Sleep until the take is one that will do.
    fn wait_for(&self, will_do: impl Fn(u64) -> bool) -> u64 {
        self.0
            .take_changed
            .wait_while(self.queue(), |queue| !will_do(queue.take))
            .unwrap()
            .take
    }

    fn is_speaking(&self) -> bool {
        self.queue().take != NOBODY
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.0.queue.lock().unwrap()
    }
}

/// How many samples pass before anything can be heard, less a hair so the
/// first consonant keeps its edge.
pub fn silence_before(samples: &[f32]) -> usize {
    const AUDIBLE: f32 = 0.01;
    const EDGE: usize = SAMPLE_RATE as usize / 50;
    samples
        .iter()
        .position(|sample| sample.abs() > AUDIBLE)
        .map_or(samples.len(), |heard| heard.saturating_sub(EDGE))
}

// ---- the audio thread --------------------------------------------------

/// The endless sound the audio device plays.
struct Voice {
    speaker: Speaker,
    batch: std::vec::IntoIter<f32>,
    /// Everything that isn't silence, for the pill.
    heard: Sender<Vec<f32>>,
}

impl Voice {
    fn next_batch(&self) -> Vec<f32> {
        let mut queue = self.speaker.queue();
        if queue.samples.is_empty() {
            return vec![0.0; BATCH];
        }
        let end = queue.samples.len().min(BATCH);
        let batch: Vec<f32> = queue.samples.drain(..end).collect();
        let _ = self.heard.send(batch.clone());
        batch
    }
}

impl Iterator for Voice {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        self.batch.next().or_else(|| {
            self.batch = self.next_batch().into_iter();
            self.batch.next()
        })
    }
}

impl rodio::Source for Voice {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Play whatever is said, for the app's lifetime. rodio's OutputStream
/// can't leave the thread that made it, so this one opens, holds and drops
/// it.
pub fn start(app: &App) {
    let (heard, monitor) = channel();
    std::thread::spawn({
        let app = app.clone();
        move || loop {
            let take = app.speaker.wait_for(|take| take != NOBODY);
            match play(&app.speaker, heard.clone()) {
                Ok(_stream) => {
                    app.speaker.wait_for(|take| take == NOBODY);
                }
                Err(why) => {
                    app.tell(Event::Failed { take, why });
                    app.speaker.wait_for(|next| next != take);
                }
            }
        }
    });
    std::thread::spawn({
        let app = app.clone();
        move || loop {
            app.speaker.wait_for(|take| take != NOBODY);
            watch(&app, &monitor);
        }
    });
}

fn play(speaker: &Speaker, heard: Sender<Vec<f32>>) -> Result<rodio::OutputStream, String> {
    let voice = Voice {
        speaker: speaker.clone(),
        batch: Vec::new().into_iter(),
        heard,
    };
    let (stream, handle) =
        rodio::OutputStream::try_default().map_err(|e| format!("no audio output device: {e}"))?;
    handle
        .play_raw(voice)
        .map_err(|e| format!("audio output failed: {e}"))?;
    Ok(stream)
}

// ---- the monitor -------------------------------------------------------

/// Feed the pill until the voice stops, and notice when a take has played
/// to its end.
fn watch(app: &App, heard: &Receiver<Vec<f32>>) {
    let mut spectrum = Spectrum::new();
    let mut silent_frames = 0;
    while app.speaker.is_speaking() {
        std::thread::sleep(FRAME);
        let fresh: Vec<f32> = heard.try_iter().flatten().collect();
        if !fresh.is_empty() {
            silent_frames = 0;
            pill::draw(app, spectrum.hear(&fresh));
            continue;
        }
        silent_frames += 1;
        if silent_frames == DONE_FRAMES {
            spectrum = Spectrum::new();
            pill::draw(app, [0; BANDS]);
        }
        if silent_frames >= DONE_FRAMES {
            if let Some(take) = app.speaker.finished() {
                app.tell(Event::Finished { take });
            }
        }
    }
    pill::draw(app, [0; BANDS]);
}

/// FFT window: 2048 samples at 48kHz ≈ 43ms of audio per frame.
const FFT_N: usize = 2048;

/// Log-spaced band edges, tuned for speech: energy concentrates low, and
/// little of interest happens above 5kHz. Linear bins would leave the top
/// of the display dark.
const MIN_HZ: f32 = 80.0;
const MAX_HZ: f32 = 5000.0;

/// Exponential smoothing between frames — the browser AnalyserNode's
/// default, which the first prototypes were tuned against.
const SMOOTHING: f32 = 0.75;

/// Hysteresis as a fraction of one row: a band parked on a cell boundary
/// would otherwise strobe, and at 6 rows that's a sixth of the display.
const HYSTERESIS: f32 = 0.12;

/// The dB window mapped onto the rows. Tuned by ear against real speech,
/// not by theory.
const DB_FLOOR: f32 = -55.0;
const DB_CEIL: f32 = -10.0;

struct Spectrum {
    fft: Arc<dyn Fft<f32>>,
    /// Hann window: tapers the frame's edges so the FFT sees a tone, not
    /// the click of a rectangular cut.
    hann: Vec<f32>,
    bands: [(usize, usize); BANDS],
    /// The newest FFT_N samples.
    recent: Vec<f32>,
    /// Smoothed, 0..1.
    levels: [f32; BANDS],
    heights: Heights,
}

impl Spectrum {
    fn new() -> Self {
        Self {
            fft: FftPlanner::new().plan_fft_forward(FFT_N),
            hann: (0..FFT_N)
                .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / FFT_N as f32).cos()))
                .collect(),
            bands: band_map(),
            recent: vec![0.0; FFT_N],
            levels: [0.0; BANDS],
            heights: [0; BANDS],
        }
    }

    fn hear(&mut self, fresh: &[f32]) -> Heights {
        self.recent.extend(fresh);
        self.recent.drain(..self.recent.len() - FFT_N);
        let mut bins: Vec<Complex<f32>> = self
            .recent
            .iter()
            .zip(&self.hann)
            .map(|(sample, taper)| Complex::from(sample * taper))
            .collect();
        self.fft.process(&mut bins);

        for (band, &(low, high)) in self.bands.iter().enumerate() {
            // MAX across the band's bins, not mean — six rows have no
            // headroom to average consonants away.
            let peak = bins[low..=high]
                .iter()
                .map(|bin| bin.norm() / (FFT_N as f32 / 2.0))
                .fold(0.0, f32::max);
            let db = 20.0 * peak.max(1e-9).log10();
            let level = ((db - DB_FLOOR) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0);
            self.levels[band] = SMOOTHING * self.levels[band] + (1.0 - SMOOTHING) * level;
            self.heights[band] = quantize(self.levels[band], self.heights[band]);
        }
        self.heights
    }
}

/// Log-spaced FFT-bin ranges for each of the 32 bands.
fn band_map() -> [(usize, usize); BANDS] {
    let last = FFT_N / 2 - 1;
    let bin = |hz: f32| hz * FFT_N as f32 / SAMPLE_RATE as f32;
    let edge = |i: usize| MIN_HZ * (MAX_HZ / MIN_HZ).powf(i as f32 / BANDS as f32);
    std::array::from_fn(|i| {
        let low = (bin(edge(i)).floor() as usize).min(last);
        let high = (bin(edge(i + 1)).ceil() as usize).clamp(low, last);
        (low, high)
    })
}

/// Quantize a 0..1 level onto the rows, refusing to move off the previous
/// row unless the value clears the boundary by the hysteresis margin.
fn quantize(level: f32, previous: u8) -> u8 {
    let scaled = level * f32::from(ROWS);
    if (scaled - f32::from(previous)).abs() < 0.5 + HYSTERESIS {
        return previous;
    }
    scaled.round().clamp(0.0, f32::from(ROWS)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_map_is_monotonic_and_in_range() {
        let map = band_map();
        for (i, &(low, high)) in map.iter().enumerate() {
            assert!(low <= high, "band {i}: {low} > {high}");
            assert!(high < FFT_N / 2, "band {i}: {high} out of range");
            if i > 0 {
                assert!(map[i - 1].0 <= low, "band {i} starts before the last");
            }
        }
    }

    #[test]
    fn quantize_commits_through_hysteresis() {
        // A level parked exactly on a boundary must not strobe: from row 3,
        // 3.5+ε stays at 3 until it clears the margin.
        assert_eq!(quantize(3.55 / f32::from(ROWS), 3), 3);
        assert_eq!(quantize(3.75 / f32::from(ROWS), 3), 4);
        assert_eq!(quantize(2.45 / f32::from(ROWS), 3), 3);
        assert_eq!(quantize(2.25 / f32::from(ROWS), 3), 2);
    }

    #[test]
    fn quantize_clamps_to_grid() {
        assert_eq!(quantize(2.0, 0), ROWS); // over-hot input can't overflow
        assert_eq!(quantize(0.0, 1), 0);
    }

    #[test]
    fn a_tone_lights_its_own_band() {
        let hz = 1000.0;
        let tone: Vec<f32> = (0..FFT_N)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / SAMPLE_RATE as f32).sin() * 0.5)
            .collect();
        let mut spectrum = Spectrum::new();
        let mut heights = [0; BANDS];
        for _ in 0..20 {
            heights = spectrum.hear(&tone);
        }
        let loudest = (0..BANDS).max_by_key(|&band| heights[band]).unwrap();
        let (low, high) = spectrum.bands[loudest];
        let hz_of = |bin: usize| bin as f32 * SAMPLE_RATE as f32 / FFT_N as f32;
        assert!(hz_of(low) <= hz && hz <= hz_of(high));
        assert_eq!(heights[0], 0);
        assert_eq!(heights[BANDS - 1], 0);
    }

    fn voice(speaker: &Speaker) -> (Voice, Receiver<Vec<f32>>) {
        let (heard, monitor) = channel();
        let voice = Voice {
            speaker: speaker.clone(),
            batch: Vec::new().into_iter(),
            heard,
        };
        (voice, monitor)
    }

    #[test]
    fn samples_pass_through_untouched_then_silence() {
        let speaker = Speaker::default();
        let (mut voice, heard) = voice(&speaker);
        speaker.begin(1);
        assert!(speaker.add(1, vec![0.1, -0.2]));
        assert!(speaker.add(1, vec![0.3]));
        let played: Vec<f32> = voice.by_ref().take(5).collect();
        assert_eq!(played, [0.1, -0.2, 0.3, 0.0, 0.0]);
        // The pill hears the voice, not the silence.
        assert_eq!(heard.try_iter().flatten().count(), 3);
    }

    #[test]
    fn a_stopped_take_can_never_speak_again() {
        let speaker = Speaker::default();
        speaker.begin(1);
        assert!(speaker.add(1, vec![0.5; 10]));
        speaker.begin(2);
        assert!(!speaker.add(1, vec![0.5; 10]));
        assert!(speaker.queue().samples.is_empty());
        speaker.stop();
        assert!(!speaker.add(2, vec![0.5; 10]));
        speaker.complete(2);
        assert_eq!(speaker.finished(), None);
    }

    #[test]
    fn leading_silence_is_found_but_not_the_first_consonant() {
        let quiet = vec![0.001; 5_000];
        assert_eq!(silence_before(&quiet), 5_000);
        let speech = [&quiet[..], &[0.02, 0.5]].concat();
        assert_eq!(silence_before(&speech), 5_000 - 960);
        assert_eq!(silence_before(&[0.5; 10]), 0);
    }

    #[test]
    fn a_take_finishes_once_and_only_when_complete() {
        let speaker = Speaker::default();
        let (mut voice, _heard) = voice(&speaker);
        speaker.begin(7);
        speaker.add(7, vec![0.5]);
        voice.next();
        // Dry, but more is coming: an underrun, not the end.
        assert_eq!(speaker.finished(), None);
        speaker.add(7, vec![0.5]);
        speaker.complete(7);
        assert_eq!(speaker.finished(), None);
        voice.by_ref().take(BATCH).for_each(drop);
        assert_eq!(speaker.finished(), Some(7));
        assert_eq!(speaker.finished(), None);
    }
}
