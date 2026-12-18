//! Spotify (Personal app) client for the Music panel's Spotify provider.
//!
//! Authorization uses Authorization Code + PKCE: a loopback listener catches
//! the redirect at `http://127.0.0.1:8888/callback`, the code is exchanged
//! for a token saved owner-only, and an expired token is refreshed before
//! calling the Web API. Only endpoints in the Personal OpenAPI schema are
//! used. `stop` maps to pause (Spotify has no stop).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use gentle_core::music::MusicState;
use gentle_core::spotify::{self as sp, Playback, SpotifyError, Token};
use sha2::{Digest, Sha256};

/// The token file inside the app's data folder.
pub const TOKEN_FILE: &str = "spotify-token.json";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";
/// How long the login flow waits for the browser to answer.
const LOGIN_WAIT: Duration = Duration::from_secs(180);
/// How long a status answer is reused before asking Spotify again.
const STATUS_CACHE_TTL: Duration = Duration::from_millis(1000);

/// File in the app data folder with the user's own Spotify Client ID.
pub const CLIENT_ID_FILE: &str = "spotify-client-id";

/// The user's Spotify Client ID from the environment or the app data file;
/// empty when they have not configured their own Spotify app yet.
pub fn client_id() -> String {
    if let Ok(value) = std::env::var("GENTLE_SHELL_SPOTIFY_CLIENT_ID") {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    if let Some(dir) = crate::shared::data_dir::app()
        && let Ok(value) = std::fs::read_to_string(dir.join(CLIENT_ID_FILE))
    {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    String::new()
}

/// Save the user's Spotify Client ID in the app data folder; returns the
/// trimmed ID or a validation/IO message.
pub fn save_client_id(value: &str) -> Result<String, String> {
    let value = value.trim();
    let valid = (16..=64).contains(&value.len())
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric());
    if !valid {
        return Err("a Spotify Client ID has 16 to 64 letters or digits".into());
    }
    let dir = crate::shared::data_dir::app().ok_or_else(|| "no app data folder".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(CLIENT_ID_FILE), format!("{value}\n"))
        .map_err(|error| error.to_string())?;
    Ok(value.to_string())
}

/// Where the Spotify token lives in this account's app data folder.
pub fn token_path() -> Option<PathBuf> {
    crate::shared::data_dir::app().map(|dir| dir.join(TOKEN_FILE))
}

/// Whether a saved token exists (the user has connected Spotify).
pub fn connected() -> bool {
    token_path().and_then(|path| load_token(&path)).is_some()
}

/// Put the bundled Spotify logo in the app data folder once and return its
/// path, for the panel's attribution row.
pub fn logo_path() -> Option<PathBuf> {
    let dir = crate::shared::data_dir::app()?;
    let path = dir.join("spotify-logo.png");
    if !path.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&path, include_bytes!("../../../assets/spotify-logo.png")).ok()?;
    }
    Some(path)
}

/// How many playlists a search lists in the panel (the API allows 1–10).
pub const SEARCH_LIMIT: u8 = 8;

/// The Spotify device name this computer should prefer so audio plays
/// locally. `GENTLE_SHELL_SPOTIFY_DEVICE` overrides the host name.
pub fn local_device_name() -> Option<String> {
    if let Ok(name) = std::env::var("GENTLE_SHELL_SPOTIFY_DEVICE") {
        let name = name.trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let name = std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_string())
        })
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
        });
    name.filter(|name| !name.trim().is_empty())
}

pub fn load_token(path: &Path) -> Option<Token> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Save the token atomically, owner-only on Unix. On Windows the app data
/// folder is already inside the user profile.
pub fn save_token(path: &Path, token: &Token) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string(token)
        .map_err(|error| format!("could not encode the token: {error}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("could not protect {}: {error}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|error| format!("could not save {}: {error}", path.display()))?;
    Ok(())
}

pub fn delete_token(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// One HTTP answer, without the transport's own types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub body: String,
}

/// One HTTP request the Spotify client sends.
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub bearer: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub body: Option<&'a str>,
}

/// The HTTP transport, injectable so tests drive the client without network.
pub trait Transport: Send + Sync {
    fn send(&self, request: &Request<'_>) -> Result<HttpResponse, String>;
}

/// The real transport: ureq with the platform certificate store.
pub struct Ureq;

impl Transport for Ureq {
    fn send(&self, request: &Request<'_>) -> Result<HttpResponse, String> {
        let agent: ureq::Agent = crate::shared::http::config()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(15)))
            .user_agent("gentle-shell")
            .build()
            .into();
        let auth = request.bearer.map(|token| format!("Bearer {token}"));
        let mut response = match request.method {
            "GET" => {
                let mut builder = agent.get(request.url);
                if let Some(auth) = auth.as_deref() {
                    builder = builder.header("Authorization", auth);
                }
                builder
                    .call()
                    .map_err(|error| format!("Spotify request failed: {error}"))?
            }
            method @ ("POST" | "PUT") => {
                let mut builder = if method == "POST" {
                    agent.post(request.url)
                } else {
                    agent.put(request.url)
                };
                if let Some(auth) = auth.as_deref() {
                    builder = builder.header("Authorization", auth);
                }
                if let Some(content_type) = request.content_type {
                    builder = builder.header("Content-Type", content_type);
                }
                builder
                    .send(request.body.unwrap_or(""))
                    .map_err(|error| format!("Spotify request failed: {error}"))?
            }
            other => return Err(format!("unsupported HTTP method {other}")),
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let body = response.body_mut().read_to_string().unwrap_or_default();
        Ok(HttpResponse {
            status,
            retry_after,
            body,
        })
    }
}

/// The PKCE verifier and challenge (S256).
pub fn pkce_pair() -> Result<(String, String), String> {
    let verifier = random_urlsafe(64)?;
    let challenge = code_challenge(&verifier);
    Ok((verifier, challenge))
}

/// The S256 challenge for a verifier.
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_urlsafe(bytes: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|error| format!("no system randomness: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}

/// A login waiting for Spotify's loopback callback.
pub struct Login {
    listener: TcpListener,
    verifier: String,
    state: String,
    redirect_uri: String,
    client_id: String,
}

/// Start a login: bind the loopback listener and return the URL to open.
pub fn start_login(client_id: &str, redirect_uri: &str) -> Result<(String, Login), String> {
    start_login_on(
        client_id,
        redirect_uri,
        &format!("127.0.0.1:{}", sp::LOOPBACK_PORT),
    )
}

fn start_login_on(
    client_id: &str,
    redirect_uri: &str,
    bind: &str,
) -> Result<(String, Login), String> {
    let (verifier, challenge) = pkce_pair()?;
    let state = random_urlsafe(32)?;
    let listener = TcpListener::bind(bind)
        .map_err(|error| format!("could not listen on {bind} for the Spotify callback: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("could not configure the Spotify callback listener: {error}"))?;
    let url = sp::authorize_url(client_id, redirect_uri, &challenge, &state);
    Ok((
        url,
        Login {
            listener,
            verifier,
            state,
            redirect_uri: redirect_uri.to_string(),
            client_id: client_id.to_string(),
        },
    ))
}

impl Login {
    /// Wait (up to 3 minutes) for the browser's callback, exchange its code
    /// for a token and save it. Stops early (and releases the loopback
    /// listener) once `cancel` is set, e.g. when the provider switches away.
    pub fn wait_until(
        self,
        transport: &dyn Transport,
        token_path: &Path,
        now: i64,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Token, SpotifyError> {
        let deadline = Instant::now() + LOGIN_WAIT;
        loop {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                return Err(SpotifyError::Invalid(
                    "Spotify sign-in was cancelled".into(),
                ));
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(token) = self.handle(stream, transport, token_path, now)? {
                        return Ok(token);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(SpotifyError::Invalid(
                            "timed out waiting for Spotify authorization".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    return Err(SpotifyError::Network(format!(
                        "Spotify callback failed: {error}"
                    )));
                }
            }
        }
    }

    fn handle(
        &self,
        mut stream: TcpStream,
        transport: &dyn Transport,
        token_path: &Path,
        now: i64,
    ) -> Result<Option<Token>, SpotifyError> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buffer = [0u8; 8192];
        let read = stream.read(&mut buffer).unwrap_or(0);
        let request = String::from_utf8_lossy(&buffer[..read]);
        let target = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_string();
        if !target.starts_with(sp::CALLBACK_PATH) {
            let _ = respond(&mut stream, "404 Not Found", "Not found");
            return Ok(None);
        }
        let code = match sp::parse_callback(&target, &self.state) {
            Ok(code) => code,
            Err(error) => {
                let _ = respond(
                    &mut stream,
                    "400 Bad Request",
                    "No se pudo conectar con Spotify.",
                );
                return Err(error);
            }
        };
        let _ = respond(
            &mut stream,
            "200 OK",
            "Spotify conectado. Puedes cerrar esta ventana.",
        );
        let form = sp::auth_code_form(&code, &self.redirect_uri, &self.client_id, &self.verifier);
        let response = transport
            .send(&Request {
                method: "POST",
                url: sp::TOKEN_URL,
                bearer: None,
                content_type: Some(FORM),
                body: Some(&form),
            })
            .map_err(SpotifyError::Network)?;
        if !(200..300).contains(&response.status) {
            return Err(sp::classify_error(
                response.status,
                &response.body,
                response.retry_after,
            ));
        }
        let token = Token::from_token_response(&response.body, now, None)?;
        save_token(token_path, &token).map_err(SpotifyError::Invalid)?;
        Ok(Some(token))
    }
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) -> std::io::Result<()> {
    let body =
        format!("<!doctype html><meta charset=\"utf-8\"><title>Spotify</title><p>{message}</p>");
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

struct CachedStatus {
    at: Instant,
    value: Option<MusicState>,
}

static STATUS_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedStatus>>> = OnceLock::new();

fn status_cache() -> &'static Mutex<HashMap<PathBuf, CachedStatus>> {
    STATUS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cached status less than `STATUS_CACHE_TTL` old, to stay inside quota.
fn cached_status(path: &Path) -> Option<Option<MusicState>> {
    let guard = status_cache().lock().ok()?;
    let entry = guard.get(path)?;
    (entry.at.elapsed() < STATUS_CACHE_TTL).then(|| entry.value.clone())
}

fn store_status(path: &Path, value: Option<MusicState>) {
    if let Ok(mut guard) = status_cache().lock() {
        let now = Instant::now();
        guard.retain(|_, entry| entry.at.elapsed() < STATUS_CACHE_TTL);
        guard.insert(path.to_path_buf(), CachedStatus { at: now, value });
    }
}

/// One Spotify API session bound to a saved token file.
pub struct Service<'a> {
    pub client_id: &'a str,
    pub token_path: &'a Path,
    pub transport: &'a dyn Transport,
}

impl Service<'_> {
    fn token(&self, now: i64) -> Result<Token, SpotifyError> {
        let token = load_token(self.token_path).ok_or(SpotifyError::NotConnected)?;
        if token.is_expired(now) {
            self.refresh(&token, now)
        } else {
            Ok(token)
        }
    }

    fn refresh(&self, token: &Token, now: i64) -> Result<Token, SpotifyError> {
        let form = sp::refresh_token_form(&token.refresh_token, self.client_id);
        let response = self
            .transport
            .send(&Request {
                method: "POST",
                url: sp::TOKEN_URL,
                bearer: None,
                content_type: Some(FORM),
                body: Some(&form),
            })
            .map_err(SpotifyError::Network)?;
        if (200..300).contains(&response.status) {
            let refreshed =
                Token::from_token_response(&response.body, now, Some(&token.refresh_token))?;
            save_token(self.token_path, &refreshed).map_err(SpotifyError::Invalid)?;
            Ok(refreshed)
        } else {
            delete_token(self.token_path);
            match response.status {
                400 | 401 => Err(SpotifyError::Unauthorized),
                status => Err(sp::classify_error(
                    status,
                    &response.body,
                    response.retry_after,
                )),
            }
        }
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        content_type: Option<&str>,
        now: i64,
    ) -> Result<HttpResponse, SpotifyError> {
        let mut token = self.token(now)?;
        let mut refreshed = false;
        let mut rate_retries = 0u32;
        loop {
            let response = self
                .transport
                .send(&Request {
                    method,
                    url,
                    bearer: Some(&token.access_token),
                    content_type,
                    body,
                })
                .map_err(SpotifyError::Network)?;
            let status = response.status;
            if (200..300).contains(&status) {
                return Ok(response);
            }
            if status == 401 && !refreshed {
                refreshed = true;
                token = self.refresh(&token, now)?;
                continue;
            }
            let error = sp::classify_error(status, &response.body, response.retry_after);
            if status == 429
                && rate_retries < 2
                && let SpotifyError::RateLimited {
                    quota: false,
                    retry_after,
                } = &error
            {
                rate_retries += 1;
                std::thread::sleep(Duration::from_secs(retry_after.unwrap_or(1)));
                continue;
            }
            return Err(error);
        }
    }

    pub fn playback(&self, now: i64) -> Result<Option<Playback>, SpotifyError> {
        let response = self.request("GET", &sp::api_url("/me/player", &[]), None, None, now)?;
        if response.status == 204 {
            return Ok(None);
        }
        sp::parse_playback(&response.body)
    }

    pub fn status(&self, now: i64) -> Result<Option<MusicState>, SpotifyError> {
        Ok(self.playback(now)?.map(|playback| playback.music))
    }

    pub fn devices(&self, now: i64) -> Result<Vec<sp::Device>, SpotifyError> {
        let response = self.request(
            "GET",
            &sp::api_url("/me/player/devices", &[]),
            None,
            None,
            now,
        )?;
        sp::parse_devices(&response.body)
    }

    fn play_on(
        &self,
        device_id: Option<&str>,
        body: Option<&str>,
        now: i64,
    ) -> Result<(), SpotifyError> {
        let query: Vec<(&str, &str)> = device_id
            .map(|id| vec![("device_id", id)])
            .unwrap_or_default();
        let url = sp::api_url("/me/player/play", &query);
        let content_type = body.map(|_| JSON);
        self.request("PUT", &url, body, content_type, now)
            .map(|_| ())
    }

    fn play_anywhere(&self, body: Option<&str>, now: i64) -> Result<(), SpotifyError> {
        let devices = self.devices(now)?;
        let preferred = local_device_name();
        let Some(device) = sp::pick_device_for(&devices, preferred.as_deref()) else {
            return Err(SpotifyError::NoActiveDevice);
        };
        self.play_on(Some(&device.id), body, now)
    }

    pub fn start(&self, now: i64) -> Result<(), SpotifyError> {
        self.play_anywhere(None, now)
    }

    pub fn pause(&self, now: i64) -> Result<(), SpotifyError> {
        self.request(
            "PUT",
            &sp::api_url("/me/player/pause", &[]),
            None,
            None,
            now,
        )
        .map(|_| ())
    }

    pub fn next(&self, now: i64) -> Result<(), SpotifyError> {
        self.request(
            "POST",
            &sp::api_url("/me/player/next", &[]),
            None,
            None,
            now,
        )
        .map(|_| ())
    }

    pub fn volume(&self, percent: u32, now: i64) -> Result<(), SpotifyError> {
        if percent > 100 {
            return Err(SpotifyError::Invalid("volume must be 0 to 100".into()));
        }
        let value = percent.to_string();
        self.request(
            "PUT",
            &sp::api_url("/me/player/volume", &[("volume_percent", &value)]),
            None,
            None,
            now,
        )
        .map(|_| ())
    }

    pub fn toggle(&self, now: i64) -> Result<(), SpotifyError> {
        match self.playback(now)? {
            Some(playback) if playback.music.playing => self.pause(now),
            Some(_) | None => self.start(now),
        }
    }

    pub fn search_playlists(
        &self,
        query: &str,
        limit: u8,
        now: i64,
    ) -> Result<Vec<sp::Playlist>, SpotifyError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(SpotifyError::Invalid("the search text is empty".into()));
        }
        let trimmed: String = query.chars().take(250).collect();
        let limit = limit.clamp(1, 10).to_string();
        let response = self.request(
            "GET",
            &sp::api_url(
                "/search",
                &[("q", &trimmed), ("type", "playlist"), ("limit", &limit)],
            ),
            None,
            None,
            now,
        )?;
        let playlists = sp::parse_search_playlists(&response.body)?;
        if playlists.is_empty() {
            return Err(SpotifyError::EmptySearch);
        }
        Ok(playlists)
    }

    pub fn playlist_items(
        &self,
        playlist_id: &str,
        limit: u8,
        now: i64,
    ) -> Result<Vec<sp::Track>, SpotifyError> {
        let limit = limit.clamp(1, 100).to_string();
        let path = format!("/playlists/{playlist_id}/items");
        let response = self.request(
            "GET",
            &sp::api_url(&path, &[("limit", &limit)]),
            None,
            None,
            now,
        )?;
        sp::parse_playlist_items(&response.body)
    }

    pub fn queue(&self, now: i64) -> Result<Vec<sp::Track>, SpotifyError> {
        let response = self.request(
            "GET",
            &sp::api_url("/me/player/queue", &[]),
            None,
            None,
            now,
        )?;
        sp::parse_queue(&response.body)
    }

    fn play_uris(&self, uris: &[String], now: i64) -> Result<(), SpotifyError> {
        if uris.is_empty() {
            return Err(SpotifyError::Invalid("no track to play".into()));
        }
        let body = serde_json::json!({ "uris": uris }).to_string();
        self.play_anywhere(Some(&body), now)
    }
}

fn parse_volume(value: Option<&str>) -> Result<u32, SpotifyError> {
    value
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|percent| *percent <= 100)
        .ok_or_else(|| SpotifyError::Invalid("volume must be a whole number from 0 to 100".into()))
}

/// Search Spotify playlists for the panel's search field.
pub fn search_playlists(
    query: &str,
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Vec<sp::Playlist>, SpotifyError> {
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    service.search_playlists(query, SEARCH_LIMIT, now)
}

/// The playlist URI the current playback runs from, if any.
pub fn current_playlist_uri(
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Option<String>, SpotifyError> {
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    Ok(service
        .playback(now)?
        .and_then(|playback| playback.context_uri))
}

/// Load the tracks of a playlist without starting playback.
pub fn load_playlist(
    playlist_uri: &str,
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Vec<sp::Track>, SpotifyError> {
    let id = sp::playlist_id(playlist_uri)
        .ok_or_else(|| SpotifyError::Invalid("expected a Spotify playlist URI".into()))?;
    let token = load_token(token_path).ok_or(SpotifyError::NotConnected)?;
    if !token.has_scope(sp::PLAYLIST_SCOPE) {
        return Err(SpotifyError::Unauthorized);
    }
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    service.playlist_items(id, 100, now)
}

/// The current playback queue's tracks (currently playing first).
pub fn queue_tracks(
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Vec<sp::Track>, SpotifyError> {
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    service.queue(now)
}

/// Fetch the first 100 tracks of a playlist and start playing them in that
/// order on the preferred device (this computer's Spotify when available).
pub fn open_playlist(
    playlist_uri: &str,
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<(Vec<sp::Track>, Option<MusicState>), SpotifyError> {
    let id = sp::playlist_id(playlist_uri)
        .ok_or_else(|| SpotifyError::Invalid("expected a Spotify playlist URI".into()))?;
    let token = load_token(token_path).ok_or(SpotifyError::NotConnected)?;
    if !token.has_scope(sp::PLAYLIST_SCOPE) {
        delete_token(token_path);
        return Err(SpotifyError::Unauthorized);
    }
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    let tracks = match service.playlist_items(id, 100, now) {
        Ok(tracks) => tracks,
        Err(SpotifyError::NotFound(_)) => {
            // Spotify-owned editorial playlists answer 404 on /items; play
            // the context as before so music still starts, without a list.
            let body = serde_json::json!({ "context_uri": playlist_uri }).to_string();
            service.play_anywhere(Some(&body), now)?;
            return Ok((Vec::new(), service.status(now)?));
        }
        Err(error) => return Err(error),
    };
    if tracks.is_empty() {
        return Err(SpotifyError::Invalid(
            "the playlist has no playable tracks".into(),
        ));
    }
    let uris: Vec<String> = tracks.iter().map(|track| track.uri.clone()).collect();
    service.play_uris(&uris, now)?;
    let state = service.status(now)?;
    Ok((tracks, state))
}

/// Play `tracks` from `start` in this order, the order the panel's playlist
/// list shows.
pub fn play_tracks(
    tracks: &[sp::Track],
    start: usize,
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Option<MusicState>, SpotifyError> {
    let uris: Vec<String> = tracks
        .iter()
        .skip(start)
        .take(100)
        .map(|track| track.uri.clone())
        .collect();
    if uris.is_empty() {
        return Err(SpotifyError::Invalid("no track to play".into()));
    }
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    service.play_uris(&uris, now)?;
    let state = service.status(now)?;
    Ok(state)
}

/// Run one Music action against Spotify, answering like `gentle-stream ctl`:
/// `Ok(None)` when nothing is playing. Status answers are cached for a
/// second to stay within quota; control actions always ask fresh.
pub fn run_action(
    action: &str,
    value: Option<&str>,
    transport: &dyn Transport,
    token_path: &Path,
    now: i64,
) -> Result<Option<MusicState>, SpotifyError> {
    let service = Service {
        client_id: &client_id(),
        token_path,
        transport,
    };
    if action == "status" {
        if let Some(cached) = cached_status(token_path) {
            return Ok(cached);
        }
        let state = service.status(now)?;
        store_status(token_path, state.clone());
        return Ok(state);
    }
    let outcome: Result<(), SpotifyError> = match action {
        "start" | "play" => service.start(now),
        "pause" | "stop" => service.pause(now),
        "next" => service.next(now),
        "toggle" => service.toggle(now),
        "volume" => parse_volume(value).and_then(|percent| service.volume(percent, now)),
        other => Err(SpotifyError::Invalid(format!(
            "unknown Spotify action: {other}"
        ))),
    };
    outcome?;
    let state = service.status(now)?;
    store_status(token_path, state.clone());
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Clone)]
    struct Sent {
        method: String,
        url: String,
        bearer: Option<String>,
        content_type: Option<String>,
        body: Option<String>,
    }

    struct Fake {
        sent: Mutex<Vec<Sent>>,
        replies: Mutex<std::collections::VecDeque<HttpResponse>>,
    }

    impl Fake {
        fn new(replies: Vec<HttpResponse>) -> Self {
            Self {
                sent: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
            }
        }

        fn calls(&self) -> Vec<Sent> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Transport for Fake {
        fn send(&self, request: &Request<'_>) -> Result<HttpResponse, String> {
            self.sent.lock().unwrap().push(Sent {
                method: request.method.into(),
                url: request.url.into(),
                bearer: request.bearer.map(str::to_string),
                content_type: request.content_type.map(str::to_string),
                body: request.body.map(str::to_string),
            });
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| "fake transport ran out of replies".to_string())
        }
    }

    fn reply(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            retry_after: None,
            body: body.into(),
        }
    }

    fn token(expires_at: i64) -> Token {
        Token {
            access_token: "token".into(),
            refresh_token: "refresh".into(),
            expires_at,
            scope: sp::SCOPES.into(),
        }
    }

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(name: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gentle-spotify-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("token.json")
    }

    const PLAYING: &str = r#"{"is_playing":true,"device":{"id":"d","name":"PC","volume_percent":80},"item":{"type":"track","name":"Song","uri":"spotify:track:t","artists":[{"name":"Artist"}]}}"#;

    #[test]
    fn pkce_matches_the_rfc_vector_and_is_random() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (verifier, challenge) = pkce_pair().unwrap();
        assert!((43..=128).contains(&verifier.len()));
        assert_eq!(code_challenge(&verifier), challenge);
        assert_ne!(pkce_pair().unwrap().0, verifier);
    }

    #[test]
    fn token_file_round_trips_and_is_owner_only_on_unix() {
        let path = temp_path("token-file");
        let saved = token(4600);
        save_token(&path, &saved).unwrap();
        assert_eq!(load_token(&path), Some(saved));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        delete_token(&path);
        assert!(load_token(&path).is_none());
    }

    #[test]
    fn status_refreshes_an_expired_token_before_calling_the_api() {
        let path = temp_path("refresh-expired");
        save_token(&path, &token(0)).unwrap();
        let fake = Fake::new(vec![
            reply(200, r#"{"access_token":"fresh","expires_in":3600}"#),
            reply(200, PLAYING),
        ]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        let state = service.status(2000).unwrap().unwrap();
        assert_eq!(state.name, "Song");
        assert_eq!(state.genre, "Artist");
        assert!(state.playing);
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].method, "POST");
        assert_eq!(calls[0].url, sp::TOKEN_URL);
        assert!(
            calls[0]
                .body
                .as_deref()
                .unwrap()
                .contains("grant_type=refresh_token")
        );
        assert_eq!(calls[1].method, "GET");
        assert_eq!(calls[1].url, sp::api_url("/me/player", &[]));
        assert_eq!(calls[1].bearer.as_deref(), Some("fresh"));
        let saved = load_token(&path).unwrap();
        assert_eq!(saved.access_token, "fresh");
        assert_eq!(saved.refresh_token, "refresh");
        assert_eq!(saved.expires_at, 5600);
    }

    #[test]
    fn a_401_refreshes_once_and_a_failed_refresh_deletes_the_token() {
        let path = temp_path("401-retry");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![
            reply(401, r#"{"error":{"status":401,"message":"expired"}}"#),
            reply(200, r#"{"access_token":"fresh","expires_in":3600}"#),
            reply(200, PLAYING),
        ]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        assert!(service.status(100).unwrap().is_some());
        let calls = fake.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1].url, sp::TOKEN_URL);
        assert_eq!(calls[2].bearer.as_deref(), Some("fresh"));

        let path2 = temp_path("401-fail");
        save_token(&path2, &token(0)).unwrap();
        let fake2 = Fake::new(vec![reply(
            400,
            r#"{"error":"invalid_grant","error_description":"Refresh token revoked"}"#,
        )]);
        let service2 = Service {
            client_id: "cid",
            token_path: &path2,
            transport: &fake2,
        };
        assert_eq!(service2.status(100), Err(SpotifyError::Unauthorized));
        assert!(load_token(&path2).is_none());
    }

    #[test]
    fn status_maps_204_to_none_and_403_to_forbidden() {
        let path = temp_path("status-codes");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![
            reply(204, ""),
            reply(
                403,
                r#"{"error":{"status":403,"message":"Player command failed: Premium required","reason":"PREMIUM_REQUIRED"}}"#,
            ),
        ]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        assert_eq!(service.status(10), Ok(None));
        assert_eq!(service.status(10), Err(SpotifyError::Forbidden));
    }

    #[test]
    fn retries_a_429_with_retry_after_but_never_quota_exceeded() {
        let path = temp_path("429");
        save_token(&path, &token(99999)).unwrap();
        let mut rate_limited = reply(
            429,
            r#"{"error":{"status":429,"message":"API rate limit exceeded"}}"#,
        );
        rate_limited.retry_after = Some(0);
        let fake = Fake::new(vec![rate_limited, reply(200, PLAYING)]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        assert!(service.status(10).unwrap().is_some());
        assert_eq!(fake.calls().len(), 2);

        let path2 = temp_path("429-quota");
        save_token(&path2, &token(99999)).unwrap();
        let mut quota = reply(
            429,
            r#"{"error":{"status":429,"message":"API rate limit exceeded","reason":"QUOTA_EXCEEDED"}}"#,
        );
        quota.retry_after = Some(0);
        let fake2 = Fake::new(vec![quota]);
        let service2 = Service {
            client_id: "cid",
            token_path: &path2,
            transport: &fake2,
        };
        assert_eq!(
            service2.status(10),
            Err(SpotifyError::RateLimited {
                quota: true,
                retry_after: Some(0)
            })
        );
        assert_eq!(fake2.calls().len(), 1);
    }

    #[test]
    fn control_actions_use_the_personal_endpoints() {
        let path = temp_path("actions");
        save_token(&path, &token(99999)).unwrap();

        let fake = Fake::new(vec![reply(204, "")]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        service.pause(10).unwrap();
        let calls = fake.calls();
        assert_eq!(calls[0].method, "PUT");
        assert_eq!(calls[0].url, sp::api_url("/me/player/pause", &[]));

        let fake = Fake::new(vec![reply(204, "")]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        service.next(10).unwrap();
        let calls = fake.calls();
        assert_eq!(calls[0].method, "POST");
        assert_eq!(calls[0].url, sp::api_url("/me/player/next", &[]));

        let fake = Fake::new(vec![reply(204, "")]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        service.volume(55, 10).unwrap();
        assert_eq!(
            fake.calls()[0].url,
            "https://api.spotify.com/v1/me/player/volume?volume_percent=55"
        );
        assert_eq!(
            service.volume(101, 10),
            Err(SpotifyError::Invalid("volume must be 0 to 100".into()))
        );

        // Play picks a device first and targets its id.
        let fake = Fake::new(vec![
            reply(
                200,
                r#"{"devices":[{"id":"dev1","name":"PC","is_active":true,"is_restricted":false}]}"#,
            ),
            reply(204, ""),
        ]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        service.start(10).unwrap();
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].url, sp::api_url("/me/player/devices", &[]));
        assert_eq!(
            calls[1].url,
            "https://api.spotify.com/v1/me/player/play?device_id=dev1"
        );

        // Toggle reads playback first, then pauses when it is playing.
        let fake = Fake::new(vec![reply(200, PLAYING), reply(204, "")]);
        let service = Service {
            client_id: "cid",
            token_path: &path,
            transport: &fake,
        };
        service.toggle(10).unwrap();
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].url, sp::api_url("/me/player", &[]));
        assert_eq!(calls[1].url, sp::api_url("/me/player/pause", &[]));
    }

    #[test]
    fn search_lists_playlists() {
        let path = temp_path("playlists-search");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![reply(
            200,
            r#"{"playlists":{"items":[{"name":"Lofi Beats","uri":"spotify:playlist:p1","owner":{"display_name":"Andrez"}},{"name":"Rain","uri":"spotify:playlist:p2"}]}}"#,
        )]);
        let playlists = search_playlists("lofi rain", &fake, &path, 500).unwrap();
        assert_eq!(playlists.len(), 2);
        assert_eq!(playlists[0].name, "Lofi Beats");
        assert_eq!(playlists[0].owner, "Andrez");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].url,
            "https://api.spotify.com/v1/search?q=lofi+rain&type=playlist&limit=8"
        );
    }

    #[test]
    fn open_playlist_loads_its_tracks_and_plays_them_in_order() {
        let path = temp_path("playlist-open");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![
            reply(
                200,
                r#"{"items":[{"is_local":false,"item":{"name":"Song A","uri":"spotify:track:a","artists":[{"name":"X"}]}},{"is_local":false,"item":{"name":"Song B","uri":"spotify:track:b","artists":[{"name":"Y"}]}}]}"#,
            ),
            reply(
                200,
                r#"{"devices":[{"id":"dev1","name":"PC","is_active":true,"is_restricted":false}]}"#,
            ),
            reply(204, ""),
            reply(200, PLAYING),
        ]);
        let (tracks, state) = open_playlist("spotify:playlist:p1", &fake, &path, 500).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].name, "Song A");
        assert_eq!(state.unwrap().name, "Song");
        let calls = fake.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls[0].url,
            "https://api.spotify.com/v1/playlists/p1/items?limit=100"
        );
        assert_eq!(calls[1].url, sp::api_url("/me/player/devices", &[]));
        assert_eq!(
            calls[2].url,
            "https://api.spotify.com/v1/me/player/play?device_id=dev1"
        );
        assert_eq!(calls[2].content_type.as_deref(), Some("application/json"));
        assert_eq!(
            calls[2].body.as_deref(),
            Some(r#"{"uris":["spotify:track:a","spotify:track:b"]}"#)
        );
    }

    #[test]
    fn open_playlist_falls_back_to_context_when_items_are_not_listed() {
        let path = temp_path("playlist-editorial");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![
            reply(
                404,
                r#"{"error":{"status":404,"message":"Playlist not found"}}"#,
            ),
            reply(
                200,
                r#"{"devices":[{"id":"dev1","name":"PC","is_active":true,"is_restricted":false}]}"#,
            ),
            reply(204, ""),
            reply(200, PLAYING),
        ]);
        let (tracks, state) = open_playlist("spotify:playlist:p1", &fake, &path, 500).unwrap();
        assert!(tracks.is_empty());
        assert!(state.is_some());
        let calls = fake.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls[2].body.as_deref(),
            Some(r#"{"context_uri":"spotify:playlist:p1"}"#)
        );
    }

    #[test]
    fn play_tracks_plays_the_reordered_suffix() {
        let path = temp_path("tracks-order");
        save_token(&path, &token(99999)).unwrap();
        let tracks = vec![
            sp::Track {
                name: "A".into(),
                artists: String::new(),
                uri: "spotify:track:a".into(),
            },
            sp::Track {
                name: "B".into(),
                artists: String::new(),
                uri: "spotify:track:b".into(),
            },
            sp::Track {
                name: "C".into(),
                artists: String::new(),
                uri: "spotify:track:c".into(),
            },
        ];
        let fake = Fake::new(vec![
            reply(
                200,
                r#"{"devices":[{"id":"dev1","name":"PC","is_active":true,"is_restricted":false}]}"#,
            ),
            reply(204, ""),
            reply(200, PLAYING),
        ]);
        let state = play_tracks(&tracks, 1, &fake, &path, 500).unwrap();
        assert!(state.is_some());
        assert_eq!(
            fake.calls()[1].body.as_deref(),
            Some(r#"{"uris":["spotify:track:b","spotify:track:c"]}"#)
        );
    }

    #[test]
    fn open_playlist_requires_the_playlist_scope_and_clears_the_token() {
        let path = temp_path("playlist-scope");
        let mut old = token(99999);
        old.scope = "user-read-playback-state".into();
        save_token(&path, &old).unwrap();
        let fake = Fake::new(vec![]);
        assert_eq!(
            open_playlist("spotify:playlist:p1", &fake, &path, 500).unwrap_err(),
            SpotifyError::Unauthorized
        );
        assert!(load_token(&path).is_none());
    }

    #[test]
    fn status_is_cached_for_repeated_polls() {
        let path = temp_path("cache");
        save_token(&path, &token(99999)).unwrap();
        let fake = Fake::new(vec![reply(200, PLAYING)]);
        let first = run_action("status", None, &fake, &path, 10).unwrap();
        let second = run_action("status", None, &fake, &path, 10).unwrap();
        assert_eq!(first, second);
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn login_wait_stops_when_cancelled_and_releases_the_port() {
        let path = temp_path("login-cancel");
        let (_, login) = start_login_on("cid", sp::REDIRECT_URI, "127.0.0.1:0").unwrap();
        let addr = login.listener.local_addr().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_for_wait = cancel.clone();
        let fake = Fake::new(vec![]);
        let result = std::thread::scope(|scope| {
            let handle =
                scope.spawn(move || login.wait_until(&fake, &path, 0, Some(cancel_for_wait)));
            std::thread::sleep(Duration::from_millis(120));
            cancel.store(true, Ordering::Relaxed);
            handle.join().unwrap()
        });
        assert!(matches!(result, Err(SpotifyError::Invalid(_))));
        TcpListener::bind(addr).expect("the listener is released after cancelling");
    }

    #[test]
    fn login_waits_for_the_loopback_callback_and_saves_the_token() {
        let path = temp_path("login");
        let fake = Fake::new(vec![reply(
            200,
            r#"{"access_token":"a","refresh_token":"r","expires_in":3600,"scope":"s"}"#,
        )]);
        let (url, login) = start_login_on("cid", sp::REDIRECT_URI, "127.0.0.1:0").unwrap();
        assert!(url.starts_with(sp::AUTH_URL));
        let state = login.state.clone();
        let addr = login.listener.local_addr().unwrap();
        let token = std::thread::scope(|scope| {
            let path_for_thread = path.clone();
            let transport = &fake;
            let handle =
                scope.spawn(move || login.wait_until(transport, &path_for_thread, 1000, None));
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request = format!(
                "GET /callback?code=the-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            assert!(answer.contains("200 OK"), "answer was {answer:?}");
            handle.join().unwrap().unwrap()
        });
        assert_eq!(token.access_token, "a");
        assert_eq!(token.refresh_token, "r");
        assert_eq!(token.expires_at, 4600);
        assert_eq!(load_token(&path), Some(token));
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, sp::TOKEN_URL);
        assert!(
            calls[0]
                .body
                .as_deref()
                .unwrap()
                .contains("grant_type=authorization_code")
        );
    }
}
