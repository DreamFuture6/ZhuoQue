use super::*;

#[cfg(windows)]
#[test]
fn returning_drag_restores_cursor_and_only_releases_edge_capture() {
    use std::ptr::{null, null_mut};
    use windows_sys::{Win32::UI::Input::KeyboardAndMouse::SetCapture, core::w};
    unsafe {
        let edge = CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!edge.is_null());
        SetCapture(edge);
        let original = SetCursor(null_mut());
        let hidden = ShowCursor(0);
        restore_edge_cursor(null_mut());
        let untouched = GetCapture();
        let count = ShowCursor(0);
        SetCursor(null_mut());
        restore_edge_cursor(edge);
        let restored = GetCursor();
        let released = GetCapture();
        SetCursor(original);
        DestroyWindow(edge);
        assert_eq!(untouched, edge);
        assert_eq!(count, hidden);
        assert!(!restored.is_null());
        assert!(released.is_null());
    }
}

#[test]
fn receiver_waits_for_unlock_and_restarts_after_network_recovery() {
    use Listener::*;
    assert_eq!(listener_action(true, false, true, None), Poll);
    assert_eq!(listener_action(false, true, true, None), Poll); // UAC
    assert_eq!(listener_action(false, false, true, None), Pause);
    assert_eq!(listener_action(false, false, false, None), Wait);
    assert_eq!(listener_action(true, false, false, None), Resume);
    let now = std::time::Instant::now();
    assert_eq!(
        listener_action(true, false, false, Some(now + Duration::from_secs(3))),
        Wait
    );
    assert_eq!(listener_action(true, false, false, Some(now)), Resume);
}

fn click(window: &slint::Window, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

#[test]
fn spinbox_return_validates_speed_and_leaves_input() -> Result<()> {
    use slint::platform::{Key, WindowEvent};
    let _adapter = crate::platform::offscreen_window()?;
    let dialog = crate::KvmDeviceDialog::new()?;
    dialog.show()?;
    let window = dialog.window();
    window.set_size(slint::PhysicalSize::new(420, 334));
    let key = |text: slint::SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    };
    for (text, value) in [("2.5", 25), ("9.9", 25), ("0", 25), ("3", 30)] {
        click(window, 324., 143.);
        key(Key::End.into());
        for _ in 0..5 {
            key(Key::Backspace.into());
        }
        for c in text.chars() {
            key(c.to_string().into());
        }
        key(Key::Return.into());
        assert_eq!(dialog.get_speed(), value, "{text}");
        key(Key::UpArrow.into());
        assert_eq!(dialog.get_speed(), value);
    }
    Ok(())
}

#[test]
fn device_dialog_toggles_sleep_without_changing_speed() -> Result<()> {
    let _adapter = crate::platform::offscreen_window()?;
    let dialog = crate::KvmDeviceDialog::new()?;
    assert!(dialog.get_prevent_sleep());
    dialog.set_speed(15);
    dialog.show()?;
    let window = dialog.window();
    window.set_size(slint::PhysicalSize::new(420, 334));
    for expected in [false, true] {
        click(window, 360., 227.);
        assert_eq!(dialog.get_prevent_sleep(), expected);
        assert_eq!(dialog.get_speed(), 15);
    }
    Ok(())
}

#[test]
fn audio_controls_use_the_selected_device_and_lane() -> Result<()> {
    let _adapter = crate::platform::offscreen_window()?;
    let ui = Settings::new()?;
    ui.set_desktop_features(true);
    let page = ui.global::<Kvm>();
    page.set_sender(true);
    page.set_stage(4);
    page.set_limit(4);
    page.set_count(2);
    page.set_devices(utils::model((1..=2).map(|desk| KvmDevice {
        desk,
        audio: true,
        speaker: if desk == 2 { 2 } else { 0 },
        name: format!("设备{desk}").into(),
        ip: "192.168.0.1".into(),
        ..Default::default()
    })));
    let actions = Rc::new(RefCell::new(Vec::new()));
    let received = actions.clone();
    page.on_audio(move |lane, desk, role| {
        received.borrow_mut().push((lane, desk, role));
    });
    ui.show()?;
    let window = ui.window();
    window.set_size(slint::PhysicalSize::new(768, 800));
    click(window, 86., 294.);
    click(window, 665., 88.);
    click(window, 242., 418.); // 本机扬声器，关闭 → 入口 → 出口 → 入口
    for speaker in [2, 1] {
        page.set_local(KvmDevice {
            speaker,
            ..Default::default()
        });
        click(window, 242., 418.);
    }
    click(window, 280., 418.); // 本机麦克风
    click(window, 590., 606.); // 第一台被控端的麦克风
    click(window, 552., 670.); // 第二台被控端的扬声器
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(552., 670.);
    let button = PointerEventButton::Right;
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(
        *actions.borrow(),
        [
            (0, 0, 2),
            (0, 0, 1),
            (0, 0, 2),
            (1, 0, 2),
            (1, 1, 2),
            (0, 2, 1),
            (0, 2, 0)
        ]
    );
    Ok(())
}

#[test]
fn receiver_audio_colors_only_change_icon_strokes() -> Result<()> {
    let _adapter = crate::platform::offscreen_window()?;
    let bar = KvmBar::new()?;
    bar.set_ip("192.168.100.200".into());
    bar.set_expanded(true);
    bar.show()?;
    let window = bar.window();
    window.set_size(slint::PhysicalSize::new(244, 34));
    let off = window.take_snapshot()?;
    bar.set_speaker(1);
    bar.set_microphone(2);
    let on = window.take_snapshot()?;
    let pixels = on
        .as_slice()
        .iter()
        .zip(off.as_slice())
        .take(244 * 30)
        .filter_map(|(new, old)| (new != old).then_some(new));
    let mut green = 0;
    let mut orange = 0;
    for p in pixels {
        if p.g > p.r {
            green += 1;
        }
        if p.r > p.g {
            orange += 1;
        }
    }
    // 只改变轮廓。若又填满两块 27 × 19 的矩形，着色面积会超出范围。
    assert!((20..250).contains(&green), "{green}");
    assert!((20..250).contains(&orange), "{orange}");
    Ok(())
}

#[test]
fn controller_disconnects_below_the_monitor_map() -> Result<()> {
    let _adapter = crate::platform::offscreen_window()?;
    let ui = Settings::new()?;
    ui.set_desktop_features(true);
    let page = ui.global::<Kvm>();
    page.set_sender(true);
    page.set_stage(4);
    page.set_limit(4);
    page.set_count(1);
    page.set_devices(utils::model(std::iter::once(KvmDevice::default())));
    let stopped = Rc::new(Cell::new(false));
    let called = stopped.clone();
    page.on_stop(move || called.set(true));
    ui.show()?;
    let window = ui.window();
    window.set_size(slint::PhysicalSize::new(768, 584));
    click(window, 86., 294.); // 其它功能
    click(window, 665., 88.); // 软件 KVM
    click(window, 665., 135.);
    assert!(!stopped.get());
    click(window, 665., 418.);
    assert!(stopped.get());
    Ok(())
}

#[test]
fn manual_actions_require_a_private_ipv4_address() {
    for invalid in [
        "",
        "192.168.1",
        "192.168.1.256",
        "10.1.2.3:80",
        "::1",
        "127.0.0.1",
        "8.8.8.8",
    ] {
        assert!(parse_peer(invalid).is_none());
    }
    assert_eq!(
        parse_peer(" 192.168.1.2 ").unwrap().octets(),
        [192, 168, 1, 2]
    );
}

#[test]
fn peer_input_only_accepts_ascii_digits_and_dots() {
    let mut ip = String::new();
    for key in ["1", "a", "９", "9", "2", "。", ".", ":", " ", "10", "1"] {
        ip = edit_input(&ip, key, true);
    }
    assert_eq!(ip, "192.1");
    assert_eq!(edit_input(&ip, "", true), "192.");
    let full = "192.168.100.123";
    assert_eq!(edit_input(full, "4", true), full);
    for (ip, key) in [
        ("", "."),
        ("192.", "."),
        ("1.2.3.4", "."),
        ("10.0", "1"),
        ("192.168.25", "6"),
        ("192.168.1.100", "0"),
    ] {
        assert_eq!(edit_input(ip, key, true), ip);
    }
    assert_eq!(edit_input("10.0.0.25", "5", true), "10.0.0.255");
}

#[test]
fn code_input_only_accepts_six_ascii_letters_and_digits() {
    let mut code = String::new();
    for key in ["a", "B", "-", "配", " ", "12", "3", "d", "4", "5", "6"] {
        code = edit_input(&code, key, false);
    }
    assert_eq!(code, "AB3D45");
    assert_eq!(edit_input(&code, "", false), "AB3D4");
    assert_eq!(edit_input("", "", false), "");
}

#[test]
fn pairing_codes_are_six_ascii_characters() -> Result<()> {
    for _ in 0..32 {
        let code = identity::code()?;
        assert!(!code.iter().any(|b| b"01ILOBGQSZ".contains(b)));
        assert!(code.iter().any(u8::is_ascii_digit) && code.iter().any(u8::is_ascii_uppercase));
        assert!(
            code.iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        );
        assert_eq!(parse_code(std::str::from_utf8(&code)?)?, code);
    }
    assert_eq!(parse_code(" a1b2c3 ")?, *b"A1B2C3");
    for bad in ["123", "A1B2C3D", "123-45", "请配对"] {
        assert!(parse_code(bad).is_err());
    }
    Ok(())
}

#[test]
fn absolute_pointer_preserves_each_pixel() {
    for width in [2, 1366, 1920, 3840, 7680, 65535] {
        for x in 0..width {
            let normalized = scale(x, width, 65536);
            assert_eq!(
                (i64::from(normalized) * i64::from(width)) >> 16,
                i64::from(x)
            );
        }
    }
}
