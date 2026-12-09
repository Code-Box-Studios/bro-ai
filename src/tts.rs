use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{Context, anyhow};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::Paths;

const VOICE_NAME: &str = "en_GB-alan-medium";

/// Piper text-to-speech, played through PipeWire.
#[derive(Debug, Clone)]
pub struct Piper {
    pub bin: PathBuf,
    pub voice: PathBuf,
    pub sample_rate: u32,
    /// Plays raw PCM from stdin: `pw-play` outside tests.
    pub player: String,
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
        Ok(Self {
            bin: p.piper_bin.clone(),
            voice,
            sample_rate,
            player: "pw-play".to_string(),
        })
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

    /// Synthesize `text` and play it. Piper's stdout is handed straight to
    /// pw-play's stdin, so audio streams while piper is still synthesizing.
    pub async fn speak(&self, text: &str) -> anyhow::Result<()> {
        let synth = self.synth_argv();
        let mut piper = Command::new(&synth[0])
            .args(&synth[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("starting piper")?;
        let piper_out: Stdio = piper
            .stdout
            .take()
            .ok_or_else(|| anyhow!("piper stdout unavailable"))?
            .try_into()
            .context("handing piper output to pw-play")?;
        let play = self.play_argv();
        let player = Command::new(&play[0])
            .args(&play[1..])
            .stdin(piper_out)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("starting pw-play")?;

        let mut stdin = piper
            .stdin
            .take()
            .ok_or_else(|| anyhow!("piper stdin unavailable"))?;
        // A broken pipe here means piper already died; its exit status below explains it.
        let written = stdin.write_all(text.as_bytes()).await;
        drop(stdin);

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
        if !piper_status.success() {
            return Err(anyhow!("piper failed: {piper_status}"));
        }
        written.context("writing text to piper")?;
        Ok(())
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
        let p = Piper {
            bin: "/x/piper".into(),
            voice: "/v/a.onnx".into(),
            sample_rate: 22050,
            player: "pw-play".into(),
        };
        assert_eq!(
            p.synth_argv(),
            ["/x/piper", "--model", "/v/a.onnx", "--output_raw"]
        );
        // Without `--raw`, pw-play asks libsndfile to find a header on stdin.
        assert_eq!(
            p.play_argv(),
            [
                "pw-play", "--raw", "--rate", "22050", "--channels", "1", "--format", "s16", "-"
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

    #[tokio::test]
    async fn player_error_is_not_masked_by_piper() {
        let dir = tempfile::tempdir().unwrap();
        // Piper writes far more than a pipe holds, so it dies of SIGPIPE once
        // the player is gone.
        let piper = script(dir.path(), "piper", "cat >/dev/null; head -c 4000000 /dev/zero");
        let player = script(
            dir.path(),
            "player",
            "echo 'sndfile: failed to open audio file' >&2; exit 1",
        );
        let p = Piper {
            bin: piper,
            voice: "/v/a.onnx".into(),
            sample_rate: 22050,
            player: player.display().to_string(),
        };
        let err = p.speak("Paused.").await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("failed to open audio file"), "{msg}");
        assert!(!msg.contains("piper"), "{msg}");
    }
}
