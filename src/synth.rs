//! Stage 3: the voice. Talks to the Caramel-2 sidecar over localhost HTTP —
//! text goes in, raw PCM comes out while it is still being made. Talked to,
//! never linked against: the model may stay a black box; the plumbing may
//! not (north star).

use crate::settings::Voice;
use crate::speak::SAMPLE_RATE;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Where the sidecar listens. sidecar.rs passes this on the command line.
pub const PORT: u16 = 8880;

/// One sentence's journey. All milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spoken {
    /// Spent waiting for a warm engine, before the request that worked.
    pub engine_wait_ms: u64,
    /// That request, until its first sound.
    pub first_sound_ms: u64,
    /// That request, until its last.
    pub total_ms: u64,
    /// The length of the audio itself, at normal speed.
    pub audio_ms: u64,
}

impl Spoken {
    /// Seconds of voice made per second of work.
    pub fn pace(&self) -> f32 {
        self.audio_ms as f32 / self.total_ms.max(1) as f32
    }
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);

fn caramel_name(voice: Voice) -> &'static str {
    match voice {
        Voice::Female => "caramel-2-female",
        Voice::Male => "caramel-2-male",
    }
}

async fn request(text: &str, voice: Voice) -> reqwest::Result<reqwest::Response> {
    CLIENT
        .post(format!("http://127.0.0.1:{PORT}/v1/audio/speech"))
        .json(&serde_json::json!({ "input": text, "voice": caramel_name(voice) }))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
}

/// Speak one sentence, handing over the sound as it arrives. Patient: if
/// the press raced the engine's warmup, wait for warmth instead of failing
/// the take. Dropping this drops the connection, which is how the sidecar
/// knows to stop.
pub async fn speak(
    text: &str,
    voice: Voice,
    patience: Duration,
    mut hear: impl FnMut(Vec<f32>),
) -> Result<Spoken, String> {
    let start = Instant::now();
    let (mut response, asked) = loop {
        let asked = Instant::now();
        match request(text, voice).await {
            Ok(response) => break (response, asked),
            // A refusal is an answer: asking again won't change it.
            Err(e) if e.is_status() || start.elapsed() >= patience => {
                return Err(format!("the voice didn't answer: {e}"));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(400)).await,
        }
    };
    let mut spoken = Spoken {
        engine_wait_ms: ms(asked - start),
        ..Spoken::default()
    };
    let mut decoder = Decoder::default();
    let mut samples = 0;
    while let Some(bytes) = response.chunk().await.map_err(|e| e.to_string())? {
        if samples == 0 {
            spoken.first_sound_ms = ms(asked.elapsed());
        }
        let sound = decoder.decode(&bytes);
        samples += sound.len() as u64;
        hear(sound);
    }
    if samples == 0 {
        return Err("the voice returned no audio".into());
    }
    spoken.total_ms = ms(asked.elapsed());
    spoken.audio_ms = samples * 1000 / u64::from(SAMPLE_RATE);
    Ok(spoken)
}

fn ms(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

/// 16-bit little-endian bytes → samples. The network splits the stream
/// where it likes, so half a sample may have to wait for its other half.
#[derive(Default)]
struct Decoder {
    leftover: Option<u8>,
}

impl Decoder {
    fn decode(&mut self, bytes: &[u8]) -> Vec<f32> {
        let bytes: Vec<u8> = self
            .leftover
            .take()
            .into_iter()
            .chain(bytes.iter().copied())
            .collect();
        let (pairs, leftover) = bytes.as_chunks();
        self.leftover = leftover.first().copied();
        pairs
            .iter()
            .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_survive_any_split() {
        let bytes: Vec<u8> = [0i16, 16384, -32768, 1]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        for size in 1..=bytes.len() {
            let mut decoder = Decoder::default();
            let samples: Vec<f32> = bytes
                .chunks(size)
                .flat_map(|chunk| decoder.decode(chunk))
                .collect();
            assert_eq!(samples, [0.0, 0.5, -1.0, 1.0 / 32768.0], "split by {size}");
        }
    }

    #[test]
    fn pace_is_audio_over_work() {
        let spoken = Spoken {
            total_ms: 500,
            audio_ms: 2000,
            ..Spoken::default()
        };
        assert_eq!(spoken.pace(), 4.0);
    }
}
