//! `bro status` and `bro config set`: what the top-bar icon and the app
//! window read and change.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Serialize;
use toml_edit::{DocumentMut, value};

use crate::config::{Config, paths};
use crate::setup::DEFAULT_CONFIG;

pub const SETTABLE_KEYS: [&str; 4] = [
    "spotify_client_id",
    "echo_cancel",
    "whisper_model",
    "duck_level",
];
pub const WHISPER_MODELS: [&str; 2] = ["base.en", "small.en"];

/// Where `bro setup` writes the user unit: `$XDG_CONFIG_HOME/systemd/user/bro.service`.
pub fn unit_path() -> PathBuf {
    // `config_dir` is `$XDG_CONFIG_HOME/bro`.
    let base = paths().config_dir;
    base.parent()
        .unwrap_or(&base)
        .join("systemd")
        .join("user")
        .join("bro.service")
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Status {
    pub config_path: String,
    pub config_error: Option<String>,
    pub echo_cancel: bool,
    pub whisper_model: String,
    pub duck_level: f32,
    pub spotify_client_id: Option<String>,
    pub spotify_connected: bool,
    pub service_installed: bool,
}

/// Reads the config and the two files; never fails. A config that does not
/// load is reported in `config_error` and the other settings are defaults.
pub fn status(config_path: &Path, token_path: &Path, unit_path: &Path) -> Status {
    let (config, config_error) = match Config::load(config_path) {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(format!("{e:#}"))),
    };
    Status {
        config_path: config_path.display().to_string(),
        config_error,
        echo_cancel: config.echo_cancel,
        whisper_model: config.whisper_model,
        duck_level: config.duck_level,
        spotify_client_id: config.spotify_client_id,
        spotify_connected: token_path.is_file(),
        service_installed: unit_path.is_file(),
    }
}

/// Sets one key in the config file, keeping its comments and other keys. A
/// missing file starts from the default config text. The edited text must
/// load as a `Config` before it replaces the file.
pub fn set_value(config_path: &Path, key: &str, raw: &str) -> anyhow::Result<()> {
    if !SETTABLE_KEYS.contains(&key) {
        bail!(
            "cannot set `{key}`; settable keys: {}",
            SETTABLE_KEYS.join(", ")
        );
    }
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DEFAULT_CONFIG.to_string(),
        Err(e) => {
            return Err(e).with_context(|| format!("reading config {}", config_path.display()));
        }
    };
    let mut doc: DocumentMut = text
        .parse()
        .with_context(|| format!("parsing config {}", config_path.display()))?;
    match key {
        "echo_cancel" => {
            let on = match raw {
                "true" => true,
                "false" => false,
                _ => bail!("echo_cancel must be true or false"),
            };
            put(&mut doc, key, value(on));
        }
        "duck_level" => {
            let level: f64 = raw
                .parse()
                .map_err(|_| anyhow::anyhow!("duck_level must be a number between 0 and 1"))?;
            if !(0.0..=1.0).contains(&level) {
                bail!("duck_level must be between 0 and 1");
            }
            put(&mut doc, key, value(level));
        }
        "whisper_model" => {
            if !WHISPER_MODELS.contains(&raw) {
                bail!(
                    "whisper_model must be one of: {}",
                    WHISPER_MODELS.join(", ")
                );
            }
            put(&mut doc, key, value(raw));
        }
        _ => {
            let id = raw.trim();
            if id.is_empty() {
                doc.remove(key);
            } else if id.chars().all(|c| c.is_ascii_alphanumeric()) {
                put(&mut doc, key, value(id));
            } else {
                bail!("spotify_client_id must be letters and digits only");
            }
        }
    }
    let edited = doc.to_string();
    Config::from_toml_str(&edited).context("the edited config is not valid")?;
    write_atomically(config_path, &edited)
}

/// Replaces `key`'s value in the root table, keeping the comment on its line.
fn put(doc: &mut DocumentMut, key: &str, mut new: toml_edit::Item) {
    if let (Some(old), Some(new_value)) =
        (doc.get(key).and_then(|i| i.as_value()), new.as_value_mut())
    {
        *new_value.decor_mut() = old.decor().clone();
    }
    doc[key] = new;
}

fn write_atomically(path: &Path, text: &str) -> anyhow::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    let dir = dir.unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path.file_name().context("config path has no file name")?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::from(e).context(format!("replacing {}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, text).unwrap();
        (dir, p)
    }

    #[test]
    fn set_creates_file_from_default_text_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("nested").join("config.toml");
        set_value(&p, "duck_level", "0.5").unwrap();
        assert!(
            std::fs::read_to_string(&p)
                .unwrap()
                .contains("# bro configuration.")
        );
        let c = Config::load(&p).unwrap();
        assert_eq!(c.duck_level, 0.5);
        assert_eq!(
            Config {
                duck_level: 0.5,
                ..Config::default()
            },
            c
        );
    }

    #[test]
    fn set_preserves_comments_and_other_keys() {
        let (_d, p) = cfg(
            "# mine\nwhisper_model = \"small.en\"\n\n[app_aliases]\nchrome = \"com.google.Chrome\"\n",
        );
        set_value(&p, "echo_cancel", "false").unwrap();
        set_value(&p, "spotify_client_id", "abc123").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("# mine"), "{text}");
        assert!(text.contains("whisper_model = \"small.en\""), "{text}");
        assert!(text.contains("chrome = \"com.google.Chrome\""), "{text}");
        let c = Config::load(&p).unwrap();
        assert!(!c.echo_cancel);
        assert_eq!(c.spotify_client_id.as_deref(), Some("abc123"));
        assert_eq!(c.app_aliases["chrome"], "com.google.Chrome");
        let alias_at = text.find("[app_aliases]").unwrap();
        assert!(text.find("echo_cancel").unwrap() < alias_at, "{text}");
    }

    #[test]
    fn set_keeps_the_comment_on_the_changed_line() {
        let (_d, p) = cfg("duck_level = 0.3 # quiet\n");
        set_value(&p, "duck_level", "0.6").unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "duck_level = 0.6 # quiet\n"
        );
    }

    #[test]
    fn set_rejects_bad_values_and_leaves_file_untouched() {
        let original = "# mine\nduck_level = 0.3\n";
        let (_d, p) = cfg(original);
        for (key, val) in [
            ("duck_level", "1.5"),
            ("duck_level", "loud"),
            ("echo_cancel", "yes"),
            ("whisper_model", "large"),
            ("mic_volume", "3"),
            ("spotify_client_id", "a b"),
        ] {
            assert!(set_value(&p, key, val).is_err(), "{key}={val}");
            assert_eq!(
                std::fs::read_to_string(&p).unwrap(),
                original,
                "{key}={val}"
            );
        }
        let err = set_value(&p, "mic_volume", "3").unwrap_err();
        assert!(format!("{err:#}").contains("spotify_client_id"), "{err:#}");
    }

    #[test]
    fn set_empty_client_id_removes_key() {
        let (_d, p) = cfg("");
        set_value(&p, "spotify_client_id", "abc123").unwrap();
        assert_eq!(
            Config::load(&p).unwrap().spotify_client_id.as_deref(),
            Some("abc123")
        );
        set_value(&p, "spotify_client_id", "  ").unwrap();
        assert_eq!(Config::load(&p).unwrap().spotify_client_id, None);
    }

    #[test]
    fn status_reports_config_and_files() {
        let (d, p) = cfg("duck_level = 0.4\n");
        let token = d.path().join("spotify_token.json");
        std::fs::write(&token, "{}").unwrap();
        let s = status(&p, &token, &d.path().join("bro.service"));
        assert_eq!(
            s,
            Status {
                config_path: p.display().to_string(),
                config_error: None,
                echo_cancel: true,
                whisper_model: "base.en".into(),
                duck_level: 0.4,
                spotify_client_id: None,
                spotify_connected: true,
                service_installed: false,
            }
        );
    }

    #[test]
    fn status_reports_parse_error_without_failing() {
        let (d, p) = cfg("duck_levl = 0.4\n");
        let s = status(&p, &d.path().join("t"), &d.path().join("u"));
        assert!(
            s.config_error.as_deref().unwrap().contains("duck_levl"),
            "{s:?}"
        );
        assert_eq!(s.duck_level, 0.3);
        assert!(s.echo_cancel);
        assert_eq!(s.whisper_model, "base.en");
    }
}
