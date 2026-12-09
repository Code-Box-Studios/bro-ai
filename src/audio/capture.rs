use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel, sync_channel};
use std::time::Duration;

use anyhow::{Context, bail};

const FRAME_SAMPLES: usize = 320; // 20 ms of 16 kHz mono
const FRAME_BYTES: usize = FRAME_SAMPLES * 2; // s16
const RESPAWN_DELAY: Duration = Duration::from_secs(1);
const MAX_EMPTY_STARTS: u32 = 3;
/// A capture child that sends no full frame for this long is stuck: it is
/// killed and counts as an empty start.
const STALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Silence appended after a WAV file so the wake tracker sees the speech end.
const WAV_TAIL_FRAMES: usize = 150; // 3 s

/// `pw-record` writing raw s16le to stdout. Without `--raw` it wraps stdout in
/// a big-endian AU container. `--latency 20ms` hands over about one frame at a
/// time instead of the default 100 ms bursts.
pub fn record_argv(source: Option<&str>) -> Vec<String> {
    let mut argv: Vec<String> = [
        "pw-record",
        "--raw",
        "--rate",
        "16000",
        "--channels",
        "1",
        "--format",
        "s16",
        "--latency",
        "20ms",
    ]
    .map(String::from)
    .to_vec();
    if let Some(src) = source {
        argv.push("--target".into());
        argv.push(src.into());
    }
    argv.push("-".into());
    argv
}

pub fn spawn_capture(source: Option<String>) -> Receiver<Vec<i16>> {
    spawn_capture_with(record_argv, source)
}

pub fn spawn_capture_with(
    make_argv: impl Fn(Option<&str>) -> Vec<String> + Send + 'static,
    source: Option<String>,
) -> Receiver<Vec<i16>> {
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("bro-capture".into())
        .spawn(move || {
            let mut source = source;
            let mut empty_starts = 0;
            loop {
                let argv = make_argv(source.as_deref());
                match run_once(&argv, &tx, STALL_TIMEOUT) {
                    RunEnd::ReceiverGone => return,
                    RunEnd::Exited => empty_starts = 0,
                    RunEnd::Empty | RunEnd::Stalled => empty_starts += 1,
                }
                respawn(&mut source, &mut empty_starts);
            }
        });
    if let Err(e) = spawned {
        tracing::error!("could not start capture thread: {e}");
    }
    rx
}

/// Frames from a 16 kHz mono 16-bit WAV file, the last one zero-padded to a
/// full frame, then 3 s of silence. The receiver disconnects after the last
/// frame, which is how a file-fed pipeline knows the input has ended.
pub fn wav_frames(path: &Path) -> anyhow::Result<Receiver<Vec<i16>>> {
    let reader =
        hound::WavReader::open(path).with_context(|| format!("opening {}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000
        || spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        bail!("{} is not 16 kHz mono 16-bit PCM", path.display());
    }
    let samples = reader
        .into_samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("reading {}", path.display()))?;
    let (tx, rx) = channel();
    let speech = samples.chunks(FRAME_SAMPLES).map(|chunk| {
        let mut frame = chunk.to_vec();
        frame.resize(FRAME_SAMPLES, 0);
        frame
    });
    let silence = std::iter::repeat_n(vec![0; FRAME_SAMPLES], WAV_TAIL_FRAMES);
    for frame in speech.chain(silence) {
        // `rx` is still held here, so the send cannot fail.
        let _ = tx.send(frame);
    }
    Ok(rx)
}

fn respawn(source: &mut Option<String>, empty_starts: &mut u32) {
    tracing::warn!("capture process ended, respawning");
    if source.is_some() && *empty_starts >= MAX_EMPTY_STARTS {
        tracing::info!("named source yields no audio, falling back to the default source");
        *source = None;
        *empty_starts = 0;
    }
    std::thread::sleep(RESPAWN_DELAY);
}

/// How one run of the capture child ended.
#[derive(Debug, PartialEq)]
enum RunEnd {
    /// The child did not start, or exited without a full frame.
    Empty,
    /// The child sent audio, then exited.
    Exited,
    /// The child sent no full frame for the stall timeout and was killed.
    Stalled,
    /// The receiver is gone: capture stops.
    ReceiverGone,
}

/// Runs the child until it exits or sends nothing for `stall`, forwarding
/// each frame to `tx`. A separate thread reads, so a silent child cannot
/// block this one.
fn run_once(argv: &[String], tx: &Sender<Vec<i16>>, stall: Duration) -> RunEnd {
    let Some((program, args)) = argv.split_first() else {
        return RunEnd::Empty;
    };
    let mut child = match Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!("could not start {program}: {e}");
            return RunEnd::Empty;
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        return RunEnd::Empty;
    };
    let (frame_tx, frame_rx) = sync_channel(64);
    // Not joined: it ends when the child's stdout closes or `frame_rx` drops.
    let reader = std::thread::Builder::new()
        .name("bro-capture-read".into())
        .spawn(move || {
            let mut buf = [0u8; FRAME_BYTES];
            while stdout.read_exact(&mut buf).is_ok() {
                let samples: Vec<i16> = buf
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b))
                    .collect();
                if frame_tx.send(samples).is_err() {
                    return;
                }
            }
        });
    let mut frames = 0u32;
    let end = match reader {
        Err(e) => {
            tracing::warn!("could not start the capture reader: {e}");
            RunEnd::Empty
        }
        Ok(_) => loop {
            match frame_rx.recv_timeout(stall) {
                Ok(samples) => {
                    if tx.send(samples).is_err() {
                        break RunEnd::ReceiverGone;
                    }
                    frames += 1;
                }
                Err(RecvTimeoutError::Timeout) => {
                    tracing::warn!("{program} sent no audio for {stall:?}, restarting it");
                    break RunEnd::Stalled;
                }
                Err(RecvTimeoutError::Disconnected) if frames == 0 => break RunEnd::Empty,
                Err(RecvTimeoutError::Disconnected) => break RunEnd::Exited,
            }
        },
    };
    let _ = child.kill();
    let _ = child.wait();
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_argv_shapes() {
        // Without `--raw`, pw-record writes a big-endian AU stream to stdout.
        assert_eq!(
            record_argv(None),
            [
                "pw-record",
                "--raw",
                "--rate",
                "16000",
                "--channels",
                "1",
                "--format",
                "s16",
                "--latency",
                "20ms",
                "-"
            ]
        );
        assert_eq!(record_argv(Some("mic"))[10..], ["--target", "mic", "-"]);
    }

    fn write_wav(path: &Path, sample_rate: u32, samples: &[i16]) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for &s in samples {
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn wav_frames_pads_and_appends_silence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        write_wav(&path, 16_000, &[7; 500]);
        let frames: Vec<Vec<i16>> = wav_frames(&path).unwrap().iter().collect();
        assert_eq!(frames.len(), 2 + WAV_TAIL_FRAMES);
        assert!(frames.iter().all(|f| f.len() == FRAME_SAMPLES));
        assert!(frames[0].iter().all(|&s| s == 7));
        assert_eq!(frames[1][..180], [7; 180]);
        assert_eq!(frames[1][180..], [0; 140]);
        assert!(frames[2..].iter().flatten().all(|&s| s == 0));
    }

    #[test]
    fn wav_frames_rejects_other_rates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        write_wav(&path, 44_100, &[0; 10]);
        let err = wav_frames(&path).expect_err("44.1 kHz must be refused");
        assert!(err.to_string().contains("16 kHz mono"), "{err}");
    }

    #[test]
    fn capture_respawns() {
        let rx = spawn_capture_with(
            |_| {
                vec![
                    "sh".into(),
                    "-c".into(),
                    "head -c 640 /dev/zero; exit 1".into(),
                ]
            },
            None,
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap().len(), 320);
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap().len(), 320);
    }

    #[test]
    fn capture_restarts_a_child_that_sends_nothing() {
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = starts.clone();
        let fake = move |_: Option<&str>| {
            let script = match counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => "sleep 10",
                _ => "head -c 640 /dev/zero; sleep 5",
            };
            vec!["sh".into(), "-c".into(), script.into()]
        };
        let rx = spawn_capture_with(fake, None);
        // The silent first child is killed after 3 s, then respawned after 1 s.
        assert!(rx.recv_timeout(Duration::from_secs(6)).is_ok());
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_silent_child_is_killed_as_stalled() {
        let (tx, rx) = channel();
        let argv = ["sh", "-c", "sleep 10"].map(String::from);
        let start = std::time::Instant::now();
        assert_eq!(
            run_once(&argv, &tx, Duration::from_millis(200)),
            RunEnd::Stalled
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        let argv = ["sh", "-c", "head -c 700 /dev/zero"].map(String::from);
        assert_eq!(run_once(&argv, &tx, Duration::from_secs(3)), RunEnd::Exited);
        let argv = ["sh", "-c", "head -c 100 /dev/zero"].map(String::from);
        assert_eq!(run_once(&argv, &tx, Duration::from_secs(3)), RunEnd::Empty);
        drop(rx);
        let argv = ["sh", "-c", "head -c 640 /dev/zero"].map(String::from);
        assert_eq!(
            run_once(&argv, &tx, Duration::from_secs(3)),
            RunEnd::ReceiverGone
        );
    }

    #[test]
    fn capture_falls_back_to_default() {
        let fake = |src: Option<&str>| {
            let script = if src.is_some() {
                "exit 1"
            } else {
                "head -c 640 /dev/zero; sleep 5"
            };
            vec!["sh".into(), "-c".into(), script.into()]
        };
        let rx = spawn_capture_with(fake, Some("bro-aec-source".into()));
        assert!(rx.recv_timeout(Duration::from_secs(6)).is_ok());
    }
}
