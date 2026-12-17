//! Directed window messages only: never attach input queues, activate a
//! window or wait for its message loop. Success means queued, not handled.

use super::{Button, Chord, Key, Window, hwnd, virtual_key};
use gentle_core::screen::{Op, parse_keys};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYEVENTF_EXTENDEDKEY, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx,
    GA_ROOT, GCL_STYLE, GUITHREADINFO, GetAncestor, GetClassLongW, GetGUIThreadInfo,
    GetWindowThreadProcessId, PostMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEWHEEL,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

pub fn input(w: &Window, op: &Op) -> Result<(), String> {
    match op {
        Op::Click {
            x,
            y,
            button,
            count,
            ..
        } => click(w, *x, *y, *button, *count),
        Op::Scroll {
            x: Some(x),
            y: Some(y),
            dy,
            ..
        } => {
            // The high word of WM_MOUSEWHEEL is signed. Never silently clip
            // or reverse a large scroll when narrowing to the wire format.
            let delta = -(*dy / 100. * 120.).round();
            if !(f64::from(i16::MIN)..=f64::from(i16::MAX)).contains(&delta) {
                return Err("scroll is outside the Windows message wheel range".into());
            }
            let (target, _, screen) = Target::pointer(w, *x, *y)?;
            target.post(
                WM_MOUSEWHEEL,
                (delta as i16 as u16 as usize) << 16,
                coordinates(screen)?,
            )
        }
        Op::Type { text, .. } => {
            // A posted Tab may switch controls later. We can't know the new
            // recipient synchronously, so reject mixed input before posting.
            if text.contains('\t') && text != "\t" {
                return Err("send Tab separately from background text".into());
            }
            let target = Target::keyboard(w)?;
            if text == "\t" {
                return target.press(VK_TAB, false);
            }
            // Use WM_CHAR throughout: translating a Return keydown would
            // append its character after the rest of the already queued text.
            for unit in text.encode_utf16() {
                let unit = match unit {
                    13 => continue,
                    10 => 13,
                    other => other,
                };
                target.post(WM_CHAR, unit as usize, 1)?;
            }
            Ok(())
        }
        Op::Key { keys, .. } => {
            let chords = parse_keys(keys)?;
            if chords.iter().rev().skip(1).any(|c| c.key == Key::Tab) {
                return Err("send keys after Tab in a separate background operation".into());
            }
            chords.iter().try_for_each(|chord| key(w, chord))
        }
        _ => Err("expected a window input operation with resolved coordinates".into()),
    }
}

// Check both ends before each post. A child may belong to another process,
// or a handle may have been recycled since the window was authorized.
fn validate(w: &Window, target: HWND) -> Result<u32, String> {
    let root = hwnd(w);
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(root, Some(&mut pid)) };
    if thread == 0 || pid != w.pid || unsafe { GetAncestor(target, GA_ROOT) } != root {
        return Err("window is gone or its owner changed".into());
    }
    if target != root {
        let child = unsafe { GetWindowThreadProcessId(target, Some(&mut pid)) };
        if child == 0 || pid != w.pid {
            return Err("control is gone or belongs to another process".into());
        }
    }
    Ok(thread)
}

struct Target<'a> {
    window: &'a Window,
    handle: HWND,
}

impl<'a> Target<'a> {
    fn keyboard(window: &'a Window) -> Result<Self, String> {
        let root = hwnd(window);
        let thread = validate(window, root)?;
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(thread, &mut info) }.map_err(|e| e.to_string())?;
        let handle = if unsafe { GetAncestor(info.hwndFocus, GA_ROOT) } == root {
            info.hwndFocus
        } else {
            root
        };
        Ok(Self { window, handle })
    }

    // Hit-test only inside the requested window, ignoring anything covering
    // it. Buttons take client coordinates; the wheel takes screen coordinates.
    fn pointer(window: &'a Window, x: f64, y: f64) -> Result<(Self, POINT, POINT), String> {
        let mut handle = hwnd(window);
        let screen = POINT {
            x: (window.x + x).round() as i32,
            y: (window.y + y).round() as i32,
        };
        loop {
            validate(window, handle)?;
            let mut client = screen;
            unsafe { ScreenToClient(handle, &mut client) }
                .ok()
                .map_err(|e| e.to_string())?;
            let child = unsafe {
                ChildWindowFromPointEx(
                    handle,
                    client,
                    CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
                )
            };
            if child.0.is_null() {
                return Err("point is outside the window's client area".into());
            }
            if child == handle {
                return Ok((Self { window, handle }, client, screen));
            }
            handle = child;
        }
    }

    fn post(&self, message: u32, value: usize, data: isize) -> Result<(), String> {
        validate(self.window, self.handle)?;
        unsafe { PostMessageW(Some(self.handle), message, WPARAM(value), LPARAM(data)) }
            .map_err(|e| format!("Windows blocked the input: {e}"))
    }

    fn press(&self, vk: VIRTUAL_KEY, alt: bool) -> Result<(), String> {
        self.key_event(vk, false, alt)?;
        self.key_event(vk, true, alt)
    }

    fn key_event(&self, vk: VIRTUAL_KEY, up: bool, alt: bool) -> Result<(), String> {
        // key_event builds an INPUT_KEYBOARD, so its active union field is ki.
        let key = unsafe { super::key_event(vk, up).Anonymous.ki };
        let mut data = 1u32 | (u32::from(key.wScan) << 16);
        if key.dwFlags.contains(KEYEVENTF_EXTENDEDKEY) {
            data |= 1 << 24;
        }
        if alt {
            data |= 1 << 29;
        }
        if up {
            data |= 3 << 30;
        }
        let message = match (alt || vk == VK_MENU, up) {
            (true, false) => WM_SYSKEYDOWN,
            (true, true) => WM_SYSKEYUP,
            (false, false) => WM_KEYDOWN,
            (false, true) => WM_KEYUP,
        };
        self.post(message, vk.0 as usize, data as isize)
    }
}

fn coordinates(point: POINT) -> Result<isize, String> {
    let (Ok(x), Ok(y)) = (i16::try_from(point.x), i16::try_from(point.y)) else {
        return Err("point is outside the Windows message coordinate range".into());
    };
    Ok(x as u16 as isize | ((y as u16 as isize) << 16))
}

/// Click `count` times at `x`, `y` in the window.
fn click(w: &Window, x: f64, y: f64, button: Button, count: u8) -> Result<(), String> {
    let (target, client, _) = Target::pointer(w, x, y)?;
    let position = coordinates(client)?;
    // MK_LBUTTON, MK_RBUTTON and MK_MBUTTON respectively.
    let (down, double, up, held) = match button {
        Button::Left => (WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, 1),
        Button::Right => (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, 2),
        Button::Middle => (WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP, 16),
    };
    let doubles = unsafe { GetClassLongW(target.handle, GCL_STYLE) } & CS_DBLCLKS.0 != 0;
    for i in 0..count.max(1) {
        let message = if doubles && i % 2 == 1 { double } else { down };
        target.post(message, held, position)?;
        target.post(up, 0, position)?;
    }
    Ok(())
}

/// Posted modifiers reach the app's message loop, not global keyboard
/// state. Apps that poll physical key state may ignore these shortcuts.
fn key(w: &Window, chord: &Chord) -> Result<(), String> {
    let target = Target::keyboard(w)?;
    let (vk, needs) = virtual_key(chord.key)?;
    let m = chord.modifiers;
    let held: Vec<VIRTUAL_KEY> = [
        (m.cmd, VK_LWIN),
        (m.ctrl || needs.ctrl, VK_CONTROL),
        (m.alt || needs.alt, VK_MENU),
        (m.shift || needs.shift, VK_SHIFT),
    ]
    .into_iter()
    .filter_map(|(on, vk)| on.then_some(vk))
    .collect();
    let mut alt = false;
    let mut pressed = 0;
    let down = held.iter().try_for_each(|&modifier| {
        target.key_event(modifier, false, alt)?;
        pressed += 1;
        alt |= modifier == VK_MENU;
        Ok::<_, String>(())
    });
    let mut result = down.and_then(|()| target.press(vk, alt));
    // Always attempt every release, even if the queue refused a later key.
    for &modifier in held[..pressed].iter().rev() {
        result = result.and(target.key_event(modifier, true, alt));
        alt &= modifier != VK_MENU;
    }
    result
}
