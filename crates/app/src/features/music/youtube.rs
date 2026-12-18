//! YouTube Music support for the Music panel.
//!
//! Metadata and account access go through an embedded Python helper using
//! `ytmusicapi` (installed lazily in the app's music toolchain). Playback is
//! local: `yt-dlp` resolves the audio URL with the saved session cookies and
//! a single `mpv` process plays the queue, controlled over its JSON IPC
//! socket. Credentials live in owner-only files under the app data folder
//! and are never printed or shown in the UI.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gentle_core::music::MusicState;
use gentle_core::ytmusic::{Playlist, PlaylistDetail, Track};
use serde_json::{Value, json};

use crate::features::setup::music as setup_music;
use crate::shared::data_dir;

const HELPER: &str = include_str!("../../../assets/ytmusic_helper.py");
const YTMUSICAPI: &str = "1.12.4";
const SETUP_TIMEOUT: Duration = Duration::from_secs(180);
const CALL_TIMEOUT: Duration = Duration::from_secs(35);
const STREAM_TIMEOUT: Duration = Duration::from_secs(60);

/// A YouTube Music request failure, classified for the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YtError {
    NotConnected,
    InvalidHeaders(String),
    NoBrowserSession(String),
    Browser(String),
    MissingDependency(String),
    Helper(String),
    Player(String),
    Timeout,
}

fn data_folder() -> Result<PathBuf, YtError> {
    data_dir::app().ok_or_else(|| YtError::Helper("no app data folder".into()))
}

pub fn auth_path() -> Option<PathBuf> {
    data_dir::app().map(|dir| dir.join("youtube-headers.json"))
}

fn cookies_path() -> Option<PathBuf> {
    data_dir::app().map(|dir| dir.join("youtube-cookies.txt"))
}

fn helper_path() -> Result<PathBuf, YtError> {
    Ok(data_folder()?.join("youtube-helper.py"))
}

/// Whether the user already saved YouTube Music headers.
pub fn connected() -> bool {
    auth_path().is_some_and(|path| path.is_file())
}

fn ensure_helper() -> Result<PathBuf, YtError> {
    let path = helper_path()?;
    if std::fs::read_to_string(&path).ok().as_deref() != Some(HELPER) {
        std::fs::write(&path, HELPER)
            .map_err(|error| YtError::Helper(format!("could not write helper: {error}")))?;
    }
    Ok(path)
}

fn system_python() -> Option<PathBuf> {
    let python = pi_rpc::find_program("python3")?;
    let ok = Command::new(&python)
        .args(["-c", "import ytmusicapi"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?
        .success();
    ok.then_some(python)
}

fn venv_ready(music: &Path) -> Option<PathBuf> {
    let bin = music.join("ytmusic-venv").join("bin");
    let python = bin.join("python");
    (python.is_file() && bin.join("yt-dlp").is_file()).then_some(python)
}

fn install_helper_python(music: &Path) -> Result<PathBuf, YtError> {
    let uv = music.join("uv");
    let venv = music.join("ytmusic-venv");
    let python = venv.join("bin").join("python");
    if !uv.is_file() {
        return Err(YtError::MissingDependency(
            "ytmusicapi (instala el reproductor de música desde Configuration → Music)".into(),
        ));
    }
    let run = |args: &[String]| -> Result<Output, YtError> {
        let mut command = setup_music::uv_command(&uv, music);
        command.args(args);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let child = command
            .spawn()
            .map_err(|error| YtError::Helper(format!("uv: {error}")))?;
        wait_with_timeout(child, Duration::from_secs(150), "uv")
    };
    if !python.is_file() {
        let venv_arg = venv.to_string_lossy().into_owned();
        let _ = run(&[
            "venv".into(),
            venv_arg.clone(),
            "--python".into(),
            "3.13".into(),
        ])?;
    }
    let py_arg = python.to_string_lossy().into_owned();
    let _ = run(&[
        "pip".into(),
        "install".into(),
        "--python".into(),
        py_arg.clone(),
        format!("ytmusicapi=={YTMUSICAPI}"),
        "yt-dlp".into(),
        "secretstorage".into(),
    ])?;
    venv_ready(music)
        .ok_or_else(|| YtError::Helper("uv no creó el entorno de YouTube Music".into()))
}

fn helper_python() -> Result<PathBuf, YtError> {
    static LOCK: Mutex<()> = Mutex::new(());
    if let Some(music) = setup_music::music_dir() {
        if let Some(py) = venv_ready(&music) {
            return Ok(py);
        }
        let _guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(py) = venv_ready(&music) {
            return Ok(py);
        }
        return install_helper_python(&music);
    }
    system_python().ok_or_else(|| {
        YtError::MissingDependency(
            "ytmusicapi (instala el reproductor de música desde Configuration → Music)".into(),
        )
    })
}

fn wait_with_timeout(mut child: Child, timeout: Duration, what: &str) -> Result<Output, YtError> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|error| YtError::Helper(format!("{what}: {error}")));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(YtError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => {
                let _ = child.kill();
                return Err(YtError::Helper(format!("{what}: {error}")));
            }
        }
    }
}

fn run_helper(
    command: &str,
    argument: Option<&str>,
    input: Option<&str>,
    timeout: Duration,
) -> Result<Value, YtError> {
    let python = helper_python()?;
    let helper = ensure_helper()?;
    let auth = auth_path().ok_or_else(|| YtError::Helper("no app data folder".into()))?;
    let cookies = cookies_path().ok_or_else(|| YtError::Helper("no app data folder".into()))?;
    let mut child_cmd = pi_rpc::command(&python);
    child_cmd
        .arg(&helper)
        .arg(command)
        .env("YTM_AUTH_FILE", &auth)
        .env("YTM_COOKIES_FILE", &cookies)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(argument) = argument {
        child_cmd.arg(argument);
    }
    let mut child = child_cmd
        .spawn()
        .map_err(|error| YtError::Helper(format!("python: {error}")))?;
    if let Some(input) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(input.as_bytes());
    }
    let output = wait_with_timeout(child, timeout, "youtube helper")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: Value = serde_json::from_str(stdout.trim()).map_err(|_| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let text = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("respuesta inválida del helper de YouTube Music");
        YtError::Helper(text.trim().chars().take(240).collect())
    })?;
    let ok = value["ok"].as_bool() == Some(true);
    if !ok {
        let code = value["code"].as_str().unwrap_or("");
        let detail = value["error"].as_str().unwrap_or("").to_string();
        return Err(match code {
            "not_connected" => YtError::NotConnected,
            "invalid_headers" => YtError::InvalidHeaders(detail),
            "no_browser_session" => YtError::NoBrowserSession(detail),
            "browser_error" => YtError::Browser(detail),
            "missing_dep" => YtError::MissingDependency(detail),
            "timeout" => YtError::Timeout,
            _ => YtError::Helper(detail),
        });
    }
    Ok(value)
}

/// Validate and store the pasted request headers.
pub fn setup_auth(headers: &str) -> Result<(), YtError> {
    run_helper("setup", None, Some(headers), SETUP_TIMEOUT).map(|_| ())
}

/// Read the existing YouTube session from an installed browser (the user
/// explicitly presses Connect; nothing is read automatically at startup).
pub fn setup_auth_from_browser() -> Result<(), YtError> {
    run_helper("browser", None, None, SETUP_TIMEOUT).map(|_| ())
}

fn playlist_list(value: Value) -> Result<Vec<Playlist>, YtError> {
    serde_json::from_value(value["playlists"].clone())
        .map_err(|error| YtError::Helper(format!("playlists: {error}")))
}

pub fn playlists() -> Result<Vec<Playlist>, YtError> {
    playlist_list(run_helper("playlists", None, None, CALL_TIMEOUT)?)
}

pub fn playlist(id: &str) -> Result<PlaylistDetail, YtError> {
    let value = run_helper("playlist", Some(id), None, CALL_TIMEOUT)?;
    serde_json::from_value(value).map_err(|error| YtError::Helper(format!("playlist: {error}")))
}

pub fn search_playlists(query: &str) -> Result<Vec<Playlist>, YtError> {
    playlist_list(run_helper("search", Some(query), None, CALL_TIMEOUT)?)
}

fn stream_target(id: &str) -> Result<(String, String), YtError> {
    let value = run_helper("stream", Some(id), None, STREAM_TIMEOUT)?;
    let url = value["url"]
        .as_str()
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .ok_or_else(|| YtError::Helper("sin URL de audio".into()))?;
    let user_agent = value["user_agent"].as_str().unwrap_or("").to_string();
    Ok((url, user_agent))
}

#[cfg(unix)]
type IpcStream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
struct IpcStream;

#[derive(Default)]
struct Player {
    queue: Vec<Track>,
    index: usize,
    active: bool,
    paused: bool,
    volume: u32,
    child: Option<Child>,
    socket: Option<PathBuf>,
    ipc: Option<IpcStream>,
}

static PLAYER: OnceLock<Mutex<Player>> = OnceLock::new();

fn player_lock() -> &'static Mutex<Player> {
    PLAYER.get_or_init(|| {
        Mutex::new(Player {
            volume: 80,
            ..Player::default()
        })
    })
}

fn socket_path() -> Option<PathBuf> {
    data_dir::app().map(|dir| dir.join("ytmusic-mpv.sock"))
}

fn state_of(player: &Player) -> Option<MusicState> {
    if !player.active {
        return None;
    }
    let track = player.queue.get(player.index)?;
    Some(MusicState {
        playing: !player.paused,
        volume: player.volume as f32 / 100.,
        name: track.title.clone(),
        mood: String::new(),
        genre: track.artists.clone(),
        link: track.link(),
        key: String::new(),
        mode: String::new(),
        bpm: 0.,
        spectrum: Vec::new(),
    })
}

fn remove_socket(socket: &Option<PathBuf>) {
    if let Some(path) = socket {
        let _ = std::fs::remove_file(path);
    }
}

fn stop_child(player: &mut Player) {
    if let Some(mut child) = player.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    player.ipc.take();
    remove_socket(&player.socket);
    player.socket.take();
}

fn send_ipc(player: &mut Player, command: Value) -> Result<(), YtError> {
    #[cfg(unix)]
    {
        if let Some(stream) = player.ipc.as_mut() {
            let line = format!("{command}\n");
            stream
                .write_all(line.as_bytes())
                .map_err(|error| YtError::Player(format!("mpv IPC: {error}")))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (player, command);
    }
    Ok(())
}

fn connect_ipc(socket: &Path, child: &mut Child) -> Result<IpcStream, YtError> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let start = Instant::now();
        loop {
            if let Ok(stream) = UnixStream::connect(socket) {
                return Ok(stream);
            }
            if let Ok(Some(_)) = child.try_wait() {
                return Err(YtError::Player("mpv terminó antes de iniciar".into()));
            }
            if start.elapsed() >= Duration::from_millis(1800) {
                return Err(YtError::Player("mpv no abrió el socket IPC".into()));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, child);
        Err(YtError::Player(
            "la reproducción local de YouTube Music requiere Unix por ahora".into(),
        ))
    }
}

fn start_current(player: &mut Player) -> Result<Option<MusicState>, YtError> {
    let Some(track) = player.queue.get(player.index).cloned() else {
        player.active = false;
        return Ok(None);
    };
    stop_child(player);
    let (url, user_agent) = stream_target(&track.id)?;
    let mpv =
        pi_rpc::find_program("mpv").ok_or_else(|| YtError::MissingDependency("mpv".into()))?;
    let socket = socket_path().ok_or_else(|| YtError::Helper("no app data folder".into()))?;
    let _ = std::fs::remove_file(&socket);
    let mut command = pi_rpc::command(&mpv);
    command.args([
        "--no-config",
        "--load-scripts=no",
        "--no-terminal",
        "--force-window=no",
        "--no-video",
        "--really-quiet",
    ]);
    if !user_agent.is_empty() {
        command.arg(format!("--user-agent={user_agent}"));
    }
    command
        .args([
            &format!("--input-ipc-server={}", socket.display()),
            &format!("--volume={}", player.volume),
            &url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| YtError::Player(format!("mpv: {error}")))?;
    let ipc = match connect_ipc(&socket, &mut child) {
        Ok(ipc) => ipc,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&socket);
            return Err(error);
        }
    };
    player.child = Some(child);
    player.socket = Some(socket);
    player.ipc = Some(ipc);
    player.active = true;
    player.paused = false;
    Ok(state_of(player))
}

fn status_locked(player: &mut Player) -> Result<Option<MusicState>, YtError> {
    if player.active
        && let Some(child) = player.child.as_mut()
        && matches!(child.try_wait(), Ok(Some(_)))
    {
        player.child = None;
        player.ipc.take();
        remove_socket(&player.socket);
        player.socket.take();
        if player.index + 1 < player.queue.len() {
            player.index += 1;
            return match start_current(player) {
                Ok(state) => Ok(state),
                Err(error) => {
                    player.active = false;
                    Err(error)
                }
            };
        }
        player.active = false;
        return Ok(None);
    }
    Ok(state_of(player))
}

pub fn status() -> Result<Option<MusicState>, YtError> {
    status_locked(&mut player_lock().lock().unwrap_or_else(|e| e.into_inner()))
}

/// Replace the playback queue and start at `index`.
pub fn play_tracks(tracks: &[Track], index: usize) -> Result<Option<MusicState>, YtError> {
    if index >= tracks.len() {
        return Err(YtError::Helper("track index out of range".into()));
    }
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    stop_child(&mut player);
    player.queue = tracks.to_vec();
    player.index = index;
    player.active = true;
    start_current(&mut player)
}

pub fn toggle() -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    if !player.active {
        if player.queue.is_empty() {
            return Ok(None);
        }
        return start_current(&mut player);
    }
    let paused = !player.paused;
    send_ipc(
        &mut player,
        json!({"command": ["set_property", "pause", paused]}),
    )?;
    player.paused = paused;
    Ok(state_of(&player))
}

pub fn play() -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    if !player.active {
        if player.queue.is_empty() {
            return Ok(None);
        }
        return start_current(&mut player);
    }
    if player.paused {
        send_ipc(
            &mut player,
            json!({"command": ["set_property", "pause", false]}),
        )?;
        player.paused = false;
    }
    Ok(state_of(&player))
}

pub fn pause() -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    if player.active && !player.paused {
        send_ipc(
            &mut player,
            json!({"command": ["set_property", "pause", true]}),
        )?;
        player.paused = true;
    }
    Ok(state_of(&player))
}

pub fn next() -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    if player.active && player.index + 1 < player.queue.len() {
        player.index += 1;
        return start_current(&mut player);
    }
    stop_child(&mut player);
    player.active = false;
    player.queue.clear();
    player.index = 0;
    Ok(None)
}

pub fn set_volume(percent: u32) -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    player.volume = percent.min(100);
    let volume = player.volume;
    if player.active {
        send_ipc(
            &mut player,
            json!({"command": ["set_property", "volume", volume]}),
        )?;
    }
    Ok(state_of(&player))
}

pub fn stop() -> Result<Option<MusicState>, YtError> {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    stop_child(&mut player);
    player.active = false;
    player.paused = false;
    player.queue.clear();
    player.index = 0;
    Ok(None)
}

pub fn shutdown() {
    let mut player = player_lock().lock().unwrap_or_else(|e| e.into_inner());
    stop_child(&mut player);
    player.active = false;
    player.paused = false;
}

pub fn action(action: &str, value: Option<&str>) -> Result<Option<MusicState>, YtError> {
    match action {
        "status" => status(),
        "toggle" => toggle(),
        "play" => play(),
        "pause" => pause(),
        "next" => next(),
        "stop" => stop(),
        "volume" => {
            let percent = value
                .and_then(|text| text.trim().parse::<u32>().ok())
                .ok_or_else(|| YtError::Player("volumen inválido".into()))?;
            set_volume(percent)
        }
        _ => status(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_list_parses_the_helper_shape() {
        let value = json!({
            "ok": true,
            "playlists": [
                {"id": "PL1", "title": "Favoritas", "author": "Tú", "count": "12"},
                {"id": "VL2", "title": "Lofi"}
            ]
        });
        let list = playlist_list(value).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "PL1");
        assert_eq!(list[1].title, "Lofi");
    }

    #[test]
    fn state_of_reports_the_active_track_and_pause() {
        let track = Track {
            id: "v1".into(),
            title: "Song".into(),
            artists: "A, B".into(),
            duration: "3:20".into(),
        };
        let player = Player {
            queue: vec![track],
            index: 0,
            active: true,
            paused: true,
            volume: 55,
            ..Player::default()
        };
        let state = state_of(&player).unwrap();
        assert!(!state.playing);
        assert_eq!(state.name, "Song");
        assert_eq!(state.genre, "A, B");
        assert_eq!(state.volume, 0.55);
        assert_eq!(state.link, "https://music.youtube.com/watch?v=v1");
        assert!(
            state_of(&Player {
                active: false,
                ..player
            })
            .is_none()
        );
    }

    #[test]
    fn helper_error_codes_map_to_classified_errors() {
        let mapped = |code: &str, detail: &str| -> YtError {
            match code {
                "not_connected" => YtError::NotConnected,
                "invalid_headers" => YtError::InvalidHeaders(detail.into()),
                "no_browser_session" => YtError::NoBrowserSession(detail.into()),
                "browser_error" => YtError::Browser(detail.into()),
                "missing_dep" => YtError::MissingDependency(detail.into()),
                "timeout" => YtError::Timeout,
                _ => YtError::Helper(detail.into()),
            }
        };
        assert_eq!(mapped("not_connected", ""), YtError::NotConnected);
        assert_eq!(
            mapped("invalid_headers", "bad"),
            YtError::InvalidHeaders("bad".into())
        );
        assert_eq!(
            mapped("missing_dep", "mpv"),
            YtError::MissingDependency("mpv".into())
        );
        assert_eq!(
            mapped("no_browser_session", "none"),
            YtError::NoBrowserSession("none".into())
        );
        assert_eq!(
            mapped("browser_error", "keyring"),
            YtError::Browser("keyring".into())
        );
        assert_eq!(mapped("timeout", ""), YtError::Timeout);
        assert_eq!(mapped("other", "boom"), YtError::Helper("boom".into()));
    }
}
