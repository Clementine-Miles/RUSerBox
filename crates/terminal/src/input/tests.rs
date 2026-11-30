use super::*;
use crate::Dimensions;

fn terminal() -> Terminal {
    Terminal::new(Dimensions::new(40, 240).unwrap())
}

#[test]
fn cursor_and_keypad_modes_are_scoped_to_the_terminal() {
    let mut first = terminal();
    let second = terminal();
    let plain = Modifiers::default();
    first.feed(b"\x1b[?1h\x1b=", |_| {});
    assert_eq!(first.encode_key(Key::Up, plain).unwrap(), b"\x1bOA");
    assert_eq!(second.encode_key(Key::Up, plain).unwrap(), b"\x1b[A");
    let five = Key::Keypad(KeypadKey::Digit(5));
    assert_eq!(first.encode_key(five, plain).unwrap(), b"\x1bOu");
    assert_eq!(second.encode_key(five, plain).unwrap(), b"5");
    first.feed(b"\x1bc", |_| {});
    assert_eq!(first.encode_key(five, plain).unwrap(), b"5");
}

#[test]
fn modified_keys_follow_foot_legacy_sequences() {
    let terminal = terminal();
    let plain = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    let ctrl = Modifiers {
        ctrl: true,
        ..plain
    };
    let alt_ctrl = Modifiers { alt: true, ..ctrl };
    let shift_ctrl = Modifiers {
        shift: true,
        ..ctrl
    };
    for (key, modifiers, expected) in [
        (Key::Tab, shift, &b"\x1b[Z"[..]),
        (Key::Tab, shift_ctrl, b"\x1b[27;6;9~"),
        (Key::Enter, ctrl, b"\x1b[27;5;13~"),
        (Key::Backspace, alt_ctrl, b"\x1b\x08"),
        (Key::Character('C'), ctrl, b"\x03"),
        (Key::Character('['), ctrl, b"\x1b"),
        (Key::Character(' '), ctrl, b"\0"),
        (Key::Character('中'), plain, "中".as_bytes()),
        (Key::Home, shift, b"\x1b[1;2H"),
        (Key::PageUp, alt_ctrl, b"\x1b[5;7~"),
        (Key::Function(1), plain, b"\x1bOP"),
        (Key::Function(12), alt_ctrl, b"\x1b[24;7~"),
    ] {
        assert_eq!(terminal.encode_key(key, modifiers).unwrap(), expected);
    }
    assert_eq!(terminal.encode_key(Key::Function(13), plain), None);
    assert_eq!(terminal.encode_key(Key::Character('\x1b'), plain), None);
}

#[test]
fn paste_normalizes_lines_and_excludes_embedded_control_sequences() {
    let mut terminal = terminal();
    let content = "一\r\n二\n\0\x08\x7f\t\x1b[201~\u{009b}201~";
    assert_eq!(
        terminal.encode_paste(content).unwrap(),
        "一\r二\r\t[201~201~".as_bytes(),
    );
    terminal.feed(b"\x1b[?2004h", |_| {});
    assert_eq!(
        terminal.encode_paste(content).unwrap(),
        "\x1b[200~一\r\n二\n\0\x08\x7f\t[201~201~\x1b[201~".as_bytes(),
    );
    assert_eq!(
        terminal.encode_paste(&"x".repeat(MAX_PASTE_BYTES + 1)),
        Err(PasteTooLarge),
    );
}

#[test]
fn sgr_click_drag_and_motion_use_current_tracking_and_cell_coordinates() {
    let mut terminal = terminal();
    let mut event = MouseEvent {
        row: 0,
        column: 2,
        action: MouseAction::Press(MouseButton::Right),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(terminal.encode_mouse(event), None);
    terminal.feed(b"\x1b[?1000;1006h", |_| {});
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[<18;3;1M");
    event.action = MouseAction::Release(MouseButton::Right);
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[<18;3;1m");
    event.action = MouseAction::Move(Some(MouseButton::Left));
    assert_eq!(terminal.encode_mouse(event), None);
    terminal.feed(b"\x1b[?1002h\x1b[?1000l", |_| {});
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[<48;3;1M");
    event.action = MouseAction::Move(None);
    assert_eq!(terminal.encode_mouse(event), None);
    terminal.feed(b"\x1b[?1003h", |_| {});
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[<51;3;1M");
    event.action = MouseAction::Scroll(WheelDirection::Down);
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[<81;3;1M");
    event.column = 240;
    assert_eq!(terminal.encode_mouse(event), None);
}

#[test]
fn legacy_coordinates_never_wrap_when_the_grid_is_wider_than_223_cells() {
    let mut terminal = terminal();
    terminal.feed(b"\x1b[?1000h", |_| {});
    let mut event = MouseEvent {
        row: 0,
        column: 222,
        action: MouseAction::Release(MouseButton::Left),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(terminal.encode_mouse(event).unwrap(), b"\x1b[M#\xff!");
    event.column += 1;
    assert_eq!(terminal.encode_mouse(event), None);
}
