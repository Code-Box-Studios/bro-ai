//! Daemon side of the overlay contract: bro owns `dev.bro.Assistant` on the
//! session bus and emits signals that the GNOME Shell extension listens to.
//!
//! zbus 6 has no blocking API, so `DbusOverlay` runs the async connection on
//! its own worker thread (a private current-thread tokio runtime) and the
//! `Overlay` methods only push onto an unbounded channel. They never block and
//! never touch the caller's runtime, so a `DbusOverlay` may be called from a
//! plain std thread, from `spawn_blocking`, or directly inside async code.
//! Signals are emitted in call order. `connect()` blocks briefly while the
//! worker connects, so call it at startup rather than from a hot async path.

use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use zbus::Connection;
use zbus::fdo::{RequestNameFlags, RequestNameReply};

pub const BUS_NAME: &str = "dev.bro.Assistant";

/// Another bro owns [`BUS_NAME`].
#[derive(Debug, thiserror::Error)]
#[error("bro is already running ({BUS_NAME} is taken)")]
pub struct AlreadyRunning;

impl AlreadyRunning {
    /// `bro run`'s exit status for it. The units list it in
    /// `RestartPreventExitStatus`, so systemd doesn't restart into it forever.
    pub const EXIT_CODE: i32 = 3;
}
pub const OBJECT_PATH: &str = "/dev/bro/Assistant";
pub const INTERFACE: &str = "dev.bro.Assistant";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OverlayState {
    Idle,
    Listening,
    Thinking,
    Answering,
}

impl OverlayState {
    pub fn as_str(&self) -> &'static str {
        match self {
            OverlayState::Idle => "idle",
            OverlayState::Listening => "listening",
            OverlayState::Thinking => "thinking",
            OverlayState::Answering => "answering",
        }
    }
}

pub trait Overlay: Send + Sync {
    fn state(&self, s: OverlayState);
    /// Microphone level; clamped to 0..=1.
    fn level(&self, l: f32);
    fn transcript(&self, text: &str, is_final: bool);
    fn reply(&self, text: &str);
    /// Waits briefly for the signals sent so far to go out, before exiting.
    fn flush(&self) {}
}

/// How long `flush` waits for the overlay worker.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Clamps a level to 0..=1; NaN becomes 0.
fn clamp_level(l: f32) -> f32 {
    if l.is_nan() { 0.0 } else { l.clamp(0.0, 1.0) }
}

enum Signal {
    State(&'static str),
    Level(f64),
    Transcript(String, bool),
    Reply(String),
    /// Answered once every signal queued before it has been emitted.
    Flush(std::sync::mpsc::Sender<()>),
}

pub struct DbusOverlay {
    tx: Option<UnboundedSender<Signal>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl DbusOverlay {
    /// Connects to the session bus and claims `BUS_NAME` without queueing.
    pub fn connect() -> Result<Self> {
        let (tx, mut rx) = unbounded_channel::<Signal>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

        let worker = std::thread::Builder::new()
            .name("bro-overlay".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.into()));
                        return;
                    }
                };
                rt.block_on(async move {
                    let conn = match claim_name().await {
                        Ok(conn) => {
                            let _ = ready_tx.send(Ok(()));
                            conn
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    while let Some(sig) = rx.recv().await {
                        if let Signal::Flush(done) = sig {
                            let _ = done.send(());
                            continue;
                        }
                        if let Err(e) = emit(&conn, sig).await {
                            tracing::warn!("overlay signal failed: {e}");
                        }
                    }
                });
            })
            .context("spawning overlay thread")?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Some(tx),
                worker: Mutex::new(Some(worker)),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => Err(anyhow!("overlay thread exited during startup")),
        }
    }

    fn send(&self, sig: Signal) {
        if let Some(tx) = &self.tx {
            if tx.send(sig).is_err() {
                tracing::warn!("overlay thread is gone; dropping signal");
            }
        }
    }
}

async fn claim_name() -> Result<Connection> {
    let conn = Connection::session()
        .await
        .context("connecting to the session bus")?;
    // Set up the (empty) object server first so zbus does not warn that the
    // name is requested before one exists; bro serves no methods.
    conn.object_server();
    let reply = conn
        .request_name_with_flags(BUS_NAME, RequestNameFlags::DO_NOT_QUEUE.into())
        .await;
    match reply {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(conn),
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) | Err(zbus::Error::NameTaken) => {
            Err(AlreadyRunning.into())
        }
        Err(e) => Err(anyhow!(e).context(format!("requesting {BUS_NAME}"))),
    }
}

async fn emit(conn: &Connection, sig: Signal) -> zbus::Result<()> {
    let dest = None::<&str>;
    match sig {
        Signal::State(s) => {
            conn.emit_signal(dest, OBJECT_PATH, INTERFACE, "StateChanged", &(s,))
                .await
        }
        Signal::Level(l) => {
            conn.emit_signal(dest, OBJECT_PATH, INTERFACE, "Level", &(l,))
                .await
        }
        Signal::Transcript(t, f) => {
            conn.emit_signal(dest, OBJECT_PATH, INTERFACE, "Transcript", &(t, f))
                .await
        }
        Signal::Reply(t) => {
            conn.emit_signal(dest, OBJECT_PATH, INTERFACE, "Reply", &(t,))
                .await
        }
        Signal::Flush(_) => Ok(()),
    }
}

impl Overlay for DbusOverlay {
    fn state(&self, s: OverlayState) {
        self.send(Signal::State(s.as_str()));
    }

    fn level(&self, l: f32) {
        self.send(Signal::Level(f64::from(clamp_level(l))));
    }

    fn transcript(&self, text: &str, is_final: bool) {
        self.send(Signal::Transcript(text.to_owned(), is_final));
    }

    fn reply(&self, text: &str) {
        self.send(Signal::Reply(text.to_owned()));
    }

    fn flush(&self) {
        let (done, flushed) = std::sync::mpsc::channel();
        self.send(Signal::Flush(done));
        let _ = flushed.recv_timeout(FLUSH_TIMEOUT);
    }
}

impl Drop for DbusOverlay {
    fn drop(&mut self) {
        // Closing the channel ends the worker loop, which drops the connection
        // and releases the bus name; wait so the name is free on return.
        self.tx = None;
        if let Some(h) = self.worker.lock().ok().and_then(|mut w| w.take()) {
            let _ = h.join();
        }
    }
}

/// Overlay that does nothing, for headless runs and tests.
pub struct NoopOverlay;

impl Overlay for NoopOverlay {
    fn state(&self, _s: OverlayState) {}
    fn level(&self, _l: f32) {}
    fn transcript(&self, _text: &str, _is_final: bool) {}
    fn reply(&self, _text: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::time::Duration;
    use zbus::message::Message;
    use zbus::{Connection, MatchRule, MessageStream};

    #[test]
    fn state_strings_are_the_wire_values() {
        assert_eq!(OverlayState::Idle.as_str(), "idle");
        assert_eq!(OverlayState::Listening.as_str(), "listening");
        assert_eq!(OverlayState::Thinking.as_str(), "thinking");
        assert_eq!(OverlayState::Answering.as_str(), "answering");
    }

    #[test]
    fn level_is_clamped_to_unit_range() {
        assert_eq!(clamp_level(-0.5), 0.0);
        assert_eq!(clamp_level(0.25), 0.25);
        assert_eq!(clamp_level(3.0), 1.0);
        assert_eq!(clamp_level(f32::NAN), 0.0);
    }

    async fn next_signal(stream: &mut MessageStream) -> Message {
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("timed out waiting for a signal")
            .expect("stream ended")
            .expect("bad message")
    }

    #[test]
    #[ignore = "owns dev.bro.Assistant"]
    fn emits_signals() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = Connection::session().await.unwrap();
            let rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(INTERFACE)
                .build()
                .unwrap();
            let mut stream = MessageStream::for_match_rule(rule, &listener, None)
                .await
                .unwrap();

            let o = DbusOverlay::connect().unwrap();
            o.state(OverlayState::Listening);
            o.transcript("play", false);
            o.reply("Paused.");

            let m = next_signal(&mut stream).await;
            assert_eq!(m.header().member().unwrap().as_str(), "StateChanged");
            assert_eq!(m.body().deserialize::<(String,)>().unwrap().0, "listening");

            let m = next_signal(&mut stream).await;
            assert_eq!(m.header().member().unwrap().as_str(), "Transcript");
            assert_eq!(
                m.body().deserialize::<(String, bool)>().unwrap(),
                ("play".to_string(), false)
            );

            let m = next_signal(&mut stream).await;
            assert_eq!(m.header().member().unwrap().as_str(), "Reply");
            assert_eq!(m.body().deserialize::<(String,)>().unwrap().0, "Paused.");
        });
    }

    #[test]
    #[ignore = "owns dev.bro.Assistant"]
    fn second_instance_refused() {
        let _a = DbusOverlay::connect().unwrap();
        let err = DbusOverlay::connect()
            .err()
            .expect("second connect must fail");
        assert!(err.to_string().contains("bro is already running"), "{err}");
    }
}
