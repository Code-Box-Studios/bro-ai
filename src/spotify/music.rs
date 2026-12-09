//! The [`Music`] implementation: MPRIS for transport and status, the Web API
//! for play, volume and shuffle.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::dispatch::{AppLauncher, Music, MusicError, Track};
use crate::intent::{Intent, VolumeChange};
use crate::spotify::mpris::Mpris;
use crate::spotify::plan::{PlayChoice, choose, search_request};
use crate::spotify::web::{Device, WebApi};

const DEVICE_POLL: Duration = Duration::from_millis(500);
const DEFAULT_VOLUME: u8 = 50;
const VOLUME_STEP: u8 = 10;

pub struct SpotifyMusic<A: AppLauncher> {
    mpris: Mpris,
    web: Option<WebApi>,
    apps: Arc<A>,
    device_wait: Duration,
    hostname: String,
}

impl<A: AppLauncher> SpotifyMusic<A> {
    pub fn new(mpris: Mpris, web: Option<WebApi>, apps: Arc<A>, device_wait: Duration) -> Self {
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|h| h.trim().to_string())
            .unwrap_or_default();
        Self {
            mpris,
            web,
            apps,
            device_wait,
            hostname,
        }
    }

    #[cfg(test)]
    fn with_hostname(mut self, hostname: &str) -> Self {
        self.hostname = hostname.to_string();
        self
    }

    /// MPRIS failed for a reason other than Spotify not running, and the Web
    /// API is available to try instead.
    fn should_fall_back(&self, error: &MusicError) -> bool {
        self.web.is_some() && !matches!(error, MusicError::NotRunning)
    }

    fn web(&self) -> Result<&WebApi, MusicError> {
        self.web.as_ref().ok_or(MusicError::NotLoggedIn)
    }

    async fn find(&self, web: &WebApi, intent: &Intent) -> Result<Option<PlayChoice>, MusicError> {
        let (q, types) = search_request(intent);
        let results = web.search(&q, &types).await?;
        let mine = match intent {
            Intent::PlayPlaylist { .. } => web.my_playlists().await?,
            _ => Vec::new(),
        };
        Ok(choose(intent, &results, &mine))
    }

    /// The Computer device to play on, preferring this machine by hostname.
    fn pick_device(&self, devices: Vec<Device>) -> Option<String> {
        let mut computers: Vec<Device> = devices
            .into_iter()
            .filter(|d| d.kind == "Computer")
            .collect();
        let at = computers
            .iter()
            .position(|d| d.name == self.hostname)
            .unwrap_or(0);
        if at >= computers.len() {
            return None;
        }
        computers.swap_remove(at).id
    }

    /// A device id, polling for one if none is listed. Spotify is launched
    /// first unless it is already running: a Spotify still starting up lists
    /// its device a little later, and a second launch only raises its window.
    async fn device(&self, web: &WebApi) -> Result<String, MusicError> {
        if let Some(id) = self.pick_device(web.devices().await?) {
            return Ok(id);
        }
        if !self.mpris.is_running().await {
            let entry = self.apps.find("spotify").ok_or(MusicError::NotRunning)?;
            self.apps.launch(&entry).map_err(MusicError::Other)?;
        }
        let deadline = Instant::now() + self.device_wait;
        while Instant::now() < deadline {
            tokio::time::sleep(DEVICE_POLL).await;
            if let Some(id) = self.pick_device(web.devices().await?) {
                return Ok(id);
            }
        }
        Err(MusicError::NotRunning)
    }
}

/// What the user asked for, for the "couldn't find" reply.
fn spoken_target(intent: &Intent) -> String {
    match intent {
        Intent::Play {
            query,
            artist: Some(a),
        } => format!("{query} by {a}"),
        Intent::Play { query, .. } => query.clone(),
        Intent::PlayAlbum { name }
        | Intent::PlayArtist { name }
        | Intent::PlayPlaylist { name, .. } => name.clone(),
        _ => String::new(),
    }
}

impl<A: AppLauncher> Music for SpotifyMusic<A> {
    fn play(
        &self,
        intent: &Intent,
    ) -> impl std::future::Future<Output = Result<String, MusicError>> + Send {
        async move {
            let web = self.web()?;
            let mut choice = self.find(web, intent).await?;
            if choice.is_none() {
                if let Intent::Play {
                    query,
                    artist: Some(artist),
                } = intent
                {
                    let retry = Intent::Play {
                        query: format!("{query} by {artist}"),
                        artist: None,
                    };
                    choice = self.find(web, &retry).await?;
                }
            }
            let choice = choice.ok_or_else(|| MusicError::NotFound(spoken_target(intent)))?;
            let device = self.device(web).await?;
            web.play(&device, &choice.target).await?;
            Ok(choice.label)
        }
    }

    fn pause(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
        async move {
            match self.mpris.pause().await {
                Err(e) if self.should_fall_back(&e) => self.web()?.pause().await,
                other => other,
            }
        }
    }

    fn resume(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
        async move {
            match self.mpris.play().await {
                Err(e) if self.should_fall_back(&e) => self.web()?.resume().await,
                other => other,
            }
        }
    }

    fn next(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
        async move {
            match self.mpris.next().await {
                Err(e) if self.should_fall_back(&e) => self.web()?.next().await,
                other => other,
            }
        }
    }

    fn previous(&self) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
        async move {
            match self.mpris.previous().await {
                Err(e) if self.should_fall_back(&e) => self.web()?.previous().await,
                other => other,
            }
        }
    }

    fn volume(
        &self,
        change: VolumeChange,
    ) -> impl std::future::Future<Output = Result<u8, MusicError>> + Send {
        async move {
            let web = self.web()?;
            let level = match change {
                VolumeChange::Set(n) => n.min(100),
                VolumeChange::Up | VolumeChange::Down => {
                    let current = web.current_volume().await?.unwrap_or(DEFAULT_VOLUME);
                    if change == VolumeChange::Up {
                        current.saturating_add(VOLUME_STEP).min(100)
                    } else {
                        current.saturating_sub(VOLUME_STEP)
                    }
                }
            };
            web.set_volume(level).await?;
            Ok(level)
        }
    }

    fn shuffle(
        &self,
        on: bool,
    ) -> impl std::future::Future<Output = Result<(), MusicError>> + Send {
        async move { self.web()?.shuffle(on).await }
    }

    fn now_playing(
        &self,
    ) -> impl std::future::Future<Output = Result<Option<Track>, MusicError>> + Send {
        async move {
            match self.mpris.now_playing().await {
                Err(e) if self.should_fall_back(&e) => self.web()?.currently_playing().await,
                other => other,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::AppEntry;
    use crate::spotify::auth::{Auth, Token, TokenStore};
    use serde_json::json;
    use std::sync::Mutex;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct FakeApps {
        has_spotify: bool,
        launched: Mutex<Vec<String>>,
    }

    impl AppLauncher for FakeApps {
        fn find(&self, spoken: &str) -> Option<AppEntry> {
            (self.has_spotify && spoken == "spotify").then(|| AppEntry {
                id: "spotify.desktop".into(),
                name: "Spotify".into(),
                generic_name: None,
                keywords: vec![],
                path: "/usr/share/applications/spotify.desktop".into(),
            })
        }

        fn launch(&self, app: &AppEntry) -> anyhow::Result<()> {
            self.launched.lock().unwrap().push(app.id.clone());
            Ok(())
        }
    }

    fn api_for(server: &MockServer, dir: &tempfile::TempDir) -> WebApi {
        let store = TokenStore {
            path: dir.path().join("spotify_token.json"),
        };
        store
            .save(&Token {
                access_token: "tok".into(),
                refresh_token: "refresh".into(),
                expires_at: 4_000_000_000,
            })
            .unwrap();
        let auth = Auth::new(
            reqwest::Client::new(),
            "http://127.0.0.1:1".into(),
            "cid".into(),
            store,
        );
        WebApi::new(server.uri(), auth)
    }

    async fn music(
        server: &MockServer,
        dir: &tempfile::TempDir,
        apps: Arc<FakeApps>,
    ) -> SpotifyMusic<FakeApps> {
        let mpris = Mpris::new("org.mpris.MediaPlayer2.nobody").await.unwrap();
        SpotifyMusic::new(
            mpris,
            Some(api_for(server, dir)),
            apps,
            Duration::from_secs(1),
        )
        .with_hostname("fedora")
    }

    fn apps(has_spotify: bool) -> Arc<FakeApps> {
        Arc::new(FakeApps {
            has_spotify,
            launched: Mutex::new(vec![]),
        })
    }

    fn blinding_lights() -> serde_json::Value {
        json!({"tracks": {"items": [{
            "name": "Blinding Lights",
            "uri": "spotify:track:bl",
            "artists": [{"name": "The Weeknd"}]
        }]}, "artists": {"items": []}})
    }

    fn play_intent() -> Intent {
        Intent::Play {
            query: "blinding lights".into(),
            artist: None,
        }
    }

    #[tokio::test]
    async fn play_launches_spotify_and_waits_for_device() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(blinding_lights()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": []})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": [
                {"id": "d", "name": "fedora", "type": "Computer",
                 "volume_percent": 30, "is_active": false}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .and(query_param("device_id", "d"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(true);
        let music = music(&server, &dir, apps.clone()).await;
        assert_eq!(
            music.play(&play_intent()).await.unwrap(),
            "Blinding Lights by The Weeknd"
        );
        assert_eq!(*apps.launched.lock().unwrap(), vec!["spotify.desktop"]);
    }

    #[tokio::test]
    async fn play_waits_for_a_running_spotify_without_launching_it_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(blinding_lights()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": []})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": [
                {"id": "d", "name": "fedora", "type": "Computer",
                 "volume_percent": 30, "is_active": false}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .and(query_param("device_id", "d"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        // Spotify owns its MPRIS name but has not listed a device yet.
        let name = format!("org.mpris.MediaPlayer2.brotest_music{}", std::process::id());
        let _spotify = zbus::connection::Builder::session()
            .name(name.as_str())
            .build()
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(true);
        let music = SpotifyMusic::new(
            Mpris::new(&name).await.unwrap(),
            Some(api_for(&server, &dir)),
            apps.clone(),
            Duration::from_secs(1),
        )
        .with_hostname("fedora");
        assert_eq!(
            music.play(&play_intent()).await.unwrap(),
            "Blinding Lights by The Weeknd"
        );
        assert!(apps.launched.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn play_gives_up_after_wait() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(blinding_lights()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": []})))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        let started = Instant::now();
        assert!(matches!(
            music.play(&play_intent()).await,
            Err(MusicError::NotRunning)
        ));
        assert!(started.elapsed() >= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn play_without_spotify_installed_is_not_running() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(blinding_lights()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": []})))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(false)).await;
        assert!(matches!(
            music.play(&play_intent()).await,
            Err(MusicError::NotRunning)
        ));
    }

    #[tokio::test]
    async fn play_prefers_this_host_among_computers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(blinding_lights()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": [
                {"id": "phone", "name": "Phone", "type": "Smartphone",
                 "volume_percent": 30, "is_active": true},
                {"id": "other", "name": "laptop", "type": "Computer",
                 "volume_percent": 30, "is_active": false},
                {"id": "mine", "name": "fedora", "type": "Computer",
                 "volume_percent": 30, "is_active": false}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .and(query_param("device_id", "mine"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(true);
        let music = music(&server, &dir, apps.clone()).await;
        music.play(&play_intent()).await.unwrap();
        assert!(apps.launched.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stand_by_me_retries_without_artist() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "track:stand artist:me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"tracks": {"items": []}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "stand by me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {"items": [{
                    "name": "Stand by Me",
                    "uri": "spotify:track:sbm",
                    "artists": [{"name": "Ben E. King"}]
                }]},
                "artists": {"items": []}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": [
                {"id": "d", "name": "fedora", "type": "Computer",
                 "volume_percent": 30, "is_active": true}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        let intent = Intent::Play {
            query: "stand".into(),
            artist: Some("me".into()),
        };
        assert_eq!(
            music.play(&intent).await.unwrap(),
            "Stand by Me by Ben E. King"
        );
    }

    #[tokio::test]
    async fn nothing_found_reports_original_target() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"tracks": {"items": []}})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        let intent = Intent::Play {
            query: "zzz".into(),
            artist: Some("qqq".into()),
        };
        match music.play(&intent).await {
            Err(MusicError::NotFound(t)) => assert_eq!(t, "zzz by qqq"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn play_without_web_is_not_logged_in() {
        let mpris = Mpris::new("org.mpris.MediaPlayer2.nobody").await.unwrap();
        let music = SpotifyMusic::new(mpris, None, apps(true), Duration::from_secs(1));
        assert!(matches!(
            music.play(&play_intent()).await,
            Err(MusicError::NotLoggedIn)
        ));
    }

    #[tokio::test]
    async fn volume_up_steps_ten() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device": {"volume_percent": 45}
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/volume"))
            .and(query_param("volume_percent", "55"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        assert_eq!(music.volume(VolumeChange::Up).await.unwrap(), 55);
    }

    #[tokio::test]
    async fn volume_down_clamps_and_defaults() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/volume"))
            .and(query_param("volume_percent", "40"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        assert_eq!(music.volume(VolumeChange::Down).await.unwrap(), 40);
    }

    struct BrokenPlayer;

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl BrokenPlayer {
        fn pause(&self) -> zbus::fdo::Result<()> {
            Err(zbus::fdo::Error::Failed("boom".into()))
        }
    }

    /// A player whose methods fail and which has no properties; keep the
    /// connection alive for the name to stay owned.
    async fn serve_broken() -> (zbus::Connection, String) {
        let name = format!(
            "org.mpris.MediaPlayer2.brotest{}_music_{}",
            std::process::id(),
            BROKEN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        let conn = zbus::connection::Builder::session()
            .name(name.as_str())
            .serve_at("/org/mpris/MediaPlayer2", BrokenPlayer)
            .build()
            .await
            .unwrap();
        (conn, name)
    }

    static BROKEN_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    #[tokio::test]
    async fn transport_falls_back_to_web_on_mpris_error() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/pause"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/currently-playing"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "item": {"name": "Blinding Lights", "artists": [{"name": "The Weeknd"}]}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (_conn, name) = serve_broken().await;
        let mpris = Mpris::new(&name).await.unwrap();
        let music = SpotifyMusic::new(
            mpris,
            Some(api_for(&server, &dir)),
            apps(true),
            Duration::from_secs(1),
        );
        music.pause().await.unwrap();
        assert_eq!(
            music.now_playing().await.unwrap(),
            Some(Track {
                title: "Blinding Lights".into(),
                artist: "The Weeknd".into(),
            })
        );
    }

    #[tokio::test]
    async fn transport_not_running_does_not_fall_back() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/pause"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let music = music(&server, &dir, apps(true)).await;
        assert!(matches!(music.pause().await, Err(MusicError::NotRunning)));
    }

    #[tokio::test]
    async fn mpris_error_without_web_is_returned() {
        let (_conn, name) = serve_broken().await;
        let mpris = Mpris::new(&name).await.unwrap();
        let music = SpotifyMusic::new(mpris, None, apps(true), Duration::from_secs(1));
        assert!(matches!(music.pause().await, Err(MusicError::Other(_))));
    }
}
