use super::*;
use gentle_core::screen::Op;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, ES_MULTILINE, ES_WANTRETURN, MSG, PM_REMOVE,
    PeekMessageW, WINDOW_STYLE, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEWHEEL, WS_CHILD, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

struct Fixture(HWND);

impl Fixture {
    fn new() -> Self {
        // Never show or activate the popup. Only its child has WS_VISIBLE,
        // so hit testing works without putting anything on the desktop.
        let root = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!("test"),
                WS_POPUP | WINDOW_STYLE((ES_MULTILINE | ES_WANTRETURN) as u32),
                100,
                100,
                300,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) }.unwrap();
    }
}

fn next(hwnd: HWND, message: u32) -> MSG {
    let mut event = MSG::default();
    assert!(
        unsafe { PeekMessageW(&mut event, Some(hwnd), WM_KEYDOWN, WM_MOUSEWHEEL, PM_REMOVE) }
            .as_bool()
    );
    assert_eq!(event.hwnd, hwnd);
    assert_eq!(event.message, message);
    event
}

#[test]
fn background_pointer_targets_the_child_in_client_and_screen_coordinates() {
    let root = Fixture::new();
    let child = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE,
            10,
            20,
            100,
            80,
            Some(root.0),
            None,
            None,
            None,
        )
    }
    .unwrap();
    let w = describe(root.0).unwrap();
    let click = Op::Click {
        window: w.id,
        x: 12.,
        y: 23.,
        button: Button::Left,
        count: 1,
        foreground: false,
        screenshot: false,
    };
    let wheel = |dy| Op::Scroll {
        window: w.id,
        x: Some(12.),
        y: Some(23.),
        dy,
        foreground: false,
        screenshot: false,
    };
    background(&w, &click).unwrap();
    background(&w, &wheel(100.)).unwrap();
    let down = next(child, WM_LBUTTONDOWN);
    assert_eq!(down.wParam.0, 1);
    assert_eq!(down.lParam.0, 2 | (3 << 16));
    assert_eq!(next(child, WM_LBUTTONUP).lParam, down.lParam);
    let scroll = next(child, WM_MOUSEWHEEL);
    assert_eq!((scroll.wParam.0 >> 16) as i16, -120);
    assert_eq!(scroll.lParam.0, 112 | (123 << 16));

    for dy in [-30_000., 30_000.] {
        assert!(background(&w, &wheel(dy)).is_err());
    }
    let stale = Window { pid: 0, ..w };
    assert!(background(&stale, &click).is_err());
    assert_no_input(root.0);
}

#[test]
#[ignore = "requires an isolated, idle Windows desktop"]
fn background_leaves_cursor_and_foreground_unchanged() {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let desktop = || {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.unwrap();
        (point, unsafe { GetForegroundWindow() })
    };
    let before = desktop();
    background_pointer_targets_the_child_in_client_and_screen_coordinates();
    background_text_and_shortcuts_stay_ordered_without_focus();
    assert_eq!(before, desktop());
}

fn assert_no_input(root: HWND) {
    // Filtering by parent also checks the queues for its children.
    let mut event = MSG::default();
    assert!(
        !unsafe { PeekMessageW(&mut event, Some(root), WM_KEYDOWN, WM_MOUSEWHEEL, PM_REMOVE) }
            .as_bool()
    );
}

#[test]
fn background_text_and_shortcuts_stay_ordered_without_focus() {
    let root = Fixture::new();
    let w = describe(root.0).unwrap();
    let text = |s: &str| Op::Type {
        window: w.id,
        text: s.into(),
        per_key: false,
        foreground: false,
        screenshot: false,
    };
    let keys = |s: &str| Op::Key {
        window: w.id,
        keys: s.into(),
        foreground: false,
        screenshot: false,
    };
    background(&w, &text("é😀\r\nβ")).unwrap();
    for unit in "é😀\rβ".encode_utf16() {
        let event = next(root.0, WM_CHAR);
        assert_eq!(event.wParam.0, unit as usize);
        unsafe { DispatchMessageW(&event) };
    }
    assert!(title(root.0).contains("é😀\r\nβ"));
    background(&w, &keys("ctrl+tab")).unwrap();
    for (message, vk) in [
        (WM_KEYDOWN, VK_CONTROL),
        (WM_KEYDOWN, VK_TAB),
        (WM_KEYUP, VK_TAB),
        (WM_KEYUP, VK_CONTROL),
    ] {
        assert_eq!(next(root.0, message).wParam.0, vk.0 as usize);
    }
    assert!(background(&w, &text("first\tsecond")).is_err());
    assert!(background(&w, &keys("home tab end")).is_err());
    let stale = Window { pid: 0, ..w };
    assert!(background(&stale, &text("x")).is_err());
    assert_no_input(root.0);
}
