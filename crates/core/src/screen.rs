//! Agents using desktop apps, as they use pages with `gentle-browser`: the
//! operations a `gentle-screen` command (or the `screen` tool) asks for —
//! launch an app, list windows, capture one, click, type and press keys in
//! it — how its command line reads, how a key chord is named, and which
//! path input takes (in the background or through the front). The
//! app runs them through the OS (`features/screen`); this module only reads,
//! decides and words them.
//!
//! Input only reaches apps `gentle-screen launch` started (and their child
//! processes), never an app the user is using: see [`may_drive`].

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Windows on screen, optionally only an app's (by name) or a process's.
    Windows {
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        pid: Option<u32>,
    },
    /// Start `command` and wait (up to `wait` seconds, 20 by default) for
    /// its first window. `app` names the app when the command hands off to
    /// another process (`open -a Calculator`).
    Launch {
        command: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        wait: Option<f64>,
    },
    /// A PNG of a window (by id), of an app's or a process's front window,
    /// or of the whole screen when none is named. Its pixels are the
    /// window's coordinates for `click`.
    Screenshot {
        #[serde(default)]
        window: Option<u64>,
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        pid: Option<u32>,
    },
    /// Click at `x`, `y` in the window (its screenshot's pixels).
    /// `foreground` (on every input op) skips the background path.
    /// `screenshot` (on every input op) answers the window's picture after
    /// the input too, saving the agent a second call.
    Click {
        window: u64,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
        #[serde(default = "one")]
        count: u8,
        #[serde(default)]
        foreground: bool,
        #[serde(default)]
        screenshot: bool,
    },
    /// Type `text` into the window's focused field. `per_key` sends one key
    /// event per character, for apps that read keys rather than text.
    Type {
        window: u64,
        text: String,
        #[serde(default)]
        per_key: bool,
        #[serde(default)]
        foreground: bool,
        #[serde(default)]
        screenshot: bool,
    },
    /// Press keys: `enter`, `cmd+s`, `ctrl+shift+tab`; several, spaced.
    Key {
        window: u64,
        keys: String,
        #[serde(default)]
        foreground: bool,
        #[serde(default)]
        screenshot: bool,
    },
    /// Scroll by `dy` (positive is down) at `x`, `y`, or the window's middle.
    Scroll {
        window: u64,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        dy: f64,
        #[serde(default)]
        foreground: bool,
        #[serde(default)]
        screenshot: bool,
    },
    /// Stop an app `launch` started.
    Quit { pid: u32 },
}

fn one() -> u8 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

impl Op {
    /// The window an input op drives.
    pub fn input_window(&self) -> Option<u64> {
        match self {
            Op::Click { window, .. }
            | Op::Type { window, .. }
            | Op::Key { window, .. }
            | Op::Scroll { window, .. } => Some(*window),
            _ => None,
        }
    }

    /// The window-relative point an input op lands on in a `width`×`height`
    /// window (a scroll without one, its middle), so input waits until no
    /// other app's window covers it. Typing and keys go to the focused
    /// window wherever it is: `None`.
    pub fn point(&self, width: f64, height: f64) -> Option<(f64, f64)> {
        match *self {
            Op::Click { x, y, .. } => Some((x, y)),
            Op::Scroll { x, y, .. } => Some((x.unwrap_or(width / 2.), y.unwrap_or(height / 2.))),
            _ => None,
        }
    }

    /// Whether an input op asked for the foreground path only
    /// (`--foreground`, `"foreground": true`).
    pub fn foreground_only(&self) -> bool {
        match self {
            Op::Click { foreground, .. }
            | Op::Type { foreground, .. }
            | Op::Key { foreground, .. }
            | Op::Scroll { foreground, .. } => *foreground,
            _ => false,
        }
    }

    /// Whether an input op asks for the window's picture after it.
    pub fn wants_screenshot(&self) -> bool {
        match self {
            Op::Click { screenshot, .. }
            | Op::Type { screenshot, .. }
            | Op::Key { screenshot, .. }
            | Op::Scroll { screenshot, .. } => *screenshot,
            _ => false,
        }
    }
}

/// `text` in pieces of at most `max_units` UTF-16 code units (what one key
/// event carries), never splitting a character; a character longer than
/// `max_units` is a piece of its own.
pub fn text_chunks(text: &str, max_units: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let (mut start, mut units) = (0, 0);
    for (at, c) in text.char_indices() {
        if units > 0 && units + c.len_utf16() > max_units {
            chunks.push(&text[start..at]);
            (start, units) = (at, 0);
        }
        units += c.len_utf16();
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

/// The size a capture of `captured` pixels is scaled to so its pixels are
/// the window's coordinates (`window`, rounded, at least 1), or `None` when
/// it already is.
pub fn picture_size(captured: (u32, u32), window: (f64, f64)) -> Option<(u32, u32)> {
    let size = (
        window.0.round().max(1.) as u32,
        window.1.round().max(1.) as u32,
    );
    (size != captured).then_some(size)
}

/// One window, as `windows` lists it. Coordinates are the OS's for input
/// (points on macOS, pixels on Windows and Linux), top-left origin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: u64,
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The answer the command prints: `{"ok": …}` or `{"error": {kind, message}}`.
pub fn ok(value: Value) -> Value {
    json!({ "ok": value })
}

pub fn error(kind: &str, message: impl Into<String>) -> Value {
    json!({ "error": { "kind": kind, "message": message.into() } })
}

/// Whether input may reach a window of `pid`: it is a process `launch`
/// started, or one of their children (`parent` names a process's parent).
/// Everything else is the user's.
pub fn may_drive(pid: u32, launched: &[u32], parent: impl Fn(u32) -> Option<u32>) -> bool {
    let mut current = Some(pid);
    // A process tree is shallow; the bound only guards a cycle.
    for _ in 0..64 {
        let Some(p) = current else {
            return false;
        };
        if launched.contains(&p) {
            return true;
        }
        if p <= 1 {
            return false;
        }
        current = parent(p).filter(|parent| *parent != p);
    }
    false
}

/// Window `id` from `windows` (frontmost first) once input at `point`
/// (window-relative) would reach it: no window of another process listed
/// before it covers that point. An app the OS already calls active still
/// has its windows reordered a few frames later, and a click sent before
/// that lands on the window that was over it.
pub fn in_front(windows: &[Window], id: u64, point: (f64, f64)) -> Option<&Window> {
    let at = windows.iter().position(|w| w.id == id)?;
    let target = &windows[at];
    let (x, y) = (target.x + point.0, target.y + point.1);
    let covers =
        |w: &Window| (w.x..w.x + w.width).contains(&x) && (w.y..w.y + w.height).contains(&y);
    windows[..at]
        .iter()
        .all(|w| w.pid == target.pid || !covers(w))
        .then_some(target)
}

/// The window `windows` names by app (case-insensitive substring of the
/// app's name) or pid: the first one listed, which is the frontmost.
pub fn pick<'a>(windows: &'a [Window], app: Option<&str>, pid: Option<u32>) -> Option<&'a Window> {
    windows.iter().find(|w| matches(w, app, pid))
}

/// `w` belongs to `app` (case-insensitive substring) and `pid`, when given.
pub fn matches(w: &Window, app: Option<&str>, pid: Option<u32>) -> bool {
    app.is_none_or(|app| w.app.to_lowercase().contains(&app.to_lowercase()))
        && pid.is_none_or(|pid| w.pid == pid)
}

// ── Keys ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    /// ⌘ on macOS; the Windows key elsewhere.
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A character key, lowercase (`a`, `1`, `/`).
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// F1–F12.
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: Modifiers,
    pub key: Key,
}

/// `cmd+shift+s`, `Enter`, `ctrl+tab`: modifiers then one key, joined by
/// `+`. `meta`/`super`/`win` read as cmd, `option`/`opt` as alt, `control`
/// as ctrl.
pub fn parse_chord(text: &str) -> Result<Chord, String> {
    let bad = || format!("not a key: {text}");
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let (key, mods) = parts.split_last().ok_or_else(bad)?;
    let mut modifiers = Modifiers::default();
    for m in mods {
        match m.to_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "win" => modifiers.cmd = true,
            "ctrl" | "control" => modifiers.ctrl = true,
            "alt" | "option" | "opt" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            _ => return Err(bad()),
        }
    }
    let lower = key.to_lowercase();
    let key = match lower.as_str() {
        "enter" | "return" => Key::Enter,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "space" => Key::Space,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        f if f.len() >= 2
            && f.starts_with('f')
            && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
        {
            Key::F(f[1..].parse().map_err(|_| bad())?)
        }
        _ => {
            let mut chars = lower.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_whitespace() => Key::Char(c),
                _ => return Err(bad()),
            }
        }
    };
    Ok(Chord { modifiers, key })
}

/// Every chord in `keys` (space-separated).
pub fn parse_keys(keys: &str) -> Result<Vec<Chord>, String> {
    let chords: Result<Vec<Chord>, String> = keys.split_whitespace().map(parse_chord).collect();
    match chords {
        Ok(c) if c.is_empty() => Err("no keys given".into()),
        other => other,
    }
}

// ── Which path input takes (macOS) ──────────────────────────────────────────

/// The path an input op took, in its answer. `background`: Accessibility or
/// events posted to the app's process, with the app left behind and the
/// user's pointer where it was. `foreground`: the app brought to the front
/// and events at the window's place (the pointer moves).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Background,
    Foreground,
}

/// An Accessibility element, as a background click sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AxElement {
    pub role: String,
    pub subrole: String,
    /// It offers `AXPress`.
    pub pressable: bool,
    /// Its `AXFocused` is settable.
    pub focusable: bool,
}

/// What a click does without the foreground: press element `n` of the
/// chain, focus the first (a text input, caret at the point), or nothing
/// (the foreground path clicks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickRoute {
    Press(usize),
    Focus,
    Foreground,
}

/// How many elements, from the one at the point up through its parents,
/// a click looks at for a control to press.
pub const CLICK_DEPTH: usize = 5;

/// Whether an Accessibility action or value that answered `code` may have
/// run. An error doesn't prove it didn't (a press that opens a menu, or a
/// slow handler, times out after acting: `kAXErrorCannotComplete`), so only
/// the errors that say it never reached the element leave it unsent:
/// IllegalArgument, InvalidUIElement, AttributeUnsupported,
/// ActionUnsupported, NotImplemented and APIDisabled.
pub fn ax_action_sent(code: i32) -> bool {
    !matches!(code, -25201 | -25202 | -25205 | -25206 | -25208 | -25211)
}

/// Controls a press actuates. Web content gives `AXPress` to any clickable
/// `AXGroup` too (VS Code's editor lines): pressing one reports success and
/// does nothing a click would (no focus, no caret), so those aren't here.
const CONTROLS: [&str; 8] = [
    "AXButton",
    "AXRadioButton",
    "AXCheckBox",
    "AXLink",
    "AXMenuItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXDisclosureTriangle",
];
const TEXT_INPUTS: [&str; 4] = ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"];
/// Roles whose press would act on a whole region, not a control: the walk
/// up from the element at the point stops there.
const CONTAINERS: [&str; 5] = [
    "AXWindow",
    "AXWebArea",
    "AXApplication",
    "AXScrollArea",
    "AXSplitGroup",
];
/// A window's title-bar buttons. Pressing one through Accessibility
/// actuates it for real: the green one entered full screen, which switched
/// Spaces and brought the app forward.
const TITLE_BAR: [&str; 4] = [
    "AXCloseButton",
    "AXMinimizeButton",
    "AXZoomButton",
    "AXFullScreenButton",
];

/// Whether `role` is a control a press actuates.
pub fn is_control(role: &str) -> bool {
    CONTROLS.contains(&role)
}

/// Whether `role` takes text (focus and caret through Accessibility).
pub fn is_text_input(role: &str) -> bool {
    TEXT_INPUTS.contains(&role)
}

/// Whether a click may have a background route: a single left click.
/// Accessibility has no right, middle or double click, and posted mouse
/// clicks don't act in an app that isn't active.
pub fn may_click_in_background(button: Button, count: u8) -> bool {
    button == Button::Left && count <= 1
}

/// The background route of a click, from the element at the point and its
/// parents (`chain`, at most [`CLICK_DEPTH`] are read): the first pressable
/// control up to a region (never a title-bar button), else the text input
/// at the point, else none (the foreground clicks).
pub fn click_route(button: Button, count: u8, chain: &[AxElement]) -> ClickRoute {
    if !may_click_in_background(button, count) {
        return ClickRoute::Foreground;
    }
    for (n, el) in chain.iter().take(CLICK_DEPTH).enumerate() {
        if CONTAINERS.contains(&el.role.as_str()) {
            break;
        }
        if TITLE_BAR.contains(&el.subrole.as_str()) {
            return ClickRoute::Foreground;
        }
        if is_control(&el.role) && el.pressable {
            return ClickRoute::Press(n);
        }
    }
    match chain.first() {
        Some(el) if is_text_input(&el.role) && el.focusable => ClickRoute::Focus,
        _ => ClickRoute::Foreground,
    }
}

/// Where a click in a text input puts the caret: `character` is
/// Accessibility's answer for the point (`AXRangeForPosition`: location and
/// length), `text_len` the input's length in UTF-16 units. Before that
/// character; past the text (below its last line) the answer has no
/// character, `(0, 0)`, and a click there puts the caret at the end.
pub fn caret_at(character: (i64, i64), text_len: i64) -> i64 {
    match character {
        (location, length) if length > 0 => location,
        _ => text_len,
    }
}

/// Whether `chords` can go to the app's process in the background: none
/// holds ⌘. Menu key equivalents (⌘A, ⌘S) only run in the active app, so
/// one ⌘ chord sends the whole op through the front.
pub fn keys_in_background(chords: &[Chord]) -> bool {
    chords.iter().all(|c| !c.modifiers.cmd)
}

// ── The command line ────────────────────────────────────────────────────────

pub const USAGE: &str = "\
gentle-screen: launch desktop apps, look at their windows and use them

  gentle-screen launch [--app NAME] [--wait S] [--cwd DIR] -- <command…>
  gentle-screen windows [--app NAME] [--pid N]
  gentle-screen screenshot [--window ID | --app NAME | --pid N]   (the whole screen without one)
  gentle-screen click <window> <x> <y> [--right] [--double] [--foreground] [--screenshot]
  gentle-screen type <window> <text> [--per-key] [--foreground] [--screenshot]
  gentle-screen key <window> <keys> [--foreground] [--screenshot]   enter, cmd+s, ctrl+shift+tab (several, spaced)
  gentle-screen scroll <window> <dy> [--at X,Y] [--foreground] [--screenshot]
  gentle-screen quit <pid>
  gentle-screen --json '<op>'

x and y are pixels of that window's screenshot. Input only reaches apps
`launch` started. Windows and Linux (X11/XWayland) send background events
without moving your pointer or asking for focus. Apps can ignore events;
there is no automatic foreground retry. On macOS input runs in the background when it
can (your pointer and front app stay), else brings it to the front and
moves the pointer; each answer says which: \"mode\": \"background\" or
\"foreground\". --foreground always brings it to the front. --screenshot
answers the window's picture after the input as well; --per-key types one
key event per character. Pictures are JPEG files in the temporary folder.
Answers {\"ok\": …} or {\"error\": {\"kind\", \"message\"}} (exit 1).";

/// The op in `gentle-screen`'s arguments.
pub fn parse_args(args: &[String]) -> Result<Op, String> {
    // `launch … -- command`: everything after `--` is the command.
    let (args, command) = match args.iter().position(|a| a == "--") {
        Some(at) => (&args[..at], args[at + 1..].to_vec()),
        None => (args, Vec::new()),
    };
    let mut words: Vec<&str> = Vec::new();
    let mut flags: Vec<(&str, Option<&str>)> = Vec::new();
    let valued = [
        "--app", "--pid", "--window", "--wait", "--cwd", "--at", "--json",
    ];
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if valued.contains(&arg) {
            flags.push((arg, args.get(i + 1).map(String::as_str)));
            i += 2;
        } else if arg.starts_with("--") && arg.len() > 2 {
            flags.push((arg, None));
            i += 1;
        } else {
            words.push(arg);
            i += 1;
        }
    }
    let flag = |name: &str| flags.iter().find(|(f, _)| *f == name).and_then(|(_, v)| *v);
    let has = |name: &str| flags.iter().any(|(f, _)| *f == name);
    if let Some(json) = flag("--json") {
        return serde_json::from_str(json).map_err(|e| format!("--json: {e}"));
    }
    let usage = || USAGE.to_string();
    let word = |n: usize| words.get(n).copied().ok_or_else(usage);
    let number = |text: &str, what: &str| -> Result<f64, String> {
        text.parse::<f64>()
            .map_err(|_| format!("{what} must be a number"))
    };
    let window = || -> Result<u64, String> {
        word(1)?
            .parse()
            .map_err(|_| "the window is its id, from `gentle-screen windows`".to_string())
    };
    let pid = |text: Option<&str>| -> Result<Option<u32>, String> {
        text.map(|p| {
            p.parse()
                .map_err(|_| "--pid takes a process id".to_string())
        })
        .transpose()
    };
    match word(0)? {
        "windows" => Ok(Op::Windows {
            app: flag("--app").map(str::to_string),
            pid: pid(flag("--pid"))?,
        }),
        "launch" => {
            if command.is_empty() {
                return Err("launch needs a command after `--`".into());
            }
            Ok(Op::Launch {
                command,
                cwd: flag("--cwd").map(str::to_string),
                app: flag("--app").map(str::to_string),
                wait: flag("--wait").map(|w| number(w, "--wait")).transpose()?,
            })
        }
        "screenshot" => Ok(Op::Screenshot {
            window: flag("--window")
                .map(|w| {
                    w.parse()
                        .map_err(|_| "--window takes a window id".to_string())
                })
                .transpose()?,
            app: flag("--app").map(str::to_string),
            pid: pid(flag("--pid"))?,
        }),
        "click" => Ok(Op::Click {
            window: window()?,
            x: number(word(2)?, "x")?,
            y: number(word(3)?, "y")?,
            button: if has("--right") {
                Button::Right
            } else if has("--middle") {
                Button::Middle
            } else {
                Button::Left
            },
            count: if has("--double") { 2 } else { 1 },
            foreground: has("--foreground"),
            screenshot: has("--screenshot"),
        }),
        "type" => Ok(Op::Type {
            window: window()?,
            text: words
                .get(2..)
                .filter(|w| !w.is_empty())
                .ok_or_else(usage)?
                .join(" "),
            foreground: has("--foreground"),
            per_key: has("--per-key"),
            screenshot: has("--screenshot"),
        }),
        "key" => {
            let keys = words
                .get(2..)
                .filter(|w| !w.is_empty())
                .ok_or_else(usage)?
                .join(" ");
            parse_keys(&keys)?;
            Ok(Op::Key {
                window: window()?,
                keys,
                foreground: has("--foreground"),
                screenshot: has("--screenshot"),
            })
        }
        "scroll" => {
            let at = flag("--at")
                .map(|at| {
                    let (x, y) = at.split_once(',').ok_or("--at takes X,Y")?;
                    Ok::<_, String>((number(x.trim(), "x")?, number(y.trim(), "y")?))
                })
                .transpose()?;
            Ok(Op::Scroll {
                window: window()?,
                dy: number(word(2)?, "dy")?,
                x: at.map(|a| a.0),
                y: at.map(|a| a.1),
                foreground: has("--foreground"),
                screenshot: has("--screenshot"),
            })
        }
        "quit" => Ok(Op::Quit {
            pid: word(1)?
                .parse()
                .map_err(|_| "quit takes a process id".to_string())?,
        }),
        _ => Err(usage()),
    }
}

#[cfg(test)]
mod tests {
    /// An Accessibility error doesn't prove the action didn't run: only the
    /// errors that say it never reached the element leave it unsent.
    #[test]
    fn only_refusals_leave_an_accessibility_action_unsent() {
        assert!(ax_action_sent(0));
        // kAXErrorCannotComplete: a press that opened a menu timed out.
        assert!(ax_action_sent(-25204));
        assert!(ax_action_sent(-25200));
        for refused in [-25201, -25202, -25205, -25206, -25208, -25211] {
            assert!(!ax_action_sent(refused), "{refused}");
        }
    }

    #[test]
    fn foreground_must_be_a_boolean() {
        let bad = r#"{"op":"click","window":1,"x":1,"y":1,"foreground":"yes"}"#;
        assert!(serde_json::from_str::<Op>(bad).is_err());
        let scroll = r#"{"op":"scroll","window":1,"dy":3,"foreground":true}"#;
        assert!(
            serde_json::from_str::<Op>(scroll)
                .unwrap()
                .foreground_only()
        );
    }

    #[test]
    fn mode_answers_in_snake_case() {
        assert_eq!(
            serde_json::to_value(Mode::Background).unwrap(),
            "background"
        );
        assert_eq!(
            serde_json::to_value(Mode::Foreground).unwrap(),
            "foreground"
        );
    }

    #[test]
    fn nested_title_bar_buttons_stay_in_the_foreground() {
        let chain = [
            el("AXStaticText", "", false, false),
            el("AXButton", "AXFullScreenButton", true, false),
            el("AXWindow", "", false, false),
        ];
        assert_eq!(click_route(Button::Left, 1, &chain), ClickRoute::Foreground);
    }

    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn the_command_line_reads_each_op() {
        assert_eq!(
            parse_args(&args(
                "launch --app Calculator --wait 5 -- open -a Calculator"
            ))
            .unwrap(),
            Op::Launch {
                command: vec!["open".into(), "-a".into(), "Calculator".into()],
                cwd: None,
                app: Some("Calculator".into()),
                wait: Some(5.),
            }
        );
        assert!(parse_args(&args("launch --app X")).is_err());
        assert_eq!(
            parse_args(&args("click 42 10 20.5 --double")).unwrap(),
            Op::Click {
                window: 42,
                x: 10.,
                y: 20.5,
                button: Button::Left,
                count: 2,
                foreground: false,
                screenshot: false,
            }
        );
        assert_eq!(
            parse_args(&args("type 42 hello world")).unwrap(),
            Op::Type {
                window: 42,
                text: "hello world".into(),
                foreground: false,
                per_key: false,
                screenshot: false,
            }
        );
        assert!(parse_args(&args("key 42 cmd+nope+s")).is_err());
        assert_eq!(
            parse_args(&args("scroll 42 300 --at 5,6")).unwrap(),
            Op::Scroll {
                window: 42,
                x: Some(5.),
                y: Some(6.),
                dy: 300.,
                foreground: false,
                screenshot: false,
            }
        );
        assert_eq!(
            parse_args(&args("screenshot --app Safari")).unwrap(),
            Op::Screenshot {
                window: None,
                app: Some("Safari".into()),
                pid: None
            }
        );
        assert!(parse_args(&args("click notanid 1 2")).is_err());
        let json = r#"{"op":"click","window":7,"x":1,"y":2}"#;
        assert_eq!(
            serde_json::from_str::<Op>(json).unwrap(),
            Op::Click {
                window: 7,
                x: 1.,
                y: 2.,
                button: Button::Left,
                count: 1,
                foreground: false,
                screenshot: false,
            }
        );
    }

    #[test]
    fn foreground_forces_the_foreground_path_on_every_input_op() {
        assert_eq!(
            parse_args(&args("click 42 10 20 --foreground")).unwrap(),
            Op::Click {
                window: 42,
                x: 10.,
                y: 20.,
                button: Button::Left,
                count: 1,
                foreground: true,
                screenshot: false,
            }
        );
        for line in [
            "type 42 hi --foreground",
            "key 42 enter --foreground",
            "scroll 42 300 --foreground",
        ] {
            assert!(parse_args(&args(line)).unwrap().foreground_only(), "{line}");
        }
        // The flag is not part of the text.
        assert_eq!(
            parse_args(&args("type 42 hi --foreground")).unwrap(),
            Op::Type {
                window: 42,
                text: "hi".into(),
                per_key: false,
                foreground: true,
                screenshot: false,
            }
        );
        // Without it, the background path is tried first.
        for line in ["click 42 1 2", "type 42 hi", "key 42 enter", "scroll 42 3"] {
            assert!(
                !parse_args(&args(line)).unwrap().foreground_only(),
                "{line}"
            );
        }
        // The `screen` tool's option.
        let json = r#"{"op":"key","window":7,"keys":"enter","foreground":true}"#;
        assert!(serde_json::from_str::<Op>(json).unwrap().foreground_only());
        let json = r#"{"op":"type","window":7,"text":"x"}"#;
        assert!(!serde_json::from_str::<Op>(json).unwrap().foreground_only());
        // Ops that send no input ignore it.
        let json = r#"{"op":"windows","foreground":true}"#;
        assert!(!serde_json::from_str::<Op>(json).unwrap().foreground_only());
        assert!(USAGE.contains("--foreground"));
    }

    fn el(role: &str, subrole: &str, pressable: bool, focusable: bool) -> AxElement {
        AxElement {
            role: role.into(),
            subrole: subrole.into(),
            pressable,
            focusable,
        }
    }

    #[test]
    fn a_left_click_presses_the_control_at_the_point_or_a_parent() {
        assert_eq!(
            click_route(Button::Left, 1, &[el("AXButton", "", true, false)]),
            ClickRoute::Press(0)
        );
        // VS Code's activity bar: the text inside a radio button.
        let chain = [
            el("AXStaticText", "", false, false),
            el("AXGroup", "", false, false),
            el("AXRadioButton", "", true, false),
        ];
        assert_eq!(click_route(Button::Left, 1, &chain), ClickRoute::Press(2));
        for role in [
            "AXButton",
            "AXRadioButton",
            "AXCheckBox",
            "AXLink",
            "AXMenuItem",
            "AXMenuButton",
            "AXPopUpButton",
            "AXDisclosureTriangle",
        ] {
            assert!(is_control(role), "{role}");
            assert_eq!(
                click_route(Button::Left, 1, &[el(role, "", true, false)]),
                ClickRoute::Press(0),
                "{role}"
            );
        }
        // A control without AXPress: its parent may have one.
        let chain = [
            el("AXButton", "", false, false),
            el("AXCheckBox", "", true, false),
        ];
        assert_eq!(click_route(Button::Left, 1, &chain), ClickRoute::Press(1));
    }

    #[test]
    fn title_bar_buttons_are_never_pressed_in_the_background() {
        // The green button entered full screen and switched Spaces.
        for subrole in [
            "AXCloseButton",
            "AXMinimizeButton",
            "AXZoomButton",
            "AXFullScreenButton",
        ] {
            assert_eq!(
                click_route(Button::Left, 1, &[el("AXButton", subrole, true, false)]),
                ClickRoute::Foreground,
                "{subrole}"
            );
            // Nor a control around one.
            let chain = [
                el("AXButton", subrole, true, false),
                el("AXButton", "", true, false),
            ];
            assert_eq!(
                click_route(Button::Left, 1, &chain),
                ClickRoute::Foreground,
                "{subrole}"
            );
        }
    }

    #[test]
    fn a_click_in_a_text_input_focuses_it() {
        for role in ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"] {
            assert!(is_text_input(role), "{role}");
            assert_eq!(
                click_route(Button::Left, 1, &[el(role, "", false, true)]),
                ClickRoute::Focus,
                "{role}"
            );
            // Not focusable: the foreground clicks.
            assert_eq!(
                click_route(Button::Left, 1, &[el(role, "", false, false)]),
                ClickRoute::Foreground,
                "{role}"
            );
        }
        // Only the element at the point is focused, not a parent.
        let chain = [
            el("AXStaticText", "", false, false),
            el("AXTextArea", "", false, true),
        ];
        assert_eq!(click_route(Button::Left, 1, &chain), ClickRoute::Foreground);
        assert!(!is_text_input("AXGroup") && !is_control("AXGroup"));
    }

    #[test]
    fn other_clicks_fall_back_to_the_foreground() {
        let button = [el("AXButton", "", true, false)];
        // Right, middle and double clicks: AX has no press for them.
        assert_eq!(
            click_route(Button::Right, 1, &button),
            ClickRoute::Foreground
        );
        assert_eq!(
            click_route(Button::Middle, 1, &button),
            ClickRoute::Foreground
        );
        assert_eq!(
            click_route(Button::Left, 2, &button),
            ClickRoute::Foreground
        );
        // Nothing found at the point.
        assert_eq!(click_route(Button::Left, 1, &[]), ClickRoute::Foreground);
        // Web content's pressable groups do nothing a click would.
        assert_eq!(
            click_route(Button::Left, 1, &[el("AXGroup", "", true, false)]),
            ClickRoute::Foreground
        );
        // The walk up stops at a region: a press there acts on all of it.
        for container in [
            "AXWindow",
            "AXWebArea",
            "AXApplication",
            "AXScrollArea",
            "AXSplitGroup",
        ] {
            let chain = [
                el("AXGroup", "", true, false),
                el(container, "", true, false),
                el("AXButton", "", true, false),
            ];
            assert_eq!(
                click_route(Button::Left, 1, &chain),
                ClickRoute::Foreground,
                "{container}"
            );
        }
        // At most CLICK_DEPTH elements are looked at.
        let mut chain = vec![el("AXGroup", "", false, false); CLICK_DEPTH];
        chain.push(el("AXButton", "", true, false));
        assert_eq!(click_route(Button::Left, 1, &chain), ClickRoute::Foreground);
        chain.remove(0);
        assert_eq!(
            click_route(Button::Left, 1, &chain),
            ClickRoute::Press(CLICK_DEPTH - 1)
        );
    }

    #[test]
    fn input_ops_can_answer_the_window_picture_too() {
        for line in [
            "click 42 10 20 --screenshot",
            "type 42 hi --screenshot",
            "key 42 enter --screenshot",
            "scroll 42 100 --screenshot",
        ] {
            let op = parse_args(&args(line)).unwrap();
            assert!(op.wants_screenshot(), "{line}");
            assert_eq!(op.input_window(), Some(42), "{line}");
        }
        for line in [
            "click 42 10 20",
            "type 42 hi",
            "key 42 enter",
            "scroll 42 100",
            "screenshot --window 42",
        ] {
            assert!(
                !parse_args(&args(line)).unwrap().wants_screenshot(),
                "{line}"
            );
        }
        // The flags aren't typed, and they combine with --foreground.
        assert_eq!(
            parse_args(&args(
                "type 42 hi there --screenshot --per-key --foreground"
            ))
            .unwrap(),
            Op::Type {
                window: 42,
                text: "hi there".into(),
                per_key: true,
                foreground: true,
                screenshot: true,
            }
        );
        let json = r#"{"op":"key","window":7,"keys":"enter","screenshot":true}"#;
        assert!(serde_json::from_str::<Op>(json).unwrap().wants_screenshot());
        let json = r#"{"op":"type","window":7,"text":"x"}"#;
        assert_eq!(
            serde_json::from_str::<Op>(json).unwrap(),
            Op::Type {
                window: 7,
                text: "x".into(),
                per_key: false,
                foreground: false,
                screenshot: false,
            }
        );
    }

    #[test]
    fn the_caret_goes_before_the_character_at_the_point_or_after_the_text() {
        // TextEdit: "line two" is 20..28, its newline 28; the click's
        // character comes back with length 1.
        assert_eq!(caret_at((25, 1), 44), 25);
        // Right of a line's text: its newline, so the line's end.
        assert_eq!(caret_at((28, 1), 44), 28);
        assert_eq!(caret_at((0, 1), 44), 0);
        // Below the text no character answers (0, 0): a click there puts
        // the caret at the end, not the start.
        assert_eq!(caret_at((0, 0), 44), 44);
        // An empty field.
        assert_eq!(caret_at((0, 0), 0), 0);
    }

    #[test]
    fn keys_without_cmd_go_to_the_process_and_cmd_needs_the_front() {
        let keys = |k: &str| keys_in_background(&parse_keys(k).unwrap());
        assert!(keys("enter"));
        assert!(keys("escape right shift+left"));
        assert!(keys("ctrl+a alt+x ctrl+shift+tab f5"));
        // Menu key equivalents run only in the active app.
        assert!(!keys("cmd+a"));
        assert!(!keys("cmd+shift+s"));
        // One ⌘ chord sends the whole op through the front.
        assert!(!keys("enter cmd+s"));
    }

    #[test]
    fn text_goes_in_chunks_that_keep_characters_whole() {
        assert_eq!(text_chunks("hello world", 4), ["hell", "o wo", "rld"]);
        // 😀 is two UTF-16 units: never split, and alone when it can't fit.
        assert_eq!(text_chunks("a😀b", 2), ["a", "😀", "b"]);
        assert_eq!(text_chunks("😀", 1), ["😀"]);
        assert_eq!(text_chunks("ñandú", 20), ["ñandú"]);
        assert!(text_chunks("", 20).is_empty());
        let long = "x".repeat(45);
        assert_eq!(
            text_chunks(&long, 20)
                .iter()
                .map(|c| c.len())
                .collect::<Vec<_>>(),
            [20, 20, 5]
        );
    }

    #[test]
    fn a_picture_is_scaled_only_when_its_pixels_differ_from_the_window() {
        assert_eq!(picture_size((230, 408), (230., 408.)), None);
        // A Retina capture: twice the window's points.
        assert_eq!(picture_size((460, 816), (230., 408.)), Some((230, 408)));
        assert_eq!(picture_size((1001, 600), (500.4, 300.6)), Some((500, 301)));
        assert_eq!(picture_size((500, 301), (500.4, 300.6)), None);
        assert_eq!(picture_size((10, 10), (0.2, 0.)), Some((1, 1)));
    }

    #[test]
    fn chords_read_modifiers_then_a_key() {
        let chord = parse_chord("Cmd+Shift+S").unwrap();
        assert!(chord.modifiers.cmd && chord.modifiers.shift && !chord.modifiers.ctrl);
        assert_eq!(chord.key, Key::Char('s'));
        assert_eq!(parse_chord("enter").unwrap().key, Key::Enter);
        assert_eq!(parse_chord("ctrl+F5").unwrap().key, Key::F(5));
        assert_eq!(parse_chord("/").unwrap().key, Key::Char('/'));
        assert!(parse_chord("hyper+a").is_err());
        assert!(parse_chord("abc").is_err());
        assert_eq!(parse_keys("tab tab enter").unwrap().len(), 3);
        assert!(parse_keys("  ").is_err());
    }

    #[test]
    fn input_reaches_launched_apps_and_their_children_only() {
        // 100 launched 200, which started 300; 500 is the user's.
        let parent = |pid: u32| match pid {
            300 => Some(200),
            200 => Some(100),
            100 | 500 => Some(1),
            _ => None,
        };
        assert!(may_drive(100, &[100], parent));
        assert!(may_drive(300, &[100], parent));
        assert!(!may_drive(500, &[100], parent));
        assert!(!may_drive(500, &[], parent));
        // A loop in a broken process table ends.
        assert!(!may_drive(7, &[100], |p| Some(p + 1)));
    }

    #[test]
    fn a_window_is_in_front_once_no_other_app_covers_it() {
        let w = |id, pid, x, y, width, height| Window {
            id,
            pid,
            app: String::new(),
            title: String::new(),
            x,
            y,
            width,
            height,
        };
        let target = w(1, 10, 100., 100., 200., 300.);
        let at = (20., 30.);
        // Another app's window over the point: not yet.
        let cover = w(2, 20, 0., 0., 400., 400.);
        assert_eq!(in_front(&[cover.clone(), target.clone()], 1, at), None);
        // Reordered: in front, as it is now.
        let list = [target.clone(), cover];
        assert_eq!(in_front(&list, 1, at), Some(&target));
        // Another app's window over part of it, not the point (an
        // always-on-top one stays there): the point is reachable.
        let corner = w(3, 20, 250., 350., 100., 100.);
        let list = [corner.clone(), target.clone()];
        assert_eq!(in_front(&list, 1, at), Some(&target));
        // The same window over the point (screen 260, 360).
        assert_eq!(in_front(&list, 1, (160., 260.)), None);
        // Its own app's windows above it don't count.
        let own = w(4, 10, 0., 0., 400., 400.);
        assert_eq!(in_front(&[own, target.clone()], 1, at), Some(&target));
        assert_eq!(in_front(&[target], 9, at), None);
    }

    #[test]
    fn only_input_at_a_point_waits_for_the_window_to_be_uncovered() {
        let op = |line: &str| parse_args(&args(line)).unwrap();
        assert_eq!(op("click 42 10 20").point(200., 100.), Some((10., 20.)));
        assert_eq!(
            op("scroll 42 100 --at 5,6").point(200., 100.),
            Some((5., 6.))
        );
        assert_eq!(op("scroll 42 100").point(200., 100.), Some((100., 50.)));
        // Keys and text go to the focused window: no point to uncover.
        assert_eq!(op("type 42 hi").point(200., 100.), None);
        assert_eq!(op("key 42 enter").point(200., 100.), None);
    }

    #[test]
    fn windows_are_picked_by_app_or_pid() {
        let w = |id, pid, app: &str| Window {
            id,
            pid,
            app: app.into(),
            title: String::new(),
            x: 0.,
            y: 0.,
            width: 1.,
            height: 1.,
        };
        let list = [
            w(1, 10, "Finder"),
            w(2, 20, "Calculator"),
            w(3, 20, "Calculator"),
        ];
        assert_eq!(pick(&list, Some("calc"), None).map(|w| w.id), Some(2));
        assert_eq!(pick(&list, None, Some(10)).map(|w| w.id), Some(1));
        assert_eq!(pick(&list, Some("finder"), Some(20)), None);
    }
}
