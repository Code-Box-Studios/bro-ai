//! Accurate transcription of a finished utterance with whisper.cpp.

use std::path::Path;
use std::sync::{Mutex, Once, PoisonError};

use anyhow::{Context, anyhow};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

const PROMPT_BASE: &str =
    "Bro, open Firefox. Bro, play Blinding Lights by The Weeknd. Bro, pause.";
const MAX_PROMPT_APPS: usize = 30;
/// Samples per encoder position: Whisper's encoder sees audio in 20 ms steps.
const SAMPLES_PER_POSITION: usize = 320;
/// Encoder positions beyond the clip itself, about 10 s. With much less, the
/// decoder never sees the speech end and repeats the command over and over:
/// on the fixtures, 64 garbled 8 of 10 clips and 384 still 1 of 20.
const AUDIO_CTX_HEADROOM: usize = 512;
/// The full 30 s window.
const MAX_AUDIO_CTX: usize = 1500;
/// 1 s of silence, transcribed once in `load`.
const WARMUP_SAMPLES: usize = 16_000;

pub struct Whisper {
    /// One state reused for every call: creating one allocates its buffers.
    /// Each call starts without the previous text (`no_context`).
    state: Mutex<WhisperState>,
    threads: i32,
}

impl Whisper {
    /// Loads the model and runs one short transcription, so the first real
    /// command does not pay for whisper.cpp's lazy setup.
    pub fn load(model: &Path, threads: i32) -> anyhow::Result<Self> {
        static QUIET: Once = Once::new();
        // Without a logging backend feature this drops whisper.cpp and GGML logs.
        QUIET.call_once(whisper_rs::install_logging_hooks);

        let path = model
            .to_str()
            .with_context(|| format!("model path {} is not valid UTF-8", model.display()))?;
        let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
            .map_err(|e| anyhow!("failed to load Whisper model {}: {e}", model.display()))?;
        let state = ctx
            .create_state()
            .map_err(|e| anyhow!("failed to create Whisper state: {e}"))?;
        let whisper = Self {
            state: Mutex::new(state),
            threads,
        };
        whisper
            .transcribe(&[0.0; WARMUP_SAMPLES], "")
            .context("warming up Whisper")?;
        Ok(whisper)
    }

    /// Transcribes 16 kHz mono f32 samples as English, one trimmed segment.
    pub fn transcribe(&self, pcm: &[f32], initial_prompt: &str) -> anyhow::Result<String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.threads);
        params.set_language(Some("en"));
        params.set_no_context(true);
        params.set_no_timestamps(true);
        params.set_single_segment(true);
        // A command is at most 10 s: encode only part of the 30 s window.
        params.set_audio_ctx(audio_ctx(pcm.len()));
        // No re-decoding at higher temperatures when a decode looks poor.
        params.set_temperature_inc(0.0);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_initial_prompt(initial_prompt);

        state
            .full(params, pcm)
            .map_err(|e| anyhow!("Whisper transcription failed: {e}"))?;

        let mut text = String::new();
        for i in 0..state.full_n_segments() {
            if let Some(segment) = state.get_segment(i) {
                let part = segment
                    .to_str_lossy()
                    .map_err(|e| anyhow!("failed to read Whisper segment: {e}"))?;
                text.push_str(&part);
            }
        }
        Ok(text.trim().to_owned())
    }
}

/// Encoder positions for `samples` of audio: one per 20 ms, plus headroom,
/// at most the full window.
pub fn audio_ctx(samples: usize) -> i32 {
    (samples.div_ceil(SAMPLES_PER_POSITION) + AUDIO_CTX_HEADROOM).min(MAX_AUDIO_CTX) as i32
}

/// Biases Whisper towards the wake word, command phrasing and installed app names.
pub fn initial_prompt(app_names: &[String]) -> String {
    let apps: Vec<&str> = app_names
        .iter()
        .take(MAX_PROMPT_APPS)
        .map(String::as_str)
        .collect();
    format!("{PROMPT_BASE} Apps: {}", apps.join(", "))
}
