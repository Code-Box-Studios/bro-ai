//! Turns an [`Intent`] into an action and a fixed spoken reply.

use crate::apps::AppEntry;
use crate::intent::{Intent, VolumeChange};

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub title: String,
    pub artist: String,
}

#[derive(Debug, thiserror::Error)]
pub enum MusicError {
    #[error("not running")]
    NotRunning,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("offline")]
    Offline,
    #[error("not logged in")]
    NotLoggedIn,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub trait AppLauncher: Send + Sync {
    fn find(&self, spoken: &str) -> Option<AppEntry>;
    fn launch(&self, app: &AppEntry) -> anyhow::Result<()>;
}

pub trait Music: Send + Sync {
    /// Starts playback for a play intent and returns a spoken label, e.g.
    /// "Blinding Lights by The Weeknd" or "your Gym playlist".
    fn play(
        &self,
        intent: &Intent,
    ) -> impl std::future::Future<Output = Result<String, MusicError>> + Send;
    fn pause(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send;
    fn resume(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send;
    fn next(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send;
    fn previous(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send;
    /// Applies the change and returns the new volume level.
    fn volume(
        &self,
        change: VolumeChange,
    ) -> impl std::future::Future<Output = Result<u8, MusicError>> + Send;
    fn shuffle(&self, on: bool)
    -> impl std::future::Future<Output = Result<(), MusicError>> + Send;
    fn now_playing(
        &self,
    ) -> impl std::future::Future<Output = Result<Option<Track>, MusicError>> + Send;
}

const PAUSED: &str = "Paused.";
const RESUMING: &str = "Resuming.";
const SKIPPING: &str = "Skipping.";
const GOING_BACK: &str = "Going back.";
const SHUFFLE_ON: &str = "Shuffle on.";
const SHUFFLE_OFF: &str = "Shuffle off.";
const NOTHING_PLAYING: &str = "Nothing's playing.";
const NOT_RUNNING: &str = "Spotify isn't running.";
const OFFLINE: &str = "I can't reach Spotify right now.";
const NOT_LOGGED_IN: &str = "Spotify isn't set up yet. Run bro setup spotify.";
const OTHER_ERROR: &str = "Something went wrong with Spotify.";

/// Every reply that never changes, for the speaker to prepare ahead of time.
pub const FIXED_REPLIES: &[&str] = &[
    PAUSED,
    RESUMING,
    SKIPPING,
    GOING_BACK,
    SHUFFLE_ON,
    SHUFFLE_OFF,
    NOTHING_PLAYING,
    NOT_RUNNING,
    OFFLINE,
    NOT_LOGGED_IN,
    OTHER_ERROR,
];

/// Runs `intent` and returns the sentence to speak, or `None` for
/// [`Intent::Unknown`].
pub async fn dispatch<A: AppLauncher, M: Music>(
    intent: &Intent,
    apps: &A,
    music: &M,
) -> Option<String> {
    let reply = match intent {
        Intent::OpenApp { name } => match apps.find(name) {
            None => format!("I couldn't find an app called {name}."),
            Some(entry) => match apps.launch(&entry) {
                Ok(()) => format!("Opening {}.", entry.name),
                Err(e) => {
                    tracing::warn!("could not open {}: {e:#}", entry.name);
                    format!("I couldn't open {}.", entry.name)
                }
            },
        },
        Intent::Play { .. }
        | Intent::PlayAlbum { .. }
        | Intent::PlayArtist { .. }
        | Intent::PlayPlaylist { .. } => match music.play(intent).await {
            Ok(label) => format!("Playing {label}."),
            Err(e) => music_error_reply(&e),
        },
        Intent::Pause => ack(music.pause().await, PAUSED),
        Intent::Resume => ack(music.resume().await, RESUMING),
        Intent::Next => ack(music.next().await, SKIPPING),
        Intent::Previous => ack(music.previous().await, GOING_BACK),
        Intent::Volume(change) => match music.volume(change.clone()).await {
            Ok(level) => format!("Volume {level}."),
            Err(e) => music_error_reply(&e),
        },
        Intent::Shuffle(on) => ack(
            music.shuffle(*on).await,
            if *on { SHUFFLE_ON } else { SHUFFLE_OFF },
        ),
        Intent::NowPlaying => match music.now_playing().await {
            Ok(Some(track)) => format!("This is {} by {}.", track.title, track.artist),
            Ok(None) => NOTHING_PLAYING.to_string(),
            Err(e) => music_error_reply(&e),
        },
        Intent::Unknown => return None,
    };
    Some(reply)
}

fn ack(result: Result<(), MusicError>, ok: &str) -> String {
    match result {
        Ok(()) => ok.to_string(),
        Err(e) => music_error_reply(&e),
    }
}

/// The reply for a failed Spotify command. The error goes to the log first:
/// the command already passed gate 3, and no error carries a token.
fn music_error_reply(error: &MusicError) -> String {
    tracing::warn!("Spotify: {error:#}");
    match error {
        MusicError::NotRunning => NOT_RUNNING.to_string(),
        MusicError::NotFound(q) => format!("I couldn't find {q} on Spotify."),
        MusicError::Offline => OFFLINE.to_string(),
        MusicError::NotLoggedIn => NOT_LOGGED_IN.to_string(),
        MusicError::Other(_) => OTHER_ERROR.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::AppEntry;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeApps {
        entries: HashMap<String, AppEntry>,
        launched: Mutex<Vec<String>>,
        fail_launch: bool,
    }

    impl AppLauncher for FakeApps {
        fn find(&self, spoken: &str) -> Option<AppEntry> {
            self.entries.get(spoken).cloned()
        }

        fn launch(&self, app: &AppEntry) -> anyhow::Result<()> {
            if self.fail_launch {
                anyhow::bail!("spawn failed");
            }
            self.launched.lock().unwrap().push(app.id.clone());
            Ok(())
        }
    }

    struct FakeMusic {
        failure: Option<Box<dyn Fn() -> MusicError + Send + Sync>>,
        calls: Mutex<Vec<String>>,
        now_playing: Option<Track>,
    }

    impl FakeMusic {
        fn record(&self, call: &str) -> Result<(), MusicError> {
            self.calls.lock().unwrap().push(call.to_string());
            match &self.failure {
                Some(make) => Err(make()),
                None => Ok(()),
            }
        }
    }

    impl Music for FakeMusic {
        fn play(
            &self,
            _intent: &Intent,
        ) -> impl std::future::Future<Output = Result<String, MusicError>> + Send {
            async move {
                self.record("play")?;
                Ok("Blinding Lights by The Weeknd".to_string())
            }
        }

        fn pause(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
            async move { self.record("pause") }
        }

        fn resume(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
            async move { self.record("resume") }
        }

        fn next(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
            async move { self.record("next") }
        }

        fn previous(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
            async move { self.record("previous") }
        }

        fn volume(
            &self,
            change: VolumeChange,
        ) -> impl std::future::Future<Output = Result<u8, MusicError>> + Send {
            async move {
                self.record("volume")?;
                Ok(match change {
                    VolumeChange::Set(n) => n,
                    VolumeChange::Up => 60,
                    VolumeChange::Down => 40,
                })
            }
        }

        fn shuffle(
            &self,
            _on: bool,
        ) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
            async move { self.record("shuffle") }
        }

        fn now_playing(
            &self,
        ) -> impl std::future::Future<Output = Result<Option<Track>, MusicError>> + Send {
            async move {
                self.record("now_playing")?;
                Ok(self.now_playing.clone())
            }
        }
    }

    fn firefox() -> AppEntry {
        AppEntry {
            id: "firefox.desktop".into(),
            name: "Firefox".into(),
            generic_name: None,
            keywords: vec![],
            path: "/usr/share/applications/firefox.desktop".into(),
        }
    }

    fn fakes() -> (FakeApps, FakeMusic) {
        let apps = FakeApps {
            entries: HashMap::from([("firefox".to_string(), firefox())]),
            launched: Mutex::new(vec![]),
            fail_launch: false,
        };
        let music = FakeMusic {
            failure: None,
            calls: Mutex::new(vec![]),
            now_playing: Some(Track {
                title: "Blinding Lights".into(),
                artist: "The Weeknd".into(),
            }),
        };
        (apps, music)
    }

    fn fakes_failing(error: MusicError) -> (FakeApps, FakeMusic) {
        let (apps, mut music) = fakes();
        let text = error.to_string();
        music.failure = Some(Box::new(move || match &error {
            MusicError::NotRunning => MusicError::NotRunning,
            MusicError::NotFound(q) => MusicError::NotFound(q.clone()),
            MusicError::Offline => MusicError::Offline,
            MusicError::NotLoggedIn => MusicError::NotLoggedIn,
            MusicError::Other(_) => MusicError::Other(anyhow::anyhow!(text.clone())),
        }));
        (apps, music)
    }

    #[tokio::test]
    async fn replies() {
        let (apps, music) = fakes();
        assert_eq!(
            dispatch(
                &Intent::OpenApp {
                    name: "firefox".into()
                },
                &apps,
                &music
            )
            .await
            .as_deref(),
            Some("Opening Firefox.")
        );
        assert_eq!(*apps.launched.lock().unwrap(), vec!["firefox.desktop"]);
        assert_eq!(
            dispatch(&Intent::OpenApp { name: "zzz".into() }, &apps, &music)
                .await
                .as_deref(),
            Some("I couldn't find an app called zzz.")
        );
        assert_eq!(
            dispatch(&Intent::Pause, &apps, &music).await.as_deref(),
            Some("Paused.")
        );
        assert_eq!(
            dispatch(&Intent::Resume, &apps, &music).await.as_deref(),
            Some("Resuming.")
        );
        assert_eq!(
            dispatch(&Intent::Next, &apps, &music).await.as_deref(),
            Some("Skipping.")
        );
        assert_eq!(
            dispatch(&Intent::Previous, &apps, &music).await.as_deref(),
            Some("Going back.")
        );
        assert_eq!(
            dispatch(&Intent::Volume(VolumeChange::Set(50)), &apps, &music)
                .await
                .as_deref(),
            Some("Volume 50.")
        );
        assert_eq!(
            dispatch(&Intent::Shuffle(true), &apps, &music)
                .await
                .as_deref(),
            Some("Shuffle on.")
        );
        assert_eq!(
            dispatch(&Intent::Shuffle(false), &apps, &music)
                .await
                .as_deref(),
            Some("Shuffle off.")
        );
        assert_eq!(
            dispatch(&Intent::NowPlaying, &apps, &music)
                .await
                .as_deref(),
            Some("This is Blinding Lights by The Weeknd.")
        );
        assert_eq!(dispatch(&Intent::Unknown, &apps, &music).await, None);
    }

    #[tokio::test]
    async fn play_intents_reply_with_label() {
        let (apps, music) = fakes();
        let intents = [
            Intent::Play {
                query: "x".into(),
                artist: None,
            },
            Intent::PlayAlbum { name: "x".into() },
            Intent::PlayArtist { name: "x".into() },
            Intent::PlayPlaylist {
                name: "x".into(),
                mine: true,
            },
        ];
        for intent in &intents {
            assert_eq!(
                dispatch(intent, &apps, &music).await.as_deref(),
                Some("Playing Blinding Lights by The Weeknd.")
            );
        }
        assert_eq!(music.calls.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn nothing_playing_and_launch_failure() {
        let (mut apps, mut music) = fakes();
        music.now_playing = None;
        assert_eq!(
            dispatch(&Intent::NowPlaying, &apps, &music)
                .await
                .as_deref(),
            Some("Nothing's playing.")
        );
        apps.fail_launch = true;
        assert_eq!(
            dispatch(
                &Intent::OpenApp {
                    name: "firefox".into()
                },
                &apps,
                &music
            )
            .await
            .as_deref(),
            Some("I couldn't open Firefox.")
        );
    }

    #[tokio::test]
    async fn music_errors() {
        let (apps, music) = fakes_failing(MusicError::NotRunning);
        assert_eq!(
            dispatch(&Intent::Next, &apps, &music).await.as_deref(),
            Some("Spotify isn't running.")
        );
        let (apps, music) = fakes_failing(MusicError::Offline);
        assert_eq!(
            dispatch(
                &Intent::Play {
                    query: "x".into(),
                    artist: None
                },
                &apps,
                &music
            )
            .await
            .as_deref(),
            Some("I can't reach Spotify right now.")
        );
        let (apps, music) = fakes_failing(MusicError::NotFound("zzz".into()));
        assert_eq!(
            dispatch(&Intent::PlayAlbum { name: "zzz".into() }, &apps, &music)
                .await
                .as_deref(),
            Some("I couldn't find zzz on Spotify.")
        );
        let (apps, music) = fakes_failing(MusicError::NotLoggedIn);
        assert_eq!(
            dispatch(&Intent::Pause, &apps, &music).await.as_deref(),
            Some("Spotify isn't set up yet. Run bro setup spotify.")
        );
        let (apps, music) = fakes_failing(MusicError::Other(anyhow::anyhow!("boom")));
        assert_eq!(
            dispatch(&Intent::NowPlaying, &apps, &music)
                .await
                .as_deref(),
            Some("Something went wrong with Spotify.")
        );
    }

    thread_local! {
        static LOG: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Writes into this thread's [`LOG`].
    struct ThreadLog;

    impl std::io::Write for ThreadLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            LOG.with(|log| log.borrow_mut().extend_from_slice(bytes));
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs `f` and returns the warnings it logged. One global subscriber
    /// writes each thread's events to that thread's buffer: a scoped one per
    /// test races with tests on other threads over tracing's callsite cache.
    fn warnings_from(f: impl FnOnce()) -> String {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_writer(|| ThreadLog)
                .finish();
            tracing::subscriber::set_global_default(subscriber).unwrap();
        });
        LOG.with(|log| log.borrow_mut().clear());
        f();
        LOG.with(|log| String::from_utf8(log.borrow().clone()).unwrap())
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn failures_are_logged_with_their_cause() {
        let (mut apps, _) = fakes();
        apps.fail_launch = true;
        let (_, music) = fakes_failing(MusicError::Other(anyhow::anyhow!("boom")));
        let log = warnings_from(|| {
            let open = Intent::OpenApp {
                name: "firefox".into(),
            };
            block_on(dispatch(&open, &apps, &music));
            block_on(dispatch(&Intent::Pause, &apps, &music));
        });
        assert!(log.contains("spawn failed"), "{log}");
        assert!(log.contains("boom"), "{log}");
        // `{:#}` passes through `Other` to the whole anyhow chain.
        let chained = MusicError::Other(anyhow::anyhow!("boom").context("pausing"));
        assert_eq!(format!("{chained:#}"), "pausing: boom");
    }

    #[test]
    fn dispatch_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}
        let (apps, music) = fakes();
        let future = dispatch(&Intent::Pause, &apps, &music);
        assert_send(&future);
    }
}
