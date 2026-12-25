//! Listening speed. Caramel-2 has no speed setting, so the tempo is changed
//! after the fact without touching the pitch: cut the sound into short
//! slices, lay them down closer together (or further apart), and for each
//! cut pick the spot nearby where the waveforms line up, so the join falls
//! on the voice's own rhythm. The textbook name is WSOLA.
//!
//! It works on a stream: feed it audio as it arrives, get audio back.

/// All in samples at 48kHz. A slice is 40ms, neighbours overlap by 10ms,
/// and the search for the best join looks up to 15ms ahead: one full period
/// of even a very deep voice.
const SLICE: usize = 1920;
const OVERLAP: usize = 480;
const SEARCH: usize = 720;
const HOP: usize = SLICE - OVERLAP;

pub struct Stretch {
    speed: f32,
    /// Audio not used up yet.
    input: Vec<f32>,
    /// Where in `input` the next slice would start if any join would do.
    next: usize,
    /// The end of the last slice, to be blended into the start of the next.
    tail: Vec<f32>,
}

impl Stretch {
    pub fn new(speed: f32) -> Self {
        Self {
            speed,
            input: Vec::new(),
            next: 0,
            tail: Vec::new(),
        }
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        if self.speed == 1.0 {
            return samples.to_vec();
        }
        self.input.extend_from_slice(samples);
        let mut output = Vec::new();
        while self.next + SEARCH + SLICE <= self.input.len() {
            self.lay_slice(&mut output);
        }
        // Forget what no later slice can reach.
        let used = self.next.min(self.input.len());
        self.input.drain(..used);
        self.next -= used;
        output
    }

    /// No more is coming: a little silence pushes the last of it out.
    pub fn finish(mut self) -> Vec<f32> {
        if self.speed == 1.0 {
            return Vec::new();
        }
        self.push(&[0.0; SEARCH + SLICE])
    }

    fn lay_slice(&mut self, output: &mut Vec<f32>) {
        let start = self.next + best_join(&self.tail, &self.input[self.next..]);
        let slice = &self.input[start..start + SLICE];
        let blended = self
            .tail
            .iter()
            .zip(slice)
            .enumerate()
            .map(|(i, (old, new))| {
                let fade = i as f32 / OVERLAP as f32;
                old * (1.0 - fade) + new * fade
            });
        output.extend(blended);
        output.extend(&slice[self.tail.len()..HOP]);
        self.tail = slice[HOP..].to_vec();
        self.next += (HOP as f32 * self.speed).round() as usize;
    }
}

/// How far into `input` it looks most like `tail` (normalised
/// cross-correlation; the earliest spot wins a tie).
fn best_join(tail: &[f32], input: &[f32]) -> usize {
    let likeness = |at: usize| {
        let (mut product, mut energy) = (0.0, 1e-9);
        for (old, new) in tail.iter().zip(&input[at..]) {
            product += old * new;
            energy += new * new;
        }
        product / f32::sqrt(energy)
    };
    (0..SEARCH)
        .rev()
        .map(|at| (likeness(at), at))
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map_or(0, |(_, at)| at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    /// Two seconds of a buzzing 120Hz tone: the shape of a voiced sound.
    fn voice() -> Vec<f32> {
        (0..96_000)
            .map(|i| {
                let t = std::f32::consts::TAU * 120.0 * i as f32 / RATE;
                (1..=5)
                    .map(|k| (t * k as f32).sin() / k as f32)
                    .sum::<f32>()
                    * 0.3
            })
            .collect()
    }

    fn stretched(input: &[f32], speed: f32, chunk: usize) -> Vec<f32> {
        let mut stretch = Stretch::new(speed);
        let mut output: Vec<f32> = input
            .chunks(chunk)
            .flat_map(|chunk| stretch.push(chunk))
            .collect();
        output.extend(stretch.finish());
        output
    }

    /// Upward zero crossings per second.
    fn pitch(samples: &[f32]) -> f32 {
        let crossings = samples
            .windows(2)
            .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
            .count();
        crossings as f32 / (samples.len() as f32 / RATE)
    }

    #[test]
    fn normal_speed_touches_nothing() {
        let input = voice();
        assert_eq!(stretched(&input, 1.0, 15_360), input);
    }

    #[test]
    fn length_follows_speed_and_pitch_does_not() {
        let input = voice();
        for speed in [0.8, 1.25, 1.5, 1.75, 2.0] {
            let output = stretched(&input, speed, 15_360);
            let expected = input.len() as f32 / speed;
            let off = (output.len() as f32 - expected).abs() / RATE;
            assert!(off < 0.06, "{speed}×: {off}s off");
            let middle = &output[4_800..output.len() - 4_800];
            let pitch = pitch(middle);
            assert!((pitch - 120.0).abs() < 2.0, "{speed}×: {pitch}Hz");
        }
    }

    #[test]
    fn joins_are_smooth() {
        let input = voice();
        let step = |samples: &[f32]| {
            samples
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .fold(0.0, f32::max)
        };
        let output = stretched(&input, 1.5, 15_360);
        assert!(step(&output[..output.len() - 4_800]) < step(&input) * 1.3);
    }

    #[test]
    fn how_it_arrives_makes_no_difference() {
        let input = voice();
        assert_eq!(
            stretched(&input, 1.5, 15_360),
            stretched(&input, 1.5, 1_001)
        );
    }

    #[test]
    fn a_blip_shorter_than_a_slice_survives() {
        let blip = vec![0.5; 100];
        let output = stretched(&blip, 2.0, 100);
        assert!(output.iter().any(|&sample| sample > 0.4));
    }
}
