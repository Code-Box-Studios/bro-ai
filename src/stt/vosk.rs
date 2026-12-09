//! Streaming recognition with Vosk, used for wake gate 1 and live words.

use std::path::Path;
use std::sync::{Arc, Once};

use anyhow::{Context, bail};
use vosk::{DecodingState, LogLevel, Model, Recognizer};

const SAMPLE_RATE: f32 = 16_000.0;

/// Words heard so far in the current utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoskWords {
    pub words: Vec<String>,
    /// True when the endpointer fired and the utterance is closed.
    pub is_final: bool,
}

/// A loaded Vosk model, shared between streams through an `Arc`.
///
/// The `vosk` crate marks `Model` as `Send + Sync`, and the Vosk C API documents
/// that a model can back several recognizers running on different threads.
pub struct VoskModel {
    model: Model,
}

impl VoskModel {
    pub fn load(dir: &Path) -> anyhow::Result<Arc<Self>> {
        static QUIET: Once = Once::new();
        QUIET.call_once(|| vosk::set_log_level(LogLevel::Error));

        let path = dir
            .to_str()
            .with_context(|| format!("model path {} is not valid UTF-8", dir.display()))?;
        let Some(model) = Model::new(path) else {
            bail!("failed to load Vosk model from {}", dir.display());
        };
        Ok(Arc::new(Self { model }))
    }
}

/// One recognizer over a shared model: 16 kHz, full vocabulary (no grammar).
pub struct VoskStream {
    recognizer: Recognizer,
    last_partial: Vec<String>,
}

impl VoskStream {
    pub fn new(model: &Arc<VoskModel>) -> anyhow::Result<Self> {
        let Some(recognizer) = Recognizer::new(&model.model, SAMPLE_RATE) else {
            bail!("failed to create Vosk recognizer");
        };
        Ok(Self {
            recognizer,
            last_partial: Vec::new(),
        })
    }

    /// Feeds PCM and returns the final result when the endpointer fires, else
    /// the partial result if its words changed since the last call.
    pub fn accept(&mut self, pcm: &[i16]) -> Option<VoskWords> {
        match self.recognizer.accept_waveform(pcm).ok()? {
            DecodingState::Finalized => {
                self.last_partial.clear();
                let words = split_words(self.recognizer.result().single()?.text);
                (!words.is_empty()).then_some(VoskWords {
                    words,
                    is_final: true,
                })
            }
            DecodingState::Running => {
                let words = split_words(self.recognizer.partial_result().partial);
                if words.is_empty() || words == self.last_partial {
                    return None;
                }
                self.last_partial = words.clone();
                Some(VoskWords {
                    words,
                    is_final: false,
                })
            }
            DecodingState::Failed => None,
        }
    }

    /// Drops any audio and partial text held so far.
    pub fn reset(&mut self) {
        self.recognizer.reset();
        self.last_partial.clear();
    }
}

fn split_words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}
