//! 只按需抓取手势和边缘使用的鼠标键，其他点击由 X 原样重放。
use super::{Action, Commands, Config, recognizer};
use crate::{
    AppTray, Result,
    platform::{
        display,
        x11::{self, X},
    },
    settings::{input::Selection, kvm::ScreenLock},
    utils::notify,
};
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _},
        xproto::*,
    },
};

fn active(x: &X) -> Result<Window> {
    if let Some(w) = x.value(x.root, "_NET_ACTIVE_WINDOW")?.filter(|&w| w != 0) {
        return Ok(w);
    }
    Ok(x.get_input_focus()?.reply()?.focus)
}
fn fullscreen(x: &X, w: Window) -> bool {
    let check = || -> Result<bool> {
        let atom = x.atom("_NET_WM_STATE_FULLSCREEN")?;
        Ok(x.property(w, "_NET_WM_STATE")?
            .value32()
            .is_some_and(|mut v| v.any(|a| a == atom)))
    };
    check().unwrap_or(false)
}
fn app(x: &X, w: Window) -> Result<(String, String)> {
    let class = x.property(w, "WM_CLASS")?.value;
    let exe = class
        .split(|&v| v == 0)
        .find(|s| !s.is_empty())
        .ok_or("无应用名")?;
    let mut title = x.property(w, "_NET_WM_NAME")?.value;
    if title.is_empty() {
        title = x.property(w, "WM_NAME")?.value;
    }
    Ok((
        String::from_utf8_lossy(exe).into_owned(),
        String::from_utf8_lossy(&title).into_owned(),
    ))
}
fn clients(x: &X) -> Result<Vec<Window>> {
    let list = x.property(x.root, "_NET_CLIENT_LIST")?;
    Ok(list.value32().into_iter().flatten().collect())
}
pub fn windows() -> Vec<(String, String)> {
    x11::with(|x| {
        Ok(clients(x)?
            .into_iter()
            .filter_map(|w| app(x, w).ok())
            .collect())
    })
    .unwrap_or_default()
}
fn zone((x, y, w, h): display::Bounds, (px, py): (i32, i32), corner: bool) -> Option<usize> {
    let n = if corner { 3 } else { 1 };
    let side = |v, size| {
        if v < n {
            Some(0)
        } else if v >= size - n {
            Some(1)
        } else {
            None
        }
    };
    let a = side(px - x, w);
    let b = side(py - y, h);
    if corner {
        Some(4 + a? + 2 * b?)
    } else {
        a.or_else(|| b.map(|i| 2 + i))
    }
}
pub(crate) fn fullscreen_active() -> bool {
    x11::with(|x| Ok(fullscreen(x, active(x)?))).unwrap_or(true)
}
pub(crate) fn can_switch_screen(at: (i32, i32)) -> bool {
    !Selection::active()
        && display::monitor_at(at.0, at.1).is_some_and(|r| zone(r, at, true).is_none())
        && !fullscreen_active()
}

pub enum Host {
    App(slint::Weak<AppTray>),
}
pub enum Input {
    Zone,
    Run(Window, Commands),
    Hint(Option<(String, display::Bounds, i32, i32)>),
}

fn hint(data: Option<(String, display::Bounds, i32, i32)>) {
    thread_local! {static HINT:std::cell::RefCell<Option<crate::GestureHint>>=const{std::cell::RefCell::new(None)};}
    let Some((name, (x, y, w, h), font, offset)) = data else {
        if let Some(ui) = HINT.take() {
            let _ = ui.hide();
        }
        return;
    };
    let Ok(ui) = crate::GestureHint::new().map(crate::settings::themed) else {
        return;
    };
    hint(None);
    ui.set_matched(!name.is_empty());
    ui.set_caption(if name.is_empty() {
        "手势无匹配".into()
    } else {
        name.into()
    });
    ui.set_size(font as f32);
    let weak = ui.as_weak();
    HINT.set(Some(ui));
    let _ = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(window) = ui.window().winit_window().await else {
            return;
        };
        if !HINT.with_borrow(|v| {
            v.as_ref()
                .is_some_and(|current| std::ptr::eq(current.window(), ui.window()))
        }) {
            return;
        }
        let _ = display::prepare_overlay(&window);
        let _ = window.set_cursor_hittest(false);
        let _ = ui.show();
        let size = ui.window().size();
        ui.window().set_position(slint::PhysicalPosition::new(
            x + (w - size.width as i32) / 2,
            y + (h - offset - size.height as i32).max(0),
        ));
    });
}
impl Host {
    pub fn handle(&self, event: Input) {
        let Self::App(weak) = self;
        match event {
            Input::Hint(data) => hint(data),
            _ if Selection::active() => {}
            Input::Zone => {
                if let Some(tray) = weak.upgrade() {
                    tray.invoke_show_zone();
                }
            }
            Input::Run(w, cmds) => run(weak.clone(), w, cmds.into_iter(), ScreenLock::acquire()),
        }
    }
}
pub fn hotkey(host: Host, a: Action) {
    let Ok(w) = x11::with(|x| {
        let w = active(x)?;
        if fullscreen(x, w) {
            return Err("全屏".into());
        }
        Ok(w)
    }) else {
        return;
    };
    let Host::App(weak) = host;
    let lock = ScreenLock::acquire();
    if a.commands.iter().any(|c| {
        matches!(c[0].as_str(), "Text" | "SendKeys")
            || c[0] == "Window" && matches!(c[1].as_str(), "Switch" | "TaskView")
    }) {
        wait_for_release(weak, w, a.commands, lock);
    } else {
        run(weak, w, a.commands.into_iter(), lock);
    }
}
fn wait_for_release(
    weak: slint::Weak<AppTray>,
    w: Window,
    cmds: Commands,
    lock: Option<ScreenLock>,
) {
    let Ok(released) = x11::with(|x| {
        if active(x)? != w {
            return Err("目标窗口已改变".into());
        }
        Ok(x.query_keymap()?.reply()?.keys == [0; 32])
    }) else {
        return;
    };
    if released {
        run(weak, w, cmds.into_iter(), lock)
    } else {
        slint::Timer::single_shot(Duration::from_millis(20), move || {
            wait_for_release(weak, w, cmds, lock)
        });
    }
}

fn keysym(virtual_key: u16) -> u32 {
    use xkeysym::key::*;
    match virtual_key {
        0x10 => Shift_L,
        0x11 => Control_L,
        0x12 => Alt_L,
        0x5b => Super_L,
        13 => Return,
        9 => Tab,
        27 => Escape,
        8 => BackSpace,
        46 => Delete,
        45 => Insert,
        36 => Home,
        35 => End,
        33 => Page_Up,
        34 => Page_Down,
        37 => Left,
        38 => Up,
        39 => Right,
        40 => Down,
        44 => Print,
        166 => XF86_Back,
        167 => XF86_Forward,
        173 => XF86_AudioMute,
        174 => XF86_AudioLowerVolume,
        175 => XF86_AudioRaiseVolume,
        176 => XF86_AudioNext,
        177 => XF86_AudioPrev,
        179 => XF86_AudioPlay,
        187 => equal,
        189 => minus,
        188 => comma,
        190 => period,
        191 => slash,
        186 => semicolon,
        219 => bracketleft,
        221 => bracketright,
        220 => backslash,
        222 => apostrophe,
        192 => grave,
        112..=135 => F1 + u32::from(virtual_key - 112),
        _ => u32::from(virtual_key),
    }
}
fn send(x: &X, syms: &[u32]) -> Result<()> {
    let start = x.setup().min_keycode;
    let map = x
        .get_keyboard_mapping(start, x.setup().max_keycode - start + 1)?
        .reply()?;
    let mut keys = Vec::new();
    for sym in syms {
        let i = map
            .keysyms
            .chunks(map.keysyms_per_keycode as usize)
            .position(|line| line.contains(sym))
            .ok_or("当前键盘没有对应按键")?;
        keys.push(start + i as u8);
    }
    let mut count = 0;
    let mut result = Ok(());
    for &k in &keys {
        result = x.fake(KEY_PRESS_EVENT, k, 0, 0);
        if result.is_err() {
            break;
        }
        count += 1;
    }
    for &k in keys[..count].iter().rev() {
        let _ = x.fake(KEY_RELEASE_EVENT, k, 0, 0);
    }
    result
}
fn window(x: &X, w: Window, arg: &str) -> Result<()> {
    use xkeysym::key;
    let (name, words) = match arg {
        "TaskView" => return send(x, &[key::Super_L]),
        "Switch" => return send(x, &[key::Alt_L, key::Tab]),
        "Close" => ("_NET_CLOSE_WINDOW", [0, 2, 0, 0, 0]),
        "Minimize" => ("WM_CHANGE_STATE", [3, 0, 0, 0, 0]),
        "Pin" | "Top" => (
            "_NET_WM_STATE",
            [
                if arg == "Pin" { 1 } else { 2 },
                x.atom("_NET_WM_STATE_ABOVE")?,
                0,
                2,
                0,
            ],
        ),
        "Focus" => ("_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0]),
        _ => (
            "_NET_WM_STATE",
            [
                if arg == "Restore" { 0 } else { 2 },
                x.atom("_NET_WM_STATE_MAXIMIZED_HORZ")?,
                x.atom("_NET_WM_STATE_MAXIMIZED_VERT")?,
                2,
                0,
            ],
        ),
    };
    let e = ClientMessageEvent::new(32, w, x.atom(name)?, words);
    x.send_event(
        false,
        x.root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        e,
    )?
    .check()?;
    Ok(())
}

fn brightness(up: bool) -> Result<()> {
    use x11rb::protocol::randr::ConnectionExt as _;
    let bus = x11::with(|x| {
        let p = x.pointer()?;
        let monitors = x.randr_get_monitors(x.root, true)?.reply()?;
        let m = monitors
            .monitors
            .iter()
            .find(|m| {
                (0..i32::from(m.width)).contains(&(i32::from(p.root_x) - i32::from(m.x)))
                    && (0..i32::from(m.height)).contains(&(i32::from(p.root_y) - i32::from(m.y)))
            })
            .ok_or("未找到显示器")?;
        let output = x
            .randr_get_output_info(*m.outputs.first().ok_or("没有输出")?, 0u32)?
            .reply()?;
        let name = std::str::from_utf8(&output.name)?.replace("HDMI-", "HDMI-A-");
        for entry in std::fs::read_dir("/sys/class/drm")?.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .ends_with(&format!("-{name}"))
                && let Ok(ddc) = entry.path().join("ddc").canonicalize()
                && let Some(bus) = ddc
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|v| v.strip_prefix("i2c-"))
                    .and_then(|s| s.parse::<u32>().ok())
            {
                return Ok(bus);
            }
        }
        Err("没有 DDC 总线".into())
    });
    if let Ok(n) = bus {
        let mut c = Command::new("ddcutil");
        c.args([
            "--bus",
            &n.to_string(),
            "setvcp",
            "10",
            if up { "+" } else { "-" },
            "5",
        ]);
        if launch(c).is_ok() {
            return Ok(());
        }
    }
    x11::with(|x| {
        send(
            x,
            &[if up {
                xkeysym::key::XF86_MonBrightnessUp
            } else {
                xkeysym::key::XF86_MonBrightnessDown
            }],
        )
    })
}

fn launch(mut command: Command) -> Result<()> {
    let mut child = command.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
fn command(tray: &AppTray, w: Window, row: &[String]) -> Result<()> {
    use xkeysym::key;
    let arg = row[1].as_str();
    match row[0].as_str() {
        "Internal" => match arg {
            "Capture" | "OCR" => tray.invoke_capture(arg == "OCR"),
            "Audio" => tray.invoke_open_audio(),
            "Settings" => tray.invoke_settings_request(),
            "Reopen" => tray.invoke_reopen_last_pin(),
            "CloseAll" => tray.invoke_close_all_request(),
            "Exit" => tray.invoke_exit_request(),
            _ => return Err("未知操作".into()),
        },
        "Execute" | "OpenUrl" => {
            if arg.eq_ignore_ascii_case("calc.exe") && row.len() == 2 {
                for name in ["gnome-calculator", "kcalc", "galculator", "xcalc"] {
                    if launch(Command::new(name)).is_ok() {
                        return Ok(());
                    }
                }
                return Err("未找到计算器".into());
            }
            let mut c = if row[0] == "Execute" && !std::path::Path::new(arg).is_dir() {
                Command::new(arg)
            } else {
                let mut c = Command::new("xdg-open");
                c.arg(arg);
                c
            };
            if let Some(params) = row.get(2) {
                c.args(shlex::split(params).ok_or("参数引号不匹配")?);
            }
            launch(c)?;
        }
        "Window" => x11::with(|x| window(x, w, arg))?,
        "System" => match arg {
            "Explorer" => {
                let mut open = Command::new("xdg-open");
                open.arg(std::env::var_os("HOME").ok_or("未找到主目录")?);
                launch(open)?;
            }
            "BrightnessUp" | "BrightnessDown" => brightness(arg == "BrightnessUp")?,
            "Lock" | "Sleep" | "Shutdown" | "Restart" => {
                let (tool, op) = match arg {
                    "Lock" => ("loginctl", "lock-session"),
                    "Sleep" => ("systemctl", "suspend"),
                    "Shutdown" => ("systemctl", "poweroff"),
                    _ => ("systemctl", "reboot"),
                };
                let mut c = Command::new(tool);
                c.arg(op);
                launch(c)?;
            }
            _ => x11::with(|x| {
                send(
                    x,
                    &[match arg {
                        "VolumeUp" => key::XF86_AudioRaiseVolume,
                        "VolumeDown" => key::XF86_AudioLowerVolume,
                        "Mute" => key::XF86_AudioMute,
                        _ => return Err("未知系统操作".into()),
                    }],
                )
            })?,
        },
        "Text" | "SendKeys" => x11::with(|x| {
            if active(x)? != w {
                return Err("目标窗口已改变".into());
            }
            if row[0] == "Text" {
                arboard::Clipboard::new()?.set_text(arg)?;
                send(x, &[key::Control_L, key::V])
            } else {
                let syms: Vec<_> = super::keys(arg)
                    .ok_or("无效快捷键")?
                    .into_iter()
                    .map(keysym)
                    .collect();
                send(x, &syms)
            }
        })?,
        _ => return Err("未知指令".into()),
    }
    Ok(())
}
fn run(
    weak: slint::Weak<AppTray>,
    w: Window,
    mut rows: std::vec::IntoIter<Vec<String>>,
    _lock: Option<ScreenLock>,
) {
    let Some(tray) = weak.upgrade() else { return };
    while let Some(row) = rows.next() {
        if row[0] == "Delay" {
            slint::Timer::single_shot(
                Duration::from_millis(row[1].parse().unwrap_or(0)),
                move || run(weak, w, rows, _lock),
            );
            return;
        }
        if let Err(e) = command(&tray, w, &row) {
            notify("指令执行失败", &e.to_string());
            return;
        }
    }
}

pub struct Listener {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    config: Config,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        hint(None);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}
fn grab(x: &X, key: ButtonIndex) -> Result<()> {
    // 不抢占窗口管理器保留的 Alt/Super + 鼠标组合键。
    for mods in [
        ModMask::default(),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ] {
        x.grab_button(
            false,
            x.root,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::SYNC,
            GrabMode::ASYNC,
            0u32,
            0u32,
            key,
            mods,
        )?
        .check()?;
    }
    Ok(())
}
impl Listener {
    pub fn sync(
        slot: &mut Option<Self>,
        c: &Config,
        dispatch: impl Fn(Input) + Send + 'static,
    ) -> Result<()> {
        if slot.as_ref().is_some_and(|l| l.config == *c) {
            return Ok(());
        }
        slot.take();
        if !c.enabled && !c.shake_enabled() && !c.triggers.iter().any(|t| t.enabled) {
            return Ok(());
        }
        let x = X::open()?;
        if c.enabled {
            grab(&x, ButtonIndex::M3)?;
        }
        if c.shake_enabled() || c.triggers.iter().any(|t| t.enabled) {
            x.xinput_xi_query_version(2, 1)?.reply()?;
            x.xinput_xi_select_events(
                x.root,
                &[xinput::EventMask {
                    deviceid: 1, // XIAllMasterDevices
                    mask: vec![xinput::XIEventMask::RAW_MOTION],
                }],
            )?
            .check()?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let config = c.clone();
        let worker = thread::Builder::new()
            .name("x11-gestures".into())
            .spawn(move || {
                if let Err(e) = listen(&x, &config, &running, dispatch) {
                    notify("鼠标监听已停止", &e.to_string());
                }
            })?;
        *slot = Some(Self {
            stop,
            worker: Some(worker),
            config: c.clone(),
        });
        Ok(())
    }
}
struct Stroke {
    points: Vec<(f32, f32)>,
    target: Window,
    group: Option<usize>,
    last: Instant,
}
// 窗框也可能有自己的 WM_CLASS。按窗口管理器登记的客户窗口识别整个窗框，含标题栏。
fn under_pointer(x: &X, child: Window) -> Result<Window> {
    if child == 0 {
        return Ok(x.root);
    }
    let clients = clients(x)?;
    let mut w = child;
    while !clients.contains(&w) {
        let frame = x.query_tree(w)?.reply()?;
        if let Some(&client) = frame.children.iter().find(|id| clients.contains(id)) {
            return Ok(client);
        }
        let next = x.query_pointer(w)?.reply()?.child;
        if next == 0 {
            break;
        }
        w = next;
    }
    Ok(w)
}

fn target(x: &X, c: &Config, child: Window, gesture: bool) -> Option<(Window, Option<usize>)> {
    let hovered = under_pointer(x, child).ok()?;
    let w = if gesture { hovered } else { active(x).ok()? };
    let own = |w| x.value(w, "_NET_WM_PID").ok().flatten() == Some(std::process::id());
    if own(w) || hovered != w && own(hovered) || fullscreen(x, w) {
        return None;
    }
    let (exe, title) = app(x, w).unwrap_or_default();
    c.allows(&exe, &title).then(|| (w, c.group(&exe)))
}

// 全屏抓取滚轮再 ReplayPointer 会丢失部分应用的 XI2 平滑滚动。
// 仅在命中已配置的边缘时接管对应按钮，离开即还给应用。
fn edge_buttons(x: &X, c: &Config, edge: Option<usize>, grabbed: &mut [bool; 3]) -> Result<()> {
    for (i, key) in [ButtonIndex::M4, ButtonIndex::M5, ButtonIndex::M2]
        .into_iter()
        .enumerate()
    {
        let enabled = edge.is_some_and(|n| {
            let t = &c.triggers[n];
            t.enabled && !t.actions[i].is_empty()
        });
        if enabled != grabbed[i] {
            if enabled {
                grab(x, key)?;
            } else {
                x.ungrab_button(key, x.root, ModMask::ANY)?.check()?;
            }
            grabbed[i] = enabled;
        }
    }
    Ok(())
}
fn listen(x: &X, c: &Config, stop: &AtomicBool, dispatch: impl Fn(Input)) -> Result<()> {
    let mut grabbed = [false; 3];
    let mut stroke: Option<Stroke> = None;
    let mut corner = None;
    let mut shake = None;
    let mut trail = None;
    let mut last_hint = None;
    let mut painted = None::<Instant>;
    let mut monitors = display::monitors();
    let mut updated = Instant::now();
    let timeout = Duration::from_millis(c.timeout as u64);
    let xdnd = x.atom("XdndSelection")?;
    while !stop.load(Relaxed) {
        if updated.elapsed() >= Duration::from_secs(3) {
            monitors = display::monitors();
            updated = Instant::now();
        }
        let hit = |p: (i32, i32), angle| {
            monitors
                .iter()
                .find(|&&(a, b, w, h)| (a..a + w).contains(&p.0) && (b..b + h).contains(&p.1))
                .and_then(|&r| zone(r, p, angle))
        };
        let Some(event) = x.poll_for_event()? else {
            if stroke.as_ref().is_some_and(|s| s.last.elapsed() > timeout) {
                trail.take();
                if last_hint.take().is_some() {
                    dispatch(Input::Hint(None));
                }
            }
            x.wait(30)?;
            continue;
        };
        match event {
            Event::ButtonPress(e) => {
                let edge = hit((e.root_x.into(), e.root_y.into()), false);
                let dir = match e.detail {
                    4 => 0,
                    5 => 1,
                    _ => 2,
                };
                let trigger = edge
                    .map(|i| &c.triggers[i])
                    .filter(|t| t.enabled && !t.actions[dir].is_empty());
                let gesture = e.detail == 3 && c.enabled;
                let action = (!Selection::active() && (gesture || trigger.is_some()))
                    .then(|| target(x, c, e.child, gesture))
                    .flatten();
                let Some((w, group)) = action else {
                    x.allow_events(Allow::REPLAY_POINTER, e.time)?;
                    x.flush()?;
                    continue;
                };
                x.allow_events(Allow::ASYNC_POINTER, e.time)?;
                x.flush()?;
                if gesture {
                    stroke = Some(Stroke {
                        points: vec![(e.root_x.into(), e.root_y.into())],
                        target: w,
                        group,
                        last: Instant::now(),
                    });
                } else if let Some(t) = trigger {
                    dispatch(Input::Run(w, t.actions[dir].clone()));
                }
            }
            Event::MotionNotify(e) => {
                let Some(s) = stroke.as_mut() else { continue };
                let p = (e.root_x as f32, e.root_y as f32);
                let d = recognizer::distance(*s.points.last().unwrap(), p);
                if d < if s.points.len() == 1 {
                    c.distance as f32
                } else {
                    3.
                } || s.points.len() >= 1024
                    || s.last.elapsed() > timeout
                {
                    continue;
                }
                // 确认是拖动后再请求聚焦，普通右键点击仍由原应用处理。
                if s.points.len() == 1 && s.target != x.root && active(x).ok() != Some(s.target) {
                    let _ = window(x, s.target, "Focus");
                }
                s.points.push(p);
                s.last = Instant::now();
                if painted.is_some_and(|t| t.elapsed() < Duration::from_millis(16)) {
                    continue;
                }
                painted = Some(Instant::now());
                let name = recognizer::recognize(&s.points, c.sensitivity)
                    .and_then(|sign| c.find(s.group, sign))
                    .map_or("", |a| a.name.as_str());
                if last_hint != Some(name)
                    && let Some(r) = display::monitor_at(p.0 as i32, p.1 as i32)
                {
                    last_hint = Some(name);
                    dispatch(Input::Hint(Some((name.into(), r, c.font, c.offset))));
                }
                if trail.is_none() {
                    trail = Trail::new(c.width as u32).ok();
                }
                if let Some(t) = &trail {
                    let _ = t.draw(&s.points, c.arrow);
                }
            }
            Event::ButtonRelease(e) if e.detail == 3 => {
                trail.take();
                if last_hint.take().is_some() {
                    dispatch(Input::Hint(None));
                }
                let Some(s) = stroke.take() else { continue };
                if s.points.len() == 1 {
                    x.ungrab_button(ButtonIndex::M3, x.root, ModMask::ANY)?
                        .check()?;
                    x.fake(BUTTON_PRESS_EVENT, 3, 0, 0)?;
                    x.fake(BUTTON_RELEASE_EVENT, 3, 0, 0)?;
                    grab(x, ButtonIndex::M3)?;
                } else if s.last.elapsed() < timeout
                    && let Some(sign) = recognizer::recognize(&s.points, c.sensitivity)
                    && let Some(a) = c.find(s.group, sign)
                {
                    dispatch(Input::Run(s.target, a.commands.clone()));
                }
            }
            Event::XinputRawMotion(e) if e.valuator_mask.first().is_some_and(|v| v & 3 != 0) => {
                if Selection::active() || stroke.is_some() {
                    edge_buttons(x, c, None, &mut grabbed)?;
                    continue;
                }
                let p = x.pointer()?;
                let at = (i32::from(p.root_x), i32::from(p.root_y));
                edge_buttons(x, c, hit(at, false), &mut grabbed)?;
                let next = hit(at, true);
                if !p.mask.contains(KeyButMask::BUTTON1)
                    && next != corner
                    && let Some(i) = next
                    && c.triggers[i].enabled
                    && let Some((w, _)) = target(x, c, p.child, false)
                {
                    dispatch(Input::Run(w, c.triggers[i].actions[0].clone()));
                }
                corner = next;
                if c.shake_enabled() && p.mask.contains(KeyButMask::BUTTON1) {
                    let (anchor, previous, count, start) =
                        shake.get_or_insert((at, 0, 0, Instant::now()));
                    let (dx, dy) = (at.0 - anchor.0, at.1 - anchor.1);
                    if dx.abs().max(dy.abs()) >= 32 && *count < 3 {
                        let dir = if dx.abs() > dy.abs() {
                            dx.signum()
                        } else {
                            2 * dy.signum()
                        };
                        if dir == -*previous && start.elapsed() < Duration::from_millis(800) {
                            *count += 1;
                        } else if dir != *previous || start.elapsed() >= Duration::from_millis(800)
                        {
                            *start = Instant::now();
                            *count = 0;
                        }
                        *previous = dir;
                        *anchor = at;
                        if *count == 3 && x.get_selection_owner(xdnd)?.reply()?.owner != 0 {
                            dispatch(Input::Zone);
                        }
                    }
                } else {
                    shake = None;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

static TRAIL_COLOR: AtomicU32 = AtomicU32::new(0);

pub(crate) fn set_color(c: slint::Color) {
    TRAIL_COLOR.store(
        u32::from_be_bytes([0, c.red(), c.green(), c.blue()]),
        Relaxed,
    );
}

struct Trail {
    x: X,
    window: Window,
    mask: Pixmap,
    gc: Gcontext,
    area: Rectangle,
}
impl Trail {
    fn new(width: u32) -> Result<Self> {
        let x = X::open()?;
        let g = x.get_geometry(x.root)?.reply()?;
        let area = Rectangle {
            x: 0,
            y: 0,
            width: g.width,
            height: g.height,
        };
        let window = x.generate_id()?;
        let mask = x.generate_id()?;
        let gc = x.generate_id()?;
        // Mutter 会给普通形状窗口加阴影。优先使用 ARGB 视觉，仍只绘制一位蒙版。
        let argb = x
            .setup()
            .roots
            .iter()
            .find(|s| s.root == x.root)
            .and_then(|s| s.allowed_depths.iter().find(|d| d.depth == 32))
            .and_then(|d| {
                d.visuals
                    .iter()
                    .find(|v| v.class == VisualClass::TRUE_COLOR)
            });
        let (depth, visual, colormap) = if let Some(v) = argb {
            let map = x.generate_id()?;
            x.create_colormap(ColormapAlloc::NONE, map, x.root, v.visual_id)?;
            (32, v.visual_id, map)
        } else {
            (0, 0, 0)
        };
        x.create_window(
            depth,
            window,
            x.root,
            0,
            0,
            g.width,
            g.height,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .override_redirect(1)
                .colormap(colormap)
                .border_pixel(0)
                .background_pixel(0xff00_0000 | TRAIL_COLOR.load(Relaxed)),
        )?;
        x.input_region(window, &[])?;
        x.create_pixmap(1, mask, x.root, g.width, g.height)?;
        x.create_gc(
            gc,
            mask,
            &CreateGCAux::new()
                .line_width(width)
                .cap_style(CapStyle::ROUND)
                .join_style(JoinStyle::ROUND),
        )?;
        Ok(Self {
            x,
            window,
            mask,
            gc,
            area,
        })
    }
    fn draw(&self, points: &[(f32, f32)], arrow: bool) -> Result<()> {
        use x11rb::protocol::shape::{ConnectionExt, SK, SO};
        let x = &self.x;
        let point = |(a, b): (f32, f32)| Point {
            x: a as i16,
            y: b as i16,
        };
        x.change_gc(self.gc, &ChangeGCAux::new().foreground(0))?;
        x.poly_fill_rectangle(self.mask, self.gc, &[self.area])?;
        x.change_gc(self.gc, &ChangeGCAux::new().foreground(1))?;
        x.poly_line(
            CoordMode::ORIGIN,
            self.mask,
            self.gc,
            &points.iter().copied().map(point).collect::<Vec<_>>(),
        )?;
        if arrow {
            x.fill_poly(
                self.mask,
                self.gc,
                PolyShape::CONVEX,
                CoordMode::ORIGIN,
                &recognizer::arrow(points, 16.).map(point),
            )?;
        }
        x.shape_mask(SO::SET, SK::BOUNDING, self.window, 0, 0, self.mask)?;
        x.map_window(self.window)?;
        x.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn virtual_keys_and_monitor_edges() {
        use xkeysym::key;
        assert_eq!(keysym(0x11), key::Control_L);
        assert_eq!(keysym(0x43), key::C);
        assert_eq!(keysym(0x7b), key::F12);
        let r = (1280, 100, 800, 600);
        assert_eq!(zone(r, (1281, 101), true), Some(4));
        assert_eq!(zone(r, (2079, 699), true), Some(7));
        assert_eq!(zone(r, (2079, 300), false), Some(1));
        assert_eq!(zone(r, (1282, 300), false), None);
    }
    #[test]
    #[ignore = "仅在隔离 Xvfb 中测试滚轮和边缘动作"]
    fn x11_wheel_only_grabbed_at_enabled_edge() -> Result<()> {
        assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
        let x = X::open()?;
        let mut slot = None;
        let (tx, rx) = std::sync::mpsc::channel();
        Listener::sync(&mut slot, &Config::default(), move |e| {
            let _ = tx.send(e);
        })?;
        let move_to = |px| -> Result<()> {
            x.fake(MOTION_NOTIFY_EVENT, 0, px, 300)?;
            thread::sleep(Duration::from_millis(50));
            Ok(())
        };
        let wheel = |button| -> Result<()> {
            x.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
            x.fake(BUTTON_RELEASE_EVENT, button, 0, 0)
        };
        move_to(0)?;
        wheel(4)?;
        let Input::Run(_, action) = rx.recv_timeout(Duration::from_secs(1))? else {
            panic!("边缘动作未触发")
        };
        assert_eq!(action[0], ["System", "BrightnessUp"]);
        move_to(400)?;
        // 另一客户端可以直接接收滚轮，不能依赖 ReplayPointer。
        for (button, key) in [(4, ButtonIndex::M4), (5, ButtonIndex::M5)] {
            grab(&x, key)?;
            wheel(button)?;
            assert!(
                matches!(x.poll_for_event()?, Some(Event::ButtonPress(e)) if e.detail == button)
            );
            x.allow_events(Allow::ASYNC_POINTER, 0u32)?.check()?;
            assert!(
                matches!(x.poll_for_event()?, Some(Event::ButtonRelease(e)) if e.detail == button)
            );
        }
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    #[ignore = "仅在隔离 Xvfb 中测试右键手势"]
    fn x11_gesture() -> Result<()> {
        assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
        let x = X::open()?;
        let mut slot = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let c = Config::default();
        Listener::sync(&mut slot, &c, move |e| {
            if let Input::Run(_, commands) = e {
                let _ = tx.send(commands);
            }
        })?;
        x.fake(MOTION_NOTIFY_EVENT, 0, 100, 200)?;
        x.fake(BUTTON_PRESS_EVENT, 3, 0, 0)?;
        for n in 1..=10 {
            x.fake(MOTION_NOTIFY_EVENT, 0, 100 + 10 * n, 200)?;
        }
        x.fake(BUTTON_RELEASE_EVENT, 3, 0, 0)?;
        let commands = rx.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(commands[0], ["SendKeys", "Forward"]);

        // 无 WM_CLASS 的本进程窗口也应放行右键和边缘滚轮。
        use x11rb::wrapper::ConnectionExt as _;
        let w = x.hidden()?;
        let pid = x.atom("_NET_WM_PID")?;
        let owner = [std::process::id()];
        x.change_property32(PropMode::REPLACE, w, pid, AtomEnum::CARDINAL, &owner)?
            .check()?;
        for gesture in [true, false] {
            assert!(target(&x, &c, w, gesture).is_none());
        }
        Ok(())
    }
}
