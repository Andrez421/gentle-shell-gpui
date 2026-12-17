use super::{Button, Display, Keyboard, Target, Window, background, connect, input_ready};
use gentle_core::screen::Op;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, KeyButMask};
use x11rb::wrapper::ConnectionExt as _;

fn mapped(d: &Display, parent: u32) -> u32 {
    let id = d.conn.generate_id().unwrap();
    d.conn
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            id,
            parent,
            10,
            20,
            120,
            100,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new().override_redirect(1),
        )
        .unwrap()
        .check()
        .unwrap();
    d.conn.map_window(id).unwrap().check().unwrap();
    id
}

#[test]
#[ignore = "only run on an isolated Xvfb display"]
fn background_input_on_xvfb() {
    let app = connect().unwrap();
    let id = mapped(&app, app.root);
    let pid = std::process::id();
    let set_pid = |owner| {
        app.conn
            .change_property32(
                xproto::PropMode::REPLACE,
                id,
                app.atom("_NET_WM_PID").unwrap(),
                AtomEnum::CARDINAL,
                &[owner],
            )
            .unwrap()
            .check()
            .unwrap();
    };
    set_pid(pid);
    let w = Window {
        id: id.into(),
        pid,
        app: String::new(),
        title: String::new(),
        x: 10.,
        y: 20.,
        width: 120.,
        height: 100.,
    };
    // Another client owns both a child at the click point and a covering window.
    let other = connect().unwrap();
    mapped(&other, id);
    mapped(&other, other.root);
    let desktop = || {
        let p = app.conn.query_pointer(app.root).unwrap().reply().unwrap();
        let focus = app.conn.get_input_focus().unwrap().reply().unwrap().focus;
        (p.root_x, p.root_y, focus)
    };
    let before = desktop();
    input_ready().unwrap();
    let click = Op::Click {
        window: w.id,
        x: 14.,
        y: 25.,
        button: Button::Right,
        count: 2,
        foreground: false,
        screenshot: false,
    };
    background(&w, &click).unwrap();
    for dy in [-100., 200.] {
        let scroll = Op::Scroll {
            window: w.id,
            x: Some(14.),
            y: Some(25.),
            dy,
            foreground: false,
            screenshot: false,
        };
        background(&w, &scroll).unwrap();
    }
    let type_text = |text: &str| Op::Type {
        window: w.id,
        text: text.into(),
        per_key: false,
        foreground: false,
        screenshot: false,
    };
    background(&w, &type_text("A")).unwrap();
    let key = Op::Key {
        window: w.id,
        keys: "ctrl+a alt+super+shift+a".into(),
        foreground: false,
        screenshot: false,
    };
    background(&w, &key).unwrap();
    // Reject the whole string before delivering its mapped prefix.
    assert!(background(&w, &type_text("a🦀")).is_err());
    let next = || app.conn.poll_for_event().unwrap().unwrap();
    for button in [3, 3, 4, 5, 5] {
        let Event::ButtonPress(down) = next() else {
            panic!("missing button press");
        };
        let Event::ButtonRelease(up) = next() else {
            panic!("missing button release");
        };
        for event in [down, up] {
            assert_eq!((event.event, event.child, event.detail), (id, 0, button));
            assert_eq!((event.event_x, event.event_y), (14, 25));
            assert_eq!((event.root_x, event.root_y), (24, 45));
        }
        assert_eq!(u16::from(down.state), 0);
        assert_eq!(u16::from(up.state), 1 << (7 + button));
    }
    let keyboard = Keyboard::load(&app).unwrap();
    let a = keyboard.find(u32::from('a')).unwrap().0;
    for state in [
        KeyButMask::SHIFT,
        KeyButMask::CONTROL,
        KeyButMask::MOD1 | KeyButMask::MOD4 | KeyButMask::SHIFT,
    ] {
        let Event::KeyPress(down) = next() else {
            panic!("missing key press");
        };
        let Event::KeyRelease(up) = next() else {
            panic!("missing key release");
        };
        for event in [down, up] {
            assert_eq!((event.event, event.child, event.detail), (id, 0, a));
            assert_eq!(u16::from(event.state), u16::from(state));
        }
    }
    // Change ownership between press and release on the very same connection.
    let sender = connect().unwrap();
    let target = Target::new(&sender, &w).unwrap();
    let mut event = xproto::KeyPressEvent {
        response_type: xproto::KEY_PRESS_EVENT,
        event: id,
        root: app.root,
        detail: a,
        ..Default::default()
    };
    target.send(event).unwrap();
    assert!(matches!(next(), Event::KeyPress(_)));
    set_pid(pid + 1);
    event.response_type = xproto::KEY_RELEASE_EVENT;
    assert!(target.send(event).is_err());
    assert!(background(&w, &click).is_err());
    assert!(background(&w, &key).is_err());
    app.conn.destroy_window(id).unwrap().check().unwrap();
    assert!(background(&w, &type_text("a")).is_err());
    assert_eq!(desktop(), before);
    assert!(app.conn.poll_for_event().unwrap().is_none());
    assert!(other.conn.poll_for_event().unwrap().is_none());
}
