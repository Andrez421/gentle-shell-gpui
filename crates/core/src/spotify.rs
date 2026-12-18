//! Spotify (Personal app) support for the Music panel: the pure pieces.
//!
//! The app drives Spotify's Web API with Authorization Code + PKCE. Only the
//! endpoints in the Personal schema are used (`/me/player`, `/me/player/play`,
//! `/me/player/pause`, `/me/player/next`, `/me/player/volume`, `/search`,
//! `/me/player/devices`, and `PUT /me/player` for transfer). This module holds
//! the parsing and rules, so the HTTP and UI layers stay thin and testable.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::music::MusicState;

/// The app settings key holding the chosen Music provider.
pub const SETTINGS_KEY: &str = "musicProvider";
/// Loopback redirect URI registered on the Spotify app.
pub const REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";
/// The loopback port the redirect URI names.
pub const LOOPBACK_PORT: u16 = 8888;
/// The loopback path the redirect URI names.
pub const CALLBACK_PATH: &str = "/callback";
pub const AUTH_URL: &str = "https://accounts.spotify.com/authorize";
pub const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
pub const API_BASE: &str = "https://api.spotify.com/v1";
/// The scopes the app needs: playback state, playback control and reading
/// the items of a playlist for the ordered song list.
pub const SCOPES: &str =
    "user-read-playback-state user-modify-playback-state playlist-read-private";
/// The scope `GET /playlists/{id}/items` needs.
pub const PLAYLIST_SCOPE: &str = "playlist-read-private";

/// Which player the Music panel talks to; saved in `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    #[default]
    Gentle,
    Spotify,
    Youtube,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Gentle, Provider::Spotify, Provider::Youtube];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Gentle => "gentle",
            Provider::Spotify => "spotify",
            Provider::Youtube => "youtube",
        }
    }

    /// Read the saved choice; anything else is the existing player.
    pub fn from_settings(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str) {
            Some("spotify") => Provider::Spotify,
            Some("youtube") => Provider::Youtube,
            _ => Provider::Gentle,
        }
    }

    pub fn to_settings(self) -> Value {
        Value::String(self.id().into())
    }
}

/// A saved Spotify OAuth token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds after which the access token must be refreshed.
    pub expires_at: i64,
    #[serde(default)]
    pub scope: String,
}

impl Token {
    /// Refresh this long before the token actually expires.
    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at <= now + 60
    }

    /// Whether this token was granted `scope`.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scope
            .split_whitespace()
            .any(|granted| granted == scope)
    }

    /// Parse a token endpoint answer. A refresh answer may omit
    /// `refresh_token`; then `previous_refresh` keeps the old one.
    pub fn from_token_response(
        body: &str,
        now: i64,
        previous_refresh: Option<&str>,
    ) -> Result<Self, SpotifyError> {
        let value: Value = serde_json::from_str(body)
            .map_err(|error| SpotifyError::Invalid(format!("invalid token response: {error}")))?;
        let access_token = value["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| SpotifyError::Invalid("token response has no access_token".into()))?
            .to_string();
        let expires_in = value["expires_in"]
            .as_i64()
            .filter(|seconds| *seconds > 0)
            .ok_or_else(|| SpotifyError::Invalid("token response has no expires_in".into()))?;
        let refresh_token = value["refresh_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .or_else(|| previous_refresh.map(str::to_string))
            .ok_or_else(|| SpotifyError::Invalid("token response has no refresh_token".into()))?;
        Ok(Self {
            access_token,
            refresh_token,
            expires_at: now.saturating_add(expires_in),
            scope: value["scope"].as_str().unwrap_or_default().to_string(),
        })
    }
}

/// Seconds since the Unix epoch, the clock token expiry compares against.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

/// What `GET /me/player` reports: the track as a [`MusicState`] plus the
/// device and track the controls need.
#[derive(Clone, Debug, PartialEq)]
pub struct Playback {
    pub music: MusicState,
    pub device_id: Option<String>,
    pub device_name: String,
    pub restricted: bool,
    pub track_uri: Option<String>,
    /// The playlist URI when playback runs from a playlist context.
    pub context_uri: Option<String>,
}

/// One Spotify Connect device from `GET /me/player/devices`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_active: bool,
    pub is_restricted: bool,
}

/// A playlist found by `GET /search?type=playlist`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub name: String,
    pub uri: String,
    pub owner: String,
}

/// The open.spotify.com URL for a `spotify:<type>:<id>` URI.
pub fn spotify_web_url(uri: &str) -> String {
    match uri.strip_prefix("spotify:") {
        Some(path) => format!("https://open.spotify.com/{}", path.replace(':', "/")),
        None => uri.to_string(),
    }
}

/// One track of a playlist, for the ordered playback list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub name: String,
    pub artists: String,
    pub uri: String,
}

/// Why a Spotify request failed, classified from the HTTP answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpotifyError {
    /// No token saved: the user must connect Spotify.
    NotConnected,
    /// 401 or a failed refresh: connect Spotify again.
    Unauthorized,
    /// 403: allowlist, app owner Premium, missing scope, or user not Premium.
    Forbidden,
    /// 404 with NO_ACTIVE_DEVICE: no device to play on.
    NoActiveDevice,
    BadRequest(String),
    NotFound(String),
    /// 429. `quota` is `QUOTA_EXCEEDED` (stop calling, do not retry).
    RateLimited {
        quota: bool,
        retry_after: Option<u64>,
    },
    Server(u16),
    /// The mood search found no playlist.
    EmptySearch,
    Invalid(String),
    Network(String),
    Other(u16, String),
}

/// Build a full Web API URL from a path and query pairs, form-encoding the
/// values (the mood search query can hold spaces and any language).
pub fn api_url(path: &str, query: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in query {
        serializer.append_pair(key, value);
    }
    let encoded = serializer.finish();
    if encoded.is_empty() {
        format!("{API_BASE}{path}")
    } else {
        format!("{API_BASE}{path}?{encoded}")
    }
}

/// Parse a successful `GET /me/player` body. `Ok(None)` when the answer
/// carries no item (no playback to show).
pub fn parse_playback(json: &str) -> Result<Option<Playback>, SpotifyError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SpotifyError::Invalid(format!("invalid playback response: {error}")))?;
    let Some(item) = value.get("item").filter(|item| item.is_object()) else {
        return Ok(None);
    };
    let name = item["name"].as_str().unwrap_or_default().to_string();
    let artists = item["artists"]
        .as_array()
        .map(|artists| {
            artists
                .iter()
                .filter_map(|artist| artist["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let track_uri = item["uri"]
        .as_str()
        .filter(|uri| !uri.is_empty())
        .map(str::to_string);
    let device = value.get("device").filter(|device| device.is_object());
    let device_id = device
        .and_then(|device| device["id"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let device_name = device
        .and_then(|device| device["name"].as_str())
        .unwrap_or_default()
        .to_string();
    let restricted = device
        .and_then(|device| device["is_restricted"].as_bool())
        .unwrap_or(false);
    let volume = device
        .and_then(|device| device["volume_percent"].as_f64())
        .map(|percent| (percent / 100.).clamp(0., 1.) as f32)
        .unwrap_or(0.);
    let playing = value["is_playing"].as_bool().unwrap_or(false);
    let context_uri = value["context"]["uri"]
        .as_str()
        .filter(|uri| uri.starts_with("spotify:playlist:"))
        .map(str::to_string);
    let link = track_uri
        .as_deref()
        .map(spotify_web_url)
        .unwrap_or_default();
    Ok(Some(Playback {
        music: MusicState {
            playing,
            volume,
            name,
            genre: artists,
            link,
            ..MusicState::default()
        },
        device_id,
        device_name,
        restricted,
        track_uri,
        context_uri,
    }))
}

/// Parse `GET /me/player/devices`.
pub fn parse_devices(json: &str) -> Result<Vec<Device>, SpotifyError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SpotifyError::Invalid(format!("invalid device response: {error}")))?;
    let Some(devices) = value.get("devices").and_then(Value::as_array) else {
        return Err(SpotifyError::Invalid(
            "device response has no devices".into(),
        ));
    };
    Ok(devices
        .iter()
        .filter_map(|device| {
            let id = device["id"].as_str().filter(|id| !id.is_empty())?;
            Some(Device {
                id: id.to_string(),
                name: device["name"].as_str().unwrap_or_default().to_string(),
                is_active: device["is_active"].as_bool().unwrap_or(false),
                is_restricted: device["is_restricted"].as_bool().unwrap_or(false),
            })
        })
        .collect())
}

/// Pick the device a play command should target: a device whose name matches
/// `preferred` (this computer's Spotify, so audio plays locally), else the
/// active unrestricted one, else the first unrestricted one, else none.
pub fn pick_device_for<'a>(devices: &'a [Device], preferred: Option<&str>) -> Option<&'a Device> {
    if let Some(preferred) = preferred.map(str::trim).filter(|name| !name.is_empty()) {
        let needle = normalize_device_name(preferred);
        if needle.len() >= 3
            && let Some(device) = devices.iter().find(|device| {
                if device.is_restricted {
                    return false;
                }
                let name = normalize_device_name(&device.name);
                name.len() >= 3 && (name.contains(&needle) || needle.contains(&name))
            })
        {
            return Some(device);
        }
    }
    let not_web = |device: &Device| !device.name.to_lowercase().contains("web player");
    devices
        .iter()
        .find(|device| device.is_active && !device.is_restricted && not_web(device))
        .or_else(|| {
            devices
                .iter()
                .find(|device| !device.is_restricted && not_web(device))
        })
        .or_else(|| {
            devices
                .iter()
                .find(|device| device.is_active && !device.is_restricted)
        })
        .or_else(|| devices.iter().find(|device| !device.is_restricted))
}

/// Device names compare without spaces, hyphens or case so `MacBook Pro`,
/// `MacBook-Pro.local` and `macbook-pro.local` are the same machine.
fn normalize_device_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// [`pick_device_for`] without a preferred local name.
pub fn pick_device(devices: &[Device]) -> Option<&Device> {
    pick_device_for(devices, None)
}

/// The playlist id inside a `spotify:playlist:<id>` URI.
pub fn playlist_id(uri: &str) -> Option<&str> {
    uri.strip_prefix("spotify:playlist:")
        .filter(|id| !id.is_empty())
}

/// Parse the tracks of a playlist from `GET /playlists/{id}/items`: entries
/// carry the track under `item` (or the deprecated `track`), skipping local
/// files and entries without a name or URI.
pub fn parse_playlist_items(json: &str) -> Result<Vec<Track>, SpotifyError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SpotifyError::Invalid(format!("invalid playlist response: {error}")))?;
    let items = value["items"].as_array();
    Ok(items
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            if entry["is_local"].as_bool().unwrap_or(false) {
                return None;
            }
            let track = [&entry["item"], &entry["track"]]
                .into_iter()
                .find(|track| track.is_object())?;
            let name = track["name"].as_str().filter(|name| !name.is_empty())?;
            let uri = track["uri"].as_str().filter(|uri| !uri.is_empty())?;
            let artists = track["artists"]
                .as_array()
                .map(|artists| {
                    artists
                        .iter()
                        .filter_map(|artist| artist["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            Some(Track {
                name: name.to_string(),
                artists,
                uri: uri.to_string(),
            })
        })
        .collect())
}

/// Parse `GET /me/player/queue`: the currently playing track (when there
/// is one) followed by the upcoming tracks.
pub fn parse_queue(json: &str) -> Result<Vec<Track>, SpotifyError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SpotifyError::Invalid(format!("invalid queue response: {error}")))?;
    let mut tracks = Vec::new();
    let queue = value["queue"].as_array();
    for entry in std::iter::once(&value["currently_playing"]).chain(queue.into_iter().flatten()) {
        let Some(name) = entry["name"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let Some(uri) = entry["uri"]
            .as_str()
            .filter(|uri| uri.starts_with("spotify:"))
        else {
            continue;
        };
        let artists = entry["artists"]
            .as_array()
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(|artist| artist["name"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        tracks.push(Track {
            name: name.to_string(),
            artists,
            uri: uri.to_string(),
        });
    }
    Ok(tracks)
}

/// Parse every playlist a search returns that has a URI, in API order.
pub fn parse_search_playlists(json: &str) -> Result<Vec<Playlist>, SpotifyError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SpotifyError::Invalid(format!("invalid search response: {error}")))?;
    let items = value["playlists"]["items"].as_array();
    Ok(items
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let uri = item["uri"].as_str().filter(|uri| !uri.is_empty())?;
            Some(Playlist {
                name: item["name"].as_str().unwrap_or_default().to_string(),
                uri: uri.to_string(),
                owner: item["owner"]["display_name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect())
}

/// Classify a non-2xx Spotify API answer from its status, error body and
/// optional `Retry-After` seconds.
pub fn classify_error(status: u16, body: &str, retry_after: Option<u64>) -> SpotifyError {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let message = value["error"]["message"].as_str().unwrap_or_default();
    let reason = value["error"]["reason"].as_str();
    match status {
        401 => SpotifyError::Unauthorized,
        403 => SpotifyError::Forbidden,
        404 => {
            if reason == Some("NO_ACTIVE_DEVICE") || message.contains("No active device") {
                SpotifyError::NoActiveDevice
            } else {
                SpotifyError::NotFound(message.to_string())
            }
        }
        429 => SpotifyError::RateLimited {
            quota: reason == Some("QUOTA_EXCEEDED"),
            retry_after,
        },
        400 => SpotifyError::BadRequest(message.to_string()),
        500..=599 => SpotifyError::Server(status),
        _ => SpotifyError::Other(status, message.to_string()),
    }
}

/// The URL the user's browser opens to authorize the app.
pub fn authorize_url(client_id: &str, redirect_uri: &str, challenge: &str, state: &str) -> String {
    let mut url = Url::parse(AUTH_URL).expect("the authorize URL is valid");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", challenge)
        .append_pair("state", state)
        .append_pair("scope", SCOPES);
    url.to_string()
}

/// `application/x-www-form-urlencoded` body for the PKCE code exchange.
pub fn auth_code_form(code: &str, redirect_uri: &str, client_id: &str, verifier: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("client_id", client_id)
        .append_pair("code_verifier", verifier)
        .finish()
}

/// `application/x-www-form-urlencoded` body for refreshing a token.
pub fn refresh_token_form(refresh_token: &str, client_id: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", refresh_token)
        .append_pair("client_id", client_id)
        .finish()
}

/// Pull the authorization `code` out of the loopback callback's request
/// target (`/callback?code=…&state=…`), checking the path, that no `error`
/// was returned and that `state` matches.
pub fn parse_callback(target: &str, expected_state: &str) -> Result<String, SpotifyError> {
    if !target.starts_with('/') {
        return Err(SpotifyError::Invalid(
            "the callback target is not a path".into(),
        ));
    }
    let url = Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|error| SpotifyError::Invalid(format!("invalid callback URL: {error}")))?;
    if url.path() != CALLBACK_PATH {
        return Err(SpotifyError::Invalid(format!(
            "unexpected callback path: {}",
            url.path()
        )));
    }
    let (mut code, mut error, mut description, mut state) = (None, None, None, None);
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "error" => error = Some(value.into_owned()),
            "error_description" => description = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            _ => {}
        }
    }
    if let Some(error) = error {
        let detail = description
            .filter(|detail| !detail.is_empty())
            .map(|detail| format!(" ({detail})"))
            .unwrap_or_default();
        return Err(SpotifyError::Invalid(format!(
            "Spotify authorization was denied: {error}{detail}"
        )));
    }
    if state.as_deref() != Some(expected_state) {
        return Err(SpotifyError::Invalid(
            "callback state does not match".into(),
        ));
    }
    code.filter(|code| !code.is_empty())
        .ok_or_else(|| SpotifyError::Invalid("callback has no code".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pairs(form: &str) -> HashMap<String, String> {
        url::form_urlencoded::parse(form.as_bytes())
            .into_owned()
            .collect()
    }

    #[test]
    fn provider_round_trips_through_settings() {
        assert_eq!(
            Provider::ALL,
            [Provider::Gentle, Provider::Spotify, Provider::Youtube]
        );
        assert_eq!(Provider::from_settings(None), Provider::Gentle);
        assert_eq!(
            Provider::from_settings(Some(&Value::String("spotify".into()))),
            Provider::Spotify
        );
        assert_eq!(
            Provider::from_settings(Some(&Value::String("youtube".into()))),
            Provider::Youtube
        );
        assert_eq!(
            Provider::from_settings(Some(&Value::String("weird".into()))),
            Provider::Gentle
        );
        assert_eq!(
            Provider::Spotify.to_settings(),
            Value::String("spotify".into())
        );
        assert_eq!(
            Provider::Youtube.to_settings(),
            Value::String("youtube".into())
        );
        assert_eq!(
            Provider::Gentle.to_settings(),
            Value::String("gentle".into())
        );
        assert_eq!(SETTINGS_KEY, "musicProvider");
        assert_eq!(REDIRECT_URI, "http://127.0.0.1:8888/callback");
        assert_eq!(
            SCOPES,
            "user-read-playback-state user-modify-playback-state playlist-read-private"
        );
        assert_eq!(PLAYLIST_SCOPE, "playlist-read-private");
    }

    #[test]
    fn token_parses_and_expires_with_margin() {
        let body = r#"{"access_token":"a","refresh_token":"r","expires_in":3600,"scope":"s"}"#;
        let token = Token::from_token_response(body, 1000, None).unwrap();
        assert_eq!(token.access_token, "a");
        assert_eq!(token.refresh_token, "r");
        assert_eq!(token.expires_at, 4600);
        assert_eq!(token.scope, "s");
        assert!(!token.is_expired(1000));
        assert!(!token.is_expired(4539));
        assert!(token.is_expired(4540));

        let refreshed = Token::from_token_response(
            r#"{"access_token":"b","expires_in":120}"#,
            2000,
            Some("r1"),
        )
        .unwrap();
        assert_eq!(refreshed.access_token, "b");
        assert_eq!(refreshed.refresh_token, "r1");
        assert_eq!(refreshed.expires_at, 2120);
        assert_eq!(refreshed.scope, "");
    }

    #[test]
    fn token_response_without_tokens_is_invalid() {
        assert!(matches!(
            Token::from_token_response(r#"{"refresh_token":"r"}"#, 0, None),
            Err(SpotifyError::Invalid(_))
        ));
        assert!(matches!(
            Token::from_token_response("not json", 0, None),
            Err(SpotifyError::Invalid(_))
        ));
    }

    #[test]
    fn parses_a_playing_track_and_its_device() {
        let json = r#"{"device":{"id":"dev1","name":"dev-home-desktop","volume_percent":80,"is_restricted":false},"is_playing":true,"item":{"type":"track","name":"Midnight Rain","uri":"spotify:track:t1","artists":[{"name":"Taylor Swift"},{"name":"X"}]}}"#;
        let playback = parse_playback(json).unwrap().unwrap();
        assert_eq!(playback.music.name, "Midnight Rain");
        assert_eq!(playback.music.genre, "Taylor Swift, X");
        assert!(playback.music.playing);
        assert!((playback.music.volume - 0.8).abs() < 1e-6);
        assert_eq!(playback.music.mood, "");
        assert!(playback.music.spectrum.is_empty());
        assert_eq!(playback.device_id.as_deref(), Some("dev1"));
        assert_eq!(playback.device_name, "dev-home-desktop");
        assert!(!playback.restricted);
        assert_eq!(playback.track_uri.as_deref(), Some("spotify:track:t1"));
        assert_eq!(playback.music.link, "https://open.spotify.com/track/t1");
        assert_eq!(playback.context_uri, None);

        let with_context = r#"{"is_playing":true,"context":{"type":"playlist","uri":"spotify:playlist:p9"},"item":{"type":"track","name":"Song","uri":"spotify:track:t","artists":[]}}"#;
        assert_eq!(
            parse_playback(with_context)
                .unwrap()
                .unwrap()
                .context_uri
                .as_deref(),
            Some("spotify:playlist:p9")
        );
        let album_context = r#"{"is_playing":true,"context":{"type":"album","uri":"spotify:album:a1"},"item":{"type":"track","name":"Song","uri":"spotify:track:t","artists":[]}}"#;
        assert_eq!(
            parse_playback(album_context).unwrap().unwrap().context_uri,
            None
        );
    }

    #[test]
    fn queue_parses_current_and_upcoming_tracks() {
        let json = r#"{"currently_playing":{"name":"Now","uri":"spotify:track:n","artists":[{"name":"A"}]},"queue":[{"name":"Next","uri":"spotify:track:x","artists":[{"name":"B"},{"name":"C"}]},{"name":"Episode","uri":"spotify:episode:e"}]}"#;
        assert_eq!(
            parse_queue(json).unwrap(),
            vec![
                Track {
                    name: "Now".into(),
                    artists: "A".into(),
                    uri: "spotify:track:n".into(),
                },
                Track {
                    name: "Next".into(),
                    artists: "B, C".into(),
                    uri: "spotify:track:x".into(),
                },
                Track {
                    name: "Episode".into(),
                    artists: String::new(),
                    uri: "spotify:episode:e".into(),
                },
            ]
        );
        assert!(
            parse_queue(r#"{"currently_playing":null,"queue":[]}"#)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            parse_queue("not json"),
            Err(SpotifyError::Invalid(_))
        ));
    }

    #[test]
    fn playback_without_item_is_none_and_bad_json_is_invalid() {
        assert!(
            parse_playback(r#"{"is_playing":false,"item":null}"#)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            parse_playback("not json"),
            Err(SpotifyError::Invalid(_))
        ));
    }

    #[test]
    fn devices_parse_and_pick_prefers_active_unrestricted() {
        let json = r#"{"devices":[{"id":"a","name":"Phone","is_active":false,"is_restricted":false},{"id":"b","name":"PC","is_active":true,"is_restricted":false},{"id":"r","name":"Speaker","is_active":true,"is_restricted":true}]}"#;
        let devices = parse_devices(json).unwrap();
        assert_eq!(devices.len(), 3);
        assert_eq!(pick_device(&devices).map(|d| d.id.as_str()), Some("b"));
        assert_eq!(pick_device(&devices[..1]).map(|d| d.id.as_str()), Some("a"));
        assert!(pick_device(&devices[2..]).is_none());
    }

    #[test]
    fn search_parses_every_playlist_with_uri_and_owner() {
        let json = r#"{"playlists":{"items":[null,{"name":"Lofi Beats","uri":"spotify:playlist:p1","owner":{"display_name":"Andrez"}},{"name":"No URI"},{"name":"Rain","uri":"spotify:playlist:p2"}]}}"#;
        assert_eq!(
            parse_search_playlists(json).unwrap(),
            vec![
                Playlist {
                    name: "Lofi Beats".into(),
                    uri: "spotify:playlist:p1".into(),
                    owner: "Andrez".into(),
                },
                Playlist {
                    name: "Rain".into(),
                    uri: "spotify:playlist:p2".into(),
                    owner: String::new(),
                },
            ]
        );
        assert!(
            parse_search_playlists(r#"{"playlists":{"items":[null]}}"#)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            parse_search_playlists("not json"),
            Err(SpotifyError::Invalid(_))
        ));
    }

    #[test]
    fn preferred_device_matches_normalized_machine_names() {
        let devices = vec![Device {
            id: "mac".into(),
            name: "MacBook Pro".into(),
            is_active: false,
            is_restricted: false,
        }];
        assert_eq!(
            pick_device_for(&devices, Some("MacBook-Pro.local")).map(|d| d.id.as_str()),
            Some("mac")
        );
        assert_eq!(
            pick_device_for(&devices, Some("DESKTOP-MO56NOU")).map(|d| d.id.as_str()),
            Some("mac")
        );
    }

    #[test]
    fn prefers_a_desktop_device_over_a_web_player_without_a_name_match() {
        let devices = vec![
            Device {
                id: "web".into(),
                name: "Web Player (Chrome)".into(),
                is_active: true,
                is_restricted: false,
            },
            Device {
                id: "local".into(),
                name: "Spotify".into(),
                is_active: false,
                is_restricted: false,
            },
        ];
        assert_eq!(
            pick_device_for(&devices, Some("cachyos")).map(|d| d.id.as_str()),
            Some("local")
        );
        assert_eq!(pick_device(&devices).map(|d| d.id.as_str()), Some("local"));
    }

    #[test]
    fn playlist_id_and_items_parse_tracks() {
        assert_eq!(playlist_id("spotify:playlist:p1"), Some("p1"));
        assert_eq!(playlist_id("spotify:album:a"), None);
        assert_eq!(playlist_id("spotify:playlist:"), None);
        let json = r#"{"items":[{"is_local":false,"item":{"name":"Song A","uri":"spotify:track:a","artists":[{"name":"X"},{"name":"Y"}]}},{"is_local":true,"item":{"name":"Local","uri":"spotify:local:x"}},{"track":{"name":"Song B","uri":"spotify:track:b","artists":[]}},{"item":null}]}"#;
        assert_eq!(
            parse_playlist_items(json).unwrap(),
            vec![
                Track {
                    name: "Song A".into(),
                    artists: "X, Y".into(),
                    uri: "spotify:track:a".into(),
                },
                Track {
                    name: "Song B".into(),
                    artists: String::new(),
                    uri: "spotify:track:b".into(),
                },
            ]
        );
        assert!(matches!(
            parse_playlist_items("not json"),
            Err(SpotifyError::Invalid(_))
        ));
    }

    #[test]
    fn token_knows_its_scopes() {
        let mut token = Token {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 4600,
            scope: "user-read-playback-state".into(),
        };
        assert!(!token.has_scope("user-modify-playback-state"));
        assert!(token.has_scope("user-read-playback-state"));
        token.scope = format!("{} {PLAYLIST_SCOPE}", token.scope);
        assert!(token.has_scope(PLAYLIST_SCOPE));
    }

    #[test]
    fn preferred_device_matches_local_name_before_the_active_one() {
        let devices = vec![
            Device {
                id: "web".into(),
                name: "Web Player (Chrome)".into(),
                is_active: true,
                is_restricted: false,
            },
            Device {
                id: "local".into(),
                name: "cachyos-ofcsis-desktop".into(),
                is_active: false,
                is_restricted: false,
            },
        ];
        assert_eq!(
            pick_device_for(&devices, Some("cachyos")).map(|d| d.id.as_str()),
            Some("local")
        );
        assert_eq!(
            pick_device_for(&devices, Some("other")).map(|d| d.id.as_str()),
            Some("local")
        );
    }

    #[test]
    fn classifies_documented_http_errors() {
        assert_eq!(classify_error(401, "", None), SpotifyError::Unauthorized);
        assert_eq!(
            classify_error(
                403,
                r#"{"error":{"status":403,"message":"Forbidden"}}"#,
                None
            ),
            SpotifyError::Forbidden
        );
        assert_eq!(
            classify_error(
                404,
                r#"{"error":{"status":404,"message":"Player command failed: No active device found","reason":"NO_ACTIVE_DEVICE"}}"#,
                None
            ),
            SpotifyError::NoActiveDevice
        );
        assert_eq!(
            classify_error(
                404,
                r#"{"error":{"status":404,"message":"Device not found"}}"#,
                None
            ),
            SpotifyError::NotFound("Device not found".into())
        );
        assert_eq!(
            classify_error(
                429,
                r#"{"error":{"status":429,"message":"API rate limit exceeded","reason":"QUOTA_EXCEEDED"}}"#,
                Some(3)
            ),
            SpotifyError::RateLimited {
                quota: true,
                retry_after: Some(3)
            }
        );
        assert_eq!(
            classify_error(
                429,
                r#"{"error":{"status":429,"message":"API rate limit exceeded"}}"#,
                Some(2)
            ),
            SpotifyError::RateLimited {
                quota: false,
                retry_after: Some(2)
            }
        );
        assert_eq!(
            classify_error(
                400,
                r#"{"error":{"status":400,"message":"Invalid request"}}"#,
                None
            ),
            SpotifyError::BadRequest("Invalid request".into())
        );
        assert_eq!(classify_error(503, "", None), SpotifyError::Server(503));
    }

    #[test]
    fn api_url_form_encodes_query_values() {
        assert_eq!(
            api_url("/me/player", &[]),
            "https://api.spotify.com/v1/me/player"
        );
        assert_eq!(
            api_url(
                "/search",
                &[("q", "lofi rain"), ("type", "playlist"), ("limit", "1")]
            ),
            "https://api.spotify.com/v1/search?q=lofi+rain&type=playlist&limit=1"
        );
        assert_eq!(
            api_url("/me/player/volume", &[("volume_percent", "55")]),
            "https://api.spotify.com/v1/me/player/volume?volume_percent=55"
        );
    }

    #[test]
    fn builds_the_authorize_url_with_pkce() {
        let url = authorize_url("cid", REDIRECT_URI, "chal", "st");
        let parsed = Url::parse(&url).unwrap();
        assert_eq!(parsed.host_str(), Some("accounts.spotify.com"));
        assert_eq!(parsed.path(), "/authorize");
        let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(query.get("client_id").map(String::as_str), Some("cid"));
        assert_eq!(query.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            query.get("redirect_uri").map(String::as_str),
            Some(REDIRECT_URI)
        );
        assert_eq!(
            query.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            query.get("code_challenge").map(String::as_str),
            Some("chal")
        );
        assert_eq!(query.get("state").map(String::as_str), Some("st"));
        assert_eq!(query.get("scope").map(String::as_str), Some(SCOPES));
    }

    #[test]
    fn builds_token_forms() {
        let form = auth_code_form("c o", REDIRECT_URI, "cid", "v");
        let fields = pairs(&form);
        assert_eq!(
            fields.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(fields.get("code").map(String::as_str), Some("c o"));
        assert_eq!(
            fields.get("redirect_uri").map(String::as_str),
            Some(REDIRECT_URI)
        );
        assert_eq!(fields.get("client_id").map(String::as_str), Some("cid"));
        assert_eq!(fields.get("code_verifier").map(String::as_str), Some("v"));

        let form = refresh_token_form("r1", "cid");
        let fields = pairs(&form);
        assert_eq!(
            fields.get("grant_type").map(String::as_str),
            Some("refresh_token")
        );
        assert_eq!(fields.get("refresh_token").map(String::as_str), Some("r1"));
        assert_eq!(fields.get("client_id").map(String::as_str), Some("cid"));
    }

    #[test]
    fn parses_the_loopback_callback() {
        assert_eq!(
            parse_callback("/callback?code=abc&state=s1", "s1"),
            Ok("abc".to_string())
        );
        assert!(matches!(
            parse_callback("/callback?error=access_denied&state=s1", "s1"),
            Err(SpotifyError::Invalid(_))
        ));
        assert!(matches!(
            parse_callback("/callback?code=abc&state=nope", "s1"),
            Err(SpotifyError::Invalid(_))
        ));
        assert!(matches!(
            parse_callback("/callback?state=s1", "s1"),
            Err(SpotifyError::Invalid(_))
        ));
        assert!(matches!(
            parse_callback("/other?code=abc&state=s1", "s1"),
            Err(SpotifyError::Invalid(_))
        ));
    }
}
