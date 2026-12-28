//! X11 端只转换输入。配对、传输、流控、布局和按键释放由两端共用。
use super::Point;
use super::*;
use crate::platform::x11::{self, X};
use std::{
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::Instant,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        screensaver::{self, ConnectionExt as _},
        xfixes::ConnectionExt as _,
        xinput::{self, ConnectionExt as _},
        xproto::*,
        xtest::ConnectionExt as _,
    },
};

pub(super) fn check_session() -> Result<()> {
    if std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland") {
        return Err("软件 KVM 需要登录 X11 桌面".into());
    }
    x11::with(|x| {
        x.xtest_get_version(2, 2)?.reply()?;
        x.xfixes_query_version(5, 0)?.reply()?;
        x.xinput_xi_query_version(2, 1)?.reply()?;
        Ok(())
    })?;
    if !desktop_active() {
        return Err("当前桌面已锁定或无法确认会话状态".into());
    }
    Ok(())
}

// 锁屏时双方都停止控制。热路径不逐个按键查询 D-Bus。
fn unlocked() -> Result<bool> {
    use zbus::blocking::{Connection, connection::Builder};
    use zbus::zvariant::OwnedValue;
    let blank = x11::with(|x| {
        Ok(matches!(
            screensaver::State::from(x.screensaver_query_info(x.root)?.reply()?.state),
            screensaver::State::ON | screensaver::State::CYCLE
        ))
    })?;
    if blank {
        return Ok(false);
    }
    if !std::path::Path::new("/run/systemd/seats").exists() {
        return Ok(true);
    }
    thread_local! {static BUS:std::cell::OnceCell<Connection>=const{std::cell::OnceCell::new()};}
    BUS.with(|cell| {
        if cell.get().is_none() {
            let _ = cell.set(
                Builder::system()?
                    .method_timeout(Duration::from_millis(150))
                    .build()?,
            );
        }
        let message = cell.get().unwrap().call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &("org.freedesktop.login1.Session",),
        )?;
        let properties: std::collections::HashMap<String, OwnedValue> =
            message.body().deserialize()?;
        let flag = |key: &str| properties.get(key).and_then(|v| bool::try_from(v).ok());
        Ok(flag("Active") == Some(true) && flag("LockedHint") == Some(false))
    })
}
pub(super) fn desktop_active() -> bool {
    thread_local! {static CACHE:Cell<Option<(Instant,bool)>>=const {Cell::new(None)};}
    CACHE.with(|c| {
        if let Some((at, ok)) = c.get()
            && at.elapsed() < Duration::from_millis(150)
        {
            return ok;
        }
        let ok = unlocked().unwrap_or(false);
        c.set(Some((Instant::now(), ok)));
        ok
    })
}

// Xorg 的 evdev 键码是 Linux KEY_* 加 8。扩展键使用 Windows Set 1 的 E0 前缀。
const EXTENDED: &[(u8, u16)] = &[
    (96, 0xe01c),
    (97, 0xe01d),
    (98, 0xe035),
    (100, 0xe038),
    (102, 0xe047),
    (103, 0xe048),
    (104, 0xe049),
    (105, 0xe04b),
    (106, 0xe04d),
    (107, 0xe04f),
    (108, 0xe050),
    (109, 0xe051),
    (110, 0xe052),
    (111, 0xe053),
    (125, 0xe05b),
    (126, 0xe05c),
    (127, 0xe05d),
];
fn scan(code: u8) -> Option<u16> {
    Some(match code.checked_sub(8)? {
        n @ 1..=88 => n.into(),
        n @ 183..=193 => u16::from(n) - 183 + 0x64,
        194 => 0x76,
        n => EXTENDED.iter().find(|v| v.0 == n)?.1,
    })
}
fn code(scan: u16) -> Option<u8> {
    Some(
        8 + match scan {
            1..=88 => scan as u8,
            0x64..=0x6e => scan as u8 - 0x64 + 183,
            0x76 => 194,
            _ => EXTENDED.iter().find(|v| v.1 == scan)?.0,
        },
    )
}
const BUTTONS: [u8; 5] = [1, 3, 2, 8, 9];
pub(super) fn event(p: Packet) -> Option<Packet> {
    match p {
        Packet::Key(k, _) if input::supported(k) && code(k).is_some() => Some(p),
        Packet::Button(0..=4, _) | Packet::Wheel(..) | Packet::Move(..) => Some(p),
        _ => None,
    }
}

pub(super) fn inject(events: &[Packet]) -> bool {
    x11::with(|x| {
        for &p in events {
            match p {
                Packet::Move(px, py) => {
                    let g = x
                        .setup()
                        .roots
                        .iter()
                        .find(|s| s.root == x.root)
                        .ok_or("无效屏幕")?;
                    let pos = |a, b| ((u32::from(a) * u32::from(b)) >> 16) as i16;
                    x.fake(
                        MOTION_NOTIFY_EVENT,
                        0,
                        pos(px, g.width_in_pixels),
                        pos(py, g.height_in_pixels),
                    )?;
                }
                Packet::Key(k, down) => x.fake(
                    if down {
                        KEY_PRESS_EVENT
                    } else {
                        KEY_RELEASE_EVENT
                    },
                    code(k).ok_or("无效键码")?,
                    0,
                    0,
                )?,
                Packet::Button(b, down) => x.fake(
                    if down {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    },
                    BUTTONS[b as usize],
                    0,
                    0,
                )?,
                Packet::Wheel(d, h) => {
                    thread_local! {static REST:Cell<[i32;2]>=const{Cell::new([0,0])};}
                    let n = REST.with(|r| {
                        let mut v = r.get();
                        let n = v[h as usize] + i32::from(d);
                        v[h as usize] = n % 120;
                        r.set(v);
                        n / 120
                    });
                    let b = match (h, n > 0) {
                        (false, true) => 4,
                        (false, false) => 5,
                        (true, false) => 6,
                        (true, true) => 7,
                    };
                    for _ in 0..n.unsigned_abs().min(32) {
                        x.fake(BUTTON_PRESS_EVENT, b, 0, 0)?;
                        x.fake(BUTTON_RELEASE_EVENT, b, 0, 0)?;
                    }
                }
                _ => return Err("无效输入".into()),
            }
        }
        Ok(())
    })
    .is_ok()
}

thread_local! {static BUTTON_MASK:Cell<u8>=const{Cell::new(0)};}
pub(super) fn dragging() -> bool {
    BUTTON_MASK.get() != 0
}

// GNOME 的系统面板会截获屏幕顶端的鼠标事件。优先使用当前显示器的工作区。
pub(super) fn show_bar(bar: &KvmBar, native: &winit::window::Window) -> Result<()> {
    platform::display::prepare_overlay(native)?;
    let window = bar.window();
    // X11 会将输入区域裁到窗口内。收起时只让色条接收鼠标，下面的透明区域可穿透。
    let id = x11::id(native)?;
    let input = move |height: i32| {
        let area = Rectangle {
            width: i16::MAX as u16,
            height: height as u16,
            ..Default::default()
        };
        x11::with(|x| x.input_region(id, &[area]))
    };
    input(bar.get_input_height())?;
    bar.on_input_changed(move |height| {
        let _ = input(height);
    });
    let p = utils::cursor_position(window);
    if let Some((left, top, width, height)) = platform::display::monitor_at(p.x, p.y) {
        let center = left + width / 2;
        let y = x11::with(|x| {
            let desk = x.value(x.root, "_NET_CURRENT_DESKTOP")?.unwrap_or(0);
            let areas = x.property(x.root, &format!("_GTK_WORKAREAS_D{desk}"))?;
            if let Some(values) = areas.value32() {
                for r in values.collect::<Vec<_>>().chunks_exact(4) {
                    if (r[0] as i32..r[0].saturating_add(r[2]) as i32).contains(&center)
                        && (top..top + height).contains(&(r[1] as i32))
                    {
                        return Ok(r[1] as i32);
                    }
                }
            }
            Ok(x.property(x.root, "_NET_WORKAREA")?
                .value32()
                .and_then(|mut a| a.nth(desk as usize * 4 + 1))
                .map(|v| v as i32)
                .filter(|v| (top..top + height).contains(v))
                .unwrap_or(top))
        })
        .unwrap_or(top);
        window.set_position(PhysicalPosition::new(
            center - native.inner_size().width as i32 / 2,
            y,
        ));
    }
    bar.show()?;
    Ok(())
}

impl Session {
    fn over_bar(&self, child: Window) -> bool {
        let id = self.bar.window().with_winit_window(x11::id);
        id.and_then(Result::ok) == Some(child)
    }
    pub(super) fn update_bar(&self) -> Result<PhysicalPosition> {
        let p = x11::with(|x| x.pointer())?;
        self.bar
            .set_expanded(self.pointer.get().is_none() && self.over_bar(p.child));
        Ok(PhysicalPosition::new(p.root_x.into(), p.root_y.into()))
    }
    pub(super) fn return_pointer(&self, (x, y): Point) -> Result<()> {
        x11::with(|c| {
            c.warp_pointer(0u32, c.root, 0, 0, 0, 0, x.try_into()?, y.try_into()?)?
                .check()?;
            Ok(())
        })?;
        // winit 与抓取线程使用不同的 X 连接，忽略返回时尚未派发的旧位移。
        self.returned.set(Some(Instant::now()));
        Ok(())
    }
    pub(super) fn enter(&self, delta: Point, carrying: bool) -> Result<()> {
        if let Some(at) = self.returned.get() {
            if at.elapsed() < 2 * TICK {
                return Ok(());
            }
            self.returned.set(None);
        }
        let p = x11::with(|x| x.pointer())?;
        let at = (
            i32::from(p.root_x) - self.desktop.0,
            i32::from(p.root_y) - self.desktop.1,
        );
        let Some((desk, pos)) = self.layout.borrow().enter(at, delta) else {
            return Ok(());
        };
        if p.mask.intersects(
            KeyButMask::BUTTON2
                | KeyButMask::BUTTON3
                | KeyButMask::CONTROL
                | KeyButMask::SHIFT
                | KeyButMask::MOD1
                | KeyButMask::MOD4,
        ) || self.over_bar(p.child)
            || !desktop_active()
            || !native::can_switch_screen(at)
        {
            return Ok(());
        }
        if p.mask.contains(KeyButMask::BUTTON1) && !carrying {
            self.probe_drag(desk, pos, delta);
            return Ok(());
        }
        let links = self.links.borrow();
        let link = &links[desk - 1];
        let Some(keys) = Keyboard::grab(at, link, link.position(pos))? else {
            return Ok(());
        };
        self.keyboard.replace(Some(keys));
        self.pointer.set(Some((desk, pos)));
        // XGrabKeyboard 已屏蔽本地被动热键，穿屏时无需逐个注销、重新注册。
        self.bar.set_controlling(true);
        Ok(())
    }
    pub(super) fn hide_away_cursor(&self, p: PhysicalPosition) -> Result<bool> {
        x11::with(|x| {
            x.xfixes_hide_cursor(x.root)?.check()?;
            Ok(())
        })?;
        self.origin.set(Some(p));
        Ok(true)
    }
    pub(super) fn restore_cursor(&self) {
        if self.origin.take().is_some() {
            let _ = x11::with(|x| {
                x.xfixes_show_cursor(x.root)?.check()?;
                Ok(())
            });
        }
    }
}

// 穿屏后抓取，释放连接时 X 自动解除键鼠抓取、光标隐藏和 1px 限位。
pub(super) struct Keyboard {
    clip: Window,
    running: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Keyboard {
    fn capture(at: Point) -> Result<Option<(X, Window)>> {
        let x = X::open()?;
        x.xfixes_query_version(5, 0)?.reply()?;
        x.xinput_xi_query_version(2, 1)?.reply()?;
        // 限位时主设备没有坐标变化，仍需从物理设备读取原始位移。
        x.xinput_xi_select_events(
            x.root,
            &[xinput::EventMask {
                deviceid: 0,
                mask: vec![xinput::XIEventMask::RAW_MOTION],
            }],
        )?
        .check()?;
        let clip = x.generate_id()?;
        x.create_window(
            0,
            clip,
            x.root,
            at.0.try_into()?,
            at.1.try_into()?,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        x.map_window(clip)?.check()?;
        let mode = GrabMode::ASYNC;
        if x.grab_keyboard(false, x.root, 0u32, mode, mode)?
            .reply()?
            .status
            != GrabStatus::SUCCESS
            || x.grab_pointer(
                false,
                x.root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                mode,
                mode,
                clip,
                0u32,
                0u32,
            )?
            .reply()?
            .status
                != GrabStatus::SUCCESS
        {
            return Ok(None);
        }
        x.xfixes_hide_cursor(x.root)?.check()?;
        Ok(Some((x, clip)))
    }
    fn grab(at: Point, link: &Link, position: Packet) -> Result<Option<Self>> {
        let Some((x, clip)) = Self::capture(at)? else {
            return Ok(None);
        };
        let running = Arc::new(AtomicBool::new(true));
        let active = running.clone();
        let worker = thread::Builder::new()
            .name("kvm-x11".into())
            .spawn(move || {
                if let Err(_e) = pump(x, &active) {
                    debug_log!("X11 输入已中断：{_e}");
                }
            })?;
        let keys = Self {
            clip,
            running,
            worker: Some(worker),
        };
        link.send(Packet::Enter)?;
        link.send(position)?;
        Ok(Some(keys))
    }
    pub(super) fn switch(&self, link: &Link, position: Packet) -> Result<bool> {
        let Some(s) = ACTIVE.with_borrow(Weak::upgrade) else {
            return Ok(false);
        };
        let Some((desk, _)) = s.pointer.get() else {
            return Ok(false);
        };
        let links = s.links.borrow();
        let old = &links[desk - 1];
        if old.live.locked() {
            return Ok(false);
        }
        if old.send(Packet::Leave).is_err() {
            old.live.shutdown();
        }
        link.send(Packet::Enter)?;
        link.send(position)?;
        Ok(true)
    }
    pub(super) fn stopped(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }
}
impl Drop for Keyboard {
    fn drop(&mut self) {
        self.running.store(false, Relaxed);
        if let Some(worker) = self.worker.take() {
            // 解除 1px 限位，同时用 UnmapNotify 唤醒等待输入的线程。
            let _ = x11::with(|x| {
                x.unmap_window(self.clip)?.ignore_error();
                x.flush()?;
                Ok(())
            });
            let _ = worker.join();
        }
        BUTTON_MASK.set(0);
    }
}
fn translate(e: Event) -> Option<(Option<Packet>, Point)> {
    Some(match e {
        Event::XinputRawMotion(e) => {
            let mask = e.valuator_mask.first().copied().unwrap_or_default();
            if mask & 3 == 0 {
                return None;
            }
            let mut values = e.axisvalues_raw.iter();
            let mut axis = |i: u32| {
                if mask & (1 << i) == 0 {
                    0
                } else {
                    values
                        .next()
                        .map_or(0, |v| v.integral + i32::from(v.frac >= 1 << 31))
                }
            };
            (None, (axis(0), axis(1)))
        }
        Event::KeyPress(k) | Event::KeyRelease(k) => {
            let scan = scan(k.detail)?;
            let down = k.response_type == KEY_PRESS_EVENT;
            let quit = scan == 0x10
                && down
                && k.state
                    .contains(KeyButMask::SHIFT | KeyButMask::CONTROL | KeyButMask::MOD1)
                && !k.state.contains(KeyButMask::MOD4);
            (
                Some(if quit {
                    Packet::Stop
                } else {
                    Packet::Key(scan, down)
                }),
                (0, 0),
            )
        }
        Event::ButtonPress(b) | Event::ButtonRelease(b) => {
            let down = b.response_type == BUTTON_PRESS_EVENT;
            let packet = match b.detail {
                4..=7 if down => Packet::Wheel(
                    if matches!(b.detail, 4 | 7) { 120 } else { -120 },
                    b.detail >= 6,
                ),
                n => {
                    let i = BUTTONS.iter().position(|&v| v == n)?;
                    Packet::Button(i as u8, down)
                }
            };
            (Some(packet), (0, 0))
        }
        _ => return None,
    })
}

fn pump(x: X, running: &Arc<AtomicBool>) -> Result<()> {
    while running.load(Relaxed) {
        let Some(e) = x.poll_for_event()? else {
            x.wait(10)?;
            continue;
        };
        let Some((p, delta)) = translate(e) else {
            continue;
        };
        let guard = running.clone();
        slint::invoke_from_event_loop(move || {
            if !guard.load(Relaxed) {
                return;
            }
            let Some(s) = ACTIVE.with_borrow(Weak::upgrade) else {
                return;
            };
            let Some((desk, at)) = s.pointer.get() else {
                return;
            };
            let Some(p) = p else {
                return travel(&s, desk, at, delta);
            };
            if p == Packet::Stop {
                if let Some(m) = s.manager.upgrade() {
                    stop(&m, "");
                }
                return;
            }
            if let Packet::Button(n, down) = p {
                let mask = BUTTON_MASK.get();
                BUTTON_MASK.set(if down {
                    mask | 1 << n
                } else {
                    mask & !(1 << n)
                });
            }
            if p == Packet::Key(1, true) {
                s.links.borrow()[desk - 1].live.escape.store(true, Relaxed);
            }
            if input::shortcut_press(p) {
                s.links.borrow()[desk - 1]
                    .live
                    .pending
                    .fetch_add(1, Relaxed);
            }
            s.send(desk, p);
        })?;
    }
    // 确认 X 已解除限位后，主线程才能在另一条连接上复位指针。
    x.ungrab_keyboard(0u32)?;
    x.ungrab_pointer(0u32)?.check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_keys_match_windows() {
        for k in 0..=255 {
            if let Some(s) = scan(k) {
                assert!(input::supported(s));
                assert_eq!(code(s), Some(k));
            }
        }
        assert_eq!(scan(105), Some(0xe01d));
        assert_eq!(scan(133), Some(0xe05b));
        assert_eq!(code(0xe04b), Some(113));
        assert_eq!(scan(24), Some(0x10));
    }
}

#[cfg(test)]
#[test]
#[ignore = "仅在隔离 Xvfb 中运行，注入远端右键手势"]
fn x11_remote_gesture_uses_accent() -> Result<()> {
    use crate::mouse::native::{Input, Listener, set_color};
    assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
    let x = X::open()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut listener = None;
    set_color(slint::Color::from_rgb_u8(0xca, 0x58, 0x1e));
    Listener::sync(&mut listener, &Default::default(), move |e| {
        let _ = tx.send(e);
    })?;
    let screen = x.get_geometry(x.root)?.reply()?;
    let point = |px| {
        Packet::Move(
            scale(px, screen.width.into(), 65536) as u16,
            scale(200, screen.height.into(), 65536) as u16,
        )
    };
    let mut held = input::Held::default();
    held.apply(Packet::Enter)?;
    held.apply(point(100))?;
    held.apply(Packet::Button(1, true))?;
    held.apply(point(200))?;
    for _ in 0..50 {
        let pixel = x
            .get_image(ImageFormat::Z_PIXMAP, x.root, 150, 200, 1, 1, u32::MAX)?
            .reply()?;
        if pixel.data.starts_with(&[0x1e, 0x58, 0xca]) {
            held.apply(Packet::Button(1, false))?;
            while let Ok(event) = rx.recv_timeout(Duration::from_secs(2)) {
                if let Input::Run(_, commands) = event {
                    assert_eq!(commands[0], ["SendKeys", "Forward"]);
                    return Ok(());
                }
            }
            return Err("远端右键未触发手势".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("未绘制主题色轨迹".into())
}

#[cfg(test)]
#[test]
#[ignore = "仅在隔离 Xvfb 中运行，抓取和注入测试键鼠"]
fn x11_control_and_release() -> Result<()> {
    use super::link::tests::loopback;
    assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
    let x = X::open()?;
    check_session()?;
    let desk = layout::Desktop::local()?;
    assert_eq!(desk.size, (1280, 800));
    let mut held = input::Held::default();
    held.apply(Packet::Enter)?;
    held.apply(Packet::Move(32768, 32768))?;
    let p = x.pointer()?;
    assert_eq!((p.root_x, p.root_y), (640, 400));
    held.apply(Packet::Key(0x1d, true))?;
    held.apply(Packet::Button(0, true))?;
    let held_mask = KeyButMask::CONTROL | KeyButMask::BUTTON1;
    assert!(x.pointer()?.mask.contains(held_mask));
    held.apply(Packet::Leave)?;
    assert!(!x.pointer()?.mask.intersects(held_mask));
    let observer = X::open()?;
    observer.xinput_xi_query_version(2, 1)?.reply()?;
    observer
        .xinput_xi_select_events(
            observer.root,
            &[xinput::EventMask {
                deviceid: 1,
                mask: vec![xinput::XIEventMask::RAW_MOTION],
            }],
        )?
        .check()?;
    x.fake(MOTION_NOTIFY_EVENT, 1, 10, 10)?;
    assert!(matches!(
        observer.poll_for_event()?,
        Some(Event::XinputRawMotion(_))
    ));
    // 保留 F1 被动热键，抓取期间仅对端收到，返回后本地立即恢复。
    let f1 = code(0x3b).unwrap();
    x.grab_key(
        false,
        x.root,
        ModMask::default(),
        f1,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
    )?
    .check()?;
    let (capture, _) = Keyboard::capture((640, 400))?.unwrap();
    x.fake(MOTION_NOTIFY_EVENT, 1, 12, 5)?;
    x.fake(KEY_PRESS_EVENT, f1, 0, 0)?;
    x.fake(KEY_RELEASE_EVENT, f1, 0, 0)?;
    x.fake(KEY_PRESS_EVENT, 105, 0, 0)?;
    x.fake(KEY_RELEASE_EVENT, 105, 0, 0)?;
    x.fake(BUTTON_PRESS_EVENT, 4, 0, 0)?;
    x.fake(BUTTON_RELEASE_EVENT, 4, 0, 0)?;
    let mut events = Vec::new();
    while let Some(e) = capture.poll_for_event()? {
        if let Some(p) = translate(e) {
            events.push(p);
        }
    }
    let delta = events
        .iter()
        .fold((0, 0), |(x, y), (_, (dx, dy))| (x + dx, y + dy));
    assert_eq!(delta, (12, 5), "{events:?}");
    let packets: Vec<_> = events.into_iter().filter_map(|v| v.0).collect();
    assert_eq!(
        packets,
        [
            Packet::Key(0x3b, true),
            Packet::Key(0x3b, false),
            Packet::Key(0xe01d, true),
            Packet::Key(0xe01d, false),
            Packet::Wheel(120, false)
        ]
    );
    drop(capture);
    let (link, rx) = loopback(3);
    let pos = link.position((50, 100));
    let keyboard = Keyboard::grab((640, 400), &link, pos)?.ok_or("无法抓取")?;
    assert_eq!(rx.recv_timeout(Duration::from_secs(2))?, Packet::Enter);
    assert_eq!(rx.recv_timeout(Duration::from_secs(2))?, pos);
    assert_ne!(
        x.grab_keyboard(false, x.root, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)?
            .reply()?
            .status,
        GrabStatus::SUCCESS
    );
    drop(keyboard);
    x.fake(KEY_PRESS_EVENT, f1, 0, 0)?;
    x.fake(KEY_RELEASE_EVENT, f1, 0, 0)?;
    let mut local = vec![];
    while let Some(e) = x.poll_for_event()? {
        if let Event::KeyPress(k) | Event::KeyRelease(k) = e {
            local.push((k.response_type, k.detail));
        }
    }
    assert_eq!(local, [(KEY_PRESS_EVENT, f1), (KEY_RELEASE_EVENT, f1)]);
    assert_eq!(
        x.grab_keyboard(false, x.root, 0u32, GrabMode::ASYNC, GrabMode::ASYNC)?
            .reply()?
            .status,
        GrabStatus::SUCCESS
    );
    Ok(())
}
