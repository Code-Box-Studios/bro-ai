use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};

/// How long one pactl call may take. The audio thread waits on `duck`.
const PACTL_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Ducks Spotify's PipeWire stream while bro listens and puts it back after.
///
/// The level Spotify had before bro lowered it (the original) is kept in
/// memory and in `duck.json` until a restore lands on a live stream: a
/// restore that fails, or finds Spotify closed, keeps it and the next
/// `restore` or `duck`, or the next start of bro, tries again. WirePlumber
/// brings a restarted Spotify back at the ducked level, so the original is
/// still right then.
///
/// The original goes stale when someone else sets the volume. bro trusts it
/// only while the stream still sits at the level bro ducked it to (within
/// 1 %); a stream at any other level means the owner changed it, and the
/// record is dropped in favour of the stream's current level.
pub struct Ducker {
    level: f32,
    state_path: PathBuf,
    original: Option<SinkInput>,
    /// bro lowered the stream and has not tried to put it back yet.
    ducked: bool,
    runner: Runner,
}

impl Ducker {
    /// Picks up an original left in `state_path` by an earlier run; call
    /// `restore` at startup to put it back.
    pub fn new(level: f32, state_path: PathBuf) -> Self {
        Self::with_runner(level, state_path, system_runner)
    }

    pub fn with_runner(level: f32, state_path: PathBuf, runner: Runner) -> Self {
        let original = match load_state(&state_path) {
            Ok(original) => original,
            Err(e) => {
                tracing::warn!("ignoring {}: {e:#}", state_path.display());
                None
            }
        };
        Self {
            // The config refuses these. A NaN leaves the volume alone rather
            // than muting Spotify.
            level: if level.is_nan() {
                1.0
            } else {
                level.clamp(0.0, 1.0)
            },
            state_path,
            original,
            ducked: false,
            runner,
        }
    }

    /// Lowers Spotify's stream to `level` of its original volume. Does nothing
    /// when Spotify has no stream or is already ducked.
    pub fn duck(&mut self) -> anyhow::Result<()> {
        if self.ducked {
            return Ok(());
        }
        let Some(stream) = find_spotify(&(self.runner)(&list_argv())?) else {
            return Ok(());
        };
        let original = match self.original.take() {
            // Still where bro left it: duck from the level before that, not
            // from the ducked one.
            Some(original) if self.left_by_bro(&stream, &original) => original,
            _ => stream.clone(),
        };
        let target = self.ducked_pct(original.volume_pct);
        self.original = Some(original);
        self.save()?;
        (self.runner)(&set_volume_argv(stream.index, target))?;
        self.ducked = true;
        Ok(())
    }

    /// Puts Spotify back at its original volume. Keeps the original when the
    /// restore fails or Spotify has no stream, and drops it unused when the
    /// volume was changed by hand since.
    pub fn restore(&mut self) -> anyhow::Result<()> {
        let ducked = std::mem::take(&mut self.ducked);
        let Some(original) = &self.original else {
            return Ok(());
        };
        let Some(stream) = find_spotify(&(self.runner)(&list_argv())?) else {
            return Ok(());
        };
        if ducked || self.left_by_bro(&stream, original) {
            (self.runner)(&set_volume_argv(stream.index, original.volume_pct))?;
        }
        self.original = None;
        remove_state(&self.state_path)
    }

    fn ducked_pct(&self, original_pct: u32) -> u32 {
        (original_pct as f32 * self.level).round() as u32
    }

    /// The stream sits at the level bro ducks `original` to.
    fn left_by_bro(&self, stream: &SinkInput, original: &SinkInput) -> bool {
        stream
            .volume_pct
            .abs_diff(self.ducked_pct(original.volume_pct))
            <= 1
    }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(dir) = self.state_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.state_path, serde_json::to_string(&self.original)?)?;
        Ok(())
    }
}

fn load_state(path: &Path) -> anyhow::Result<Option<SinkInput>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).context("parsing duck state file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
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

    thread_local! {
        /// The fake Spotify stream: (index, volume percent), or none.
        static STREAM: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
        /// How many of the next `set` calls fail.
        static FAILING_SETS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// pactl against [`STREAM`]: `list` reports it, `set` changes it.
    fn fake_pactl(argv: &[String]) -> anyhow::Result<String> {
        CALLS.with(|c| c.borrow_mut().push(argv.to_vec()));
        if argv[1] == "-f" {
            return Ok(match STREAM.get() {
                Some((index, pct)) => format!(
                    r#"[{{"index":{index},"volume":{{"front-left":{{"value_percent":"{pct}%"}}}},"properties":{{"application.name":"Spotify"}}}}]"#
                ),
                None => "[]".to_string(),
            });
        }
        if FAILING_SETS.get() > 0 {
            FAILING_SETS.set(FAILING_SETS.get() - 1);
            bail!("pactl failed");
        }
        let pct = argv[3].trim_end_matches('%').parse().unwrap();
        let index = argv[2].parse().unwrap();
        STREAM.set(Some((index, pct)));
        Ok(String::new())
    }

    fn volume() -> Option<u32> {
        STREAM.get().map(|(_, pct)| pct)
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

    fn write_record(path: &Path, volume_pct: u32) {
        let record = SinkInput {
            index: 130,
            volume_pct,
        };
        std::fs::write(path, serde_json::to_string(&record).unwrap()).unwrap();
    }

    #[test]
    fn crash_state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        write_record(&state, 80);
        // The crashed run left Spotify ducked from 80 % to 24 %.
        STREAM.set(Some((131, 24)));
        Ducker::with_runner(0.30, state.clone(), fake_pactl)
            .restore()
            .unwrap();
        assert_eq!(set_calls().len(), 1);
        assert_eq!(set_calls()[0][2..], ["131", "80%"]);
        assert!(!state.exists());
        Ducker::with_runner(0.30, state.clone(), fake_pactl)
            .restore()
            .unwrap(); // no file: no-op
        assert_eq!(set_calls().len(), 1);
    }

    #[test]
    fn a_level_outside_0_to_1_never_raises_or_inverts_the_volume() {
        let dir = tempfile::tempdir().unwrap();
        for (level, ducked) in [(1.5, 80), (-0.5, 0), (f32::NAN, 80)] {
            STREAM.set(Some((130, 80)));
            let mut ducker = Ducker::with_runner(level, dir.path().join("duck.json"), fake_pactl);
            ducker.duck().unwrap();
            assert_eq!(volume(), Some(ducked), "{level}");
            ducker.restore().unwrap();
            assert_eq!(volume(), Some(80), "{level}");
        }
    }

    #[test]
    fn failed_restore_does_not_ratchet_the_volume_down() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        STREAM.set(Some((130, 100)));
        let mut ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
        ducker.duck().unwrap();
        assert_eq!(volume(), Some(30));
        FAILING_SETS.set(1);
        assert!(ducker.restore().is_err());
        assert_eq!(volume(), Some(30));
        assert!(state.exists());
        // The next turn ducks from the original 100 %, not from 30 %.
        ducker.duck().unwrap();
        assert_eq!(volume(), Some(30));
        ducker.restore().unwrap();
        assert_eq!(volume(), Some(100));
        assert!(!state.exists());
    }

    #[test]
    fn missing_stream_keeps_the_record_until_spotify_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        STREAM.set(Some((130, 100)));
        let mut ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
        ducker.duck().unwrap();
        STREAM.set(None); // Spotify quits while ducked
        ducker.restore().unwrap();
        assert!(state.exists());
        // WirePlumber brings the new stream back at the ducked level.
        STREAM.set(Some((140, 30)));
        ducker.restore().unwrap();
        assert_eq!(volume(), Some(100));
        assert!(!state.exists());
    }

    #[test]
    fn missing_stream_record_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        STREAM.set(Some((130, 100)));
        let mut ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
        ducker.duck().unwrap();
        STREAM.set(None);
        ducker.restore().unwrap();
        drop(ducker);
        // bro restarts while Spotify is still closed, then Spotify comes back.
        let mut ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
        ducker.restore().unwrap();
        assert!(state.exists());
        STREAM.set(Some((140, 30)));
        ducker.duck().unwrap();
        assert_eq!(volume(), Some(30));
        ducker.restore().unwrap();
        assert_eq!(volume(), Some(100));
        assert!(!state.exists());
    }

    #[test]
    fn a_volume_changed_by_hand_drops_the_stale_record() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        STREAM.set(Some((130, 100)));
        let mut ducker = Ducker::with_runner(0.30, state.clone(), fake_pactl);
        ducker.duck().unwrap();
        FAILING_SETS.set(1);
        assert!(ducker.restore().is_err());
        STREAM.set(Some((130, 70))); // the owner turns Spotify back up
        ducker.duck().unwrap();
        assert_eq!(volume(), Some(21));
        ducker.restore().unwrap();
        assert_eq!(volume(), Some(70));
        assert!(!state.exists());
    }

    #[test]
    fn startup_leaves_a_hand_set_volume_alone() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("duck.json");
        write_record(&state, 80);
        STREAM.set(Some((130, 55)));
        Ducker::with_runner(0.30, state.clone(), fake_pactl)
            .restore()
            .unwrap();
        assert!(set_calls().is_empty());
        assert_eq!(volume(), Some(55));
        assert!(!state.exists());
    }
}
