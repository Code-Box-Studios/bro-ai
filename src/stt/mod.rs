//! Speech engines: Vosk for streaming recognition, whisper.cpp for finished utterances.

pub mod vosk;
pub mod whisper;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};

    use super::vosk::{VoskModel, VoskStream};
    use super::whisper::{Whisper, audio_ctx, initial_prompt};
    use crate::config::paths;
    use crate::wake::strip_wake_word;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio")
            .join(name)
    }

    fn wav_i16(name: &str) -> Vec<i16> {
        hound::WavReader::open(fixture(name))
            .unwrap()
            .into_samples::<i16>()
            .map(|s| s.unwrap())
            .collect()
    }

    fn wav(name: &str) -> Vec<f32> {
        wav_i16(name)
            .into_iter()
            .map(|s| f32::from(s) / 32768.0)
            .collect()
    }

    fn vosk_model() -> &'static Arc<VoskModel> {
        static MODEL: OnceLock<Arc<VoskModel>> = OnceLock::new();
        MODEL.get_or_init(|| {
            VoskModel::load(&paths().models_dir.join("vosk-model-small-en-us-0.15")).unwrap()
        })
    }

    fn whisper_base() -> &'static Whisper {
        static MODEL: OnceLock<Whisper> = OnceLock::new();
        MODEL.get_or_init(|| {
            Whisper::load(&paths().models_dir.join("ggml-base.en.bin"), 8).unwrap()
        })
    }

    #[test]
    fn initial_prompt_lists_first_thirty_apps() {
        assert_eq!(
            initial_prompt(&[]),
            "Bro, open Firefox. Bro, play Blinding Lights by The Weeknd. Bro, pause. Apps: "
        );
        let names: Vec<String> = (0..40).map(|i| format!("App{i}")).collect();
        let p = initial_prompt(&names);
        assert!(p.ends_with("App28, App29"), "{p}");
        assert!(!p.contains("App30"), "{p}");
    }

    #[test]
    fn audio_ctx_covers_the_clip_plus_headroom() {
        // One encoder position per 20 ms (320 samples), plus 512, at most 30 s.
        assert_eq!(audio_ctx(0), 512);
        assert_eq!(audio_ctx(320), 513);
        assert_eq!(audio_ctx(321), 514);
        assert_eq!(audio_ctx(16_000), 562);
        assert_eq!(audio_ctx(16_000 * 10), 1012);
        assert_eq!(audio_ctx(16_000 * 20), 1500);
    }

    #[test]
    #[ignore = "needs models"]
    fn whisper_hears_bro_and_app() {
        let t = whisper_base()
            .transcribe(
                &wav("bro_open_firefox.wav"),
                &initial_prompt(&["Firefox".into()]),
            )
            .unwrap()
            .to_lowercase();
        assert!(strip_wake_word(&t).is_some(), "{t}");
        assert!(t.contains("firefox"), "{t}");
    }

    #[test]
    #[ignore = "needs models"]
    fn vosk_emits_words() {
        let mut s = VoskStream::new(vosk_model()).unwrap();
        let mut all = vec![];
        for chunk in wav_i16("bro_play_blinding_lights.wav").chunks(320) {
            if let Some(w) = s.accept(chunk) {
                all.push(w);
            }
        }
        assert!(
            all.iter()
                .any(|w| w.words.iter().any(|x| x == "play")),
            "{all:?}",
            all = all.iter().map(|w| &w.words).collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore = "needs models"]
    fn transcribe_timing_base_and_small() {
        let pcm = wav("bro_play_blinding_lights.wav");
        let prompt = initial_prompt(&["Firefox".into()]);
        for name in ["ggml-base.en.bin", "ggml-small.en.bin"] {
            let w = Whisper::load(&paths().models_dir.join(name), 8).unwrap();
            let start = std::time::Instant::now();
            let t = w.transcribe(&pcm, &prompt).unwrap();
            eprintln!("{name}: {:?} -> {t:?}", start.elapsed());
            // Once, not looped: too small an audio_ctx makes Whisper repeat it.
            assert_eq!(t.matches("Weeknd").count(), 1, "{t}");
        }
    }
}
