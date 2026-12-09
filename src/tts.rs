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
            "pw-play",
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
        let mut player = Command::new(&play[0])
            .args(&play[1..])
            .stdin(piper_out)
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

        let piper_status = piper.wait().await.context("waiting for piper")?;
        let player_status = player.wait().await.context("waiting for pw-play")?;
        if !piper_status.success() {
            return Err(anyhow!("piper failed: {piper_status}"));
        }
        if !player_status.success() {
            return Err(anyhow!("pw-play failed: {player_status}"));
        }
        written.context("writing text to piper")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_shapes() {
        let p = Piper {
            bin: "/x/piper".into(),
            voice: "/v/a.onnx".into(),
            sample_rate: 22050,
        };
        assert_eq!(
            p.synth_argv(),
            ["/x/piper", "--model", "/v/a.onnx", "--output_raw"]
        );
        assert_eq!(
            p.play_argv(),
            ["pw-play", "--rate", "22050", "--channels", "1", "--format", "s16", "-"]
        );
    }
}
