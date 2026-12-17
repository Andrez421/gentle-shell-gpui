//! Running one `gentle-screen` op: the launched-apps list, finding windows,
//! scaling captures, the input rule, and the JSON answer.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use gentle_core::screen::{
    Mode, Op, Window, error, matches, may_drive, ok, parse_args, parse_keys, pick, picture_size,
};
use image::RgbImage;
use serde_json::{Value, json};

use super::native;

/// `gentle-shell-gpui --screen <args>`: the exit code (1 for an error, 2
/// for bad arguments, 124 for a timeout).
pub fn run(args: Vec<String>) -> i32 {
    let op = match parse_args(&args) {
        Ok(op) => op,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    let answer = answer(op).unwrap_or_else(|e| e);
    println!("{answer}");
    match answer["error"]["kind"].as_str() {
        None => 0,
        Some("timeout") => 124,
        Some(_) => 1,
    }
}

fn answer(op: Op) -> Result<Value, Value> {
    let mut launched = Launched::load();
    match op {
        Op::Windows { app, pid } => {
            let list: Vec<Value> = windows()?
                .into_iter()
                .filter(|w| matches(w, app.as_deref(), pid))
                .map(|w| describe(&w, &launched))
                .collect();
            Ok(ok(json!({ "windows": list })))
        }
        Op::Launch {
            command,
            cwd,
            app,
            wait,
        } => launch(
            &mut launched,
            command,
            cwd,
            app.as_deref(),
            wait.unwrap_or(20.),
        ),
        Op::Screenshot { window, app, pid } => {
            if window.is_none() && app.is_none() && pid.is_none() {
                let picture = native::capture_screen().map_err(|e| error("failed", e))?;
                return save(picture, None);
            }
            let found = match window {
                Some(id) => find(id)?,
                None => pick(&windows()?, app.as_deref(), pid).cloned(),
            }
            .ok_or_else(not_found)?;
            let picture = native::capture_window(&found).map_err(|e| error("failed", e))?;
            save(picture, Some(&found))
        }
        Op::Quit { pid } => {
            if !launched.pids.contains(&pid) {
                return Err(error(
                    "not_allowed",
                    "gentle-screen only quits apps it launched",
                ));
            }
            stop(pid);
            launched.pids.retain(|p| *p != pid);
            launched.save();
            Ok(ok(json!({ "quit": pid })))
        }
        input => drive(&launched, input),
    }
}

fn windows() -> Result<Vec<Window>, Value> {
    native::windows().map_err(|e| error("failed", e))
}

/// Window `id`, looked up alone (not the whole list).
fn find(id: u64) -> Result<Option<Window>, Value> {
    native::window(id).map_err(|e| error("failed", e))
}

fn not_found() -> Value {
    error("not_found", "no such window (see `gentle-screen windows`)")
}

/// After input, before the window's picture (`--screenshot`): time for
/// the app to handle the events and draw a few frames at 60 Hz (Calculator
/// showed a click with no wait at all; apps with transitions take longer,
/// and the agent can look again). Plain input doesn't wait: the agent's
/// next command is a new process anyway, and the events are queued in
/// order.
const SETTLE: Duration = Duration::from_millis(60);

fn describe(w: &Window, launched: &Launched) -> Value {
    json!({
        "window": w.id,
        "pid": w.pid,
        "app": w.app,
        "title": w.title,
        "x": w.x, "y": w.y, "width": w.width, "height": w.height,
        "launched": launched.allows(w.pid),
    })
}

/// Operate on a window of an app `launch` started. Only macOS may fall
/// back to the foreground without an explicit request.
fn drive(launched: &Launched, op: Op) -> Result<Value, Value> {
    let id = op.input_window().unwrap_or_default();
    let screenshot = op.wants_screenshot();
    let w = &find(id)?.ok_or_else(not_found)?;
    if !launched.allows(w.pid) {
        return Err(error(
            "not_allowed",
            format!(
                "{} wasn't started by `gentle-screen launch`; input only reaches apps it launched, never one you're using",
                w.app
            ),
        ));
    }
    // XTEST is a permission requirement only for explicit foreground input.
    if !cfg!(target_os = "linux") || op.foreground_only() {
        native::input_ready().map_err(|e| error("permission", e))?;
    }
    let op = match op {
        Op::Click { x, y, .. } => {
            inside(w, x, y)?;
            op
        }
        Op::Scroll {
            window,
            x,
            y,
            dy,
            foreground,
            screenshot,
        } => {
            let (x, y) = (x.unwrap_or(w.width / 2.), y.unwrap_or(w.height / 2.));
            inside(w, x, y)?;
            Op::Scroll {
                window,
                x: Some(x),
                y: Some(y),
                dy,
                foreground,
                screenshot,
            }
        }
        op => op,
    };
    let mode = if !op.foreground_only() && background(w, &op).map_err(|e| error("failed", e))? {
        Mode::Background
    } else {
        // The window as it is once in front: bringing it there can move it.
        let w = &native::focus(w, op.point(w.width, w.height)).map_err(|e| error("failed", e))?;
        foreground(w, op).map_err(|e| error("failed", e))?;
        Mode::Foreground
    };
    if !screenshot {
        return Ok(ok(json!({ "done": true, "mode": mode })));
    }
    std::thread::sleep(SETTLE);
    // The input happened: a picture that fails says so beside `done`
    // rather than as an error the agent would retry the input for. The
    // window is read again, since the input may have moved or closed it.
    let picture = match find(id) {
        Ok(Some(w)) => native::capture_window(&w)
            .map_err(|e| error("failed", e))
            .and_then(|picture| save(picture, Some(&w))),
        Ok(None) => Err(not_found()),
        Err(e) => Err(e),
    };
    Ok(ok(match picture {
        Ok(answer) => json!({ "done": true, "mode": mode, "screenshot": answer["ok"] }),
        Err(e) => json!({ "done": true, "mode": mode, "screenshot_error": e["error"] }),
    }))
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "requires a private Xvfb display with -extension XTEST and no window manager"]
fn foreground_without_xtest_reports_permission() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    // This test supplies its own window list. Never overwrite a real desktop's.
    assert!(
        conn.query_tree(root)
            .unwrap()
            .reply()
            .unwrap()
            .children
            .is_empty()
    );
    let id = conn.generate_id().unwrap();
    let pid = std::process::id();
    conn.create_window(
        0,
        id,
        root,
        0,
        0,
        80,
        60,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(id).unwrap().check().unwrap();
    for (window, name, kind, value) in [
        (id, "_NET_WM_PID", AtomEnum::CARDINAL, pid),
        (root, "_NET_CLIENT_LIST_STACKING", AtomEnum::WINDOW, id),
    ] {
        let atom = conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        conn.change_property32(PropMode::REPLACE, window, atom, kind, &[value])
            .unwrap()
            .check()
            .unwrap();
    }
    let launched = Launched { pids: vec![pid] };
    let op = Op::Type {
        window: id.into(),
        text: "a".into(),
        foreground: true,
        per_key: false,
        screenshot: false,
    };
    assert_eq!(
        drive(&launched, op),
        Err(error(
            "permission",
            "the X server has no XTEST extension, so input can't be sent"
        ))
    );
    assert!(conn.poll_for_event().unwrap().is_none());
}

/// The op without bringing the app forward: whether it was done.
#[cfg(target_os = "macos")]
fn background(w: &Window, op: &Op) -> Result<bool, String> {
    native::background(w, op)
}

/// Never retry directed input through the global keyboard or pointer.
#[cfg(not(target_os = "macos"))]
fn background(w: &Window, op: &Op) -> Result<bool, String> {
    native::background(w, op).map(|()| true)
}

/// The op through the front (its app brought forward first): events at the
/// window's place, the pointer moving to it.
fn foreground(w: &Window, op: Op) -> Result<(), String> {
    match op {
        Op::Click {
            x,
            y,
            button,
            count,
            ..
        } => native::click(w, x, y, button, count),
        Op::Type { text, per_key, .. } => native::type_text(w, &text, per_key),
        Op::Key { keys, .. } => {
            parse_keys(&keys).and_then(|chords| chords.iter().try_for_each(|c| native::key(w, c)))
        }
        Op::Scroll {
            x: Some(x),
            y: Some(y),
            dy,
            ..
        } => native::scroll(w, x, y, dy),
        _ => Ok(()),
    }
}

fn inside(w: &Window, x: f64, y: f64) -> Result<(), Value> {
    if (0. ..w.width).contains(&x) && (0. ..w.height).contains(&y) {
        Ok(())
    } else {
        Err(error(
            "bad_op",
            format!(
                "{x},{y} is outside the window ({}×{}): use its screenshot's pixels",
                w.width, w.height
            ),
        ))
    }
}

/// Write `picture` (a window's scaled to its size, so its pixels are click
/// points) to the temporary folder as a JPEG.
fn save(mut picture: RgbImage, window: Option<&Window>) -> Result<Value, Value> {
    if let Some(w) = window
        && let Some((width, height)) = picture_size(picture.dimensions(), (w.width, w.height))
    {
        // Area averaging: fast, and sharp enough for text at these ratios.
        picture = image::imageops::thumbnail(&picture, width, height);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let path =
        std::env::temp_dir().join(format!("gentle-screen-{}-{stamp}.jpg", std::process::id()));
    let failed = |e: String| error("failed", e);
    let file = std::fs::File::create(&path).map_err(|e| failed(e.to_string()))?;
    let mut out = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(&picture)
        .map_err(|e| failed(e.to_string()))?;
    std::io::Write::flush(&mut out).map_err(|e| failed(e.to_string()))?;
    Ok(ok(json!({
        "path": path,
        "mime": "image/jpeg",
        "width": picture.width(),
        "height": picture.height(),
        "window": window.map(|w| w.id),
    })))
}

fn launch(
    launched: &mut Launched,
    command: Vec<String>,
    cwd: Option<String>,
    app: Option<&str>,
    wait: f64,
) -> Result<Value, Value> {
    let before: Vec<u64> = windows().unwrap_or_default().iter().map(|w| w.id).collect();
    let mut process = std::process::Command::new(&command[0]);
    process
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    detach(&mut process);
    let child = process
        .spawn()
        .map_err(|e| error("failed", format!("couldn't start {}: {e}", command[0])))?;
    let pid = child.id();
    launched.pids.push(pid);
    launched.save();
    let until = Instant::now() + Duration::from_secs_f64(wait.clamp(1., 120.));
    while Instant::now() < until {
        // Checked every 50 ms: a new window shows up within a frame or two
        // of the check that first can see it.
        std::thread::sleep(Duration::from_millis(50));
        let Ok(list) = native::windows() else {
            continue;
        };
        // The app's first new window: from the process started or a child
        // of it, or (when the command hands off, `open -a`) from `app`.
        let found = list.into_iter().find(|w| {
            !before.contains(&w.id)
                && (launched.allows(w.pid) || app.is_some_and(|app| matches(w, Some(app), None)))
        });
        if let Some(w) = found {
            if !launched.allows(w.pid) {
                launched.pids.push(w.pid);
                launched.save();
            }
            return Ok(ok(json!({ "pid": pid, "window": describe(&w, launched) })));
        }
    }
    Err(error(
        "timeout",
        format!(
            "{} started (pid {pid}) but showed no window in {wait} s; `gentle-screen windows` lists them",
            command[0]
        ),
    ))
}

#[cfg(unix)]
fn detach(process: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    // Its own process group: the agent's shell ending doesn't stop it.
    process.process_group(0);
}

#[cfg(windows)]
fn detach(process: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    use windows::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    process.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    // Windows hands every inheritable handle to the new process, even with
    // its stdio set to null: without this, the app would keep a copy of the
    // pipes the agent's tool reads this answer from, and the tool (and its
    // Stop) would wait until that app exits. Unix closes them on exec.
    for std in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain Win32 calls on this process's own standard handles.
        unsafe {
            if let Ok(handle) = GetStdHandle(std) {
                let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
}

/// Ask the app to end, as `kill <pid>` (SIGTERM) did, without spawning it.
#[cfg(unix)]
fn stop(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    // A pid of 0 or less would signal a whole process group.
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: a plain signal to one process `launch` started.
        unsafe { kill(pid, SIGTERM) };
    }
}

/// Ask the app (and the processes it started) to close their windows, as
/// `taskkill /PID <pid> /T` did, without spawning it.
#[cfg(windows)]
fn stop(pid: u32) {
    native::close(pid);
}

/// The processes `launch` started (`<data dir>/screen/launched.json`),
/// the only ones input may reach.
struct Launched {
    pids: Vec<u32>,
}

impl Launched {
    fn path() -> Option<PathBuf> {
        Some(
            crate::shared::data_dir::app()?
                .join("screen")
                .join("launched.json"),
        )
    }

    /// The list, without processes that ended.
    fn load() -> Self {
        let pids: Vec<u32> = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            pids: pids.into_iter().filter(|p| native::alive(*p)).collect(),
        }
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, serde_json::to_string(&self.pids).unwrap_or_default());
    }

    fn allows(&self, pid: u32) -> bool {
        may_drive(pid, &self.pids, native::parent)
    }
}
