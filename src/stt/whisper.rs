//! Accurate transcription of a finished utterance with whisper.cpp.

use std::path::Path;
use std::sync::Once;

use anyhow::{Context, anyhow};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const PROMPT_BASE: &str =
    "Bro, open Firefox. Bro, play Blinding Lights by The Weeknd. Bro, pause.";
const MAX_PROMPT_APPS: usize = 30;

pub struct Whisper {
    ctx: WhisperContext,
    threads: i32,
}

impl Whisper {
    pub fn load(model: &Path, threads: i32) -> anyhow::Result<Self> {
        static QUIET: Once = Once::new();
        // Without a logging backend feature this drops whisper.cpp and GGML logs.
        QUIET.call_once(whisper_rs::install_logging_hooks);

        let path = model
            .to_str()
            .with_context(|| format!("model path {} is not valid UTF-8", model.display()))?;
        let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
            .map_err(|e| anyhow!("failed to load Whisper model {}: {e}", model.display()))?;
        Ok(Self { ctx, threads })
    }

    /// Transcribes 16 kHz mono f32 samples as English, one trimmed segment.
    pub fn transcribe(&self, pcm: &[f32], initial_prompt: &str) -> anyhow::Result<String> {
        let mut state = self
            .ctx
            .create_state()
            .map_err(|e| anyhow!("failed to create Whisper state: {e}"))?;

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.threads);
        params.set_language(Some("en"));
        params.set_no_timestamps(true);
        params.set_single_segment(true);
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

/// Biases Whisper towards the wake word, command phrasing and installed app names.
pub fn initial_prompt(app_names: &[String]) -> String {
    let apps: Vec<&str> = app_names
        .iter()
        .take(MAX_PROMPT_APPS)
        .map(String::as_str)
        .collect();
    format!("{PROMPT_BASE} Apps: {}", apps.join(", "))
}
