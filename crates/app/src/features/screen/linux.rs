//! `gentle-screen` on Linux: X11 (or XWayland) through x11rb. Windows are
//! the window manager's client list, captures are the root window's pixels
//! under a window (what a compositor shows), and input uses directed events
//! or, only in the foreground, XTEST.

use std::time::{Duration, Instant};

use gentle_core::screen::{Button, Chord, Key, Modifiers, Op, Window, parse_keys};
use image::RgbImage;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ButtonPressEvent, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, EventMask, ImageFormat, ImageOrder, KeyButMask, KeyPressEvent, MapState,
    StackMode,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

#[cfg(test)]
#[path = "linux/tests.rs"]
mod tests;

/// An X connection and its first screen's root window.
struct Display {
    conn: RustConnection,
    root: xproto::Window,
    width: u16,
    height: u16,
}

fn x(e: impl std::fmt::Display) -> String {
    format!("X11: {e}")
}

fn connect() -> Result<Display, String> {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return Err("gentle-screen needs an X11 session (or XWayland)".into());
    }
    let (conn, screen) = x11rb::connect(None).map_err(x)?;
    let s = &conn.setup().roots[screen];
    let (root, width, height) = (s.root, s.width_in_pixels, s.height_in_pixels);
    Ok(Display {
        conn,
        root,
        width,
        height,
    })
}

impl Display {
    fn atom(&self, name: &str) -> Result<Atom, String> {
        Ok(self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(x)?
            .reply()
            .map_err(x)?
            .atom)
    }

    /// A property's raw value, or `None` when the window has none.
    fn property(
        &self,
        window: xproto::Window,
        name: impl Into<Atom>,
        kind: impl Into<Atom>,
    ) -> Option<xproto::GetPropertyReply> {
        let reply = self
            .conn
            .get_property(false, window, name, kind, 0, u32::MAX / 4)
            .ok()?
            .reply()
            .ok()?;
        (reply.format != 0).then_some(reply)
    }

    /// Wait until the server has handled every request sent.
    fn sync(&self) -> Result<(), String> {
        self.conn.get_input_focus().map_err(x)?.reply().map_err(x)?;
        Ok(())
    }

    fn fake(&self, kind: u8, detail: u8, x_: i16, y: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x_, y, 0)
            .map_err(x)?;
        Ok(())
    }

    /// A key (keycode) down or up.
    fn press(&self, code: u8, down: bool) -> Result<(), String> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.fake(kind, code, 0, 0)
    }

    /// Move the pointer to `x`, `y` of `w`.
    fn move_to(&self, w: &Window, x_: f64, y: f64) -> Result<(), String> {
        let (x_, y) = ((w.x + x_).round() as i16, (w.y + y).round() as i16);
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, x_, y)
    }

    fn button(&self, button: u8) -> Result<(), String> {
        self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
        self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)
    }

    /// The root window's `x`, `y`, `width`×`height` (clamped to the screen).
    fn capture(&self, x_: f64, y: f64, width: f64, height: f64) -> Result<RgbImage, String> {
        let left = x_.max(0.).round() as i32;
        let top = y.max(0.).round() as i32;
        let right = ((x_ + width).round() as i32).min(i32::from(self.width));
        let bottom = ((y + height).round() as i32).min(i32::from(self.height));
        if right <= left || bottom <= top {
            return Err("the window is off screen".into());
        }
        let (w, h) = ((right - left) as u16, (bottom - top) as u16);
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                left as i16,
                top as i16,
                w,
                h,
                !0,
            )
            .map_err(x)?
            .reply()
            .map_err(x)?;
        let setup = self.conn.setup();
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == image.depth)
            .map(|f| f.bits_per_pixel);
        if !matches!(image.depth, 24 | 32)
            || bits != Some(32)
            || setup.image_byte_order != ImageOrder::LSB_FIRST
        {
            return Err(format!(
                "unsupported X11 screen format (depth {})",
                image.depth
            ));
        }
        let (w, h) = (u32::from(w), u32::from(h));
        // Rows are 32-bit pixels, BGRX in memory.
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for [b, g, r, _] in image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .take(w as usize * h as usize)
        {
            rgb.extend_from_slice(&[*r, *g, *b]);
        }
        RgbImage::from_raw(w, h, rgb).ok_or_else(|| "the X11 image is shorter than its size".into())
    }
}

/// Visible app windows, frontmost first.
pub fn windows() -> Result<Vec<Window>, String> {
    let d = connect()?;
    let mut ids = client_list(&d)?;
    // Stacking lists bottom to top.
    ids.reverse();
    let atoms = Atoms::load(&d)?;
    let mut found = Vec::new();
    for id in ids {
        found.extend(describe(&d, &atoms, id)?);
    }
    Ok(found)
}

/// Window `id` as `windows` would list it, without reading the others;
/// `None` when it isn't one of the window manager's shown app windows.
pub fn window(id: u64) -> Result<Option<Window>, String> {
    let d = connect()?;
    let Ok(id) = u32::try_from(id) else {
        return Ok(None);
    };
    if !client_list(&d)?.contains(&id) {
        return Ok(None);
    }
    describe(&d, &Atoms::load(&d)?, id)
}

/// The window manager's app windows, bottom to top.
fn client_list(d: &Display) -> Result<Vec<u32>, String> {
    let stacking = d.atom("_NET_CLIENT_LIST_STACKING")?;
    let list = d.atom("_NET_CLIENT_LIST")?;
    d.property(d.root, stacking, AtomEnum::WINDOW)
        .or_else(|| d.property(d.root, list, AtomEnum::WINDOW))
        .and_then(|p| p.value32().map(Iterator::collect))
        .ok_or_else(|| "no window list: gentle-screen needs a window manager".into())
}

/// The atoms `describe` reads a window by.
struct Atoms {
    kind: Atom,
    normal: Atom,
    dialog: Atom,
    pid: Atom,
    name: Atom,
    utf8: Atom,
}

impl Atoms {
    fn load(d: &Display) -> Result<Self, String> {
        Ok(Self {
            kind: d.atom("_NET_WM_WINDOW_TYPE")?,
            normal: d.atom("_NET_WM_WINDOW_TYPE_NORMAL")?,
            dialog: d.atom("_NET_WM_WINDOW_TYPE_DIALOG")?,
            pid: d.atom("_NET_WM_PID")?,
            name: d.atom("_NET_WM_NAME")?,
            utf8: d.atom("UTF8_STRING")?,
        })
    }
}

/// Client window `id` as a `Window`, unless it isn't shown or isn't an
/// app's (normal or dialog) window.
fn describe(d: &Display, a: &Atoms, id: u32) -> Result<Option<Window>, String> {
    let Ok(attributes) = d.conn.get_window_attributes(id).map_err(x)?.reply() else {
        return Ok(None);
    };
    if attributes.map_state != MapState::VIEWABLE {
        return Ok(None);
    }
    let kinds: Option<Vec<u32>> = d
        .property(id, a.kind, AtomEnum::ATOM)
        .and_then(|p| p.value32().map(Iterator::collect));
    if kinds.is_some_and(|k| !k.contains(&a.normal) && !k.contains(&a.dialog)) {
        return Ok(None);
    }
    let (Ok(geometry), Ok(origin)) = (
        d.conn.get_geometry(id).map_err(x)?.reply(),
        d.conn
            .translate_coordinates(id, d.root, 0, 0)
            .map_err(x)?
            .reply(),
    ) else {
        return Ok(None);
    };
    let text = |p: xproto::GetPropertyReply| String::from_utf8_lossy(&p.value).into_owned();
    let title = d
        .property(id, a.name, a.utf8)
        .or_else(|| d.property(id, AtomEnum::WM_NAME, AtomEnum::ANY))
        .map(text)
        .unwrap_or_default();
    // WM_CLASS is "instance\0class\0".
    let app = d
        .property(id, AtomEnum::WM_CLASS, AtomEnum::STRING)
        .map(|p| {
            let parts: Vec<&[u8]> = p.value.split(|b| *b == 0).collect();
            String::from_utf8_lossy(parts.get(1).filter(|c| !c.is_empty()).unwrap_or(&parts[0]))
                .into_owned()
        })
        .unwrap_or_default();
    Ok(Some(Window {
        id: u64::from(id),
        pid: d
            .property(id, a.pid, AtomEnum::CARDINAL)
            .and_then(|p| p.value32()?.next())
            .unwrap_or(0),
        app,
        title,
        x: f64::from(origin.dst_x),
        y: f64::from(origin.dst_y),
        width: f64::from(geometry.width),
        height: f64::from(geometry.height),
    }))
}

/// What the screen shows where `w` is.
pub fn capture_window(w: &Window) -> Result<RgbImage, String> {
    connect()?.capture(w.x, w.y, w.width, w.height)
}

/// The whole screen.
pub fn capture_screen() -> Result<RgbImage, String> {
    let d = connect()?;
    d.capture(0., 0., f64::from(d.width), f64::from(d.height))
}

/// A process's parent, from `/proc/<pid>/stat`.
pub fn parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (comm) state ppid …"; comm may hold spaces and parentheses.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

pub fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// Directed input only needs an X connection.
pub fn input_ready() -> Result<(), String> {
    connect().map(|_| ())
}

fn require_xtest(d: &Display) -> Result<(), String> {
    let xtest = d
        .conn
        .extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
        .map_err(x)?;
    match xtest {
        Some(_) => Ok(()),
        None => Err("the X server has no XTEST extension, so input can't be sent".into()),
    }
}

/// Ask the window manager to activate `w`, and raise it; `w` as it is once
/// it's active and, for input at `point`, no other app's window covers it
/// there.
pub fn focus(w: &Window, point: Option<(f64, f64)>) -> Result<Window, String> {
    let d = connect()?;
    require_xtest(&d)?;
    let id = w.id as u32;
    let active = d.atom("_NET_ACTIVE_WINDOW")?;
    // Source 2: a pager or tool acting for the user, which WMs obey.
    let event = ClientMessageEvent::new(32, id, active, [2, 0, 0, 0, 0]);
    d.conn
        .send_event(
            false,
            d.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(x)?;
    d.conn
        .configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .map_err(x)?;
    d.sync()?;
    // The window manager can ignore the request, or raise the window after
    // it reports it active. Before sending any XTEST events, check the
    // active window it reports on the root and, for input at a point, that
    // no other app's window covers it there (a click would land on that
    // one): until both hold (up to a second), not once after a fixed wait.
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        let front = d
            .property(d.root, active, AtomEnum::WINDOW)
            .and_then(|p| p.value32()?.next());
        if front == Some(id) {
            let Some(point) = point else {
                return Ok(w.clone());
            };
            if let Some(now) = gentle_core::screen::in_front(&windows()?, w.id, point) {
                return Ok(now.clone());
            }
        }
        if Instant::now() >= until {
            return Err(super::FOCUS_FAILED.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A directed SendEvent destination. Never propagate to a parent, follow
/// focus, or deliver to another client listening on the same window.
struct Target<'a> {
    d: &'a Display,
    id: xproto::Window,
    pid: u32,
    pid_atom: Atom,
}

impl<'a> Target<'a> {
    fn new(d: &'a Display, w: &Window) -> Result<Self, String> {
        let id = u32::try_from(w.id).map_err(x)?;
        // SendEvent reserves 0 and 1 for PointerWindow and InputFocus.
        if id <= 1 || id == d.root || w.pid == 0 {
            return Err("invalid X11 input target".into());
        }
        Ok(Self {
            d,
            id,
            pid: w.pid,
            pid_atom: d.atom("_NET_WM_PID")?,
        })
    }

    fn send(&self, event: impl Into<[u8; 32]>) -> Result<(), String> {
        // XIDs can be recycled even between press and release. Recheck the
        // launched window's PID for every event, without grabbing the server.
        let owner = self
            .d
            .property(self.id, self.pid_atom, AtomEnum::CARDINAL)
            .and_then(|p| p.value32()?.next());
        if owner != Some(self.pid) {
            return Err("the X11 window no longer belongs to the target process".into());
        }
        self.d
            .conn
            .send_event(false, self.id, EventMask::NO_EVENT, event.into())
            .map_err(x)?
            .check()
            .map_err(x)
    }

    fn buttons(&self, x_: f64, y: f64, button: u8, count: u32) -> Result<(), String> {
        let id = self.id;
        let (event_x, event_y) = (x_.round() as i16, y.round() as i16);
        let point = self
            .d
            .conn
            .translate_coordinates(id, self.d.root, event_x, event_y)
            .map_err(x)?
            .reply()
            .map_err(x)?;
        // Ignore point.child: it can be an unrelated window covering the target.
        let down = ButtonPressEvent {
            response_type: xproto::BUTTON_PRESS_EVENT,
            detail: button,
            root: self.d.root,
            event: id,
            root_x: point.dst_x,
            root_y: point.dst_y,
            event_x,
            event_y,
            same_screen: point.same_screen,
            ..Default::default()
        };
        let up = ButtonPressEvent {
            response_type: xproto::BUTTON_RELEASE_EVENT,
            // Button1Mask starts at bit 8. State precedes the event.
            state: (1u16 << (7 + button)).into(),
            ..down
        };
        for _ in 0..count {
            self.send(down)?;
            self.send(up)?;
        }
        Ok(())
    }

    fn tap(&self, code: u8, state: KeyButMask) -> Result<(), String> {
        let down = KeyPressEvent {
            response_type: xproto::KEY_PRESS_EVENT,
            detail: code,
            root: self.d.root,
            event: self.id,
            state,
            same_screen: true,
            ..Default::default()
        };
        self.send(down)?;
        self.send(KeyPressEvent {
            response_type: xproto::KEY_RELEASE_EVENT,
            ..down
        })
    }
}

/// Directed synthetic events can be ignored by the recipient. Never retry
/// through XTEST or change the server's keyboard mapping in this path.
pub fn background(w: &Window, op: &Op) -> Result<(), String> {
    let d = connect()?;
    let target = Target::new(&d, w)?;
    let taps = match op {
        Op::Click {
            x,
            y,
            button,
            count,
            ..
        } => {
            return target.buttons(*x, *y, button_number(*button), u32::from((*count).max(1)));
        }
        Op::Scroll { dy, .. } => {
            let (x, y) = op.point(w.width, w.height).ok_or("missing scroll point")?;
            let (button, count) = wheel(*dy);
            return target.buttons(x, y, button, count);
        }
        Op::Type { text, .. } => {
            let keyboard = Keyboard::load(&d)?;
            text.chars()
                .map(|c| keyboard.resolve(text_keysym(c), Modifiers::default()))
                .collect::<Result<Vec<_>, _>>()?
        }
        Op::Key { keys, .. } => {
            let keyboard = Keyboard::load(&d)?;
            parse_keys(keys)?
                .into_iter()
                .map(|c| keyboard.resolve(keysym(c.key), c.modifiers))
                .collect::<Result<Vec<_>, _>>()?
        }
        _ => return Err("expected an input operation".into()),
    };
    // Resolve the entire sequence before sending even the first key.
    taps.into_iter()
        .try_for_each(|(code, state)| target.tap(code, state))
}

fn button_number(button: Button) -> u8 {
    match button {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
    }
}

fn wheel(dy: f64) -> (u8, u32) {
    let button = if dy < 0. { 4 } else { 5 };
    let notches = (dy.abs() / 100.).round().max(1.) as u32;
    (button, notches)
}

pub fn click(w: &Window, x_: f64, y: f64, button: Button, count: u8) -> Result<(), String> {
    let d = connect()?;
    d.move_to(w, x_, y)?;
    let button = button_number(button);
    for _ in 0..count.max(1) {
        d.button(button)?;
    }
    d.sync()
}

/// Scroll by wheel notches (buttons 4 up, 5 down), one per ~100 px.
pub fn scroll(w: &Window, x_: f64, y: f64, dy: f64) -> Result<(), String> {
    let d = connect()?;
    d.move_to(w, x_, y)?;
    let (button, notches) = wheel(dy);
    for _ in 0..notches {
        d.button(button)?;
    }
    d.sync()
}

/// Type `text` as key presses (XTEST is per key, so `per_key` changes
/// nothing here). Characters the keyboard lacks go on spare keycodes a run
/// at a time, so the wait for apps to read the new mapping is paid once per
/// run, not once per character.
pub fn type_text(_: &Window, text: &str, _per_key: bool) -> Result<(), String> {
    let d = connect()?;
    let keyboard = Keyboard::load(&d)?;
    let syms: Vec<u32> = text.chars().map(text_keysym).collect();
    let mut rest = syms.as_slice();
    while let Some(&sym) = rest.first() {
        if keyboard.find(sym).is_some() {
            keyboard.tap(&d, sym, false)?;
            rest = &rest[1..];
        } else {
            let missing = rest
                .iter()
                .take_while(|s| keyboard.find(**s).is_none())
                .count();
            let typed = keyboard.tap_missing(&d, &rest[..missing])?;
            rest = &rest[typed..];
        }
    }
    d.sync()
}

/// Press `chord`'s modifiers and key, then release them in reverse.
pub fn key(_: &Window, chord: &Chord) -> Result<(), String> {
    let d = connect()?;
    let keyboard = Keyboard::load(&d)?;
    let m = chord.modifiers;
    let mut held = Vec::new();
    for (on, sym, name) in [
        (m.cmd, SUPER_L, "Super"),
        (m.ctrl, 0xffe3, "Control"),
        (m.alt, 0xffe9, "Alt"),
        (m.shift, SHIFT_L, "Shift"),
    ] {
        if on {
            let (code, _) = keyboard
                .find(sym)
                .ok_or_else(|| format!("the keyboard has no {name} key"))?;
            d.press(code, true)?;
            held.push(code);
        }
    }
    let tapped = keyboard.tap(&d, keysym(chord.key), m.shift);
    for code in held.into_iter().rev() {
        d.press(code, false)?;
    }
    tapped?;
    d.sync()
}

fn keysym(key: Key) -> u32 {
    match key {
        Key::Char(c) => char_keysym(c),
        Key::Enter => 0xff0d,
        Key::Tab => 0xff09,
        Key::Escape => 0xff1b,
        Key::Backspace => 0xff08,
        Key::Delete => 0xffff,
        Key::Space => 0x20,
        Key::Left => 0xff51,
        Key::Up => 0xff52,
        Key::Right => 0xff53,
        Key::Down => 0xff54,
        Key::Home => 0xff50,
        Key::End => 0xff57,
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        Key::F(n) => 0xffbe + u32::from(n.max(1)) - 1,
    }
}

fn text_keysym(c: char) -> u32 {
    match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        c => char_keysym(c),
    }
}

const SHIFT_L: u32 = 0xffe1;
const SUPER_L: u32 = 0xffeb;

/// A character's keysym: Latin-1 as is, the rest as Unicode keysyms.
fn char_keysym(c: char) -> u32 {
    let cp = u32::from(c);
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 + cp
    }
}

/// The server's keycode → keysyms table.
struct Keyboard {
    first: u8,
    per: usize,
    syms: Vec<u32>,
}

impl Keyboard {
    fn load(d: &Display) -> Result<Self, String> {
        let setup = d.conn.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let reply = d
            .conn
            .get_keyboard_mapping(first, last - first + 1)
            .map_err(x)?
            .reply()
            .map_err(x)?;
        Ok(Self {
            first,
            per: usize::from(reply.keysyms_per_keycode),
            syms: reply.keysyms,
        })
    }

    /// The keycode typing `sym`, and whether it needs Shift.
    fn find(&self, sym: u32) -> Option<(u8, bool)> {
        let per = self.per.max(1);
        (0..2).find_map(|level| {
            self.syms
                .chunks(per)
                .position(|row| row.get(level) == Some(&sym))
                .map(|i| (self.first + i as u8, level == 1))
        })
    }

    /// Encode modifiers in the event, not as changes to the real keyboard.
    fn resolve(&self, sym: u32, m: Modifiers) -> Result<(u8, KeyButMask), String> {
        let (code, shift) = self.find(sym).ok_or_else(|| {
            format!("the X11 keyboard has no key for keysym 0x{sym:x} in the background")
        })?;
        let mut state = KeyButMask::default();
        for (on, mask) in [
            (m.cmd, KeyButMask::MOD4),
            (m.ctrl, KeyButMask::CONTROL),
            (m.alt, KeyButMask::MOD1),
            (m.shift || shift, KeyButMask::SHIFT),
        ] {
            if on {
                state |= mask;
            }
        }
        Ok((code, state))
    }

    /// Keycodes with no keysyms, free to borrow (the highest first).
    fn spares(&self) -> Vec<u8> {
        let rows: Vec<&[u32]> = self.syms.chunks(self.per.max(1)).collect();
        (0..rows.len())
            .rev()
            .filter(|i| rows[*i].iter().all(|s| *s == 0))
            .map(|i| self.first + i as u8)
            .collect()
    }

    /// Press and release the key typing `sym` (with Shift when its level
    /// needs it and `shifted` doesn't hold it already). A keysym the
    /// keyboard lacks goes on a spare keycode for the press.
    fn tap(&self, d: &Display, sym: u32, shifted: bool) -> Result<(), String> {
        if let Some((code, shift)) = self.find(sym) {
            let shift = match self.find(SHIFT_L) {
                Some((s, _)) if shift && !shifted => Some(s),
                _ => None,
            };
            if let Some(s) = shift {
                d.press(s, true)?;
            }
            d.press(code, true)?;
            d.press(code, false)?;
            if let Some(s) = shift {
                d.press(s, false)?;
            }
            return Ok(());
        }
        self.tap_missing(d, &[sym]).map(|_| ())
    }

    /// Type `syms` (keysyms the keyboard lacks) on spare keycodes: as many
    /// as there are spares for (repeats share one), mapped together, then
    /// restored together after one wait. How many were typed.
    fn tap_missing(&self, d: &Display, syms: &[u32]) -> Result<usize, String> {
        let spares = self.spares();
        let mut given: Vec<(u32, u8)> = Vec::new();
        let mut typed = 0;
        for sym in syms {
            if !given.iter().any(|(s, _)| s == sym) {
                let Some(code) = spares.get(given.len()) else {
                    break;
                };
                given.push((*sym, *code));
            }
            typed += 1;
        }
        if typed == 0 {
            let sym = syms.first().copied().unwrap_or_default();
            return Err(format!("no key types U+{sym:04X} and no keycode is free"));
        }
        let per = self.per.max(1) as u8;
        for (sym, code) in &given {
            d.conn
                .change_keyboard_mapping(1, *code, per, &vec![*sym; usize::from(per)])
                .map_err(x)?;
        }
        d.sync()?;
        for sym in &syms[..typed] {
            if let Some((_, code)) = given.iter().find(|(s, _)| s == sym) {
                d.press(*code, true)?;
                d.press(*code, false)?;
            }
        }
        d.sync()?;
        // Apps read the new mapping lazily; restore it once they have.
        std::thread::sleep(Duration::from_millis(50));
        for (_, code) in &given {
            d.conn
                .change_keyboard_mapping(1, *code, per, &vec![0; usize::from(per)])
                .map_err(x)?;
        }
        d.sync()?;
        Ok(typed)
    }
}
