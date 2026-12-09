use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

const FRAME_BYTES: usize = 640; // 20 ms of 16 kHz s16 mono
const RESPAWN_DELAY: Duration = Duration::from_secs(1);
const MAX_EMPTY_STARTS: u32 = 3;

pub fn record_argv(source: Option<&str>) -> Vec<String> {
    let mut argv: Vec<String> = [
        "pw-record",
        "--rate",
        "16000",
        "--channels",
        "1",
        "--format",
        "s16",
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
        assert_eq!(
            record_argv(None),
            [
                "pw-record",
                "--rate",
                "16000",
                "--channels",
                "1",
                "--format",
                "s16",
                "-"
            ]
        );
        assert_eq!(record_argv(Some("mic"))[7..], ["--target", "mic", "-"]);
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
