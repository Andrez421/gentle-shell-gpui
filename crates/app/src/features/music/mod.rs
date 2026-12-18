//! Music: gentle-stream (the generative player behind Gentle Shell's
//! `/gentle:music`) in the title bar. A ♪ button appears once the player is
//! installed (Configuration → Music); it opens a small player with the piece
//! you hear, play/pause, next, volume and a mood field ("rainy night in a
//! small café") that recomposes the music at the next bar.
//!
//! Every control is one `gentle-stream ctl <action> --json` process
//! ([`client`]): `start` attaches to or starts the player, `status` polls it,
//! `volume` and `mood` steer it, `toggle`/`next`/`stop` control it. Starting
//! and reading a mood are gentle-stream's own job (its `start` may open
//! audio, its `mood` may invoke Gentle Shell's model), so the app never
//! re-implements startup or the model prompt.
//!
//! Cheap when idle: the state is polled every few seconds (to follow a player
//! started elsewhere); the popover polls a little faster while it is open.

mod client;
mod spotify;
mod view;
mod youtube;

pub use view::title_button;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gentle_core::music::MusicState;
use gentle_core::spotify::{Playlist, Provider, SpotifyError, Track};
use gentle_core::ytmusic::{Playlist as YtPlaylist, Track as YtTrack};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::*;

use crate::features::setup::music::{self as setup, MusicStatus};
use crate::shared::language;

/// How often a window in the background checks whether it came back.
const INACTIVE_POLL: Duration = Duration::from_secs(2);
/// A status or control request answers in well under this.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(8);
/// Starting the player, or the model reading a mood, may take a while.
const SLOW_TIMEOUT: Duration = Duration::from_secs(120);
/// After the user moves the volume, the player's reported value is ignored
/// this long so an older poll can't snap the slider back.
const VOLUME_SETTLE: Duration = Duration::from_millis(1500);

/// One ctl request to run off the main thread.
struct Request {
    action: &'static str,
    value: Option<String>,
    shell: Option<PathBuf>,
    timeout: Duration,
}

impl Request {
    fn slow(action: &'static str) -> Self {
        Self {
            action,
            value: None,
            shell: None,
            timeout: SLOW_TIMEOUT,
        }
    }
}

/// A request failure: gentle-stream's own text, or a classified Spotify
/// error translated when shown.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RequestError {
    Text(String),
    Spotify(SpotifyError),
    Youtube(youtube::YtError),
}

impl RequestError {
    fn text(&self, cx: &App) -> String {
        match self {
            RequestError::Text(text) => text.clone(),
            RequestError::Spotify(error) => spotify_error_text(error, cx),
            RequestError::Youtube(error) => youtube_error_text(error, cx),
        }
    }
}

fn spotify_error_text(error: &SpotifyError, cx: &App) -> String {
    match error {
        SpotifyError::NotConnected => language::text(cx, "music.spotify.error.not_connected"),
        SpotifyError::Unauthorized => language::text(cx, "music.spotify.error.unauthorized"),
        SpotifyError::Forbidden => language::text(cx, "music.spotify.error.forbidden"),
        SpotifyError::NoActiveDevice => language::text(cx, "music.spotify.error.no_device"),
        SpotifyError::RateLimited { quota: true, .. } => {
            language::text(cx, "music.spotify.error.quota")
        }
        SpotifyError::RateLimited { quota: false, .. } => {
            language::text(cx, "music.spotify.error.rate_limited")
        }
        SpotifyError::EmptySearch => language::text(cx, "music.spotify.error.empty_search"),
        SpotifyError::Server(_) => language::text(cx, "music.spotify.error.server"),
        SpotifyError::Network(_) => language::text(cx, "music.spotify.error.network"),
        SpotifyError::BadRequest(detail)
        | SpotifyError::NotFound(detail)
        | SpotifyError::Invalid(detail)
        | SpotifyError::Other(_, detail) => {
            let base = language::text(cx, "music.spotify.error.invalid");
            if detail.is_empty() {
                base
            } else {
                format!("{base} {detail}")
            }
        }
    }
}

fn youtube_error_text(error: &youtube::YtError, cx: &App) -> String {
    match error {
        youtube::YtError::NotConnected => language::text(cx, "music.youtube.error.not_connected"),
        youtube::YtError::InvalidHeaders(detail) => {
            let base = language::text(cx, "music.youtube.error.invalid");
            if detail.is_empty() {
                base
            } else {
                format!("{base} ({detail})")
            }
        }
        youtube::YtError::NoBrowserSession(_) => {
            language::text(cx, "music.youtube.browser.login_hint")
        }
        youtube::YtError::Browser(detail) => {
            let base = language::text(cx, "music.youtube.error.browser");
            if detail.is_empty() {
                base
            } else {
                format!("{base} {detail}")
            }
        }
        youtube::YtError::MissingDependency(dep) => format!(
            "{} {dep}",
            language::text(cx, "music.youtube.error.missing")
        ),
        youtube::YtError::Helper(detail) => {
            let base = language::text(cx, "music.youtube.error.helper");
            if detail.is_empty() {
                base
            } else {
                format!("{base} {detail}")
            }
        }
        youtube::YtError::Player(detail) => {
            let base = language::text(cx, "music.youtube.error.player");
            if detail.is_empty() {
                base
            } else {
                format!("{base} {detail}")
            }
        }
        youtube::YtError::Timeout => language::text(cx, "music.youtube.error.timeout"),
    }
}

/// Run one request against the selected provider. `Ok(None)` means nothing
/// is playing (or the player is gone), which callers take as cleanly stopped.
fn run_request(
    provider: Provider,
    action: &str,
    value: Option<&str>,
    shell: Option<&Path>,
    timeout: Duration,
) -> Result<Option<MusicState>, RequestError> {
    match provider {
        Provider::Gentle => {
            let Some(player) = setup::player() else {
                return Ok(None);
            };
            match client::run(&player, action, value, shell, timeout) {
                Ok(state) => Ok(state),
                Err(client::Error::NoPlayer) => Ok(None),
                Err(client::Error::Failed(error)) => Err(RequestError::Text(error)),
            }
        }
        Provider::Spotify => {
            let Some(path) = spotify::token_path() else {
                return Err(RequestError::Spotify(SpotifyError::NotConnected));
            };
            spotify::run_action(
                action,
                value,
                &spotify::Ureq,
                &path,
                gentle_core::spotify::now(),
            )
            .map_err(RequestError::Spotify)
        }
        Provider::Youtube => youtube::action(action, value).map_err(RequestError::Youtube),
    }
}

/// Read the saved Music provider. A fresh install opens on Spotify so the
/// Music button and Connect Spotify are one click away; Gentle Music stays a
/// toggle away for whoever installed gentle-stream.
fn load_provider() -> Provider {
    let saved = crate::shared::data_dir::app().and_then(|dir| {
        crate::shared::themes::read_key(
            &dir.join("settings.json"),
            gentle_core::spotify::SETTINGS_KEY,
        )
    });
    match saved {
        Some(value) => Provider::from_settings(Some(&value)),
        None => Provider::Spotify,
    }
}

fn save_provider(provider: Provider) {
    let Some(dir) = crate::shared::data_dir::app() else {
        return;
    };
    if let Err(error) = crate::shared::themes::write_key(
        &dir.join("settings.json"),
        gentle_core::spotify::SETTINGS_KEY,
        provider.to_settings(),
    ) {
        eprintln!("gentle-shell-gpui: could not save the Music provider: {error}");
    }
}

fn mood_placeholder_key(provider: Provider) -> &'static str {
    match provider {
        Provider::Gentle => "music.mood.placeholder",
        Provider::Spotify => "music.spotify.mood.placeholder",
        Provider::Youtube => "music.youtube.mood.placeholder",
    }
}

/// What the player is busy with.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Starting,
    Composing(String),
    Searching(String),
    OpeningPlaylist(String),
    YoutubeLibrary,
}

/// The title-bar button's look changed (installed, playing, paused).
pub struct MusicChanged;

pub struct Music {
    status: Option<MusicStatus>,
    /// `None`: nothing is playing.
    state: Option<MusicState>,
    job: Option<Job>,
    /// The last mood's result or the last error: text and whether it went well.
    note: Option<(String, bool)>,
    /// The player is open: poll faster.
    watching: bool,
    mood: Entity<InputState>,
    client_id_input: Entity<InputState>,
    volume: Entity<SliderState>,
    /// The user is dragging the volume: the player's value doesn't move it.
    sliding: bool,
    /// A `volume` request is running: drags only update `volume_pending`.
    volume_in_flight: bool,
    /// The latest volume the user chose that no request carries yet.
    volume_pending: Option<u32>,
    /// When the user last moved the volume: answers to polls started before
    /// it carry the old value, so the slider ignores the player for a moment.
    volume_touched: Option<Instant>,
    /// This app started the player, so quitting the app stops it.
    started_here: bool,
    provider: Provider,
    spotify_connected: bool,
    spotify_client_configured: bool,
    spotify_login: bool,
    login_cancel: Option<Arc<AtomicBool>>,
    login_url: Option<String>,
    login_seq: u64,
    job_seq: u64,
    spotify_playlists: Vec<Playlist>,
    spotify_tracks: Vec<Track>,
    youtube_connected: bool,
    youtube_headers_input: Entity<TextareaState>,
    youtube_busy: bool,
    youtube_setup_open: bool,
    youtube_manual: bool,
    youtube_playlists: Vec<YtPlaylist>,
    youtube_tracks: Vec<YtTrack>,
    youtube_playlist_name: String,
    playlist_open: bool,
    spotify_list_auto: bool,
    spotify_list_live: bool,
    spotify_list_refreshing: bool,
    spotify_now_key: String,
    playlist_scroll: ScrollHandle,
    _poll: Task<()>,
    _job: Task<()>,
    _status: Task<()>,
    _login: Task<()>,
    _subscriptions: [Subscription; 4],
}

impl EventEmitter<MusicChanged> for Music {}

impl Music {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let provider = load_provider();
        let spotify_connected = spotify::connected();
        let spotify_client_configured = !spotify::client_id().is_empty();
        let youtube_connected = youtube::connected();
        let placeholder_key = mood_placeholder_key(provider);
        let mood = cx
            .new(|cx| InputState::new(window, cx).placeholder(language::text(cx, placeholder_key)));
        let client_id_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(language::text(cx, "music.spotify.client.placeholder"))
        });
        let youtube_headers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder(language::text(cx, "music.youtube.setup.placeholder"))
        });
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(80.)
        });
        let subscriptions = [
            cx.subscribe_in(&mood, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_mood(window, cx);
                }
            }),
            cx.subscribe_in(
                &client_id_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.save_spotify_client_id(window, cx);
                    }
                },
            ),
            cx.subscribe(&volume, |this, _, event: &SliderEvent, cx| {
                let (value, done) = match event {
                    SliderEvent::Change(value) => (value.start(), false),
                    SliderEvent::Release(value) => (value.start(), true),
                };
                this.sliding = !done;
                let percent = value.round().clamp(0., 100.) as u32;
                this.set_volume(percent, cx);
            }),
            // A language chosen later: the mood field keeps the prompt it was
            // made with until it is given the new one (this view is made once
            // with the workspace).
            cx.observe_global_in::<language::InterfaceLanguage>(window, |this, window, cx| {
                this.refresh_placeholder(window, cx)
            }),
        ];
        let mut this = Self {
            status: None,
            state: None,
            job: None,
            note: None,
            watching: false,
            mood,
            client_id_input,
            volume,
            sliding: false,
            volume_in_flight: false,
            volume_pending: None,
            volume_touched: None,
            started_here: false,
            provider,
            spotify_connected,
            spotify_client_configured,
            spotify_login: false,
            login_cancel: None,
            login_url: None,
            login_seq: 0,
            job_seq: 0,
            spotify_playlists: Vec::new(),
            spotify_tracks: Vec::new(),
            youtube_connected,
            youtube_headers_input,
            youtube_busy: false,
            youtube_setup_open: false,
            youtube_manual: false,
            youtube_playlists: Vec::new(),
            youtube_tracks: Vec::new(),
            youtube_playlist_name: String::new(),
            playlist_open: false,
            spotify_list_auto: false,
            spotify_list_live: false,
            spotify_list_refreshing: false,
            spotify_now_key: String::new(),
            playlist_scroll: ScrollHandle::new(),
            _poll: Task::ready(()),
            _job: Task::ready(()),
            _status: Task::ready(()),
            _login: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this._poll = cx.spawn_in(window, async move |this, cx| {
            loop {
                // Nobody looks at a window in the background: check back
                // without asking the player.
                let Ok((wait, poll)) = this.update_in(cx, |this, window, _| {
                    if window.is_window_active() {
                        this.next_poll()
                    } else {
                        (INACTIVE_POLL, None)
                    }
                }) else {
                    return;
                };
                cx.background_executor().timer(wait).await;
                crate::shared::diagnostics::tick();
                let Some((action, provider)) = poll else {
                    continue;
                };
                let result = cx
                    .background_executor()
                    .spawn(
                        async move { run_request(provider, action, None, None, CONTROL_TIMEOUT) },
                    )
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        this.apply(provider, result, window, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        this.refresh(cx);
        this
    }

    /// A language chosen later: the mood field keeps the prompt it was made
    /// with until it is given the new one.
    fn refresh_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = language::text(cx, mood_placeholder_key(self.provider));
        self.mood.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx)
        });
        cx.notify();
    }

    /// Look for the player again (after Configuration installs or removes it).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self._status = cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async { setup::status() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.spotify_connected = spotify::connected();
                this.spotify_client_configured = !spotify::client_id().is_empty();
                this.youtube_connected = youtube::connected();
                if !status.usable() && this.provider == Provider::Gentle {
                    this.state = None;
                }
                this.status = Some(status);
                cx.emit(MusicChanged);
                cx.notify();
            });
        });
    }

    /// The button shows: gentle-stream is installed here, Spotify is the
    /// selected provider, or this system has no gentle-stream to fall back on.
    pub fn available(&self) -> bool {
        self.status.as_ref().is_some_and(MusicStatus::usable)
            || self.provider == Provider::Spotify
            || self.provider == Provider::Youtube
            || !setup::SUPPORTED
    }

    pub fn playing(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.playing)
    }

    pub fn is_open(&self) -> bool {
        self.watching
    }

    /// The same controlled popover is opened by its trigger or a slash command.
    pub fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.watching == open {
            return;
        }
        self.watching = open;
        crate::features::browser::popover_open("music", open, window, cx);
        if open
            && self.provider == Provider::Youtube
            && self.youtube_connected
            && self.youtube_playlists.is_empty()
            && self.youtube_tracks.is_empty()
            && self.job.is_none()
        {
            self.load_youtube_library(cx);
        }
        cx.emit(MusicChanged);
        cx.notify();
    }

    /// Switch between Gentle Music, Spotify and YouTube Music, saving the
    /// choice and stopping the player being left so they never sound at once.
    pub fn set_provider(
        &mut self,
        provider: Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.provider == provider {
            return;
        }
        let previous = self.provider;
        let was_playing = self.playing();
        self.provider = provider;
        save_provider(provider);
        self.state = None;
        self.note = None;
        self.job = None;
        if let Some(cancel) = self.login_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.spotify_login = false;
        self.login_url = None;
        self.login_seq = self.login_seq.wrapping_add(1);
        self._login = Task::ready(());
        self.job_seq = self.job_seq.wrapping_add(1);
        self.volume_in_flight = false;
        self.volume_pending = None;
        self.sliding = false;
        self.volume_touched = None;
        self.spotify_playlists.clear();
        self.spotify_tracks.clear();
        self.youtube_playlists.clear();
        self.youtube_tracks.clear();
        self.youtube_playlist_name.clear();
        self.youtube_busy = false;
        self.youtube_setup_open = false;
        self.youtube_manual = false;
        self.playlist_open = false;
        self.spotify_list_auto = false;
        self.spotify_list_live = false;
        self.spotify_list_refreshing = false;
        self.spotify_now_key.clear();
        self.spotify_connected = spotify::connected();
        self.spotify_client_configured = !spotify::client_id().is_empty();
        self.youtube_connected = youtube::connected();
        match (previous, provider) {
            (Provider::Gentle, Provider::Spotify | Provider::Youtube) => {
                if (self.started_here || was_playing) && setup::player().is_some() {
                    std::thread::spawn(|| {
                        let _ = run_request(Provider::Gentle, "stop", None, None, CONTROL_TIMEOUT);
                    });
                }
                self.started_here = false;
            }
            (Provider::Spotify, Provider::Gentle | Provider::Youtube)
                if self.spotify_connected && was_playing =>
            {
                std::thread::spawn(|| {
                    let Some(path) = spotify::token_path() else {
                        return;
                    };
                    let _ = spotify::run_action(
                        "pause",
                        None,
                        &spotify::Ureq,
                        &path,
                        gentle_core::spotify::now(),
                    );
                });
            }
            (Provider::Youtube, _) => {
                std::thread::spawn(|| {
                    let _ = youtube::stop();
                });
            }
            _ => {}
        }
        self.refresh_placeholder(window, cx);
        cx.emit(MusicChanged);
        cx.notify();
        self.send_status(cx);
        if provider == Provider::Youtube && self.youtube_connected {
            self.load_youtube_library(cx);
        }
    }

    /// Open Spotify's consent page and wait for the loopback redirect,
    /// saving the token when the user allows the app.
    fn start_spotify_login(&mut self, cx: &mut Context<Self>) {
        if self.spotify_login {
            return;
        }
        let client_id = spotify::client_id();
        if client_id.is_empty() {
            self.note = Some((language::text(cx, "music.spotify.client.missing"), false));
            self.spotify_client_configured = false;
            cx.notify();
            return;
        }
        let (url, login) =
            match spotify::start_login(&client_id, gentle_core::spotify::REDIRECT_URI) {
                Ok(pair) => pair,
                Err(error) => {
                    self.note = Some((
                        format!(
                            "{} {error}",
                            language::text(cx, "music.spotify.error.listen")
                        ),
                        false,
                    ));
                    cx.notify();
                    return;
                }
            };
        cx.open_url(&url);
        self.spotify_login = true;
        self.login_url = Some(url);
        self.note = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.login_cancel = Some(cancel.clone());
        self.login_seq = self.login_seq.wrapping_add(1);
        let seq = self.login_seq;
        cx.notify();
        self._login = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = spotify::token_path() else {
                        return Err(RequestError::Spotify(SpotifyError::NotConnected));
                    };
                    login
                        .wait_until(
                            &spotify::Ureq,
                            &path,
                            gentle_core::spotify::now(),
                            Some(cancel),
                        )
                        .map(|_| ())
                        .map_err(RequestError::Spotify)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.login_seq != seq || this.provider != Provider::Spotify {
                    return;
                }
                this.spotify_login = false;
                this.login_cancel = None;
                this.login_url = None;
                this.spotify_connected = spotify::connected();
                match result {
                    Ok(()) => {
                        this.note = None;
                        this.send_status(cx);
                    }
                    Err(error) => {
                        this.note = Some((error.text(cx), false));
                    }
                }
                cx.emit(MusicChanged);
                cx.notify();
            });
        });
    }

    /// Save the Spotify Client ID pasted into the setup field; the panel then
    /// shows Connect Spotify without restarting the app.
    fn save_spotify_client_id(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.client_id_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        match spotify::save_client_id(&raw) {
            Ok(_) => {
                self.client_id_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.spotify_client_configured = true;
                self.spotify_connected = spotify::connected();
                self.note = Some((language::text(cx, "music.spotify.client.saved"), true));
            }
            Err(_) => {
                self.note = Some((language::text(cx, "music.spotify.client.invalid"), false));
            }
        }
        cx.notify();
    }

    /// Open the Spotify Developer Dashboard to create the user's own app.
    fn open_spotify_dashboard(&mut self, cx: &mut Context<Self>) {
        cx.open_url("https://developer.spotify.com/dashboard");
    }

    /// Open the pending Spotify consent URL again: the browser may have put
    /// the tab on another workspace or behind another window.
    fn reopen_spotify_login(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.login_url.clone() {
            cx.open_url(&url);
        }
    }

    /// Open the current track on open.spotify.com (the attribution link).
    fn open_spotify_link(&mut self, cx: &mut Context<Self>) {
        if self.provider != Provider::Spotify {
            return;
        }
        if let Some(link) = self
            .state
            .as_ref()
            .map(|state| state.link.clone())
            .filter(|link| !link.is_empty())
        {
            cx.open_url(&link);
        }
    }

    /// Validate and save the pasted YouTube Music request headers.
    fn save_youtube_headers(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.youtube_busy {
            return;
        }
        let raw = self.youtube_headers_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.note = Some((language::text(cx, "music.youtube.error.invalid"), false));
            cx.notify();
            return;
        }
        let provider = self.provider;
        self.youtube_busy = true;
        self.note = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { youtube::setup_auth(&raw) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider {
                    this.youtube_busy = false;
                    return;
                }
                this.youtube_busy = false;
                match result {
                    Ok(()) => {
                        this.youtube_headers_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.youtube_connected = true;
                        this.youtube_setup_open = false;
                        this.youtube_manual = false;
                        this.note = None;
                        let _ = youtube::stop();
                        this.state = None;
                        this.load_youtube_library(cx);
                    }
                    Err(error) => {
                        this.youtube_connected = youtube::connected();
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_youtube_music(&mut self, cx: &mut Context<Self>) {
        cx.open_url("https://music.youtube.com");
    }

    fn open_youtube_setup(&mut self, cx: &mut Context<Self>) {
        if self.youtube_connected {
            self.youtube_setup_open = true;
            self.youtube_manual = false;
            self.note = None;
            cx.notify();
        }
    }

    fn cancel_youtube_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.youtube_connected {
            self.youtube_setup_open = false;
            self.youtube_manual = false;
            self.youtube_headers_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.note = None;
            cx.notify();
        }
    }

    fn show_youtube_manual(&mut self, cx: &mut Context<Self>) {
        self.youtube_manual = true;
        self.note = None;
        cx.notify();
    }

    fn close_youtube_manual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.youtube_manual = false;
        self.youtube_headers_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.note = None;
        cx.notify();
    }

    /// Primary YouTube Music connection: read the existing YouTube session
    /// from the browser after the user signs in. If there is no session yet,
    /// opens music.youtube.com so the next click finds it.
    fn connect_youtube_browser(&mut self, cx: &mut Context<Self>) {
        if self.youtube_busy {
            return;
        }
        let provider = self.provider;
        self.youtube_busy = true;
        self.note = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { youtube::setup_auth_from_browser() })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| {
                if this.provider != provider {
                    this.youtube_busy = false;
                    return;
                }
                this.youtube_busy = false;
                match result {
                    Ok(()) => {
                        this.youtube_connected = true;
                        this.youtube_setup_open = false;
                        this.youtube_manual = false;
                        this.note = None;
                        let _ = youtube::stop();
                        this.state = None;
                        this.load_youtube_library(cx);
                    }
                    Err(youtube::YtError::NoBrowserSession(_) | youtube::YtError::Browser(_)) => {
                        cx.open_url("https://music.youtube.com");
                        this.note = Some((
                            language::text(cx, "music.youtube.browser.login_hint"),
                            false,
                        ));
                    }
                    Err(error) => {
                        this.youtube_connected = youtube::connected();
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_youtube_link(&mut self, cx: &mut Context<Self>) {
        if self.provider != Provider::Youtube {
            return;
        }
        if let Some(link) = self
            .state
            .as_ref()
            .map(|state| state.link.clone())
            .filter(|link| !link.is_empty())
        {
            cx.open_url(&link);
        }
    }

    fn load_youtube_library(&mut self, cx: &mut Context<Self>) {
        if self.provider != Provider::Youtube
            || !self.youtube_connected
            || self.job.is_some()
            || self.youtube_busy
        {
            return;
        }
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(Job::YoutubeLibrary);
        self.note = None;
        self.youtube_playlists.clear();
        self.youtube_tracks.clear();
        self.youtube_playlist_name.clear();
        self.playlist_open = false;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { youtube::playlists() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider != Provider::Youtube || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok(playlists) => {
                        this.youtube_playlists = playlists;
                        if this.youtube_playlists.is_empty() {
                            this.note = Some((
                                language::text(cx, "music.youtube.error.no_playlists"),
                                false,
                            ));
                        } else {
                            this.note = None;
                        }
                    }
                    Err(error) => {
                        if matches!(error, youtube::YtError::NotConnected) {
                            this.youtube_connected = false;
                        }
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    fn search_youtube_playlists(&mut self, query: String, cx: &mut Context<Self>) {
        if !self.youtube_connected {
            self.note = Some((
                language::text(cx, "music.youtube.error.connect_first"),
                false,
            ));
            cx.notify();
            return;
        }
        if self.job.is_some() {
            return;
        }
        let provider = self.provider;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.youtube_playlists.clear();
        self.job = Some(Job::Searching(query.clone()));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { youtube::search_playlists(&query) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok(playlists) => {
                        if playlists.is_empty() {
                            this.note = Some((
                                language::text(cx, "music.youtube.error.empty_search"),
                                false,
                            ));
                        } else {
                            this.youtube_playlists = playlists;
                            this.note = None;
                        }
                    }
                    Err(error) => {
                        if matches!(error, youtube::YtError::NotConnected) {
                            this.youtube_connected = false;
                        }
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    fn play_youtube_playlist(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        if !self.youtube_connected {
            self.note = Some((
                language::text(cx, "music.youtube.error.connect_first"),
                false,
            ));
            cx.notify();
            return;
        }
        let provider = self.provider;
        self.youtube_playlists.clear();
        self.playlist_open = false;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(Job::OpeningPlaylist(name.clone()));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let detail = youtube::playlist(&id)?;
                    let state = if detail.tracks.is_empty() {
                        None
                    } else {
                        youtube::play_tracks(&detail.tracks, 0)?
                    };
                    Ok::<_, youtube::YtError>((detail, state))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok((detail, state)) => {
                        this.youtube_tracks = detail.tracks;
                        this.youtube_playlist_name = if detail.title.is_empty() {
                            name.clone()
                        } else {
                            detail.title
                        };
                        if this.youtube_tracks.is_empty() {
                            this.note = Some((
                                language::text(cx, "music.youtube.error.empty_playlist"),
                                false,
                            ));
                        } else {
                            this.apply(provider, Ok(state), window, cx);
                            this.note = None;
                        }
                    }
                    Err(error) => {
                        if matches!(error, youtube::YtError::NotConnected) {
                            this.youtube_connected = false;
                        }
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    fn play_youtube_track(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.job.is_some() || index >= self.youtube_tracks.len() {
            return;
        }
        let provider = self.provider;
        let tracks = self.youtube_tracks.clone();
        let track_name = tracks[index].title.clone();
        self.playlist_open = false;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(Job::OpeningPlaylist(track_name));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { youtube::play_tracks(&tracks, index) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok(state) => {
                        this.apply(provider, Ok(state), window, cx);
                        this.note = None;
                    }
                    Err(error) => {
                        if matches!(error, youtube::YtError::NotConnected) {
                            this.youtube_connected = false;
                        }
                        this.note = Some((youtube_error_text(&error, cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    /// Use the existing provider workflow, never a chat prompt.
    pub fn run_command(&mut self, args: &str, cx: &mut Context<Self>) {
        match args.trim() {
            "" | "status" => self.send_status(cx),
            "next" => self.next(cx),
            "stop" => self.stop(cx),
            "play" => self.send("play", None, None, CONTROL_TIMEOUT, cx),
            "pause" => self.send("pause", None, None, CONTROL_TIMEOUT, cx),
            mood => self.set_mood(mood.to_string(), cx),
        }
    }

    fn next_poll(&self) -> (Duration, Option<(&'static str, Provider)>) {
        if !self.available() {
            return (Duration::from_secs(5), None);
        }
        if (self.provider == Provider::Spotify && !self.spotify_connected)
            || (self.provider == Provider::Youtube && !self.youtube_connected)
        {
            return (Duration::from_secs(3), None);
        }
        let wait = match self.provider {
            Provider::Gentle => {
                if self.watching {
                    Duration::from_secs(1)
                } else if self.state.is_some() {
                    Duration::from_millis(1500)
                } else {
                    // A player started elsewhere (`/gentle:music` in a terminal) shows up.
                    Duration::from_secs(4)
                }
            }
            Provider::Spotify => {
                if self.watching {
                    Duration::from_secs(2)
                } else if self.state.is_some() {
                    Duration::from_secs(3)
                } else {
                    Duration::from_secs(5)
                }
            }
            Provider::Youtube => {
                if self.watching {
                    Duration::from_secs(1)
                } else if self.state.is_some() {
                    Duration::from_secs(2)
                } else {
                    Duration::from_secs(4)
                }
            }
        };
        (wait, Some(("status", self.provider)))
    }

    fn apply(
        &mut self,
        provider: Provider,
        result: Result<Option<MusicState>, RequestError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if provider != self.provider {
            return;
        }
        let before = (self.state.is_some(), self.playing());
        let mut changed = false;
        let mut playing_now = false;
        let mut track_changed = false;
        match result {
            Ok(Some(state)) => {
                playing_now = true;
                let key = format!("{}\u{1f}{}", state.name, state.genre);
                if matches!(provider, Provider::Spotify | Provider::Youtube)
                    && key != self.spotify_now_key
                {
                    self.spotify_now_key = key;
                    track_changed = true;
                }
                let volume = (state.volume * 100.).round();
                let slider = self.volume.read(cx).value().start();
                let settling = self.volume_in_flight
                    || self.volume_pending.is_some()
                    || self
                        .volume_touched
                        .is_some_and(|at| at.elapsed() < VOLUME_SETTLE);
                if !self.sliding && !settling && (slider - volume).abs() >= 1. {
                    self.volume
                        .update(cx, |s, cx| s.set_value(volume, window, cx));
                }
                changed |= self.state.as_ref() != Some(&state);
                self.state = Some(state);
            }
            Ok(None) => {
                changed = self.state.is_some();
                self.state = None;
                // The player this app started is gone (nothing is still
                // starting it): one that shows up later isn't ours to stop.
                if self.job.is_none() {
                    self.started_here = false;
                }
            }
            Err(error) => {
                if matches!(
                    &error,
                    RequestError::Spotify(SpotifyError::Unauthorized | SpotifyError::NotConnected)
                ) {
                    self.spotify_disconnected();
                }
                if matches!(
                    &error,
                    RequestError::Youtube(youtube::YtError::NotConnected)
                ) {
                    self.youtube_connected = false;
                }
                let note = Some((error.text(cx), false));
                changed = self.note != note;
                self.note = note;
            }
        }
        if before != (self.state.is_some(), self.playing()) {
            cx.emit(MusicChanged);
        }
        // Polls mostly bring the same state: redraw only for news.
        if changed {
            cx.notify();
        }
        if playing_now {
            self.load_current_spotify_list(false, cx);
            if track_changed {
                self.load_current_spotify_list(true, cx);
            }
        }
    }

    /// Load the current playlist (or queue) without a search: once on start
    /// (`refresh == false`) and again whenever the song changes while the
    /// list is live (`refresh == true`), so it follows playback.
    fn load_current_spotify_list(&mut self, refresh: bool, cx: &mut Context<Self>) {
        if self.provider != Provider::Spotify
            || !self.spotify_connected
            || !self.spotify_playlists.is_empty()
            || self.job.is_some()
            || self.spotify_list_refreshing
        {
            return;
        }
        if refresh {
            if !self.spotify_list_live || self.spotify_tracks.is_empty() {
                return;
            }
        } else if self.spotify_list_auto || !self.spotify_tracks.is_empty() {
            return;
        }
        if !refresh {
            self.spotify_list_auto = true;
        }
        self.spotify_list_refreshing = true;
        let provider = self.provider;
        let seq = self.job_seq;
        cx.spawn(async move |this, cx| {
            let tracks = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = spotify::token_path() else {
                        return Vec::new();
                    };
                    let now = gentle_core::spotify::now();
                    if let Ok(Some(uri)) = spotify::current_playlist_uri(&spotify::Ureq, &path, now)
                        && let Ok(tracks) = spotify::load_playlist(&uri, &spotify::Ureq, &path, now)
                        && !tracks.is_empty()
                    {
                        return tracks;
                    }
                    spotify::queue_tracks(&spotify::Ureq, &path, now).unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider == provider {
                    this.spotify_list_refreshing = false;
                }
                if this.provider != provider || this.job_seq != seq || tracks.is_empty() {
                    return;
                }
                if refresh {
                    if !this.spotify_list_live || this.spotify_tracks.is_empty() {
                        return;
                    }
                    this.spotify_tracks = tracks;
                    cx.notify();
                } else if this.spotify_tracks.is_empty() {
                    this.spotify_tracks = tracks;
                    this.spotify_list_live = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A control (`toggle`, `next`, `stop`, `volume`), answered with the new
    /// state.
    fn send(
        &mut self,
        action: &'static str,
        value: Option<String>,
        shell: Option<PathBuf>,
        timeout: Duration,
        cx: &mut Context<Self>,
    ) {
        let provider = self.provider;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    run_request(
                        provider,
                        action,
                        value.as_deref(),
                        shell.as_deref(),
                        timeout,
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.apply(provider, result, window, cx)
            });
        })
        .detach();
    }

    /// The user moved the volume. Each request is a whole process (about half
    /// a second), so a drag never queues one per step: one request runs at a
    /// time and, when it ends, the latest value (if it changed) goes next.
    fn set_volume(&mut self, percent: u32, cx: &mut Context<Self>) {
        self.volume_touched = Some(Instant::now());
        self.volume_pending = Some(percent);
        if !self.volume_in_flight {
            self.flush_volume(cx);
        }
    }

    fn flush_volume(&mut self, cx: &mut Context<Self>) {
        let Some(percent) = self.volume_pending.take() else {
            return;
        };
        self.volume_in_flight = true;
        let provider = self.provider;
        cx.spawn(async move |this, cx| {
            let value = percent.to_string();
            let result = cx
                .background_executor()
                .spawn(async move {
                    run_request(provider, "volume", Some(&value), None, CONTROL_TIMEOUT)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider {
                    return;
                }
                this.volume_in_flight = false;
                this.volume_touched = Some(Instant::now());
                if this.volume_pending.is_some() {
                    // A newer value is waiting: this answer is already stale.
                    this.flush_volume(cx);
                } else {
                    this.apply(provider, result, window, cx);
                }
            });
        })
        .detach();
    }

    fn send_status(&mut self, cx: &mut Context<Self>) {
        self.send("status", None, None, CONTROL_TIMEOUT, cx);
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.send("toggle", None, None, CONTROL_TIMEOUT, cx);
    }

    pub fn next(&mut self, cx: &mut Context<Self>) {
        self.send("next", None, None, CONTROL_TIMEOUT, cx);
    }

    /// The app is quitting: stop the music it started, even before a poll
    /// saw it play. A player started elsewhere (`/gentle:music` in a
    /// terminal) keeps playing. Blocking, but one bounded request.
    pub fn shutdown(&self) {
        if self.provider == Provider::Gentle && self.started_here {
            let _ = run_request(Provider::Gentle, "stop", None, None, CONTROL_TIMEOUT);
        }
        youtube::shutdown();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.note = None;
        self.send("stop", None, None, CONTROL_TIMEOUT, cx);
    }

    /// Send what the mood field says, and clear it.
    fn submit_mood(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.mood.read(cx).value().trim().to_string();
        if text.is_empty() || self.job.is_some() {
            return;
        }
        self.mood.update(cx, |s, cx| s.set_value("", window, cx));
        self.set_mood(text, cx);
    }

    /// Start the player (the default lo-fi piece, Spotify playback, or the
    /// first YouTube Music playlist).
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.provider == Provider::Youtube {
            if !self.youtube_connected {
                self.note = Some((
                    language::text(cx, "music.youtube.error.connect_first"),
                    false,
                ));
                cx.notify();
                return;
            }
            if self.job.is_some() {
                return;
            }
            if let Some(playlist) = self.youtube_playlists.first().cloned() {
                self.play_youtube_playlist(playlist.id, playlist.title, cx);
            } else if !self.youtube_tracks.is_empty() {
                self.play_youtube_track(0, cx);
            } else {
                self.note = Some((language::text(cx, "music.youtube.pick_playlist"), false));
                self.load_youtube_library(cx);
                cx.notify();
            }
            return;
        }
        if self.provider == Provider::Spotify && !self.spotify_connected {
            self.note = Some((language::text(cx, "music.spotify.connect_first"), false));
            cx.notify();
            return;
        }
        self.run_job(Job::Starting, vec![Request::slow("start")], false, cx);
    }

    /// Recompose to `mood` (Gentle Music) or search Spotify/YouTube playlists.
    pub fn set_mood(&mut self, mood: String, cx: &mut Context<Self>) {
        if self.provider == Provider::Youtube {
            if !self.youtube_connected {
                self.note = Some((
                    language::text(cx, "music.youtube.error.connect_first"),
                    false,
                ));
                cx.notify();
                return;
            }
            self.search_youtube_playlists(mood, cx);
            return;
        }
        if self.provider == Provider::Spotify {
            if !self.spotify_connected {
                self.note = Some((language::text(cx, "music.spotify.connect_first"), false));
                cx.notify();
                return;
            }
            self.search_spotify_playlists(mood, cx);
            return;
        }
        // In a backend the player runs there, with its login PATH: its
        // `gentle-shell` reads the mood.
        let shell = if crate::features::backend::saved() != gentle_core::backend::Backend::Local {
            PathBuf::from("gentle-shell")
        } else {
            let Ok(spec) = pi_rpc::resolve_backend(&std::env::temp_dir()) else {
                self.note = Some((language::text(cx, "music.install_first"), false));
                cx.notify();
                return;
            };
            spec.launcher
        };
        let mut requests = Vec::new();
        // A mood applied to nothing starts the player first: `ctl mood` only
        // attaches to a running one, while `ctl start` is the one that may
        // spawn.
        if self.state.is_none() {
            requests.push(Request::slow("start"));
        }
        requests.push(Request {
            action: "mood",
            value: Some(mood.clone()),
            shell: Some(shell),
            timeout: SLOW_TIMEOUT,
        });
        self.run_job(Job::Composing(mood), requests, true, cx);
    }

    /// Search Spotify playlists for the field; the results list is shown
    /// in the panel and clicking one plays it.
    fn search_spotify_playlists(&mut self, query: String, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        if !self.spotify_connected {
            self.note = Some((language::text(cx, "music.spotify.connect_first"), false));
            cx.notify();
            return;
        }
        let provider = self.provider;
        self.spotify_playlists.clear();
        self.playlist_open = false;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(Job::Searching(query.clone()));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = spotify::token_path() else {
                        return Err(RequestError::Spotify(SpotifyError::NotConnected));
                    };
                    spotify::search_playlists(
                        &query,
                        &spotify::Ureq,
                        &path,
                        gentle_core::spotify::now(),
                    )
                    .map_err(RequestError::Spotify)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok(playlists) => {
                        this.spotify_playlists = playlists;
                        this.note = None;
                    }
                    Err(error) => {
                        this.spotify_playlists.clear();
                        this.note = Some((error.text(cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    /// Play a playlist chosen from the search results: fetch its tracks,
    /// show them as the ordered playlist list and start the first one.
    fn play_spotify_playlist(&mut self, uri: String, name: String, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.spotify_playlists.clear();
        if !self.spotify_connected {
            self.note = Some((language::text(cx, "music.spotify.connect_first"), false));
            cx.notify();
            return;
        }
        let provider = self.provider;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.spotify_tracks.clear();
        self.playlist_open = false;
        self.spotify_list_auto = true;
        self.spotify_list_live = false;
        self.job = Some(Job::OpeningPlaylist(name.clone()));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = spotify::token_path() else {
                        return Err(RequestError::Spotify(SpotifyError::NotConnected));
                    };
                    spotify::open_playlist(&uri, &spotify::Ureq, &path, gentle_core::spotify::now())
                        .map_err(RequestError::Spotify)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok((tracks, state)) => {
                        this.spotify_tracks = tracks;
                        this.playlist_open = false;
                        this.spotify_list_auto = true;
                        this.spotify_list_live = false;
                        this.apply(provider, Ok(state), window, cx);
                        this.note = None;
                    }
                    Err(error) => {
                        if matches!(
                            &error,
                            RequestError::Spotify(
                                SpotifyError::Unauthorized | SpotifyError::NotConnected
                            )
                        ) {
                            this.spotify_disconnected();
                        }
                        this.note = Some((error.text(cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    /// Play the playlist list from `index` in its current (reordered) order.
    fn play_spotify_track(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.job.is_some() || index >= self.spotify_tracks.len() {
            return;
        }
        let provider = self.provider;
        let tracks = self.spotify_tracks.clone();
        let track_name = tracks[index].name.clone();
        self.playlist_open = false;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(Job::OpeningPlaylist(track_name));
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = spotify::token_path() else {
                        return Err(RequestError::Spotify(SpotifyError::NotConnected));
                    };
                    spotify::play_tracks(
                        &tracks,
                        index,
                        &spotify::Ureq,
                        &path,
                        gentle_core::spotify::now(),
                    )
                    .map_err(RequestError::Spotify)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                match result {
                    Ok(state) => {
                        this.apply(provider, Ok(state), window, cx);
                        this.note = None;
                    }
                    Err(error) => {
                        if matches!(
                            &error,
                            RequestError::Spotify(
                                SpotifyError::Unauthorized | SpotifyError::NotConnected
                            )
                        ) {
                            this.spotify_disconnected();
                        }
                        this.note = Some((error.text(cx), false));
                    }
                }
                cx.notify();
            });
        });
    }

    fn move_spotify_track(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        let len = self.spotify_tracks.len();
        if index >= len {
            return;
        }
        let target = index as isize + delta;
        if target < 0 || target as usize >= len {
            return;
        }
        self.spotify_tracks.swap(index, target as usize);
        self.spotify_list_live = false;
        cx.notify();
    }

    fn toggle_playlist(&mut self, cx: &mut Context<Self>) {
        self.playlist_open = !self.playlist_open;
        cx.notify();
    }

    fn run_job(
        &mut self,
        job: Job,
        requests: Vec<Request>,
        note_on_success: bool,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_some() {
            return;
        }
        // Starting (or a mood with nothing playing) makes the Gentle player
        // ours; Spotify playback belongs to the user's account.
        if self.state.is_none() && self.provider == Provider::Gentle {
            self.started_here = true;
        }
        let provider = self.provider;
        self.job_seq = self.job_seq.wrapping_add(1);
        let seq = self.job_seq;
        self.job = Some(job);
        self.note = None;
        cx.notify();
        self._job = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut last: Result<Option<MusicState>, RequestError> = Ok(None);
                    for request in requests {
                        last = run_request(
                            provider,
                            request.action,
                            request.value.as_deref(),
                            request.shell.as_deref(),
                            request.timeout,
                        );
                        if last.is_err() {
                            break;
                        }
                    }
                    last
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider != provider || this.job_seq != seq {
                    return;
                }
                this.job = None;
                this.note = match &result {
                    Ok(Some(state)) if note_on_success => Some((
                        format!(
                            "{} {}",
                            language::text(cx, "music.now_playing.prefix"),
                            state.name
                        ),
                        true,
                    )),
                    Ok(_) => None,
                    Err(error) => Some((error.text(cx), false)),
                };
                // Show the new piece now rather than at the next slow poll.
                this.send_status(cx);
                cx.notify();
            });
        });
    }

    fn spotify_disconnected(&mut self) {
        self.spotify_connected = spotify::connected();
        self.state = None;
    }
}
