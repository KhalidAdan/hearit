//! The coordinator: the state machine that makes hearit's decisions. The
//! whole grammar of the key lives in `grabbed`: nothing selected → stop;
//! the same selection while speaking → stop; a new selection → the new one
//! wins, instantly, no queue, no modes.
//!
//! It also runs the engine's metabolism: awake while you listen, asleep
//! after a few idle minutes (settings.json idle_minutes, default 5), woken
//! by the key itself. The user never manages any of it. The key always
//! works.
//!
//! It is pure. `event` and `tick` take what happened and what time it is,
//! and hand back what to do about it; main.rs does the doing.

use crate::gap::Gap;
use crate::grab::Grab;
use crate::normalize::normalize;
use crate::synth::Spoken;
use crate::{numbers, sentences};
use std::time::{Duration, Instant};

/// Something happened. `at_ms` stamps are wall-clock, taken at the source.
#[derive(Debug)]
pub enum Event {
    Pressed {
        at_ms: u64,
    },
    Grabbed {
        pressed_ms: u64,
        result: Result<Grab, String>,
    },
    /// A take's first sound is on its way to the speaker.
    Started {
        take: u64,
        at_ms: u64,
    },
    /// A take's first sentence is fully made.
    FirstSentence {
        take: u64,
        spoken: Spoken,
    },
    /// A take played to its end.
    Finished {
        take: u64,
    },
    Failed {
        take: u64,
        why: String,
    },
    /// The pill's ✕.
    StopClicked,
    EngineReady,
    EngineAsleep,
    /// It couldn't start, or it died waking up.
    EngineFailed,
}

/// Something to do. In order, and none of them may block the coordinator.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Grab { pressed_ms: u64 },
    StartEngine,
    SleepEngine,
    Speak { take: u64, sentences: Vec<String> },
    Silence,
    Pill(bool),
    LogGap(Gap),
}

/// What is being read aloud right now.
struct Take {
    number: u64,
    /// What was selected, not what we made of it: the key's toggle compares
    /// selections.
    text: String,
    pressed_ms: u64,
    grab_ms: u64,
    sentences: usize,
    /// The dead-air row needs both of these, and they arrive in either
    /// order. It is written once, when the second one lands.
    started_ms: Option<u64>,
    first: Option<Spoken>,
}

pub struct Coordinator {
    /// Some while speaking.
    take: Option<Take>,
    /// Numbers the takes. Never reused, so an answer meant for an old take
    /// is recognised and dropped.
    takes: u64,
    /// Only a warm engine is ever put to sleep.
    engine_ready: bool,
    /// None: never sleep.
    idle: Option<Duration>,
    sleep_at: Option<Instant>,
}

impl Coordinator {
    pub fn new(idle_minutes: u64) -> Self {
        Self {
            take: None,
            takes: 0,
            engine_ready: false,
            idle: (idle_minutes > 0).then(|| Duration::from_secs(idle_minutes * 60)),
            sleep_at: None,
        }
    }

    /// When to call `tick`, if nothing happens before then.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.sleep_at
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        if self.sleep_at.is_some_and(|at| now >= at) {
            self.sleep_at = None;
            return vec![Effect::SleepEngine];
        }
        Vec::new()
    }

    pub fn event(&mut self, event: Event, now: Instant) -> Vec<Effect> {
        match event {
            Event::Pressed { at_ms } => vec![Effect::Grab { pressed_ms: at_ms }],
            Event::Grabbed {
                pressed_ms,
                result: Ok(grab),
            } => self.grabbed(pressed_ms, &grab, now),
            Event::Grabbed { result: Err(e), .. } => {
                eprintln!("[hearit] couldn't read the selection: {e}");
                self.stop(now)
            }
            Event::Started { take, at_ms } => self.log_gap(take, |take| {
                take.started_ms = Some(at_ms);
            }),
            Event::FirstSentence { take, spoken } => self.log_gap(take, |take| {
                take.first = Some(spoken);
            }),
            Event::Finished { take } if self.is_current(take) => self.finish(now),
            Event::Failed { take, why } if self.is_current(take) => {
                crate::diag::log(&format!("take failed: {why}"));
                self.stop(now)
            }
            // An answer meant for an older take.
            Event::Finished { .. } | Event::Failed { .. } => Vec::new(),
            Event::StopClicked => self.stop(now),
            Event::EngineReady => {
                self.engine_ready = true;
                self.rest(now);
                Vec::new()
            }
            Event::EngineAsleep => {
                self.engine_ready = false;
                self.sleep_at = None;
                Vec::new()
            }
            // Every path forward is a pill that never speaks: end the take
            // now. The why is in engine.log and the tray's tooltip already.
            Event::EngineFailed => {
                self.engine_ready = false;
                self.stop(now)
            }
        }
    }

    /// The whole grammar. It never gets more complicated than this.
    fn grabbed(&mut self, pressed_ms: u64, grab: &Grab, now: Instant) -> Vec<Effect> {
        let text = grab.text.trim();
        let repeated = self.take.as_ref().is_some_and(|take| take.text == text);
        // Normalize BEFORE splitting (friction #5: dotted abbreviations
        // fracture the splitter).
        let sentences = sentences::split(&numbers::spell(&normalize(text)));
        if sentences.is_empty() || repeated {
            return self.stop(now);
        }

        self.takes += 1;
        self.sleep_at = None;
        self.take = Some(Take {
            number: self.takes,
            text: text.to_string(),
            pressed_ms,
            grab_ms: grab.total_ms,
            sentences: sentences.len(),
            started_ms: None,
            first: None,
        });
        println!(
            "[hearit] speaking {} chars as {} sentence(s)",
            text.chars().count(),
            sentences.len()
        );
        vec![
            // Speaking first silences the old voice.
            Effect::Speak {
                take: self.takes,
                sentences,
            },
            Effect::Pill(true),
            // It may be asleep. When it isn't, this costs nothing.
            Effect::StartEngine,
        ]
    }

    /// Every path to silence runs through here: the key with nothing
    /// selected, the key on the same text, the pill's ✕, a failed take.
    fn stop(&mut self, now: Instant) -> Vec<Effect> {
        let mut effects = vec![Effect::Silence];
        effects.extend(self.finish(now));
        effects
    }

    fn finish(&mut self, now: Instant) -> Vec<Effect> {
        self.take = None;
        self.rest(now);
        vec![Effect::Pill(false)]
    }

    /// Back to idle: from here the engine has `idle` left to be needed.
    fn rest(&mut self, now: Instant) {
        self.sleep_at = match self.idle {
            Some(idle) if self.engine_ready && self.take.is_none() => Some(now + idle),
            _ => None,
        };
    }

    fn is_current(&self, take: u64) -> bool {
        self.take
            .as_ref()
            .is_some_and(|current| current.number == take)
    }

    /// Note half of what the dead-air row needs, and write it if that was
    /// the second half.
    fn log_gap(&mut self, number: u64, note: impl FnOnce(&mut Take)) -> Vec<Effect> {
        let Some(take) = self.take.as_mut().filter(|take| take.number == number) else {
            return Vec::new();
        };
        note(take);
        let (Some(started_ms), Some(first)) = (take.started_ms, &take.first) else {
            return Vec::new();
        };
        vec![Effect::LogGap(Gap {
            dead_air_ms: started_ms.saturating_sub(take.pressed_ms),
            chars: take.text.chars().count(),
            sentences: take.sentences,
            grab_ms: take.grab_ms,
            engine_wait_ms: first.engine_wait_ms,
            first_synth_ms: first.first_sound_ms,
            first_audio_ms: first.audio_ms,
        })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESSED: u64 = 1_000;
    const TEXT: &str = "The ledger deserves real numbers.";

    /// A coordinator on a pretend clock.
    struct Rig {
        coordinator: Coordinator,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                coordinator: Coordinator::new(5),
                now: Instant::now(),
            }
        }

        fn tell(&mut self, event: Event) -> Vec<Effect> {
            self.coordinator.event(event, self.now)
        }

        fn wait(&mut self, time: Duration) -> Vec<Effect> {
            self.now += time;
            self.coordinator.tick(self.now)
        }

        fn select(&mut self, text: &str) -> Vec<Effect> {
            self.tell(Event::Grabbed {
                pressed_ms: PRESSED,
                result: Ok(Grab {
                    text: text.into(),
                    total_ms: 60,
                }),
            })
        }
    }

    fn speaks(effects: &[Effect]) -> Option<(u64, &[String])> {
        effects.iter().find_map(|effect| match effect {
            Effect::Speak { take, sentences } => Some((*take, &sentences[..])),
            _ => None,
        })
    }

    fn stops(effects: &[Effect]) -> bool {
        effects == [Effect::Silence, Effect::Pill(false)]
    }

    // ---- the grammar ---------------------------------------------------

    #[test]
    fn a_press_grabs_and_a_selection_speaks() {
        let mut rig = Rig::new();
        let effects = rig.tell(Event::Pressed { at_ms: PRESSED });
        assert_eq!(
            effects,
            [Effect::Grab {
                pressed_ms: PRESSED
            }]
        );

        let effects = rig.select(" Hello there, dear listener.\n");
        assert_eq!(
            effects,
            [
                Effect::Speak {
                    take: 1,
                    sentences: vec!["Hello there, dear listener.".into()]
                },
                Effect::Pill(true),
                Effect::StartEngine,
            ]
        );
    }

    #[test]
    fn nothing_selected_means_stop() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        assert!(stops(&rig.select("  \n")));
        assert!(stops(&rig.select("* * *")));
        // And it is harmless when nothing is speaking.
        assert!(stops(&rig.select("")));
    }

    #[test]
    fn the_same_selection_stops_and_then_starts_again() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        assert!(stops(&rig.select(TEXT)));
        assert_eq!(speaks(&rig.select(TEXT)).unwrap().0, 2);
    }

    #[test]
    fn a_new_selection_wins() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        let effects = rig.select("Something else entirely.");
        assert_eq!(speaks(&effects).unwrap().0, 2);
        // The old take's ending is no longer news.
        assert!(rig.tell(Event::Finished { take: 1 }).is_empty());
        let failed = Event::Failed {
            take: 1,
            why: "late".into(),
        };
        assert!(rig.tell(failed).is_empty());
        assert_eq!(rig.tell(Event::Finished { take: 2 }), [Effect::Pill(false)]);
    }

    #[test]
    fn the_voice_gets_words_and_whole_sentences() {
        let mut rig = Rig::new();
        let effects =
            rig.select("The U.S. raised $60 million in 2019. It went up 3.5% after that.");
        assert_eq!(
            speaks(&effects).unwrap().1,
            [
                "The U S raised sixty million dollars in twenty nineteen.",
                "It went up three point five percent after that."
            ]
        );
    }

    #[test]
    fn every_failure_ends_in_silence() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        assert!(stops(&rig.tell(Event::Failed {
            take: 1,
            why: "test".into()
        })));
        rig.select(TEXT);
        assert!(stops(&rig.tell(Event::EngineFailed)));
        rig.select(TEXT);
        assert!(stops(&rig.tell(Event::StopClicked)));
        rig.select(TEXT);
        assert!(stops(&rig.tell(Event::Grabbed {
            pressed_ms: PRESSED,
            result: Err("clipboard busy".into())
        })));
    }

    // ---- the dead-air ledger -------------------------------------------

    fn first_sentence(take: u64) -> Event {
        Event::FirstSentence {
            take,
            spoken: Spoken {
                engine_wait_ms: 120,
                first_sound_ms: 350,
                total_ms: 900,
                audio_ms: 4_200,
            },
        }
    }

    fn the_row() -> Effect {
        Effect::LogGap(Gap {
            dead_air_ms: 980,
            chars: TEXT.len(),
            sentences: 1,
            grab_ms: 60,
            engine_wait_ms: 120,
            first_synth_ms: 350,
            first_audio_ms: 4_200,
        })
    }

    #[test]
    fn the_row_waits_for_both_clocks_in_either_order() {
        let started = Event::Started {
            take: 1,
            at_ms: 1_980,
        };
        let mut rig = Rig::new();
        rig.select(TEXT);
        assert!(rig.tell(started).is_empty());
        assert_eq!(rig.tell(first_sentence(1)), [the_row()]);

        let started = Event::Started {
            take: 1,
            at_ms: 1_980,
        };
        let mut rig = Rig::new();
        rig.select(TEXT);
        assert!(rig.tell(first_sentence(1)).is_empty());
        assert_eq!(rig.tell(started), [the_row()]);
    }

    #[test]
    fn a_dead_take_writes_no_row() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        rig.tell(Event::Started {
            take: 1,
            at_ms: 1_980,
        });
        rig.tell(Event::StopClicked);
        assert!(rig.tell(first_sentence(1)).is_empty());
    }

    // ---- the engine's metabolism ---------------------------------------

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn an_idle_engine_sleeps_once() {
        let mut rig = Rig::new();
        rig.tell(Event::EngineReady);
        assert!(rig.wait(4 * MINUTE).is_empty());
        assert_eq!(rig.wait(MINUTE), [Effect::SleepEngine]);
        rig.tell(Event::EngineAsleep);
        assert!(rig.wait(60 * MINUTE).is_empty());
    }

    #[test]
    fn it_never_sleeps_mid_take() {
        let mut rig = Rig::new();
        rig.tell(Event::EngineReady);
        rig.wait(4 * MINUTE);
        rig.select(TEXT);
        assert!(rig.wait(20 * MINUTE).is_empty());
        // The clock starts over when the voice stops.
        rig.tell(Event::Finished { take: 1 });
        assert!(rig.wait(4 * MINUTE).is_empty());
        assert_eq!(rig.wait(MINUTE), [Effect::SleepEngine]);
    }

    #[test]
    fn an_engine_that_warms_up_mid_take_still_sleeps_later() {
        let mut rig = Rig::new();
        rig.select(TEXT);
        rig.tell(Event::EngineReady);
        assert_eq!(rig.coordinator.next_deadline(), None);
        rig.tell(Event::Finished { take: 1 });
        assert_eq!(rig.wait(5 * MINUTE), [Effect::SleepEngine]);
    }

    #[test]
    fn zero_minutes_means_never() {
        let mut coordinator = Coordinator::new(0);
        coordinator.event(Event::EngineReady, Instant::now());
        assert_eq!(coordinator.next_deadline(), None);
    }
}
