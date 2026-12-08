use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub models_dir: PathBuf,
    pub lib_dir: PathBuf,
    pub piper_bin: PathBuf,
    pub voices_dir: PathBuf,
}

fn xdg_dir(var: &str, home_rel: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(home_rel)
        }
    }
}

pub fn paths() -> Paths {
    let config_dir = xdg_dir("XDG_CONFIG_HOME", ".config").join("bro");
    let data_dir = xdg_dir("XDG_DATA_HOME", ".local/share").join("bro");
    let state_dir = xdg_dir("XDG_STATE_HOME", ".local/state").join("bro");
    Paths {
        models_dir: data_dir.join("models"),
        lib_dir: data_dir.join("lib"),
        piper_bin: data_dir.join("piper").join("piper"),
        voices_dir: data_dir.join("voices"),
        config_dir,
        data_dir,
        state_dir,
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mic_source: Option<String>,
    pub echo_cancel: bool,
    pub spotify_client_id: Option<String>,
    pub spotify_redirect_port: u16,
    pub whisper_model: String,
    pub duck_level: f32,
    pub vad_threshold: f32,
    pub app_aliases: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mic_source: None,
            echo_cancel: true,
            spotify_client_id: None,
            spotify_redirect_port: 8898,
            whisper_model: "base.en".to_string(),
            duck_level: 0.30,
            vad_threshold: 0.015,
            app_aliases: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load config from `path`; a missing file yields defaults.
    pub fn load(path: &Path) -> anyhow::Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("parsing config {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading config {}", path.display())),
        }
    }

    pub fn default_path() -> PathBuf {
        paths().config_dir.join("config.toml")
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_file_missing() {
        let c = Config::load(Path::new("/nonexistent/bro.toml")).unwrap();
        assert_eq!(c.spotify_redirect_port, 8898);
        assert_eq!(c.whisper_model, "base.en");
        assert!(c.echo_cancel);
        assert!((c.duck_level - 0.30).abs() < 1e-6);
        assert!(c.mic_source.is_none());
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "echo_cancel = false\n[app_aliases]\nchrome = \"com.google.Chrome\"\n").unwrap();
        let c = Config::load(&p).unwrap();
        assert!(!c.echo_cancel);
        assert_eq!(c.app_aliases["chrome"], "com.google.Chrome");
        assert_eq!(c.spotify_redirect_port, 8898);
    }
}
