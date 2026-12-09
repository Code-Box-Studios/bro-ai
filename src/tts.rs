use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, anyhow, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::config::Paths;

const VOICE_NAME: &str = "en_GB-alan-medium";
/// Templated replies ("Opening Firefox.") kept in memory, about 3 MB at most.
const RECENT_REPLIES: usize = 32;

/// Piper text-to-speech, played through PipeWire. Each reply's audio is kept
/// in memory, so saying it again skips piper; clones share that memory.
#[derive(Clone)]
pub struct Piper {
    pub bin: PathBuf,
    pub voice: PathBuf,
    pub sample_rate: u32,
    /// Plays raw PCM from stdin: `pw-play` outside tests.
    pub player: String,
    cache: Arc<Mutex<PcmCache>>,
}

/// Synthesized replies: the fixed ones for good, the rest least recently
/// used first.
#[derive(Default)]
struct PcmCache {
    pinned: HashMap<String, Arc<[u8]>>,
    recent: VecDeque<(String, Arc<[u8]>)>,
}

impl PcmCache {
    fn get(&mut self, text: &str) -> Option<Arc<[u8]>> {
        if let Some(pcm) = self.pinned.get(text) {
            return Some(pcm.clone());
        }
        let at = self.recent.iter().position(|(t, _)| t == text)?;
        let entry = self.recent.remove(at)?;
        let pcm = entry.1.clone();
        self.recent.push_back(entry);
        Some(pcm)
    }

    fn pin(&mut self, text: &str, pcm: Arc<[u8]>) {
        self.recent.retain(|(t, _)| t != text);
        self.pinned.insert(text.to_string(), pcm);
    }

    fn remember(&mut self, text: &str, pcm: Arc<[u8]>) {
        if self.pinned.contains_key(text) {
            return;
        }
        self.recent.retain(|(t, _)| t != text);
        if self.recent.len() == RECENT_REPLIES {
            self.recent.pop_front();
        }
        self.recent.push_back((text.to_string(), pcm));
    }
}

impl Piper {
    pub fn from_paths(p: &Paths) -> anyhow::Result<Self> {
        let voice = p.voices_dir.join(format!("{VOICE_NAME}.onnx"));
        let config_path = p.voices_dir.join(format!("{VOICE_NAME}.onnx.json"));
        if !p.piper_bin.is_file() {
            return Err(anyhow!(
                "piper not found at {} (run scripts/fetch-deps.sh)",
                p.piper_bin.display()
            ));
        }
        let raw = std::fs::read_to_string(&config_path)
            .with_context(|| format!("reading {}", config_path.display()))?;
        let json: serde_json::Value = serde_json::from_str(&raw)
            .with_context(|| format!("parsing {}", config_path.display()))?;
        let sample_rate = json["audio"]["sample_rate"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| anyhow!("no audio.sample_rate in {}", config_path.display()))?;
        Ok(Self::new(p.piper_bin.clone(), voice, sample_rate))
    }

    pub fn new(bin: PathBuf, voice: PathBuf, sample_rate: u32) -> Self {
        Self {
            bin,
            voice,
            sample_rate,
            player: "pw-play".to_string(),
            cache: Arc::default(),
        }
    }

    pub fn synth_argv(&self) -> Vec<String> {
        vec![
            self.bin.display().to_string(),
            "--model".to_string(),
            self.voice.display().to_string(),
            "--output_raw".to_string(),
        ]
    }

    pub fn play_argv(&self) -> Vec<String> {
        [
            self.player.as_str(),
            "--raw",
            "--rate",
            &self.sample_rate.to_string(),
            "--channels",
            "1",
            "--format",
            "s16",
            "-",
        ]
        .map(String::from)
        .to_vec()
    }

    /// Synthesizes each of `texts` into memory for good, without playing
    /// it, so the fixed replies never wait for piper. Stops at the first
    /// failure.
    pub async fn prewarm(&self, texts: &[&str]) {
        for &text in texts {
            let cached = self.cache().get(text);
            if let Some(pcm) = cached {
                self.cache().pin(text, pcm);
                continue;
            }
            match self.synthesize(text).await {
                Ok(pcm) => self.cache().pin(text, pcm.into()),
                Err(e) => {
                    tracing::warn!("could not synthesize the fixed replies: {e:#}");
                    return;
                }
            }
        }
    }

    /// Plays `text` from memory, or synthesizes it, streaming piper's output
    /// to pw-play as it comes and keeping it for next time.
    pub async fn speak(&self, text: &str) -> anyhow::Result<()> {
        let cached = self.cache().get(text);
        match cached {
            Some(pcm) => self.play(&pcm).await,
            None => {
                let pcm = self.synthesize_and_play(text).await?;
                self.cache().remember(text, pcm.into());
                Ok(())
            }
        }
    }

    fn cache(&self) -> MutexGuard<'_, PcmCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts piper with `text` on its stdin.
    async fn start_piper(&self, text: &str) -> anyhow::Result<Child> {
        let synth = self.synth_argv();
        let mut piper = Command::new(&synth[0])
            .args(&synth[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("starting piper")?;
        let mut stdin = piper
            .stdin
            .take()
            .ok_or_else(|| anyhow!("piper stdin unavailable"))?;
        // A broken pipe here means piper already died; its exit status says why.
        let _ = stdin.write_all(text.as_bytes()).await;
        Ok(piper)
    }

    fn start_player(&self) -> anyhow::Result<Child> {
        let play = self.play_argv();
        Command::new(&play[0])
            .args(&play[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("starting pw-play")
    }

    async fn synthesize(&self, text: &str) -> anyhow::Result<Vec<u8>> {
        let mut piper = self.start_piper(text).await?;
        let mut pcm = Vec::new();
        if let Some(mut audio) = piper.stdout.take() {
            audio
                .read_to_end(&mut pcm)
                .await
                .context("reading piper's audio")?;
        }
        let status = piper.wait().await.context("waiting for piper")?;
        if !status.success() {
            bail!("piper failed: {status}");
        }
        Ok(pcm)
    }

    async fn play(&self, pcm: &[u8]) -> anyhow::Result<()> {
        let mut player = self.start_player()?;
        let mut sink = player
            .stdin
            .take()
            .ok_or_else(|| anyhow!("pw-play stdin unavailable"))?;
        // A broken pipe means pw-play exited; its status says why.
        let written = sink.write_all(pcm).await;
        drop(sink);
        let played = player
            .wait_with_output()
            .await
            .context("waiting for pw-play")?;
        if !played.status.success() {
            return Err(player_failed(played.status, &played.stderr));
        }
        written.context("writing audio to pw-play")
    }

    /// Pumps piper's output into pw-play as it arrives and returns all of it.
    async fn synthesize_and_play(&self, text: &str) -> anyhow::Result<Vec<u8>> {
        let mut piper = self.start_piper(text).await?;
        let mut player = self.start_player()?;
        let mut audio = piper
            .stdout
            .take()
            .ok_or_else(|| anyhow!("piper stdout unavailable"))?;
        let mut sink = player
            .stdin
            .take()
            .ok_or_else(|| anyhow!("pw-play stdin unavailable"))?;
        let mut pcm = Vec::new();
        let mut chunk = vec![0; 16 * 1024];
        let mut write_error = None;
        loop {
            let n = audio
                .read(&mut chunk)
                .await
                .context("reading piper's audio")?;
            if n == 0 {
                break;
            }
            pcm.extend_from_slice(&chunk[..n]);
            if let Err(e) = sink.write_all(&chunk[..n]).await {
                write_error = Some(e);
                break;
            }
        }
        drop(sink);
        drop(audio);
        let played = player
            .wait_with_output()
            .await
            .context("waiting for pw-play")?;
        let piper_status = piper.wait().await.context("waiting for piper")?;
        // A player that dies first takes piper down with SIGPIPE, so its own
        // error is the one that explains what happened.
        if !played.status.success() {
            return Err(player_failed(played.status, &played.stderr));
        }
        if let Some(e) = write_error {
            return Err(e).context("writing audio to pw-play");
        }
        if !piper_status.success() {
            bail!("piper failed: {piper_status}");
        }
        Ok(pcm)
    }
}

/// pw-play's exit status and the last line it printed.
fn player_failed(status: std::process::ExitStatus, stderr: &[u8]) -> anyhow::Error {
    let stderr = String::from_utf8_lossy(stderr);
    match stderr.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(line) => anyhow!("pw-play failed ({status}): {line}"),
        None => anyhow!("pw-play failed: {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    #[test]
    fn argv_shapes() {
        let p = Piper::new("/x/piper".into(), "/v/a.onnx".into(), 22050);
        assert_eq!(
            p.synth_argv(),
            ["/x/piper", "--model", "/v/a.onnx", "--output_raw"]
        );
        // Without `--raw`, pw-play asks libsndfile to find a header on stdin.
        assert_eq!(
            p.play_argv(),
            [
                "pw-play",
                "--raw",
                "--rate",
                "22050",
                "--channels",
                "1",
                "--format",
                "s16",
                "-"
            ]
        );
    }

    /// Writes an executable shell script and returns its path.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A piper that logs each run to `runs` and "synthesizes" the text as
    /// itself, and a player that appends what it plays to `played`.
    fn recording_piper(dir: &Path) -> Piper {
        let runs = dir.join("runs");
        let played = dir.join("played");
        let piper = script(
            dir,
            "piper",
            &format!("echo run >> '{}'; cat", runs.display()),
        );
        let player = script(dir, "player", &format!("cat >> '{}'", played.display()));
        Piper {
            player: player.display().to_string(),
            ..Piper::new(piper, "/v/a.onnx".into(), 22050)
        }
    }

    fn piper_runs(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("runs"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn played(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("played")).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_repeated_reply_is_played_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        let p = recording_piper(dir.path());
        p.speak("Opening Firefox.").await.unwrap();
        p.speak("Opening Firefox.").await.unwrap();
        assert_eq!(piper_runs(dir.path()), 1);
        assert_eq!(played(dir.path()), "Opening Firefox.Opening Firefox.");
    }

    #[tokio::test]
    async fn a_failed_synthesis_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let p = recording_piper(dir.path());
        let runs = dir.path().join("runs");
        script(
            dir.path(),
            "piper",
            &format!("echo run >> '{}'; cat; exit 1", runs.display()),
        );
        assert!(p.speak("Paused.").await.is_err());
        assert!(p.speak("Paused.").await.is_err());
        assert_eq!(piper_runs(dir.path()), 2);
    }

    #[tokio::test]
    async fn prewarmed_replies_play_without_waiting_for_piper() {
        let dir = tempfile::tempdir().unwrap();
        let p = recording_piper(dir.path());
        p.prewarm(&["Paused.", "Skipping."]).await;
        assert_eq!(piper_runs(dir.path()), 2);
        assert_eq!(played(dir.path()), "", "prewarming is silent");
        // A clone, as the pipeline holds, shares the memory.
        p.clone().speak("Skipping.").await.unwrap();
        assert_eq!(piper_runs(dir.path()), 2);
        assert_eq!(played(dir.path()), "Skipping.");
    }

    #[test]
    fn only_the_recent_templated_replies_are_kept() {
        let mut cache = PcmCache::default();
        cache.pin("Paused.", Arc::from(&b"p"[..]));
        for i in 0..RECENT_REPLIES {
            cache.remember(&format!("Opening {i}."), Arc::from(&b"o"[..]));
        }
        // Using the oldest one makes it the newest, so "Opening 1." goes next.
        assert!(cache.get("Opening 0.").is_some());
        cache.remember("Volume 50.", Arc::from(&b"v"[..]));
        assert!(cache.get("Opening 1.").is_none());
        assert!(cache.get("Opening 0.").is_some());
        assert!(cache.get("Volume 50.").is_some());
        assert!(cache.get("Paused.").is_some());
        assert_eq!(cache.recent.len(), RECENT_REPLIES);
    }

    #[tokio::test]
    async fn player_error_is_not_masked_by_piper() {
        let dir = tempfile::tempdir().unwrap();
        // Piper writes far more than a pipe holds, so it dies of SIGPIPE once
        // the player is gone.
        let piper = script(
            dir.path(),
            "piper",
            "cat >/dev/null; head -c 4000000 /dev/zero",
        );
        let player = script(
            dir.path(),
            "player",
            "echo 'sndfile: failed to open audio file' >&2; exit 1",
        );
        let p = Piper {
            player: player.display().to_string(),
            ..Piper::new(piper, "/v/a.onnx".into(), 22050)
        };
        let err = p.speak("Paused.").await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("failed to open audio file"), "{msg}");
        assert!(!msg.contains("piper"), "{msg}");
    }
}
