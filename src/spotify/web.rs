use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::dispatch::{MusicError, Track};
use crate::spotify::auth::Auth;
use crate::spotify::plan::PlayTarget;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchType {
    Track,
    Artist,
    Album,
    Playlist,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Named {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TrackItem {
    pub name: String,
    pub uri: String,
    pub artists: Vec<Named>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ArtistItem {
    pub name: String,
    pub uri: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AlbumItem {
    pub name: String,
    pub uri: String,
    pub artists: Vec<Named>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistItem {
    pub name: String,
    pub uri: String,
}

#[derive(Debug, Default)]
pub struct SearchResults {
    pub tracks: Vec<TrackItem>,
    pub artists: Vec<ArtistItem>,
    pub albums: Vec<AlbumItem>,
    pub playlists: Vec<PlaylistItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Device {
    /// Null for restricted devices, which `devices()` drops.
    pub id: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub volume_percent: Option<u8>,
    pub is_active: bool,
}

/// Spotify's search result pages; `items` can hold nulls, which are dropped.
#[derive(Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    items: Vec<Option<T>>,
    next: Option<String>,
}

impl<T> Page<T> {
    fn into_items(self) -> Vec<T> {
        self.items.into_iter().flatten().collect()
    }
}

#[derive(Deserialize)]
struct RawSearch {
    tracks: Option<Page<TrackItem>>,
    artists: Option<Page<ArtistItem>>,
    albums: Option<Page<AlbumItem>>,
    playlists: Option<Page<PlaylistItem>>,
}

#[derive(Deserialize)]
struct DevicesBody {
    devices: Vec<Device>,
}

#[derive(Deserialize)]
struct PlayerBody {
    device: Option<PlayerDevice>,
}

#[derive(Deserialize)]
struct PlayerDevice {
    volume_percent: Option<u8>,
}

#[derive(Deserialize)]
struct CurrentlyPlaying {
    item: Option<PlayingItem>,
}

#[derive(Deserialize)]
struct PlayingItem {
    name: String,
    #[serde(default)]
    artists: Vec<Named>,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    message: Option<String>,
    reason: Option<String>,
}

fn type_name(t: SearchType) -> &'static str {
    match t {
        SearchType::Track => "track",
        SearchType::Artist => "artist",
        SearchType::Album => "album",
        SearchType::Playlist => "playlist",
    }
}

fn map_transport(e: reqwest::Error) -> MusicError {
    if e.is_timeout() || e.is_connect() {
        MusicError::Offline
    } else {
        MusicError::Other(e.into())
    }
}

pub struct WebApi {
    http: reqwest::Client,
    api_base: String,
    auth: Auth,
}

impl WebApi {
    /// `api_base` is `https://api.spotify.com/v1` in production.
    pub fn new(api_base: String, auth: Auth) -> Self {
        Self::with_timeout(api_base, auth, crate::spotify::HTTP_TIMEOUT)
    }

    pub fn with_timeout(api_base: String, auth: Auth, timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("reqwest client builds with static config");
        Self {
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            auth,
        }
    }

    fn url(&self, path: &str, params: &[(&str, &str)]) -> Result<Url, MusicError> {
        Url::parse_with_params(&format!("{}{path}", self.api_base), params)
            .map_err(|e| MusicError::Other(e.into()))
    }

    /// Sends with a bearer token and maps failures to `MusicError`.
    async fn send(&self, req: RequestBuilder) -> Result<Response, MusicError> {
        let token = self.auth.access_token().await?;
        let resp = req.bearer_auth(token).send().await.map_err(map_transport)?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(MusicError::NotLoggedIn);
        }
        let body = resp.text().await.unwrap_or_default();
        let error = serde_json::from_str::<ErrorEnvelope>(&body)
            .ok()
            .map(|e| e.error);
        if status == StatusCode::NOT_FOUND
            && error.as_ref().and_then(|e| e.reason.as_deref()) == Some("NO_ACTIVE_DEVICE")
        {
            return Err(MusicError::NotRunning);
        }
        let message = error.and_then(|e| e.message).unwrap_or(body);
        Err(MusicError::Other(anyhow::anyhow!(
            "Spotify API returned {status}: {message}"
        )))
    }

    async fn get(&self, url: Url) -> Result<Response, MusicError> {
        self.send(self.http.request(Method::GET, url)).await
    }

    async fn put(&self, url: Url, body: Option<serde_json::Value>) -> Result<(), MusicError> {
        let req = self.http.request(Method::PUT, url);
        let req = match body {
            Some(b) => req.json(&b),
            None => req.header("Content-Length", "0"),
        };
        self.send(req).await.map(|_| ())
    }

    async fn post(&self, url: Url) -> Result<(), MusicError> {
        let req = self
            .http
            .request(Method::POST, url)
            .header("Content-Length", "0");
        self.send(req).await.map(|_| ())
    }

    pub async fn search(&self, q: &str, types: &[SearchType]) -> Result<SearchResults, MusicError> {
        let kinds = types
            .iter()
            .map(|t| type_name(*t))
            .collect::<Vec<_>>()
            .join(",");
        let url = self.url("/search", &[("q", q), ("type", &kinds), ("limit", "5")])?;
        let raw: RawSearch = self.get(url).await?.json().await.map_err(map_transport)?;
        Ok(SearchResults {
            tracks: raw.tracks.map(Page::into_items).unwrap_or_default(),
            artists: raw.artists.map(Page::into_items).unwrap_or_default(),
            albums: raw.albums.map(Page::into_items).unwrap_or_default(),
            playlists: raw.playlists.map(Page::into_items).unwrap_or_default(),
        })
    }

    /// The user's playlists, following `next` until the last page.
    pub async fn my_playlists(&self) -> Result<Vec<PlaylistItem>, MusicError> {
        let mut out = Vec::new();
        let mut next = Some(self.url("/me/playlists", &[("limit", "50")])?);
        while let Some(url) = next {
            let page: Page<PlaylistItem> =
                self.get(url).await?.json().await.map_err(map_transport)?;
            next = match page.next.as_deref() {
                Some(n) => Some(Url::parse(n).map_err(|e| MusicError::Other(e.into()))?),
                None => None,
            };
            out.extend(page.into_items());
        }
        Ok(out)
    }

    pub async fn devices(&self) -> Result<Vec<Device>, MusicError> {
        let url = self.url("/me/player/devices", &[])?;
        let body: DevicesBody = self.get(url).await?.json().await.map_err(map_transport)?;
        Ok(body
            .devices
            .into_iter()
            .filter(|d| d.id.is_some())
            .collect())
    }

    pub async fn play(&self, device_id: &str, target: &PlayTarget) -> Result<(), MusicError> {
        let url = self.url("/me/player/play", &[("device_id", device_id)])?;
        let body = match target {
            PlayTarget::Track { uri } => json!({ "uris": [uri] }),
            PlayTarget::Context { uri } => json!({ "context_uri": uri }),
        };
        self.put(url, Some(body)).await
    }

    pub async fn set_volume(&self, pct: u8) -> Result<(), MusicError> {
        let url = self.url("/me/player/volume", &[("volume_percent", &pct.to_string())])?;
        self.put(url, None).await
    }

    pub async fn shuffle(&self, on: bool) -> Result<(), MusicError> {
        let url = self.url(
            "/me/player/shuffle",
            &[("state", if on { "true" } else { "false" })],
        )?;
        self.put(url, None).await
    }

    pub async fn pause(&self) -> Result<(), MusicError> {
        self.put(self.url("/me/player/pause", &[])?, None).await
    }

    /// Resumes the current playback (no body, so no new context is started).
    pub async fn resume(&self) -> Result<(), MusicError> {
        self.put(self.url("/me/player/play", &[])?, None).await
    }

    pub async fn next(&self) -> Result<(), MusicError> {
        self.post(self.url("/me/player/next", &[])?).await
    }

    pub async fn previous(&self) -> Result<(), MusicError> {
        self.post(self.url("/me/player/previous", &[])?).await
    }

    /// The current track; `None` when nothing is playing (204 or no item).
    pub async fn currently_playing(&self) -> Result<Option<Track>, MusicError> {
        let resp = self
            .get(self.url("/me/player/currently-playing", &[])?)
            .await?;
        if resp.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let body: CurrentlyPlaying = resp.json().await.map_err(map_transport)?;
        Ok(body.item.map(|t| Track {
            title: t.name,
            artist: t
                .artists
                .into_iter()
                .map(|a| a.name)
                .collect::<Vec<_>>()
                .join(", "),
        }))
    }

    /// The active device's volume; `None` when nothing is playing (204).
    pub async fn current_volume(&self) -> Result<Option<u8>, MusicError> {
        let resp = self.get(self.url("/me/player", &[])?).await?;
        if resp.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let body: PlayerBody = resp.json().await.map_err(map_transport)?;
        Ok(body.device.and_then(|d| d.volume_percent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spotify::auth::{Token, TokenStore};
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn auth_with_token(dir: &tempfile::TempDir) -> Auth {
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
        Auth::new(
            reqwest::Client::new(),
            "http://127.0.0.1:1".into(),
            "cid".into(),
            store,
        )
    }

    async fn api_for(server: &MockServer, dir: &tempfile::TempDir) -> WebApi {
        WebApi::new(server.uri(), auth_with_token(dir))
    }

    #[tokio::test]
    async fn play_request_shape() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .and(query_param("device_id", "dev1"))
            .and(wiremock::matchers::header("authorization", "Bearer tok"))
            .and(body_json(json!({"context_uri": "spotify:playlist:b"})))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        api.play(
            "dev1",
            &PlayTarget::Context {
                uri: "spotify:playlist:b".into(),
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn play_track_sends_uris() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .and(body_json(json!({"uris": ["spotify:track:t1"]})))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        api.play(
            "dev1",
            &PlayTarget::Track {
                uri: "spotify:track:t1".into(),
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn search_skips_null_playlists() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "gym"))
            .and(query_param("type", "playlist"))
            .and(query_param("limit", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "playlists": {"items": [null, {"name": "Gym", "uri": "spotify:playlist:g"}]}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        let r = api.search("gym", &[SearchType::Playlist]).await.unwrap();
        assert_eq!(r.playlists.len(), 1);
        assert_eq!(r.playlists[0].name, "Gym");
        assert!(r.tracks.is_empty());
    }

    #[tokio::test]
    async fn my_playlists_follows_next() {
        let server = MockServer::start().await;
        let next = format!("{}/me/playlists?offset=50&limit=50", server.uri());
        Mock::given(method("GET"))
            .and(path("/me/playlists"))
            .and(query_param("offset", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{"name": "Two", "uri": "spotify:playlist:2"}],
                "next": null
            })))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/playlists"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{"name": "One", "uri": "spotify:playlist:1"}, null],
                "next": next
            })))
            .with_priority(2)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        let names: Vec<_> = api
            .my_playlists()
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["One", "Two"]);
    }

    #[tokio::test]
    async fn devices_maps_type_to_kind() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "devices": [{"id": "d1", "name": "Desk", "type": "Computer",
                             "volume_percent": 40, "is_active": true}]
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        let d = api.devices().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, "Computer");
        assert_eq!(d[0].volume_percent, Some(40));
        assert!(d[0].is_active);
    }

    #[tokio::test]
    async fn devices_drops_null_ids() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "devices": [
                    {"id": null, "name": "Restricted", "type": "Speaker",
                     "volume_percent": null, "is_active": false},
                    {"id": "d1", "name": "Desk", "type": "Computer",
                     "volume_percent": 40, "is_active": true}
                ]
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        let d = api.devices().await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].id.as_deref(), Some("d1"));
    }

    #[tokio::test]
    async fn current_volume_reads_device_or_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device": {"volume_percent": 55}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        assert_eq!(api.current_volume().await.unwrap(), Some(55));

        let idle = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&idle)
            .await;
        let api = api_for(&idle, &dir).await;
        assert_eq!(api.current_volume().await.unwrap(), None);
    }

    #[tokio::test]
    async fn pause_request() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/pause"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        api_for(&server, &dir).await.pause().await.unwrap();
    }

    #[tokio::test]
    async fn resume_request() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/play"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        api_for(&server, &dir).await.resume().await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert!(requests[0].body.is_empty());
    }

    #[tokio::test]
    async fn next_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/me/player/next"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        api_for(&server, &dir).await.next().await.unwrap();
    }

    #[tokio::test]
    async fn previous_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/me/player/previous"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        api_for(&server, &dir).await.previous().await.unwrap();
    }

    #[tokio::test]
    async fn currently_playing_parses() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player/currently-playing"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "is_playing": true,
                "item": {"name": "Blinding Lights",
                         "artists": [{"name": "The Weeknd"}, {"name": "Other"}]}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/currently-playing"))
            .respond_with(ResponseTemplate::new(204))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/player/currently-playing"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"is_playing": false, "item": null})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        assert_eq!(
            api.currently_playing().await.unwrap(),
            Some(Track {
                title: "Blinding Lights".into(),
                artist: "The Weeknd, Other".into(),
            })
        );
        assert_eq!(api.currently_playing().await.unwrap(), None);
        assert_eq!(api.currently_playing().await.unwrap(), None);
    }

    #[tokio::test]
    async fn volume_and_shuffle_params() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/volume"))
            .and(query_param("volume_percent", "30"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/shuffle"))
            .and(query_param("state", "true"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        api.set_volume(30).await.unwrap();
        api.shuffle(true).await.unwrap();
    }

    #[tokio::test]
    async fn timeout_is_offline() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"devices": []}))
                    .set_delay(Duration::from_secs(1)),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = WebApi::with_timeout(
            server.uri(),
            auth_with_token(&dir),
            Duration::from_millis(300),
        );
        assert!(matches!(api.devices().await, Err(MusicError::Offline)));
    }

    #[tokio::test]
    async fn connection_refused_is_offline() {
        let dir = tempfile::tempdir().unwrap();
        let api = WebApi::new("http://127.0.0.1:1".into(), auth_with_token(&dir));
        assert!(matches!(api.devices().await, Err(MusicError::Offline)));
    }

    #[tokio::test]
    async fn unauthorized_is_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/player/devices"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        assert!(matches!(api.devices().await, Err(MusicError::NotLoggedIn)));
    }

    #[tokio::test]
    async fn no_active_device_is_not_running() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/volume"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": {"status": 404, "message": "Player command failed: No active device found",
                          "reason": "NO_ACTIVE_DEVICE"}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        assert!(matches!(
            api.set_volume(10).await,
            Err(MusicError::NotRunning)
        ));
    }

    #[tokio::test]
    async fn other_404_and_server_errors_are_other() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/player/volume"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": {"status": 404, "message": "Not found"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/me/player/shuffle"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let api = api_for(&server, &dir).await;
        assert!(matches!(
            api.set_volume(10).await,
            Err(MusicError::Other(_))
        ));
        assert!(matches!(api.shuffle(true).await, Err(MusicError::Other(_))));
    }
}
