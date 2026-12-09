use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};

/// How long one pactl call may take. The audio thread waits on `duck`.
const PACTL_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct SinkInput {
    pub index: u32,
    pub volume_pct: u32,
}

/// Runs an argv and returns its stdout.
pub type Runner = fn(&[String]) -> anyhow::Result<String>;

pub fn find_spotify(pactl_json: &str) -> Option<SinkInput> {
    let value: serde_json::Value = serde_json::from_str(pactl_json).ok()?;
    value.as_array()?.iter().find_map(|stream| {
        let name = stream["properties"]["application.name"].as_str()?;
        if !name.eq_ignore_ascii_case("spotify") {
            return None;
        }
        let index = u32::try_from(stream["index"].as_u64()?).ok()?;
        let first = stream["volume"].as_object()?.values().next()?;
        let pct = first["value_percent"]
            .as_str()?
            .trim()
            .trim_end_matches('%')
            .parse()
            .ok()?;
        Some(SinkInput {
            index,
            volume_pct: pct,
        })
    })
}

pub fn set_volume_argv(index: u32, pct: u32) -> Vec<String> {
    vec![
        "pactl".into(),
        "set-sink-input-volume".into(),
        index.to_string(),
        format!("{pct}%"),
    ]
}

fn list_argv() -> Vec<String> {
    ["pactl", "-f", "json", "list", "sink-inputs"]
        .map(String::from)
        .to_vec()
}

/// Runs `argv` and returns its stdout, killing it after [`PACTL_TIMEOUT`].
fn system_runner(argv: &[String]) -> anyhow::Result<String> {
    let (program, args) = argv.split_first().context("empty command")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("running {program}"))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    // Read on another thread so a long listing can't fill the pipe and stall
    // the child while this one waits for it to exit.
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + PACTL_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} timed out after {PACTL_TIMEOUT:?}");
        }
        std::thread::sleep(POLL);
    };
    let out = reader
        .join()
        .map_err(|_| anyhow!("reading {program}'s output panicked"))?
        .with_context(|| format!("reading {program}'s output"))?;
    if !status.success() {
        bail!("{program} exited with {status}");
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub struct Ducker {
    level: f32,
    state_path: PathBuf,
    saved: Option<SinkInput>,
    runner: Runner,
}

impl Ducker {
    pub fn new(level: f32, state_path: PathBuf) -> Self {
        Self::with_runner(level, state_path, system_runner)
    }

    pub fn with_runner(level: f32, state_path: PathBuf, runner: Runner) -> Self {
        Self {
            level,
            state_path,
            saved: None,
            runner,
        }
    }

    /// Lowers Spotify's stream to `level` of its current volume. Does nothing
    /// when Spotify has no stream or is already ducked.
    pub fn duck(&mut self) -> anyhow::Result<()> {
        if self.saved.is_some() {
            return Ok(());
        }
        let Some(stream) = find_spotify(&(self.runner)(&list_argv())?) else {
            return Ok(());
        };
        if let Some(dir) = self.state_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.state_path, serde_json::to_string(&stream)?)?;
        let ducked = (stream.volume_pct as f32 * self.level).round() as u32;
        (self.runner)(&set_volume_argv(stream.index, ducked))?;
        self.saved = Some(stream);
        Ok(())
    }

    /// Puts Spotify back at the volume saved by `duck`. Does nothing when
    /// nothing is saved.
    pub fn restore(&mut self) -> anyhow::Result<()> {
        let Some(saved) = self.saved.take() else {
            return Ok(());
        };
        restore_stream(self.runner, &saved)?;
        remove_state(&self.state_path)
    }

    /// Restores the volume recorded in `state_path` by a previous run that
    /// did not get to call `restore`.
    pub fn restore_after_crash(state_path: &Path) -> anyhow::Result<()> {
        restore_after_crash_with(state_path, system_runner)
    }
}

pub fn restore_after_crash_with(state_path: &Path, runner: Runner) -> anyhow::Result<()> {
    if !state_path.exists() {
        return Ok(());
    }
    let saved: SinkInput = serde_json::from_str(&std::fs::read_to_string(state_path)?)
        .context("parsing duck state file")?;
    restore_stream(runner, &saved)?;
    remove_state(state_path)
}

/// Sets Spotify's current stream (its index may have changed) to the saved
/// volume. A missing stream is not an error: there is nothing to restore.
fn restore_stream(runner: Runner, saved: &SinkInput) -> anyhow::Result<()> {
    if let Some(current) = find_spotify(&runner(&list_argv())?) {
        runner(&set_volume_argv(current.index, saved.volume_pct))?;
    }
    Ok(())
}

fn remove_state(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const FIXTURE: &str = include_str!("../../tests/fixtures/pactl_sink_inputs.json");

    thread_local! {
        static CALLS: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
    }

    fn recorder(argv: &[String]) -> anyhow::Result<String> {
        CALLS.with(|c| c.borrow_mut().push(argv.to_vec()));
        Ok(if argv.get(1).map(String::as_str) == Some("-f") {
            FIXTURE.to_string()
        } else {
            String::new()
        })
    }

    fn set_calls() -> Vec<Vec<String>> {
        CALLS.with(|c| {
            c.borrow()
                .iter()
                .filter(|a| a[1] == "set-sink-input-volume")
                .cloned()
                .collect()
        })
    }

    #[test]
    fn finds_spotify_stream() {
        assert_eq!(
            find_spotify(FIXTURE),
            Some(SinkInput {
                index: 130,
                volume_pct: 100
            })
        );
    }

    #[test]
    fn no_spotify_or_no_channels_is_none() {
        let chrome_only = r#"[{"index":1,"volume":{"a":{"value_percent":"50%"}},"properties":{"application.name":"Google Chrome"}}]"#;
        let no_channels =
            r#"[{"index":2,"volume":{},"properties":{"application.name":"Spotify"}}]"#;
        assert_eq!(find_spotify(chrome_only), None);
        assert_eq!(find_spotify(no_channels), None);
        assert_eq!(find_spotify("not json"), None);
    }

    #[test]
    fn duck_math() {
        assert_eq!(
            set_volume_argv(130, (100.0 * 0.30f32).round() as u32),
            ["pactl", "set-sink-input-volume", "130", "30%"]
        );
    }

    #[test]
    fn duck_and_restore_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("sub/duck.json");
        let mut ducker = Ducker::with_runner(0.30, state.clone(), recorder);
        ducker.duck().unwrap();
        assert!(state.exists());
        ducker.duck().unwrap(); // already ducked: no second set
        assert_eq!(set_calls().len(), 1);
        assert_eq!(set_calls()[0][2..], ["130", "30%"]);
        ducker.restore().unwrap();
        assert_eq!(set_calls().len(), 2);
        assert_eq!(set_calls()[1][2..], ["130", "100%"]);
        assert!(!state.exists());
        ducker.restore().unwrap(); // nothing saved: no-op
        assert_eq!(set_calls().len(), 2);
    }

    #[test]
    fn system_runner_gives_up_on_a_hung_command() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let argv = ["sh", "-c", "sleep 30"].map(String::from);
            let _ = tx.send(system_runner(&argv).map_err(|e| e.to_string()));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("pactl must not hang the caller");
        assert!(result.unwrap_err().contains("timed out"));
    }

    #[test]
    fn system_runner_returns_stdout_and_fails_on_exit_code() {
        let echo = ["sh", "-c", "echo hi"].map(String::from);
        assert_eq!(system_runner(&echo).unwrap(), "hi\n");
        let fail = ["sh", "-c", "exit 3"].map(String::from);
        assert!(system_runner(&fail).is_err());
    }

    #[test]
    fn crash_state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        std::fs::write(
            &state,
            serde_json::to_string(&SinkInput {
                index: 130,
                volume_pct: 80,
            })
            .unwrap(),
        )
        .unwrap();
        restore_after_crash_with(&state, recorder).unwrap();
        assert_eq!(set_calls().len(), 1);
        assert_eq!(set_calls()[0][2..], ["130", "80%"]);
        assert!(!state.exists());
        restore_after_crash_with(&state, recorder).unwrap(); // no file: no-op
        assert_eq!(set_calls().len(), 1);
    }
}
