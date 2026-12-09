//! First-run setup: config, Spotify sign-in, echo cancellation, the GNOME
//! extension and the systemd user service.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

use crate::config::{Config, paths};
use crate::overlay::AlreadyRunning;
use crate::spotify::auth::{TokenStore, login};

pub const ACCOUNTS_BASE: &str = "https://accounts.spotify.com";

pub(crate) const DEFAULT_CONFIG: &str = r#"# bro configuration. Every key is listed; the values shown are the defaults.

# Microphone to listen on (a PipeWire source name, see `pactl list short sources`).
# Unset means the system default microphone.
# mic_source = "alsa_input.usb-Generic_AB13X"

# Cancel bro's own speakers out of the microphone so that music playing on the
# speakers does not drown out the wake word. Needs `bro setup` to have written
# ~/.config/pipewire/pipewire.conf.d/bro-echo-cancel.conf.
echo_cancel = true

# Client ID of your Spotify developer app. See the "Spotify developer app"
# section of the README.
# spotify_client_id = ""

# Local port for the Spotify sign-in redirect. The Redirect URI in the Spotify
# dashboard must be http://127.0.0.1:<port>/callback.
spotify_redirect_port = 8898

# Whisper model used for the command: ggml-<whisper_model>.bin in
# ~/.local/share/bro/models/.
whisper_model = "base.en"

# Level Spotify is ducked to while bro listens and speaks, 0.0 to 1.0.
duck_level = 0.3

# Voice-activity threshold on the microphone, as a fraction of full scale.
vad_threshold = 0.015

# Extra names for "open <name>", mapping to a desktop application id.
# [app_aliases]
# chrome = "com.google.Chrome"
"#;

const EXT_FILES: [(&str, &str); 4] = [
    (
        "metadata.json",
        include_str!("../extension/bro@local/metadata.json"),
    ),
    (
        "extension.js",
        include_str!("../extension/bro@local/extension.js"),
    ),
    (
        "stylesheet.css",
        include_str!("../extension/bro@local/stylesheet.css"),
    ),
    (
        "icons/bro-symbolic.svg",
        include_str!("../extension/bro@local/icons/bro-symbolic.svg"),
    ),
];

/// PipeWire drop-in that adds an echo-cancelled microphone, `bro-aec-source`.
///
/// `monitor.mode = true` takes the echo reference from the default sink's
/// monitor instead of creating a virtual sink. `priority.session = 0` keeps
/// the new source from becoming the default microphone. `nofail` lets
/// PipeWire start without the module if it fails to load, rather than not at
/// all. A `mic` with `"` or `\` would break out of the quoted value, so it is
/// refused.
pub fn aec_conf(mic: Option<&str>) -> anyhow::Result<String> {
    if let Some(m) = mic
        && m.contains(['"', '\\'])
    {
        bail!("mic_source can't contain \" or \\ (it is {m:?}); fix it in config.toml");
    }
    let target = mic
        .map(|m| format!(" target.object = \"{m}\""))
        .unwrap_or_default();
    Ok(format!(
        r#"context.modules = [
  {{ name = libpipewire-module-echo-cancel
    args = {{
      library.name = aec/libspa-aec-webrtc
      monitor.mode = true
      capture.props = {{ node.name = "bro-aec-capture" node.passive = true{target} }}
      source.props = {{ node.name = "bro-aec-source" node.description = "bro echo-cancelled mic" priority.session = 0 }}
    }}
    flags = [ nofail ]
  }}
]
"#
    ))
}

/// The systemd user unit. The daemon logs at info by default (see
/// `init_tracing`), so the unit sets no `RUST_LOG`. `LimitCORE=0`: a core
/// dump would write mic audio to disk.
pub fn unit_file(bin: &Path) -> String {
    format!(
        "[Unit]
Description=bro voice assistant
PartOf=graphical-session.target
After=graphical-session.target pipewire.service pipewire-pulse.service

[Service]
ExecStart={} run
Restart=on-failure
RestartSec=2
RestartPreventExitStatus={}
LimitCORE=0

[Install]
WantedBy=graphical-session.target
",
        bin.display(),
        AlreadyRunning::EXIT_CODE
    )
}

/// Writes the commented default config unless `path` already exists. Returns
/// whether it wrote.
pub fn write_default_config(path: &Path) -> anyhow::Result<bool> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    match file {
        Ok(mut file) => {
            file.write_all(DEFAULT_CONFIG.as_bytes())
                .with_context(|| format!("writing {}", path.display()))?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
    }
}

/// The PipeWire drop-in's file name.
const AEC_CONF: &str = "bro-echo-cancel.conf";
/// What earlier versions called it.
const OLD_AEC_CONF: &str = "bro-aec.conf";

/// Writes the echo-cancel drop-in into `dir` and returns its path. A drop-in
/// under the old name is removed, so echo cancellation never loads twice.
pub fn write_aec_conf(dir: &Path, mic: Option<&str>) -> anyhow::Result<PathBuf> {
    let path = write_in(dir, AEC_CONF, &aec_conf(mic)?)?;
    let old = dir.join(OLD_AEC_CONF);
    match std::fs::remove_file(&old) {
        Ok(()) => println!("Removed {}", old.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing {}", old.display())),
    }
    Ok(path)
}

/// Writes `bro.service` into `dir` and returns its path.
pub fn write_unit(dir: &Path, bin: &Path) -> anyhow::Result<PathBuf> {
    write_in(dir, "bro.service", &unit_file(bin))
}

fn write_in(dir: &Path, name: &str, text: &str) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(name);
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Writes the extension files, embedded in the binary, to `dest_root/bro@local`.
/// `_src` is the repo's extension directory; the embedded copy is used so an
/// installed binary needs no checkout. An existing install is replaced. If it
/// is a symlink (the dev install), the link is removed, never its target.
pub fn install_extension(_src: &Path, dest_root: &Path) -> anyhow::Result<()> {
    let dest = dest_root.join("bro@local");
    match dest.symlink_metadata() {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&dest),
        Ok(_) => std::fs::remove_file(&dest),
        Err(_) => Ok(()),
    }
    .with_context(|| format!("removing the old {}", dest.display()))?;
    std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
    for (name, text) in EXT_FILES {
        let path = dest.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

const APP_JS: &str = include_str!("../app/bro-app.js");
const APP_ICON: &str = include_str!("../app/dev.bro.App.svg");

/// A path as one `Exec` argument, quoted per the Desktop Entry spec: in double
/// quotes, with `"`, `` ` ``, `$` and `\` backslash-escaped and `%` doubled.
fn exec_quote(path: &Path) -> String {
    let mut out = String::from("\"");
    for c in path.display().to_string().chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The app-grid entry for the bro window.
pub fn desktop_entry(app_js: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=bro\n\
         Comment=Voice assistant\n\
         Exec=gjs -m {}\n\
         Icon=dev.bro.App\n\
         Categories=Utility;\n\
         StartupNotify=true\n",
        exec_quote(app_js)
    )
}

/// Writes `{data_home}/bro/app/bro-app.js`, `{data_home}/applications/dev.bro.App.desktop`
/// and `{data_home}/icons/hicolor/scalable/apps/dev.bro.App.svg`, from copies
/// embedded in the binary.
pub fn install_app(data_home: &Path) -> anyhow::Result<()> {
    let app_js = data_home.join("bro").join("app").join("bro-app.js");
    write_file(&app_js, APP_JS)?;
    write_file(
        &data_home.join("applications").join("dev.bro.App.desktop"),
        &desktop_entry(&app_js),
    )?;
    write_file(
        &data_home
            .join("icons")
            .join("hicolor")
            .join("scalable")
            .join("apps")
            .join("dev.bro.App.svg"),
        APP_ICON,
    )
}

fn write_file(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Only `y` or `Y`, ignoring surrounding whitespace, is a yes.
fn is_yes(answer: &str) -> bool {
    matches!(answer.trim(), "y" | "Y")
}

fn ask_restart() -> bool {
    println!("Restart PipeWire now? Audio will cut out for a second. [y/N]");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok() && is_yes(&line)
}

fn home() -> anyhow::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn xdg(var: &str, home_rel: &str) -> anyhow::Result<PathBuf> {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home()?.join(home_rel)),
    }
}

fn systemctl(args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("running systemctl")?;
    if !status.success() {
        bail!("systemctl --user {} failed ({status})", args.join(" "));
    }
    Ok(())
}

async fn spotify_login(config: &Config) -> anyhow::Result<bool> {
    let Some(client_id) = config.spotify_client_id.as_deref() else {
        return Ok(false);
    };
    let store = TokenStore {
        path: paths().config_dir.join("spotify_token.json"),
    };
    login(
        ACCOUNTS_BASE,
        client_id,
        config.spotify_redirect_port,
        &store,
    )
    .await?;
    println!("Spotify connected.");
    Ok(true)
}

const NO_CLIENT_ID: &str = "No spotify_client_id in ~/.config/bro/config.toml. Read the \"Spotify developer app\" section of the README, then run `bro setup` again.";

/// What a failed Spotify sign-in means for the rest of setup: `Ok` to carry on
/// (with the error to print), `Err` to abort.
fn login_outcome(
    only_spotify: bool,
    result: anyhow::Result<bool>,
) -> anyhow::Result<Option<String>> {
    match result {
        Ok(true) => Ok(None),
        Ok(false) if only_spotify => bail!("{NO_CLIENT_ID}"),
        Ok(false) => Ok(Some(NO_CLIENT_ID.to_string())),
        Err(e) if only_spotify => Err(e),
        Err(e) => Ok(Some(format!(
            "Spotify sign-in failed: {e:#}\nContinuing; run `bro setup spotify` later."
        ))),
    }
}

/// `bro setup`, or `bro setup spotify` when `only_spotify`.
pub async fn run_setup(only_spotify: bool) -> anyhow::Result<()> {
    let config_path = Config::default_path();
    if only_spotify {
        let config = Config::load(&config_path)?;
        login_outcome(true, spotify_login(&config).await)?;
        return Ok(());
    }

    if write_default_config(&config_path)? {
        println!("Wrote {}", config_path.display());
    }
    let config = Config::load(&config_path)?;

    if let Some(message) = login_outcome(false, spotify_login(&config).await)? {
        println!("{message}");
    }

    if config.echo_cancel {
        let dir = xdg("XDG_CONFIG_HOME", ".config")?
            .join("pipewire")
            .join("pipewire.conf.d");
        let path = write_aec_conf(&dir, config.mic_source.as_deref())?;
        println!("Wrote {}", path.display());
        if ask_restart() {
            if let Err(e) = systemctl(&["restart", "pipewire", "pipewire-pulse", "wireplumber"]) {
                println!("Could not restart PipeWire: {e:#}");
            }
        } else {
            println!("Echo cancellation starts after PipeWire restarts or you log in again.");
        }
    }

    let ext_root = xdg("XDG_DATA_HOME", ".local/share")?
        .join("gnome-shell")
        .join("extensions");
    install_extension(Path::new("extension/bro@local"), &ext_root)?;
    println!(
        "Installed the extension to {}",
        ext_root.join("bro@local").display()
    );
    let enabled = Command::new("gnome-extensions")
        .args(["enable", "bro@local"])
        .status()
        .is_ok_and(|s| s.success());
    if !enabled {
        println!("Log out and back in, then run: gnome-extensions enable bro@local");
    }

    let data_home = xdg("XDG_DATA_HOME", ".local/share")?;
    install_app(&data_home)?;
    println!(
        "Installed the app to {}",
        data_home
            .join("applications")
            .join("dev.bro.App.desktop")
            .display()
    );

    let bin = home()?.join(".cargo").join("bin").join("bro");
    let unit_dir = xdg("XDG_CONFIG_HOME", ".config")?
        .join("systemd")
        .join("user");
    let unit = write_unit(&unit_dir, &bin)?;
    println!("Wrote {}", unit.display());
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "bro.service"])?;
    // `enable --now` leaves a running service alone, so an update would keep
    // the old binary.
    systemctl(&["restart", "bro.service"])?;
    println!("bro is running. Logs: journalctl --user -u bro -f");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn aec_conf_without_mic() {
        let c = aec_conf(None).unwrap();
        assert!(c.contains("bro-aec-source"));
        assert!(c.contains("monitor.mode = true"));
        assert!(!c.contains("target.object"));
    }

    #[test]
    fn aec_conf_with_mic() {
        assert!(
            aec_conf(Some("alsa_input.usb-Generic_AB13X"))
                .unwrap()
                .contains("target.object = \"alsa_input.usb-Generic_AB13X\"")
        );
    }

    #[test]
    fn aec_conf_does_not_claim_default_source() {
        let c = aec_conf(None).unwrap();
        assert!(c.contains("priority.session = 0"));
        assert!(c.contains("node.passive = true"));
    }

    #[test]
    fn aec_conf_cannot_take_pipewire_down() {
        // Without nofail, a module that fails to load stops PipeWire starting.
        let c = aec_conf(None).unwrap();
        assert!(c.contains("flags = [ nofail ]"), "{c}");
    }

    #[test]
    fn aec_conf_refuses_quotes_and_backslashes_in_the_mic() {
        let dir = tempfile::tempdir().unwrap();
        for mic in ["alsa\"input", "alsa\\input"] {
            let err = write_aec_conf(dir.path(), Some(mic)).unwrap_err();
            assert!(err.to_string().contains("mic_source"), "{err}");
        }
        assert!(!dir.path().join("bro-echo-cancel.conf").exists());
    }

    #[test]
    fn unit_has_restart_and_target() {
        let u = unit_file(Path::new("/home/u/.cargo/bin/bro"));
        assert!(u.contains("ExecStart=/home/u/.cargo/bin/bro run"));
        assert!(u.contains("Restart=on-failure"));
        assert!(u.contains("WantedBy=graphical-session.target"));
    }

    #[test]
    fn units_never_dump_core() {
        // A core dump would hold mic audio, which must never reach the disk.
        let reference = include_str!("../systemd/bro.service");
        for unit in [unit_file(Path::new("/x/bro")).as_str(), reference] {
            assert!(unit.lines().any(|l| l == "LimitCORE=0"), "{unit}");
        }
    }

    #[test]
    fn units_do_not_restart_into_a_running_bro() {
        let line = format!("RestartPreventExitStatus={}", AlreadyRunning::EXIT_CODE);
        let reference = include_str!("../systemd/bro.service");
        for unit in [unit_file(Path::new("/x/bro")).as_str(), reference] {
            assert!(unit.lines().any(|l| l == line), "{unit}");
        }
    }

    #[test]
    fn extension_install_copies_files() {
        let src = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        install_extension(src.path(), dest.path()).unwrap();
        for f in ["metadata.json", "extension.js", "stylesheet.css"] {
            assert!(dest.path().join("bro@local").join(f).is_file(), "{f}");
        }
        assert!(
            dest.path()
                .join("bro@local/icons/bro-symbolic.svg")
                .is_file()
        );
    }

    #[test]
    fn install_app_writes_entry_icon_and_script() {
        let data_home = tempfile::tempdir().unwrap();
        install_app(data_home.path()).unwrap();
        let app_js = data_home.path().join("bro/app/bro-app.js");
        assert!(app_js.is_file());
        assert!(
            data_home
                .path()
                .join("icons/hicolor/scalable/apps/dev.bro.App.svg")
                .is_file()
        );
        let entry =
            std::fs::read_to_string(data_home.path().join("applications/dev.bro.App.desktop"))
                .unwrap();
        let expected = format!(
            "[Desktop Entry]\nType=Application\nName=bro\nComment=Voice assistant\nExec=gjs -m \"{}\"\nIcon=dev.bro.App\nCategories=Utility;\nStartupNotify=true\n",
            app_js.display()
        );
        assert_eq!(entry, expected);
        assert_eq!(entry, desktop_entry(&app_js));
        assert_eq!(std::fs::read_to_string(&app_js).unwrap(), APP_JS);
    }

    #[test]
    fn desktop_entry_quotes_a_path_with_spaces_and_specials() {
        let entry = desktop_entry(Path::new("/home/a b/$x\"`\\%/bro-app.js"));
        assert!(
            entry.contains("Exec=gjs -m \"/home/a b/\\$x\\\"\\`\\\\%%/bro-app.js\"\n"),
            "{entry}"
        );
    }

    #[test]
    fn extension_install_replaces_a_dev_symlink_without_touching_its_target() {
        let repo = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        for f in ["metadata.json", "extension.js", "stylesheet.css"] {
            std::fs::write(repo.path().join(f), "repo copy").unwrap();
        }
        let link = dest.path().join("bro@local");
        std::os::unix::fs::symlink(repo.path(), &link).unwrap();
        install_extension(Path::new("unused"), dest.path()).unwrap();
        assert!(!link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(link.is_dir());
        assert!(link.join("extension.js").is_file());
        for f in ["metadata.json", "extension.js", "stylesheet.css"] {
            assert_eq!(
                std::fs::read_to_string(repo.path().join(f)).unwrap(),
                "repo copy",
                "{f}"
            );
        }
    }

    #[test]
    fn default_config_equals_default() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        assert!(write_default_config(&p).unwrap());
        assert_eq!(Config::load(&p).unwrap(), Config::default());
        let text = std::fs::read_to_string(&p).unwrap();
        for key in [
            "mic_source",
            "echo_cancel",
            "spotify_client_id",
            "spotify_redirect_port",
            "whisper_model",
            "duck_level",
            "vad_threshold",
            "app_aliases",
        ] {
            assert!(text.contains(key), "{key}");
        }
    }

    #[test]
    fn default_config_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("config.toml");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "echo_cancel = false\n").unwrap();
        assert!(!write_default_config(&p).unwrap());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "echo_cancel = false\n"
        );
    }

    #[test]
    fn default_config_with_an_alias_uncommented_parses() {
        let with_alias =
            format!("{DEFAULT_CONFIG}\n[app_aliases]\nchrome = \"com.google.Chrome\"\n");
        let parsed: Config = toml::from_str(&with_alias).unwrap();
        assert_eq!(parsed.app_aliases["chrome"], "com.google.Chrome");
    }

    #[test]
    fn write_aec_conf_replaces_the_old_drop_in() {
        // Two drop-ins would load echo cancellation twice.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bro-aec.conf"), "old").unwrap();
        std::fs::write(dir.path().join("other.conf"), "keep").unwrap();
        write_aec_conf(dir.path(), None).unwrap();
        assert!(dir.path().join("bro-echo-cancel.conf").exists());
        assert!(!dir.path().join("bro-aec.conf").exists());
        assert!(dir.path().join("other.conf").exists());
    }

    #[test]
    fn write_aec_conf_and_unit_create_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let aec = dir.path().join("pw").join("pipewire.conf.d");
        let path = write_aec_conf(&aec, Some("mic")).unwrap();
        assert_eq!(path, aec.join("bro-echo-cancel.conf"));
        assert!(std::fs::read_to_string(path).unwrap().contains("\"mic\""));
        let units = dir.path().join("systemd").join("user");
        let path = write_unit(&units, Path::new("/x/bro")).unwrap();
        assert_eq!(path, units.join("bro.service"));
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains("/x/bro run")
        );
    }

    #[test]
    fn existing_config_is_left_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, b"whisper_model = \"tiny.en\"\r\n").unwrap();
        assert!(!write_default_config(&p).unwrap());
        assert_eq!(
            std::fs::read(&p).unwrap(),
            b"whisper_model = \"tiny.en\"\r\n"
        );
    }

    #[test]
    fn login_failure_continues_setup_but_not_setup_spotify() {
        let fail = || Err(anyhow::anyhow!("timed out"));
        let msg = login_outcome(false, fail()).unwrap().unwrap();
        assert!(msg.contains("timed out") && msg.contains("bro setup spotify"));
        assert!(login_outcome(true, fail()).is_err());
        assert_eq!(login_outcome(false, Ok(true)).unwrap(), None);
        assert!(login_outcome(false, Ok(false)).unwrap().is_some());
        assert!(login_outcome(true, Ok(false)).is_err());
    }

    #[test]
    fn restart_answer_only_accepts_y() {
        assert!(is_yes("y"));
        assert!(is_yes(" Y\n"));
        for no in ["", "\n", "n", "yes", "yy", "no"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }
}
