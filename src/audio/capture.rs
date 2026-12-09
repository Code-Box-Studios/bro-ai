use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use anyhow::{Context, bail};

const FRAME_SAMPLES: usize = 320; // 20 ms of 16 kHz mono
const FRAME_BYTES: usize = FRAME_SAMPLES * 2; // s16
const RESPAWN_DELAY: Duration = Duration::from_secs(1);
const MAX_EMPTY_STARTS: u32 = 3;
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
                let Some((frames, receiver_alive)) = run_once(&argv, &tx) else {
                    empty_starts += 1;
                    respawn(&mut source, &mut empty_starts);
                    continue;
                };
                if !receiver_alive {
                    return;
                }
                if frames == 0 {
                    empty_starts += 1;
                } else {
                    empty_starts = 0;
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

/// Runs the child until it exits. Returns the number of frames sent and
/// whether the receiver is still alive, or None if the child did not start.
fn run_once(argv: &[String], tx: &std::sync::mpsc::Sender<Vec<i16>>) -> Option<(u32, bool)> {
    let (program, args) = argv.split_first()?;
    let mut child = match Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!("could not start {program}: {e}");
            return None;
        }
    };
    let mut stdout = child.stdout.take()?;
    let mut buf = [0u8; FRAME_BYTES];
    let mut frames = 0;
    let mut alive = true;
    while stdout.read_exact(&mut buf).is_ok() {
        let samples = buf
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        if tx.send(samples).is_err() {
            alive = false;
            break;
        }
        frames += 1;
    }
    let _ = child.kill();
    let _ = child.wait();
    Some((frames, alive))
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
        let err = wav_frames(&path).err().expect("44.1 kHz must be refused");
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
