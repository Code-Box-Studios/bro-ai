//! The always-on listening loop: audio frames in, the three wake gates, the
//! command handler and its reply out, with the overlay and Spotify ducking
//! driven along the way.
//!
//! A dedicated audio thread owns the ring buffer, the Vosk stream and the wake
//! tracker. It stamps every event with the sample count (`RingBuffer::now_ms`),
//! never the wall clock, so a WAV file replays the same way every time. When the
//! tracker finishes an utterance, the thread slices its audio and hands it to
//! the async side, which runs Whisper on the blocking pool, gates 2 and 3, the
//! handler and the spoken reply. The two sides share only the `busy` flag, the
//! overlay and the ducker.
//!
//! Nothing heard before gate 3 passes is logged above debug level, and no
//! debug line carries the words.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::audio::duck::Ducker;
use crate::audio::ring::RingBuffer;
use crate::audio::vad::{is_speech, rms};
use crate::intent::{Intent, parse};
use crate::overlay::{Overlay, OverlayState};
use crate::stt::vosk::{VoskModel, VoskStream};
use crate::stt::whisper::Whisper;
use crate::tts::Piper;
use crate::wake::{WakeAction, WakeEvent, WakeTimings, WakeTracker, strip_wake_word};

/// How long one command may take, from the end of speech to the end of the
/// reply, before bro gives up on it and listens again.
pub const TURN_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the mic level goes to the overlay while listening.
const LEVEL_INTERVAL_MS: u64 = 50;
/// Ring-buffer headroom beyond the longest utterance the tracker can finish.
const RING_MARGIN_MS: u64 = 1_000;

/// Runs a command that passed all three gates.
pub trait CommandHandler: Send + Sync {
    /// Runs `intent` and returns the reply to show and speak, if any.
    fn handle(&self, intent: Intent) -> impl std::future::Future<Output = Option<String>> + Send;
}

/// The loaded speech models.
pub struct Engines {
    pub vosk: Arc<VoskModel>,
    pub whisper: Arc<Whisper>,
    /// Whisper's initial prompt, from [`crate::stt::whisper::initial_prompt`].
    pub prompt: String,
}

pub struct PipelineOptions {
    /// RMS level at which a frame counts as speech.
    pub vad_threshold: f32,
    pub timings: WakeTimings,
    /// Speak replies with the `tts` voice.
    pub speak: bool,
    /// How long the answer stays on the overlay after the reply ends.
    pub answer_linger: Duration,
    /// [`TURN_TIMEOUT`] outside tests.
    pub turn_timeout: Duration,
}

/// Listens to `frames` until their sender disconnects, then waits for the
/// command in flight, if any, and returns.
pub async fn run_pipeline<H: CommandHandler + 'static>(
    frames: Receiver<Vec<i16>>,
    engines: Engines,
    handler: Arc<H>,
    overlay: Arc<dyn Overlay>,
    ducker: Option<Arc<Mutex<Ducker>>>,
    tts: Option<Piper>,
    opts: PipelineOptions,
) -> anyhow::Result<()> {
    let busy = Arc::new(AtomicBool::new(false));
    let ducking = Ducking(ducker);
    let (utterances_tx, mut utterances) = unbounded_channel();
    let listener = Listener {
        ring: RingBuffer::new(ring_capacity_ms(&opts.timings)),
        vosk: VoskStream::new(&engines.vosk)?,
        tracker: WakeTracker::new(opts.timings),
        vad_threshold: opts.vad_threshold,
        overlay: overlay.clone(),
        ducking: ducking.clone(),
        busy: busy.clone(),
        was_busy: false,
        next_level_ms: 0,
        utterances: utterances_tx,
    };
    let audio = std::thread::Builder::new()
        .name("bro-audio".into())
        .spawn(move || listener.run(frames))
        .context("starting the audio thread")?;

    let responder = Arc::new(Responder {
        whisper: engines.whisper,
        prompt: engines.prompt,
        handler,
        overlay,
        ducking,
        tts: if opts.speak { tts } else { None },
        answer_linger: opts.answer_linger,
        busy,
    });
    // `busy` lets at most one utterance through at a time. Each runs in its own
    // task so a panic in it is contained and the pipeline carries on, and is
    // cut off after `turn_timeout` so a hung command can't leave bro deaf.
    // Aborting drops the task, and `kill_on_drop` takes piper and pw-play down.
    while let Some(utterance) = utterances.recv().await {
        let mut turn = tokio::spawn(responder.clone().respond(utterance));
        match tokio::time::timeout(opts.turn_timeout, &mut turn).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::error!("handling a command failed: {e}");
                responder.end_turn().await;
            }
            Err(_) => {
                tracing::warn!(
                    "the command took longer than {}s; giving up on it",
                    opts.turn_timeout.as_secs()
                );
                turn.abort();
                responder.end_turn().await;
            }
        }
    }
    if tokio::task::spawn_blocking(move || audio.join())
        .await?
        .is_err()
    {
        // It may have died between a duck and its restore.
        responder.ducking.restore_off_executor().await;
        return Err(anyhow!("the audio thread panicked"));
    }
    Ok(())
}

/// Puts the overlay and Spotify back when bro is told to stop. Blocking:
/// waits for the overlay's signals to go out and for pactl.
pub fn shut_down(overlay: &dyn Overlay, ducker: Option<&Mutex<Ducker>>) {
    overlay.state(OverlayState::Idle);
    overlay.flush();
    if let Some(ducker) = ducker {
        let mut ducker = ducker.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(e) = ducker.restore() {
            tracing::warn!("could not restore Spotify: {e:#}");
        }
    }
}

/// Long enough for the longest slice the tracker can finish. A slice starts a
/// pre-roll before the wake onset and ends within a frame of the
/// max-utterance cap after it; gate 1's lag bound keeps the wake itself
/// within `max_wake_lag_ms` of that onset, so the larger of the two bounds it.
fn ring_capacity_ms(t: &WakeTimings) -> u64 {
    t.max_utterance_ms.max(t.max_wake_lag_ms) + t.preroll_ms + RING_MARGIN_MS
}

/// A finished utterance, handed from the audio thread to the async side.
struct Utterance {
    pcm: Vec<f32>,
    finished_at: Instant,
}

/// The optional ducker, shared by the audio thread (duck on wake, restore on
/// drop) and the async side (restore after a command). Errors are logged and
/// never stop the pipeline.
#[derive(Clone)]
struct Ducking(Option<Arc<Mutex<Ducker>>>);

impl Ducking {
    fn duck(&self) {
        self.apply("duck", Ducker::duck);
    }

    fn restore(&self) {
        self.apply("restore", Ducker::restore);
    }

    /// `restore` on the blocking pool, keeping `pactl` off the async executor.
    async fn restore_off_executor(&self) {
        if self.0.is_none() {
            return;
        }
        let this = self.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || this.restore()).await {
            tracing::warn!("could not restore Spotify: {e}");
        }
    }

    fn apply(&self, what: &str, op: fn(&mut Ducker) -> anyhow::Result<()>) {
        let Some(ducker) = &self.0 else {
            return;
        };
        let mut ducker = ducker.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(e) = op(&mut ducker) {
            tracing::warn!("could not {what} Spotify: {e:#}");
        }
    }
}

/// The audio thread: gate 1 and the utterance boundaries.
struct Listener {
    ring: RingBuffer,
    vosk: VoskStream,
    tracker: WakeTracker,
    vad_threshold: f32,
    overlay: Arc<dyn Overlay>,
    ducking: Ducking,
    busy: Arc<AtomicBool>,
    /// A command ran since the tracker and Vosk last heard anything.
    was_busy: bool,
    next_level_ms: u64,
    utterances: UnboundedSender<Utterance>,
}

impl Listener {
    fn run(mut self, frames: Receiver<Vec<i16>>) {
        while let Ok(frame) = frames.recv() {
            if self.utterances.is_closed() {
                break;
            }
            self.on_frame(&frame);
        }
        // The input ended mid-utterance: put the overlay and Spotify back.
        if self.tracker.is_awake() {
            self.overlay.state(OverlayState::Idle);
            self.ducking.restore();
        }
    }

    fn on_frame(&mut self, frame: &[i16]) {
        self.ring.push(frame);
        let t_ms = self.ring.now_ms();
        // While a command runs, keep filling the ring but hear nothing, so bro
        // can't wake on its own reply.
        if self.busy.load(Ordering::Acquire) {
            return;
        }
        if std::mem::take(&mut self.was_busy) {
            self.tracker.reset_at(t_ms);
            self.vosk.reset();
        }

        let speech = is_speech(frame, self.vad_threshold);
        if let Some(action) = self.tracker.feed(WakeEvent::Frame { t_ms, speech })
            && self.act(action, t_ms)
        {
            return;
        }
        if let Some(heard) = self.vosk.accept(frame) {
            let text = heard.words.join(" ");
            let event = WakeEvent::Words {
                t_ms,
                words: heard.words,
                is_final: heard.is_final,
            };
            let action = self.tracker.feed(event);
            if let Some(gate1) = self.tracker.take_gate1() {
                // Timing only: words heard before a wake are never logged.
                tracing::debug!(
                    t_ms,
                    verdict = ?gate1.verdict,
                    lag_ms = ?gate1.lag_ms,
                    silence_before_ms = ?gate1.silence_before_ms,
                    "gate 1"
                );
            }
            if let Some(action) = action {
                self.act(action, t_ms);
            }
            if self.tracker.is_awake() {
                self.show_words(text);
            }
        }
        if self.tracker.is_awake() && t_ms >= self.next_level_ms {
            self.overlay.level(rms(frame));
            self.next_level_ms += LEVEL_INTERVAL_MS;
        }
    }

    /// Carries out a tracker action. Returns true when the utterance went to
    /// the async side, so this frame must not reach Vosk.
    fn act(&mut self, action: WakeAction, t_ms: u64) -> bool {
        match action {
            WakeAction::Wake => {
                self.overlay.state(OverlayState::Listening);
                self.ducking.duck();
                self.next_level_ms = t_ms;
                false
            }
            WakeAction::Drop => {
                tracing::debug!(t_ms, "no command after the wake word");
                self.overlay.state(OverlayState::Idle);
                self.ducking.restore();
                self.vosk.reset();
                false
            }
            WakeAction::Finish { start_ms, end_ms } => {
                tracing::debug!(start_ms, end_ms, "utterance finished");
                // Set here rather than on the async side, so not one more frame
                // reaches the tracker once the utterance is out.
                self.busy.store(true, Ordering::Release);
                self.was_busy = true;
                self.overlay.state(OverlayState::Thinking);
                let utterance = Utterance {
                    pcm: self.ring.slice(start_ms, end_ms),
                    finished_at: Instant::now(),
                };
                // A send fails only when the pipeline is gone; `run` then stops.
                let _ = self.utterances.send(utterance);
                true
            }
        }
    }

    /// Live words on the overlay, without the wake word.
    fn show_words(&self, text: String) {
        let shown = strip_wake_word(&text).unwrap_or(text);
        if !shown.is_empty() {
            self.overlay.transcript(&shown, false);
        }
    }
}

/// The async side: gates 2 and 3, the command and its reply.
struct Responder<H> {
    whisper: Arc<Whisper>,
    prompt: String,
    handler: Arc<H>,
    overlay: Arc<dyn Overlay>,
    ducking: Ducking,
    /// `None` when replies are not spoken.
    tts: Option<Piper>,
    answer_linger: Duration,
    busy: Arc<AtomicBool>,
}

impl<H: CommandHandler> Responder<H> {
    async fn respond(self: Arc<Self>, utterance: Utterance) {
        let Some((command, intent)) = self.command(utterance.pcm).await else {
            self.end_turn().await;
            return;
        };
        self.overlay.transcript(&command, true);
        tracing::info!(command = %command, "accepted command");
        let reply = self.handler.handle(intent).await;
        // Whisper plus the command, for latency tuning.
        tracing::debug!(
            since_finish_ms = utterance.finished_at.elapsed().as_millis() as u64,
            "reply ready"
        );
        let Some(reply) = reply else {
            self.end_turn().await;
            return;
        };
        tracing::info!(reply = %reply, "replied");
        self.overlay.reply(&reply);
        self.overlay.state(OverlayState::Answering);
        if let Some(tts) = &self.tts
            && let Err(e) = tts.speak(&reply).await
        {
            tracing::warn!("could not speak the reply: {e:#}");
        }
        self.ducking.restore_off_executor().await;
        tokio::time::sleep(self.answer_linger).await;
        self.overlay.state(OverlayState::Idle);
        self.busy.store(false, Ordering::Release);
    }

    /// Transcribes `pcm` and applies gate 2 (the transcript starts with the
    /// wake word) and gate 3 (the rest parses to a known intent). Returns the
    /// command text without the wake word, and its intent.
    async fn command(&self, pcm: Vec<f32>) -> Option<(String, Intent)> {
        let whisper = self.whisper.clone();
        let prompt = self.prompt.clone();
        let started = Instant::now();
        let transcribed =
            tokio::task::spawn_blocking(move || whisper.transcribe(&pcm, &prompt)).await;
        let transcript = match transcribed {
            Ok(Ok(text)) => text,
            Ok(Err(e)) => {
                tracing::warn!("transcription failed: {e:#}");
                return None;
            }
            Err(e) => {
                tracing::warn!("transcription failed: {e}");
                return None;
            }
        };
        tracing::debug!(
            whisper_ms = started.elapsed().as_millis() as u64,
            "transcribed"
        );
        let Some(command) = strip_wake_word(&transcript) else {
            tracing::debug!("gate 2 failed: the transcript does not start with the wake word");
            return None;
        };
        let intent = parse(&command);
        if intent == Intent::Unknown {
            tracing::debug!("gate 3 failed: not a command");
            return None;
        }
        Some((command, intent))
    }

    /// Back to idle after a gate failed or the command gave no reply.
    async fn end_turn(&self) {
        self.overlay.state(OverlayState::Idle);
        self.ducking.restore_off_executor().await;
        self.busy.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static SPOTIFY_PCT: Cell<u32> = const { Cell::new(100) };
    }

    /// pactl with one Spotify stream at [`SPOTIFY_PCT`].
    fn fake_pactl(argv: &[String]) -> anyhow::Result<String> {
        if argv[1] == "-f" {
            let pct = SPOTIFY_PCT.get();
            return Ok(format!(
                r#"[{{"index":7,"volume":{{"mono":{{"value_percent":"{pct}%"}}}},"properties":{{"application.name":"Spotify"}}}}]"#
            ));
        }
        SPOTIFY_PCT.set(argv[3].trim_end_matches('%').parse()?);
        Ok(String::new())
    }

    #[derive(Default)]
    struct RecordingOverlay(Mutex<Vec<String>>);

    impl Overlay for RecordingOverlay {
        fn state(&self, s: OverlayState) {
            self.0.lock().unwrap().push(s.as_str().to_string());
        }
        fn level(&self, _l: f32) {}
        fn transcript(&self, _text: &str, _is_final: bool) {}
        fn reply(&self, _text: &str) {}
        fn flush(&self) {
            self.0.lock().unwrap().push("flush".to_string());
        }
    }

    #[test]
    fn shut_down_hides_the_overlay_and_restores_spotify() {
        let dir = tempfile::tempdir().unwrap();
        let mut ducker = Ducker::with_runner(0.30, dir.path().join("duck.json"), fake_pactl);
        ducker.duck().unwrap();
        assert_eq!(SPOTIFY_PCT.get(), 30);
        let ducker = Mutex::new(ducker);
        let overlay = RecordingOverlay::default();
        shut_down(&overlay, Some(&ducker));
        assert_eq!(SPOTIFY_PCT.get(), 100);
        assert_eq!(*overlay.0.lock().unwrap(), ["idle", "flush"]);
        assert!(!dir.path().join("duck.json").exists());
    }
}
