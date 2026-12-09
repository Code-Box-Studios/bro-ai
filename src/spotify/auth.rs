//! Spotify Authorization Code + PKCE login, token storage and refresh.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dispatch::MusicError;

pub const SCOPES: &[&str] = &[
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
    "playlist-read-private",
    "playlist-read-collaborative",
];

/// Refresh when the access token has less than this many seconds left.
const REFRESH_MARGIN_SECS: i64 = 60;
/// How long `login` waits for the browser redirect.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

const VERIFIER_ALPHABET: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";

/// A random PKCE code verifier: 64 characters of `[A-Za-z0-9-._~]`.
pub fn new_verifier() -> String {
    let mut rng = rand::rng();
    (0..64)
        .map(|_| VERIFIER_ALPHABET[rng.random_range(0..VERIFIER_ALPHABET.len())] as char)
        .collect()
}

/// `base64url(no pad)(sha256(verifier))`.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Percent-encodes everything except RFC 3986 unreserved characters.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn authorize_url(
    accounts_base: &str,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
) -> String {
    format!(
        "{accounts_base}/authorize?response_type=code&client_id={}&redirect_uri={}\
         &code_challenge_method=S256&code_challenge={}&state={}&scope={}",
        encode(client_id),
        encode(redirect_uri),
        encode(challenge),
        encode(state),
        encode(&SCOPES.join(" ")),
    )
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

pub struct TokenStore {
    pub path: PathBuf,
}

impl TokenStore {
    pub fn load(&self) -> anyhow::Result<Option<Token>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                    format!("parsing {}", self.path.display())
                })?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    /// Writes the token with mode 0600 from creation, then renames it into place.
    pub fn save(&self, t: &Token) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        // A leftover file could have looser permissions; mode only applies on creation.
        let _ = std::fs::remove_file(&tmp);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(&serde_json::to_vec(t)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("replacing {}", self.path.display()))?;
        Ok(())
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

/// POSTs a form to `{accounts_base}/api/token`. A 400 or 401 means the grant was
/// rejected (`NotLoggedIn`); connection failures and timeouts mean `Offline`.
async fn request_token(
    http: &reqwest::Client,
    accounts_base: &str,
    form: &[(&str, &str)],
) -> Result<TokenResponse, MusicError> {
    let resp = http
        .post(format!("{accounts_base}/api/token"))
        .form(form)
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                MusicError::Offline
            } else {
                MusicError::Other(e.into())
            }
        })?;
    let status = resp.status();
    if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(MusicError::NotLoggedIn);
    }
    if !status.is_success() {
        return Err(MusicError::Other(anyhow!(
            "token endpoint returned {status}"
        )));
    }
    resp.json()
        .await
        .map_err(|e| MusicError::Other(anyhow!(e).context("parsing token response")))
}

/// Trades an authorization code for a token.
async fn exchange_code(
    http: &reqwest::Client,
    accounts_base: &str,
    client_id: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
    now: i64,
) -> Result<Token, MusicError> {
    let r = request_token(
        http,
        accounts_base,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("code_verifier", verifier),
        ],
    )
    .await?;
    let refresh_token = r
        .refresh_token
        .ok_or_else(|| MusicError::Other(anyhow!("token response has no refresh_token")))?;
    Ok(Token {
        access_token: r.access_token,
        refresh_token,
        expires_at: now + r.expires_in,
    })
}

pub struct Auth {
    http: reqwest::Client,
    accounts_base: String,
    client_id: String,
    store: TokenStore,
    cached: tokio::sync::Mutex<Option<Token>>,
    now: fn() -> i64,
}

impl Auth {
    pub fn new(
        http: reqwest::Client,
        accounts_base: String,
        client_id: String,
        store: TokenStore,
    ) -> Self {
        Self {
            http,
            accounts_base,
            client_id,
            store,
            cached: tokio::sync::Mutex::new(None),
            now: now_secs,
        }
    }

    /// A valid access token, refreshed first if under 60 s remain. The lock is held
    /// across the refresh, so concurrent callers trigger at most one.
    ///
    /// Spotify rotates refresh tokens, and `bro do` or `bro setup spotify` can
    /// refresh or replace the stored token while this process holds an older
    /// one. So before refreshing, a newer stored token is taken instead, and a
    /// rejected refresh is retried once with a refresh token stored meanwhile.
    pub async fn access_token(&self) -> Result<String, MusicError> {
        let mut cached = self.cached.lock().await;
        if cached.is_none() {
            *cached = self.store.load()?;
        }
        let mut token = cached.clone().ok_or(MusicError::NotLoggedIn)?;
        if self.is_fresh(&token) {
            return Ok(token.access_token);
        }
        if let Ok(Some(stored)) = self.store.load()
            && stored != token
            && stored.expires_at >= token.expires_at
        {
            token = stored;
            *cached = Some(token.clone());
            if self.is_fresh(&token) {
                return Ok(token.access_token);
            }
        }
        let fresh = match self.refresh(&token).await {
            Err(MusicError::NotLoggedIn) => match self.store.load() {
                Ok(Some(stored)) if stored.refresh_token != token.refresh_token => {
                    *cached = Some(stored.clone());
                    if self.is_fresh(&stored) {
                        return Ok(stored.access_token);
                    }
                    self.refresh(&stored).await?
                }
                _ => return Err(MusicError::NotLoggedIn),
            },
            other => other?,
        };
        if let Err(e) = self.store.save(&fresh) {
            tracing::warn!("could not save refreshed Spotify token: {e:#}");
        }
        let access = fresh.access_token.clone();
        *cached = Some(fresh);
        Ok(access)
    }

    fn is_fresh(&self, token: &Token) -> bool {
        token.expires_at - (self.now)() >= REFRESH_MARGIN_SECS
    }

    async fn refresh(&self, token: &Token) -> Result<Token, MusicError> {
        let r = request_token(
            &self.http,
            &self.accounts_base,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &token.refresh_token),
                ("client_id", &self.client_id),
            ],
        )
        .await?;
        Ok(Token {
            access_token: r.access_token,
            // A refresh response may omit the refresh token; keep the old one.
            refresh_token: r
                .refresh_token
                .unwrap_or_else(|| token.refresh_token.clone()),
            expires_at: (self.now)() + r.expires_in,
        })
    }
}

/// Extracts the authorization code from the redirect's request target
/// (`/callback?code=...&state=...`), checking the state.
fn parse_callback(target: &str, expected_state: &str) -> anyhow::Result<String> {
    let url = url::Url::parse("http://127.0.0.1")?.join(target)?;
    let (mut code, mut state, mut error) = (None, None, None);
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            _ => {}
        }
    }
    if let Some(e) = error {
        return Err(anyhow!("Spotify authorization failed: {e}"));
    }
    if state.as_deref() != Some(expected_state) {
        return Err(anyhow!("state mismatch in Spotify callback"));
    }
    code.ok_or_else(|| anyhow!("Spotify callback has no code"))
}

/// Waits for the browser to hit `/callback` and returns the authorization code.
/// Blocking; run it off the async runtime.
fn wait_for_code(server: &tiny_http::Server, state: &str) -> anyhow::Result<String> {
    let deadline = std::time::Instant::now() + LOGIN_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let request = server
            .recv_timeout(left)?
            .ok_or_else(|| anyhow!("timed out waiting for the Spotify login"))?;
        let target = request.url().to_string();
        if !target.starts_with("/callback") {
            let _ = request.respond(tiny_http::Response::empty(404));
            continue;
        }
        let result = parse_callback(&target, state);
        let body = match &result {
            Ok(_) => "bro is connected to Spotify. You can close this tab.".to_string(),
            Err(e) => format!("bro could not connect to Spotify: {e}"),
        };
        let _ = request.respond(tiny_http::Response::from_string(body));
        return result;
    }
}

pub async fn login(
    accounts_base: &str,
    client_id: &str,
    port: u16,
    store: &TokenStore,
) -> anyhow::Result<()> {
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let verifier = new_verifier();
    let state = new_verifier();
    let url = authorize_url(
        accounts_base,
        client_id,
        &redirect_uri,
        &pkce_challenge(&verifier),
        &state,
    );
    let server = tiny_http::Server::http(("127.0.0.1", port))
        .map_err(|e| anyhow!("binding 127.0.0.1:{port}: {e}"))?;
    let opened = std::process::Command::new("gio")
        .arg("open")
        .arg(&url)
        .status();
    if !matches!(opened, Ok(s) if s.success()) {
        eprintln!("Open this URL in your browser to log in:\n{url}");
    }
    let code = tokio::task::spawn_blocking(move || wait_for_code(&server, &state)).await??;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let token = exchange_code(
        &http,
        accounts_base,
        client_id,
        &redirect_uri,
        &code,
        &verifier,
        now_secs(),
    )
    .await?;
    store.save(&token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_is_64_unreserved_chars() {
        let v = new_verifier();
        assert_eq!(v.len(), 64);
        assert!(v.bytes().all(|b| VERIFIER_ALPHABET.contains(&b)));
        assert_ne!(v, new_verifier());
    }

    #[test]
    fn url_has_scopes_and_redirect() {
        let u = authorize_url(
            "https://accounts.spotify.com",
            "cid",
            "http://127.0.0.1:8898/callback",
            "ch",
            "st",
        );
        assert!(u.starts_with("https://accounts.spotify.com/authorize?"));
        assert!(u.contains("code_challenge_method=S256"));
        assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8898%2Fcallback"));
        assert!(u.contains("scope=user-read-playback-state%20user-modify-playback-state%20user-read-currently-playing%20playlist-read-private%20playlist-read-collaborative"));
    }

    fn store_in(dir: &tempfile::TempDir) -> TokenStore {
        TokenStore {
            path: dir.path().join("nested/spotify_token.json"),
        }
    }

    fn token(access: &str, expires_at: i64) -> Token {
        Token {
            access_token: access.into(),
            refresh_token: "refresh".into(),
            expires_at,
        }
    }

    #[test]
    fn token_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        let t = token("a", 100);
        store.save(&t).unwrap();
        let mode = std::fs::metadata(&store.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(store.load().unwrap(), Some(t));
    }

    #[test]
    fn callback_accepts_matching_state() {
        assert_eq!(
            parse_callback("/callback?code=abc&state=st", "st").unwrap(),
            "abc"
        );
    }

    #[test]
    fn callback_rejects_wrong_state_and_denial() {
        assert!(parse_callback("/callback?code=abc&state=other", "st").is_err());
        assert!(parse_callback("/callback?code=abc", "st").is_err());
        let e = parse_callback("/callback?error=access_denied&state=st", "st").unwrap_err();
        assert!(e.to_string().contains("access_denied"));
    }

    const NOW: i64 = 1_000_000;

    fn auth_for(server: &MockServer, store: TokenStore) -> Auth {
        let mut auth = Auth::new(reqwest::Client::new(), server.uri(), "cid".into(), store);
        auth.now = || NOW;
        auth
    }

    #[tokio::test]
    async fn refreshes_expired_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=refresh"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"access_token": "new", "expires_in": 3600})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        store.save(&token("old", NOW + 30)).unwrap();
        let auth = auth_for(
            &server,
            TokenStore {
                path: store.path.clone(),
            },
        );
        assert_eq!(auth.access_token().await.unwrap(), "new");
        // Cached: no second refresh (the mock expects exactly one call).
        assert_eq!(auth.access_token().await.unwrap(), "new");
        assert_eq!(store.load().unwrap(), Some(token("new", NOW + 3600)));
    }

    #[tokio::test]
    async fn fresh_token_is_not_refreshed() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        store.save(&token("still-good", NOW + 600)).unwrap();
        let auth = auth_for(&server, store);
        assert_eq!(auth.access_token().await.unwrap(), "still-good");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn revoked_refresh_is_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "invalid_grant"})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        store.save(&token("old", NOW - 10)).unwrap();
        let auth = auth_for(&server, store);
        assert!(matches!(
            auth.access_token().await,
            Err(MusicError::NotLoggedIn)
        ));
    }

    fn token_with(access: &str, refresh: &str, expires_at: i64) -> Token {
        Token {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at,
        }
    }

    #[tokio::test]
    async fn uses_a_token_another_process_refreshed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(400))
            .expect(0)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        // `bro do` refreshed while the service held the old token, which
        // rotated its refresh token away.
        store.save(&token_with("b", "r2", NOW + 3600)).unwrap();
        let auth = auth_for(
            &server,
            TokenStore {
                path: store.path.clone(),
            },
        );
        *auth.cached.lock().await = Some(token_with("a", "r1", NOW + 30));
        assert_eq!(auth.access_token().await.unwrap(), "b");
    }

    /// Stores `rotated` in the token file, as a concurrent `bro do` would,
    /// then rejects the grant.
    struct RotateThenReject {
        path: PathBuf,
        rotated: Token,
    }

    impl wiremock::Respond for RotateThenReject {
        fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
            let store = TokenStore {
                path: self.path.clone(),
            };
            store.save(&self.rotated).unwrap();
            ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": "invalid_grant"}))
        }
    }

    #[tokio::test]
    async fn retries_once_with_a_rotated_refresh_token() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        store.save(&token_with("a", "r1", NOW + 30)).unwrap();
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("refresh_token=r1"))
            .respond_with(RotateThenReject {
                path: store.path.clone(),
                rotated: token_with("c", "r2", NOW - 10),
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("refresh_token=r2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"access_token": "d", "expires_in": 3600})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let auth = auth_for(
            &server,
            TokenStore {
                path: store.path.clone(),
            },
        );
        assert_eq!(auth.access_token().await.unwrap(), "d");
        assert_eq!(
            store.load().unwrap(),
            Some(token_with("d", "r2", NOW + 3600))
        );
    }

    #[tokio::test]
    async fn no_token_is_not_logged_in() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_for(&server, store_in(&dir));
        assert!(matches!(
            auth.access_token().await,
            Err(MusicError::NotLoggedIn)
        ));
    }

    #[tokio::test]
    async fn unreachable_server_is_offline() {
        // Bind then drop a listener to get a port nothing is listening on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir);
        store.save(&token("old", NOW - 10)).unwrap();
        let mut auth = Auth::new(
            reqwest::Client::new(),
            format!("http://127.0.0.1:{port}"),
            "cid".into(),
            store,
        );
        auth.now = || NOW;
        let r = auth.access_token().await;
        assert!(matches!(r, Err(MusicError::Offline)), "{r:?}");
    }

    #[tokio::test]
    async fn exchanges_code_for_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=abc"))
            .and(body_string_contains("code_verifier=ver"))
            .and(body_string_contains("client_id=cid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "acc", "refresh_token": "ref", "expires_in": 3600
            })))
            .mount(&server)
            .await;
        let t = exchange_code(
            &reqwest::Client::new(),
            &server.uri(),
            "cid",
            "http://127.0.0.1:8898/callback",
            "abc",
            "ver",
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(
            t,
            Token {
                access_token: "acc".into(),
                refresh_token: "ref".into(),
                expires_at: NOW + 3600
            }
        );
    }
}
