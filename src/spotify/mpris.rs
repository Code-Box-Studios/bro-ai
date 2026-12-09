//! Transport control and status for Spotify over MPRIS on the session bus.

use std::collections::HashMap;
use std::time::Duration;

use zbus::OwnedVariant;
use zbus::{Connection, Proxy};

use crate::dispatch::{MusicError, Track};

const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
/// How long one D-Bus call may take. A hung Spotify never answers, and zbus
/// waits forever by default.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Mpris {
    conn: Connection,
    bus_name: String,
}

fn other(e: zbus::Error) -> MusicError {
    MusicError::Other(e.into())
}

impl Mpris {
    /// Connects to the session bus. Production name is
    /// `org.mpris.MediaPlayer2.spotify`. Every call gives up after
    /// [`CALL_TIMEOUT`] with [`MusicError::Other`].
    pub async fn new(bus_name: &str) -> anyhow::Result<Self> {
        let conn = zbus::connection::Builder::session()
            .method_timeout(CALL_TIMEOUT)
            .build()
            .await?;
        Ok(Self {
            conn,
            bus_name: bus_name.to_string(),
        })
    }

    /// True when something currently owns the bus name.
    pub async fn is_running(&self) -> bool {
        self.has_owner().await.unwrap_or(false)
    }

    async fn has_owner(&self) -> Result<bool, MusicError> {
        let name = zbus::names::BusName::try_from(self.bus_name.as_str())
            .map_err(|e| MusicError::Other(e.into()))?;
        let dbus = zbus::fdo::DBusProxy::new(&self.conn).await.map_err(other)?;
        dbus.name_has_owner(name)
            .await
            .map_err(|e| MusicError::Other(e.into()))
    }

    async fn proxy(&self) -> Result<Proxy<'_>, MusicError> {
        if !self.has_owner().await? {
            return Err(MusicError::NotRunning);
        }
        Proxy::new(
            &self.conn,
            self.bus_name.as_str(),
            OBJECT_PATH,
            PLAYER_INTERFACE,
        )
        .await
        .map_err(other)
    }

    async fn call(&self, method: &str) -> Result<(), MusicError> {
        self.proxy()
            .await?
            .call_method(method, &())
            .await
            .map_err(other)?;
        Ok(())
    }

    pub async fn play(&self) -> Result<(), MusicError> {
        self.call("Play").await
    }

    pub async fn pause(&self) -> Result<(), MusicError> {
        self.call("Pause").await
    }

    pub async fn next(&self) -> Result<(), MusicError> {
        self.call("Next").await
    }

    pub async fn previous(&self) -> Result<(), MusicError> {
        self.call("Previous").await
    }

    /// The current track, or `None` when stopped or no title is published.
    pub async fn now_playing(&self) -> Result<Option<Track>, MusicError> {
        let proxy = self.proxy().await?;
        let status: String = proxy.get_property("PlaybackStatus").await.map_err(other)?;
        if status == "Stopped" {
            return Ok(None);
        }
        let metadata: HashMap<String, OwnedVariant> =
            proxy.get_property("Metadata").await.map_err(other)?;
        let Some(title) = metadata
            .get("xesam:title")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        else {
            return Ok(None);
        };
        let artists = metadata
            .get("xesam:artist")
            .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
            .unwrap_or_default();
        Ok(Some(Track {
            title,
            artist: artists.join(", "),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use zbus::Variant;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct FakePlayer {
        calls: Arc<Mutex<Vec<String>>>,
        status: String,
        metadata: HashMap<String, OwnedVariant>,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl FakePlayer {
        fn pause(&self) {
            self.calls.lock().unwrap().push("Pause".into());
        }

        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.status.clone()
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedVariant> {
            self.metadata
                .iter()
                .map(|(k, v)| (k.clone(), v.try_clone().unwrap()))
                .collect()
        }
    }

    /// Serves a fake player under a bus name unique to this test; the returned
    /// connection must stay alive for the name to stay owned.
    async fn serve(
        status: &str,
        metadata: HashMap<String, OwnedVariant>,
    ) -> (Connection, String, Arc<Mutex<Vec<String>>>) {
        let name = format!(
            "org.mpris.MediaPlayer2.brotest{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = FakePlayer {
            calls: calls.clone(),
            status: status.into(),
            metadata,
        };
        let conn = zbus::connection::Builder::session()
            .name(name.as_str())
            .serve_at(OBJECT_PATH, fake)
            .build()
            .await
            .unwrap();
        (conn, name, calls)
    }

    #[tokio::test]
    async fn pause_calls_mpris() {
        let (_conn, name, calls) = serve("Playing", HashMap::new()).await;
        let mpris = Mpris::new(&name).await.unwrap();
        assert!(mpris.is_running().await);
        mpris.pause().await.unwrap();
        assert_eq!(*calls.lock().unwrap(), vec!["Pause"]);
    }

    #[tokio::test]
    async fn now_playing_reads_metadata() {
        let metadata = HashMap::from([
            (
                "xesam:title".to_string(),
                Variant::from("Blinding Lights").try_into().unwrap(),
            ),
            (
                "xesam:artist".to_string(),
                Variant::from(vec!["The Weeknd".to_string()])
                    .try_into()
                    .unwrap(),
            ),
        ]);
        let (_conn, name, _calls) = serve("Playing", metadata).await;
        let mpris = Mpris::new(&name).await.unwrap();
        assert_eq!(
            mpris.now_playing().await.unwrap(),
            Some(Track {
                title: "Blinding Lights".into(),
                artist: "The Weeknd".into(),
            })
        );
    }

    #[tokio::test]
    async fn now_playing_none_when_stopped() {
        let metadata = HashMap::from([(
            "xesam:title".to_string(),
            Variant::from("Old").try_into().unwrap(),
        )]);
        let (_conn, name, _calls) = serve("Stopped", metadata).await;
        let mpris = Mpris::new(&name).await.unwrap();
        assert_eq!(mpris.now_playing().await.unwrap(), None);
    }

    struct HangingPlayer;

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl HangingPlayer {
        async fn pause(&self) {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    }

    #[tokio::test]
    async fn hanging_player_times_out_as_other() {
        let name = format!(
            "org.mpris.MediaPlayer2.brotest{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let _conn = zbus::connection::Builder::session()
            .name(name.as_str())
            .serve_at(OBJECT_PATH, HangingPlayer)
            .build()
            .await
            .unwrap();
        let mpris = Mpris::new(&name).await.unwrap();
        let started = std::time::Instant::now();
        let paused = tokio::time::timeout(std::time::Duration::from_secs(5), mpris.pause())
            .await
            .expect("an MPRIS call must not hang");
        // Not `NotRunning`, so the Web API fallback still runs.
        assert!(matches!(paused, Err(MusicError::Other(_))), "{paused:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
    }

    #[tokio::test]
    async fn not_running_when_unowned() {
        let mpris = Mpris::new("org.mpris.MediaPlayer2.nobody").await.unwrap();
        assert!(!mpris.is_running().await);
        assert!(matches!(mpris.pause().await, Err(MusicError::NotRunning)));
    }
}
