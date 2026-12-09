//! End-to-end runs of the listening pipeline over the synthetic WAV fixtures.
//! They need the Vosk and Whisper models from `scripts/fetch-deps.sh`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bro::audio::capture::wav_frames;
use bro::audio::duck::Ducker;
use bro::config::paths;
use bro::intent::Intent;
use bro::overlay::{NoopOverlay, Overlay, OverlayState};
use bro::pipeline::{CommandHandler, Engines, PipelineOptions, TURN_TIMEOUT, run_pipeline};
use bro::stt::vosk::VoskModel;
use bro::stt::whisper::{Whisper, initial_prompt};
use bro::wake::WakeTimings;

/// Stores every intent it is given and replies "ok".
#[derive(Default)]
struct RecordingHandler {
    intents: Mutex<Vec<Intent>>,
}

impl CommandHandler for RecordingHandler {
    fn handle(&self, intent: Intent) -> impl Future<Output = Option<String>> + Send {
        async move {
            self.intents.lock().unwrap().push(intent);
            Some("ok".to_string())
        }
    }
}

/// Hangs on the first command, as a stuck Spotify call would, and replies
/// "ok" to the next.
#[derive(Default)]
struct HangOnceHandler {
    intents: Mutex<Vec<Intent>>,
}

impl CommandHandler for HangOnceHandler {
    fn handle(&self, intent: Intent) -> impl Future<Output = Option<String>> + Send {
        async move {
            let first = {
                let mut intents = self.intents.lock().unwrap();
                intents.push(intent);
                intents.len() == 1
            };
            if first {
                std::future::pending::<()>().await;
            }
            Some("ok".to_string())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Signal {
    State(OverlayState),
    Transcript(String, bool),
    Reply(String),
}

/// Records every overlay signal except `level`.
#[derive(Default)]
struct RecordingOverlay {
    signals: Mutex<Vec<Signal>>,
}

impl Overlay for RecordingOverlay {
    fn state(&self, s: OverlayState) {
        self.signals.lock().unwrap().push(Signal::State(s));
    }

    fn level(&self, _l: f32) {}

    fn transcript(&self, text: &str, is_final: bool) {
        let signal = Signal::Transcript(text.to_string(), is_final);
        self.signals.lock().unwrap().push(signal);
    }

    fn reply(&self, text: &str) {
        self.signals
            .lock()
            .unwrap()
            .push(Signal::Reply(text.to_string()));
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/audio")
        .join(name)
}

/// One test at a time: each Whisper run takes 8 threads, and ten at once on
/// a 16-core machine run so slowly that a turn passes `TURN_TIMEOUT`.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn vosk() -> Arc<VoskModel> {
    static MODEL: OnceLock<Arc<VoskModel>> = OnceLock::new();
    MODEL
        .get_or_init(|| {
            VoskModel::load(&paths().models_dir.join("vosk-model-small-en-us-0.15")).unwrap()
        })
        .clone()
}

fn whisper() -> Arc<Whisper> {
    static MODEL: OnceLock<Arc<Whisper>> = OnceLock::new();
    MODEL
        .get_or_init(|| {
            Arc::new(Whisper::load(&paths().models_dir.join("ggml-base.en.bin"), 8).unwrap())
        })
        .clone()
}

fn engines() -> Engines {
    let apps = ["Firefox", "Obsidian", "Spotify"].map(String::from);
    Engines {
        vosk: vosk(),
        whisper: whisper(),
        prompt: initial_prompt(&apps),
    }
}

fn options() -> PipelineOptions {
    PipelineOptions {
        vad_threshold: 0.015,
        timings: WakeTimings::default(),
        speak: false,
        answer_linger: Duration::ZERO,
        turn_timeout: TURN_TIMEOUT,
    }
}

/// Feeds the clip (then 3 s of silence) through the pipeline and returns the
/// intents the handler received.
async fn run_with(name: &str, overlay: Arc<dyn Overlay>) -> Vec<Intent> {
    let _serial = SERIAL.lock().await;
    let frames = wav_frames(&fixture(name)).unwrap();
    let handler = Arc::new(RecordingHandler::default());
    run_pipeline(
        frames,
        engines(),
        handler.clone(),
        overlay,
        None,
        None,
        options(),
    )
    .await
    .unwrap();
    handler.intents.lock().unwrap().clone()
}

async fn run_wav(name: &str) -> Vec<Intent> {
    run_with(name, Arc::new(NoopOverlay)).await
}

fn states(signals: &[Signal]) -> Vec<OverlayState> {
    signals
        .iter()
        .filter_map(|s| match s {
            Signal::State(state) => Some(*state),
            _ => None,
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs models"]
async fn open_firefox() {
    assert_eq!(
        run_wav("bro_open_firefox.wav").await,
        vec![Intent::OpenApp {
            name: "firefox".into()
        }]
    );
}

#[tokio::test]
#[ignore = "needs models"]
async fn mid_sentence_bro_ignored() {
    assert!(run_wav("thats_crazy_bro.wav").await.is_empty());
}

#[tokio::test]
#[ignore = "needs models"]
async fn not_a_command_ignored() {
    assert!(run_wav("bro_did_you_see_that.wav").await.is_empty());
}

#[tokio::test]
#[ignore = "needs models"]
async fn lone_bro_then_command() {
    assert_eq!(
        run_wav("bro_pause_open_obsidian.wav").await,
        vec![Intent::OpenApp {
            name: "obsidian".into()
        }]
    );
}

#[tokio::test]
#[ignore = "needs models"]
async fn play_with_artist() {
    assert_eq!(
        run_wav("bro_play_blinding_lights.wav").await,
        vec![Intent::Play {
            query: "blinding lights".into(),
            artist: Some("the weeknd".into())
        }]
    );
}

#[tokio::test]
#[ignore = "needs models"]
async fn overlay_follows_a_command() {
    let overlay = Arc::new(RecordingOverlay::default());
    run_with("bro_open_firefox.wav", overlay.clone()).await;
    let signals = overlay.signals.lock().unwrap().clone();
    assert_eq!(
        states(&signals),
        [
            OverlayState::Listening,
            OverlayState::Thinking,
            OverlayState::Answering,
            OverlayState::Idle
        ]
    );
    let finals: Vec<_> = signals
        .iter()
        .filter_map(|s| match s {
            Signal::Transcript(text, true) => Some(text.to_lowercase()),
            _ => None,
        })
        .collect();
    assert_eq!(finals.len(), 1, "{signals:?}");
    assert!(finals[0].starts_with("open firefox"), "{signals:?}");
    assert!(signals.contains(&Signal::Reply("ok".into())), "{signals:?}");
}

#[tokio::test]
#[ignore = "needs models"]
async fn overlay_silent_for_unwoken_speech() {
    let overlay = Arc::new(RecordingOverlay::default());
    run_with("thats_crazy_bro.wav", overlay.clone()).await;
    assert!(overlay.signals.lock().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "needs models"]
async fn overlay_fades_out_when_gate_three_fails() {
    let overlay = Arc::new(RecordingOverlay::default());
    run_with("bro_did_you_see_that.wav", overlay.clone()).await;
    let signals = overlay.signals.lock().unwrap().clone();
    assert_eq!(
        states(&signals),
        [
            OverlayState::Listening,
            OverlayState::Thinking,
            OverlayState::Idle
        ]
    );
    assert!(
        !signals
            .iter()
            .any(|s| matches!(s, Signal::Reply(_) | Signal::Transcript(_, true))),
        "{signals:?}"
    );
}

fn idle_count(overlay: &RecordingOverlay) -> usize {
    let signals = overlay.signals.lock().unwrap();
    states(&signals)
        .iter()
        .filter(|s| **s == OverlayState::Idle)
        .count()
}

#[tokio::test]
#[ignore = "needs models"]
async fn hung_command_times_out_and_the_next_one_runs() {
    let _serial = SERIAL.lock().await;
    let clip: Vec<Vec<i16>> = wav_frames(&fixture("bro_open_firefox.wav"))
        .unwrap()
        .iter()
        .collect();
    let overlay = Arc::new(RecordingOverlay::default());
    let (tx, frames) = std::sync::mpsc::channel();
    let watched = overlay.clone();
    // Says the command, waits for bro to go idle, then says it again.
    let feeder = std::thread::spawn(move || {
        for turn in 1..=2 {
            for frame in &clip {
                let _ = tx.send(frame.clone());
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while idle_count(&watched) < turn {
                if std::time::Instant::now() > deadline {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    let handler = Arc::new(HangOnceHandler::default());
    let opts = PipelineOptions {
        turn_timeout: Duration::from_secs(10),
        ..options()
    };
    let run = run_pipeline(
        frames,
        engines(),
        handler.clone(),
        overlay.clone(),
        None,
        None,
        opts,
    );
    tokio::time::timeout(Duration::from_secs(90), run)
        .await
        .expect("run_pipeline must return after a hung command")
        .unwrap();
    feeder.join().unwrap();
    assert_eq!(handler.intents.lock().unwrap().len(), 2);
    let signals = overlay.signals.lock().unwrap().clone();
    assert_eq!(
        states(&signals),
        [
            OverlayState::Listening,
            OverlayState::Thinking,
            OverlayState::Idle,
            OverlayState::Listening,
            OverlayState::Thinking,
            OverlayState::Answering,
            OverlayState::Idle
        ]
    );
}

static SPOTIFY_PCT: AtomicU32 = AtomicU32::new(100);

/// pactl with one Spotify stream at [`SPOTIFY_PCT`].
fn fake_pactl(argv: &[String]) -> anyhow::Result<String> {
    if argv[1] == "-f" {
        let pct = SPOTIFY_PCT.load(Ordering::SeqCst);
        return Ok(format!(
            r#"[{{"index":7,"volume":{{"mono":{{"value_percent":"{pct}%"}}}},"properties":{{"application.name":"Spotify"}}}}]"#
        ));
    }
    SPOTIFY_PCT.store(argv[3].trim_end_matches('%').parse()?, Ordering::SeqCst);
    Ok(String::new())
}

/// Panics on the first mic level, which the audio thread sends right after it
/// ducks Spotify for a wake.
struct PanickingOverlay;

impl Overlay for PanickingOverlay {
    fn state(&self, _s: OverlayState) {}
    fn level(&self, _l: f32) {
        panic!("overlay bug");
    }
    fn transcript(&self, _text: &str, _is_final: bool) {}
    fn reply(&self, _text: &str) {}
}

#[tokio::test]
#[ignore = "needs models"]
async fn audio_thread_panic_restores_spotify() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("duck.json");
    let ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
    let frames = wav_frames(&fixture("bro_open_firefox.wav")).unwrap();
    let handler = Arc::new(RecordingHandler::default());
    let result = run_pipeline(
        frames,
        engines(),
        handler,
        Arc::new(PanickingOverlay),
        Some(Arc::new(Mutex::new(ducker))),
        None,
        options(),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(SPOTIFY_PCT.load(Ordering::SeqCst), 100);
    assert!(!state.exists());
}
