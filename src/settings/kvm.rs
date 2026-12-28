//! KVM 保持独立于可导入导出的设置。穿屏和返回统一切换键鼠归属。
mod audio;
mod clipboard;
pub(super) mod identity;
mod input;
mod layout;
mod link;
#[cfg(target_os = "linux")]
#[path = "../platform/linux/kvm.rs"]
mod linux;

use super::{Manager, OWNER, data::Data};
#[cfg(windows)]
use crate::KvmEdge;
use crate::{Kvm, KvmBar, KvmDevice, Result, Settings, mouse::native, platform, utils};
pub(super) use audio::Endpoint;
use clipboard::drag;
use identity::{Code, Identity, Key, LOCAL, RATES};
use layout::{Layout, Point};
use link::{Link, Notice, Target};
#[cfg(windows)]
use slint::winit_030::EventResult;
use slint::{
    ComponentHandle, PhysicalPosition, Timer, TimerMode,
    winit_030::{WinitWindowAccessor, winit},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::SyncSender,
    },
    time::Duration,
};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::EqualRect,
    UI::{
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture},
        Shell::IsUserAnAdmin,
        WindowsAndMessaging::*,
    },
};
#[cfg(windows)]
use winit::event::{MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::DeviceEvents;

const MAX_RECEIVERS: usize = 4;
const TICK: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Packet {
    Stop,
    Known(bool),
    Confirm,
    Pair,
    Approved,
    Paired,
    Screen(u16, u16, u16, u16),
    Ready(u16, u16),
    Start,
    PreventSleep(bool),
    Ping(u8),
    Hold,
    Enter,
    Leave,
    Move(u16, u16),
    Button(u8, bool),
    Wheel(i16, bool),
    Key(u16, bool),
}

thread_local! {
    static REPORT: std::cell::OnceCell<Box<dyn Fn(State)>> = const { std::cell::OnceCell::new() };
    static ACTIVE: RefCell<Weak<Session>> = const { RefCell::new(Weak::new()) };
    #[cfg(windows)]
    static HELPER: Cell<u32> = const { Cell::new(0) };
    pub(super) static RECEIVING: Cell<bool> = const { Cell::new(false) };
}

// 控制端只需要知道能否穿屏。嵌套的操作（如截图转文字识别）由最后一个持有者解锁。
static ACTIONS: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct ScreenLock(());

impl ScreenLock {
    pub(crate) fn acquire() -> Option<Self> {
        if !RECEIVING.get() {
            return None;
        }
        if ACTIONS.fetch_add(1, Relaxed) == 0 {
            Self::relay(true);
        }
        Some(Self(()))
    }

    fn relay(_locked: bool) {
        #[cfg(windows)]
        if let Some(m) = OWNER.with_borrow(Weak::upgrade)
            && let Some(helper) = m.helper.borrow().as_ref()
        {
            helper.screen_lock(_locked);
        }
    }
}

impl Drop for ScreenLock {
    fn drop(&mut self) {
        if ACTIONS.fetch_sub(1, Relaxed) == 1 {
            Self::relay(false);
        }
    }
}

fn screen_locked() -> bool {
    ACTIONS.load(Relaxed) != 0
}

pub(super) struct Session {
    manager: Weak<Manager>,
    sender: bool,
    bar: KvmBar,
    #[cfg(windows)]
    edge: KvmEdge,
    timer: Timer,
    // 0 是本机，1..=4 依次对应 links。仅末尾允许有一台正在配对的设备。
    links: RefCell<Vec<Link>>,
    clipboard: RefCell<Option<clipboard::Service>>,
    audio: RefCell<[audio::Lane; 2]>,
    drag: RefCell<drag::State>,
    #[cfg(windows)]
    pub(super) suspended: Cell<bool>,
    #[cfg(target_os = "linux")]
    returned: Cell<Option<std::time::Instant>>,
    stage: Cell<i32>,
    retry_after: Cell<Option<std::time::Instant>>,
    code: Cell<Code>,
    reply: Cell<Option<SyncSender<Code>>>,
    consent: Cell<slint::Weak<crate::Prompt>>,
    layout: RefCell<Layout>,
    addresses: RefCell<String>,
    #[cfg(windows)]
    bar_hwnd: Cell<HWND>,
    pointer: Cell<Option<(usize, Point)>>,
    desktop: Point,
    origin: Cell<Option<PhysicalPosition>>,
    #[cfg(windows)]
    edge_hwnd: Cell<HWND>,
    keyboard: RefCell<Option<input::Keyboard>>,
}

#[cfg(windows)]
fn elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

fn parse_peer(text: &str) -> Option<std::net::Ipv4Addr> {
    text.trim()
        .parse()
        .ok()
        .filter(std::net::Ipv4Addr::is_private)
}

fn parse_code(text: &str) -> Result<Code> {
    let text = text.trim().as_bytes();
    if text.len() != 6 || !text.iter().all(u8::is_ascii_alphanumeric) {
        return Err("请输入正确的配对密钥".into());
    }
    Ok(Code::try_from(text)?.map(|b| b.to_ascii_uppercase()))
}

pub(super) fn init(m: &Rc<Manager>, id: &Identity) {
    #[cfg(windows)]
    if !m.config.borrow().admin || !elevated() {
        return;
    }
    std::sync::LazyLock::force(&LOCAL);
    if !id.sender && id.enabled {
        let weak = Rc::downgrade(m);
        Timer::single_shot(Duration::ZERO, move || {
            let Some(m) = weak.upgrade() else { return };
            if m.kvm.borrow().is_some() {
                return;
            }
            if let Err(e) = Session::start(&m, None) {
                let reason = e.to_string();
                stop(&m, &reason);
                utils::notify("无法开启键鼠共享", &reason);
            }
        });
    }
}

// 管道只传设置操作和显示状态。设备授权、连接和键鼠事件均留在管理员进程。
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) enum Command {
    Refresh,
    Role(bool),
    Rate(usize),
    ClipboardLimit(i32),
    Listen,
    Start {
        ip: std::net::Ipv4Addr,
        pair_only: bool,
    },
    Connect(Key),
    Disconnect(Key),
    Code(Code),
    Forget(Key, bool),
    EditDevice(Key, String, u8, bool),
    Place(usize, f32, f32, bool),
    Audio(usize, audio::Endpoint, i32),
    DragFiles(u64, Vec<std::path::PathBuf>),
    Stop,
    Closed,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct State {
    #[cfg(windows)]
    drag_probe: Option<(u64, Point)>,
    stage: i32,
    pub(super) receiving: bool,
    status: Option<String>,
    peer: String,
    local_ip: String,
    addresses: String,
    code: Code,
    devices: Vec<(Key, String, bool)>,
    audio: [audio::Route; 2],
    audio_waiting: bool,
    tiles: Vec<layout::Tile>,
}

#[cfg(windows)]
pub(super) struct Worker(Option<std::thread::JoinHandle<()>>);

#[cfg(windows)]
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = slint::quit_event_loop();
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn post_hotkey(id: u32) -> Result<()> {
    slint::invoke_from_event_loop(move || {
        let helper = HELPER.get();
        if helper != 0 {
            unsafe { PostThreadMessageW(helper, WM_HOTKEY, id as usize, 0) };
        } else if let Some(tray) = OWNER
            .with_borrow(Weak::upgrade)
            .and_then(|m| m.tray.upgrade())
        {
            tray.invoke_hotkey(id as i32, true);
            tray.invoke_hotkey(id as i32, false);
        }
    })?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn post(cmd: Command) -> Result<()> {
    slint::invoke_from_event_loop(move || {
        if let Some(m) = OWNER.with_borrow(Weak::upgrade) {
            execute(&m, cmd);
        }
    })?;
    Ok(())
}

#[cfg(windows)]
impl Worker {
    pub(super) fn start(
        id: u32,
        config: super::Config,
        report: impl Fn(State) + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("kvm".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let _runtime = platform::WinRt::ui()?;
                    HELPER.set(id);
                    REPORT.with(|f| {
                        let _ = f.set(Box::new(report));
                    });
                    let pins = Rc::new(crate::pin::Manager::default());
                    pins.install_backend()?;
                    config.apply_appearance();
                    let m = super::create_manager(
                        Default::default(),
                        Default::default(),
                        pins,
                        std::env::current_exe()?.with_file_name("settings.json"),
                        config,
                    )?;
                    global_hotkey::GlobalHotKeyEvent::set_event_handler(Some(
                        move |e: global_hotkey::GlobalHotKeyEvent| {
                            if e.id == super::keys::kvm_exit().id()
                                && e.state == global_hotkey::HotKeyState::Pressed
                            {
                                let _ = post(Command::Stop);
                            }
                        },
                    ));
                    init(&m, &Data::load()?.kvm);
                    tx.send(())?;
                    slint::run_event_loop_until_quit()?;
                    m.stop_input();
                    Ok(())
                };
                utils::notify_error("KVM 启动失败", run());
            })?;
        rx.recv_timeout(Duration::from_secs(3))?;
        Ok(Self(Some(worker)))
    }
}

fn publish(m: &Manager, status: Option<&str>) {
    let mut state = State {
        status: status.map(str::to_owned),
        ..Default::default()
    };
    if let Some(s) = m.kvm.borrow().as_ref() {
        state.stage = s.stage.get();
        state.receiving = !s.sender && state.stage == 4;
        state.code = s.code.get();
        let links = s.links.borrow();
        if !s.sender || state.stage != 4 {
            state.peer = links
                .last()
                .and_then(|l| l.ip)
                .map(|ip| ip.to_string())
                .unwrap_or_default();
        }
        state.local_ip = s.bar.get_ip().to_string();
        state.addresses = s.addresses.borrow().clone();
        state.devices = links
            .iter()
            .filter_map(|l| {
                let audio = l
                    .live
                    .clipboard
                    .get()
                    .is_some_and(|p| p.audio.is_some() && !p.closed.load(Relaxed));
                Some((l.key()?, l.ip?.to_string(), audio))
            })
            .collect();
        let audio = s.audio.borrow();
        state.audio = audio.each_ref().map(|lane| lane.route.clone());
        state.audio_waiting = audio.iter().any(audio::Lane::waiting);
        let [speaker, microphone] = audio.each_ref().map(audio::Lane::status);
        s.bar.set_speaker(speaker);
        s.bar.set_microphone(microphone);
        if s.sender {
            s.bar.set_receiver_count(state.devices.len() as i32);
        }
        state.tiles = s.layout.borrow_mut().tiles();
    }
    REPORT.with(|report| match report.get() {
        Some(send) => send(state),
        None => apply_state(state),
    });
}

fn with_page(f: impl FnOnce(&Rc<Manager>, &Settings) -> Result<()>) {
    if let Some(m) = OWNER.with_borrow(Weak::upgrade)
        && let Some(ui) = m.window.borrow().upgrade()
        && let Err(e) = f(&m, &ui)
    {
        ui.global::<Kvm>().set_status(e.to_string().into());
    }
}

fn bind_devices(page: &Kvm, state: &State, endpoints: &mut Vec<Endpoint>) -> Vec<KvmDevice> {
    use Endpoint::{Local, Remote};

    let sender = page.get_sender();
    page.set_count(state.devices.len() as i32);
    let mut computers = vec![KvmDevice::default(); state.devices.len() + 1];
    computers[0].name = LOCAL.name.as_str().into();
    computers[0].system = LOCAL.system.as_str().into();
    computers[0].ip = state.local_ip.as_str().into();
    computers[0].audio = sender;
    for (i, (_, ip, audio)) in state.devices.iter().enumerate() {
        let device = &mut computers[i + 1];
        device.desk = (i + 1) as i32;
        device.ip = ip.as_str().into();
        device.audio = sender && *audio;
    }
    endpoints.clear();
    if !sender {
        return computers;
    }
    endpoints.push(Local);
    endpoints.extend(state.devices.iter().map(|(key, _, _)| Remote(*key)));
    for (device, &key) in computers.iter_mut().zip(endpoints.iter()) {
        device.speaker = state.audio[0].role(key);
        device.microphone = state.audio[1].role(key);
    }
    page.set_local(computers[0].clone());
    page.set_audio_hint(if state.audio_waiting {
        "正在连接音频设备…".into()
    } else {
        audio::hint(&state.audio).into()
    });
    computers
}

pub(super) fn apply_state(state: State) {
    #[cfg(windows)]
    if let Some((id, at)) = state.drag_probe {
        drag::probe(id, at);
        return;
    }
    RECEIVING.set(state.receiving);
    with_page(|m, ui| {
        let page = ui.global::<Kvm>();
        let id = Data::load()?.kvm;
        page.set_sender(id.sender);
        let mut computers = bind_devices(&page, &state, &mut m.audio_endpoints.borrow_mut());
        if !id.sender || state.stage != 0 && (state.stage != 4 || page.get_stage() != 4) {
            page.set_peer(state.peer.into());
        }
        if state.stage != 2 {
            page.set_input("".into());
        }
        if let Some(text) = state.status {
            page.set_status(text.into());
        }
        page.set_stage(state.stage);
        page.set_clipboard_mb(id.clipboard_mb.clamp(16, 10240).into());
        page.set_rate(RATES.iter().position(|n| *n == id.hz).unwrap_or(3) as i32);
        page.set_addresses(state.addresses.into());
        page.set_code(if state.code == [0; 6] {
            Default::default()
        } else {
            std::str::from_utf8(&state.code)?.into()
        });
        page.set_devices(utils::model(id.paired().map(|d| {
            let mut offline = KvmDevice::default();
            let device = match state.devices.iter().position(|(key, _, _)| *key == d.key) {
                Some(i) => &mut computers[i + 1],
                None => &mut offline,
            };
            device.name = d.name().into();
            device.system = d.computer.system.as_str().into();
            device.can_connect = d.last_ip.is_some();
            device.clone()
        })));
        let count = state.tiles.len();
        page.set_tiles(utils::model(state.tiles.into_iter().map(
            |(x, y, w, h, desk, path)| crate::KvmTile {
                moves_with: utils::model((0..count).map(|i| path & (1 << i) != 0)),
                x,
                y,
                w,
                h,
                device: computers[desk].clone(),
            },
        )));
        Ok(())
    });
}

fn execute(m: &Rc<Manager>, cmd: Command) {
    let current = m.kvm.borrow().clone();
    let run = || -> Result<()> {
        use Command::*;
        match (cmd, current.as_deref()) {
            (Stop, _) => stop(m, ""),
            (Closed, Some(s)) if s.sender && s.stage.get() != 4 => {
                let i = s.links.borrow().len() - 1;
                s.remove(i, "");
            }
            (Disconnect(key), Some(s)) if s.sender => {
                if let Some(i) = s.index(key) {
                    s.remove(i, "");
                }
            }
            (Refresh, session) => publish(m, session.is_none().then_some("")),
            (cmd @ (Role(_) | ClipboardLimit(_) | Rate(_)), None) => {
                let mut data = Data::load()?;
                let id = &mut data.kvm;
                match cmd {
                    Role(sender) => {
                        id.sender = sender;
                        id.enabled = false;
                    }
                    ClipboardLimit(mb) if id.sender => id.clipboard_mb = mb.clamp(16, 10240) as u16,
                    Rate(i) if id.sender => id.hz = *RATES.get(i).ok_or("无效的控制频率")?,
                    _ => return Ok(()),
                }
                data.save()?;
                publish(m, matches!(cmd, Role(_)).then_some(""));
            }
            (cmd @ (Listen | Start { .. } | Connect(_)), session) => {
                let mut id = Data::load()?.kvm;
                let target = match cmd {
                    Listen if !id.sender => None,
                    Start { ip, pair_only } if id.sender => Some(Target {
                        ip,
                        expected: None,
                        pair_only,
                    }),
                    Connect(key) if id.sender => {
                        let ip = id
                            .device(key, true)
                            .and_then(|d| d.last_ip)
                            .ok_or("请先手动连接一次以记录设备地址")?;
                        Some(Target {
                            ip,
                            expected: Some(key),
                            pair_only: false,
                        })
                    }
                    _ => return Err("请检查本机角色".into()),
                };
                if let Some(s) = session {
                    return target.map_or(Ok(()), |target| s.add(target));
                }
                Session::start(m, target)?;
                if !id.sender {
                    set_enabled(true)?;
                }
            }
            (Code(code), Some(s)) if s.stage.get() == 2 => {
                s.reply
                    .take()
                    .and_then(|reply| reply.send(code).ok())
                    .ok_or("配对已结束")?;
                s.status(3, "正在验证配对密钥…");
            }
            (EditDevice(key, name, speed @ 1..=50, prevent_sleep), session) => {
                let mut data = Data::load()?;
                if !data.kvm.sender {
                    return Err("仅主控端可编辑被控端设置".into());
                }
                let device = data.kvm.device(key, true).ok_or("设备已删除")?;
                device.alias = identity::checked_alias(&name, &device.computer.name)?.to_owned();
                device.speed = speed;
                device.prevent_sleep = prevent_sleep;
                data.save()?;
                if let Some(s) = session.filter(|s| s.sender)
                    && let Some(i) = s.index(key)
                {
                    s.links.borrow_mut()[i].configure(speed, prevent_sleep)?;
                }
                publish(m, None);
            }
            (Forget(key, sender), session) => {
                let mut data = Data::load()?;
                data.kvm.forget(key, sender);
                data.save()?;
                if let Some(s) = session.filter(|s| s.sender == sender)
                    && let Some(i) = s.index(key)
                {
                    if sender {
                        s.remove(i, "");
                    } else {
                        s.listen("已删除配对设备")?;
                    }
                } else {
                    publish(m, None);
                }
            }
            (DragFiles(id, paths), Some(s)) => s.drag_files(id, paths),
            (Audio(lane, device, role), Some(s)) if s.sender => {
                s.set_audio(lane, device, role)?;
                publish(m, Some(""));
            }
            (Place(i, dx, dy, fine), Some(s)) if s.sender => {
                s.place(i, dx, dy, fine)?;
                publish(m, (s.stage.get() == 4).then_some(""));
            }
            _ => {}
        }
        Ok(())
    };
    if let Err(e) = run() {
        if current.is_none() && m.kvm.borrow().is_some() {
            stop(m, &e.to_string());
        } else {
            publish(m, Some(&e.to_string()));
        }
    }
}

fn dispatch(m: &Rc<Manager>, cmd: Command) -> Result<()> {
    #[cfg(windows)]
    if !elevated() {
        return m.send_kvm(cmd);
    }
    execute(m, cmd);
    Ok(())
}

fn edit_device(m: &Rc<Manager>, ui: &Settings, index: usize) -> Result<()> {
    let id = Data::load()?.kvm;
    if !id.sender {
        return Err("仅主控端可编辑被控端设置".into());
    }
    let device = id.paired().nth(index).ok_or("设备已删除")?;
    let key = device.key;
    let d = super::themed(crate::KvmDeviceDialog::new()?);
    d.set_device_name(device.computer.name.as_str().into());
    d.set_display_name(device.name().into());
    d.set_speed(device.speed.clamp(1, 50).into());
    d.set_prevent_sleep(device.prevent_sleep);
    let weak = d.as_weak();
    let m = m.clone();
    d.on_save(move || {
        let Some(d) = weak.upgrade() else {
            return false;
        };
        let name = d.get_display_name();
        let save = identity::checked_alias(&name, &d.get_device_name()).and_then(|alias| {
            dispatch(
                &m,
                Command::EditDevice(
                    key,
                    alias.to_owned(),
                    d.get_speed() as u8,
                    d.get_prevent_sleep(),
                ),
            )
        });
        if let Err(e) = save {
            utils::notify("保存被控端设置失败", &e.to_string());
            return false;
        }
        true
    });
    super::show_child(Some(ui), d)
}

fn forget(m: &Rc<Manager>, ui: &Settings, index: usize) -> Result<()> {
    let id = Data::load()?.kvm;
    let sender = id.sender;
    let device = id.paired().nth(index).ok_or("设备已删除")?;
    let key = device.key;
    let weak = Rc::downgrade(m);
    super::prompt(
        Some(ui),
        "断开连接并删除配对和布局？",
        device.name(),
        "删除",
        true,
        move || {
            let Some(m) = weak.upgrade() else { return };
            utils::notify_error(
                "删除配对记录失败",
                dispatch(&m, Command::Forget(key, sender)),
            );
        },
    );
    Ok(())
}

fn edit_input(input: &str, key: &str, address: bool) -> String {
    let mut text = input.to_owned();
    if key.is_empty() {
        text.pop();
    } else if let &[b] = key.as_bytes() {
        if address {
            let part = input.rsplit('.').next().unwrap();
            if b == b'.' && !part.is_empty() && input.matches('.').count() < 3 {
                text.push('.');
            } else if b.is_ascii_digit() && part != "0" && part.len() < 3 {
                text.push(b as char);
                if text.rsplit('.').next().unwrap().parse::<u8>().is_err() {
                    text.pop();
                }
            }
        } else if text.len() < 6 && b.is_ascii_alphanumeric() {
            text.push(b.to_ascii_uppercase() as char);
        }
    }
    text
}

pub(super) fn bind(ui: &Settings) {
    let page = ui.global::<Kvm>();
    page.set_windows(cfg!(windows));
    page.set_rates(utils::model(RATES.iter().map(|hz| hz.to_string().into())));
    page.set_limit(MAX_RECEIVERS as i32);
    let send = |cmd| with_page(|m, _| dispatch(m, cmd));
    page.on_refresh(move || send(Command::Refresh));
    page.on_select_role(move |sender| send(Command::Role(sender)));
    page.on_set_rate_index(move |i| send(Command::Rate(i as usize)));
    page.on_set_clipboard_limit(move |mb| send(Command::ClipboardLimit(mb)));
    page.on_stop(move || send(Command::Stop));
    page.on_cancel(move || send(Command::Closed));
    page.on_place(move |i, dx, dy, fine| send(Command::Place(i as usize, dx, dy, fine)));
    page.on_edit(|i| with_page(|m, ui| edit_device(m, ui, i as usize)));
    page.on_forget(|i| with_page(|m, ui| forget(m, ui, i as usize)));
    page.on_audio(|lane, desk, role| {
        with_page(|m, _| {
            // 本地派发会同步刷新设备，先取出对应的端点并结束借用。
            let endpoint = m.audio_endpoints.borrow().get(desk as usize).copied();
            let endpoint = endpoint.ok_or("设备已断开")?;
            dispatch(m, Command::Audio(lane as usize, endpoint, role))
        })
    });
    page.on_connect(|i, connected| {
        with_page(|m, _| {
            let id = Data::load()?.kvm;
            let device = id.paired().nth(i as usize).ok_or("设备已删除")?;
            dispatch(
                m,
                if connected {
                    Command::Disconnect(device.key)
                } else {
                    Command::Connect(device.key)
                },
            )
        })
    });
    page.on_edit_input(|input, key, address| edit_input(&input, &key, address).into());
    page.on_paste_peer(|| {
        with_page(|_, ui| {
            let text = arboard::Clipboard::new()?.get_text()?;
            let ip = parse_peer(&text).ok_or("请复制被控端的局域网 IPv4 地址")?;
            ui.global::<Kvm>().set_peer(ip.to_string().into());
            Ok(())
        })
    });
    page.on_listen(move || send(Command::Listen));
    page.on_confirm_code(|code| with_page(|m, _| dispatch(m, Command::Code(parse_code(&code)?))));
    page.on_valid_peer(|text| parse_peer(&text).is_some());
    page.on_start(|pair_only| {
        with_page(|m, ui| {
            let ip = parse_peer(&ui.global::<Kvm>().get_peer())
                .ok_or("请填写被控端的局域网 IPv4 地址")?;
            dispatch(m, Command::Start { ip, pair_only })
        })
    });
}

pub(super) fn settings_closed(m: &Rc<Manager>) {
    if cfg!(target_os = "linux") || m.config.borrow().admin {
        let _ = dispatch(m, Command::Closed);
    }
}

pub(super) fn stop(m: &Manager, reason: &str) {
    let session = m.kvm.take();
    publish(m, Some(reason));
    if let Some(s) = session {
        s.close();
        #[cfg(windows)]
        let _ = s.set_suspended(false);
        if reason.is_empty() && !s.sender {
            utils::notify_error("接收已关闭，但无法保存启动设置", set_enabled(false));
        }
    }
}

fn set_enabled(enabled: bool) -> Result<()> {
    let mut data = Data::load()?;
    data.kvm.enabled = enabled;
    data.save()
}

#[cfg(windows)]
fn prepare_window(w: &winit::window::Window, kind: platform::ToolWindow) -> Result<HWND> {
    let handle = platform::configure_tool_window(w, kind)?;
    platform::exclude_global_mouse(handle);
    Ok(handle.0)
}

#[cfg(windows)]
fn restore_edge_cursor(edge: HWND) {
    unsafe {
        // 从被控端拖回时左键还没松开，只释放边缘窗口自己的鼠标捕获。
        if !edge.is_null() && GetCapture() == edge {
            ReleaseCapture();
        }
        // ShowCursor 只恢复计数，无法撤销之前的 SetCursor(NULL)。
        if GetCursor().is_null() {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
        }
        ShowCursor(1);
    }
}

#[derive(Debug, PartialEq)]
enum Listener {
    Pause,
    Wait,
    Resume,
    Poll,
}

fn listener_action(
    active: bool,
    temporary: bool,
    has_link: bool,
    retry_after: Option<std::time::Instant>,
) -> Listener {
    if has_link {
        if active || temporary {
            Listener::Poll
        } else {
            Listener::Pause
        }
    } else if active && retry_after.is_none_or(|at| std::time::Instant::now() >= at) {
        Listener::Resume
    } else {
        Listener::Wait
    }
}

impl Session {
    fn start(m: &Rc<Manager>, target: Option<Target>) -> Result<()> {
        #[cfg(windows)]
        if !m.config.borrow().admin || !elevated() {
            return Err("软件 KVM 需要开启增强权限兼容".into());
        }
        #[cfg(target_os = "linux")]
        linux::check_session()?;
        let sender = target.is_some();
        let (x, y, _, _) = platform::display::desktop();
        let s = Rc::new(Self {
            manager: Rc::downgrade(m),
            sender,
            bar: super::themed(KvmBar::new()?),
            #[cfg(windows)]
            edge: KvmEdge::new()?,
            links: RefCell::new(vec![Link::start(target, &[])?]),
            clipboard: RefCell::default(),
            audio: RefCell::default(),
            drag: RefCell::default(),
            timer: Timer::default(),
            #[cfg(windows)]
            suspended: Cell::default(),
            #[cfg(target_os = "linux")]
            returned: Cell::default(),
            stage: Cell::new(1),
            retry_after: Cell::default(),
            code: Cell::new(if sender { [0; 6] } else { identity::code()? }),
            reply: Cell::default(),
            consent: Cell::default(),
            layout: RefCell::default(),
            addresses: RefCell::default(),
            #[cfg(windows)]
            bar_hwnd: Cell::default(),
            pointer: Cell::default(),
            desktop: (x, y),
            origin: Cell::default(),
            #[cfg(windows)]
            edge_hwnd: Cell::default(),
            keyboard: RefCell::default(),
        });
        s.bar.set_sender(sender);
        m.keys.borrow().kvm_shortcut(true)?;
        m.kvm.replace(Some(s.clone()));
        let bind_close = |window: &slint::Window| {
            let weak = Rc::downgrade(&s);
            window.on_close_requested(move || {
                if let Some(m) = weak.upgrade().and_then(|s| s.manager.upgrade()) {
                    stop(&m, "");
                }
                slint::CloseRequestResponse::HideWindow
            });
        };
        bind_close(s.bar.window());
        #[cfg(windows)]
        {
            let bar = s.bar.as_weak();
            s.bar.window().on_winit_window_event(move |_, event| {
                if let WindowEvent::CursorEntered { .. } | WindowEvent::CursorLeft { .. } = event
                    && let Some(bar) = bar.upgrade()
                {
                    bar.set_expanded(
                        !bar.get_controlling()
                            && matches!(event, WindowEvent::CursorEntered { .. }),
                    );
                }
                EventResult::Propagate
            });
        }
        #[cfg(windows)]
        bind_close(s.edge.window());
        #[cfg(windows)]
        if sender {
            let weak = Rc::downgrade(&s);
            s.edge.window().on_winit_window_event(move |_, e| {
                Self::event(e, |packet| {
                    if let Some(s) = weak.upgrade()
                        && let Some((desk, _)) = s.pointer.get()
                    {
                        s.send(desk, packet);
                    }
                })
            });
        }
        let weak = Rc::downgrade(&s);
        s.timer.start(TimerMode::Repeated, TICK, move || {
            if let Some(s) = weak.upgrade() {
                let result = s.tick();
                if s.sender {
                    s.check(result);
                } else if let Err(e) = result {
                    // 唤醒时桌面和网卡可能尚未恢复。只清理连接，不关闭客户端。
                    s.retry_after
                        .set(Some(std::time::Instant::now() + Duration::from_secs(3)));
                    s.pause_listener(&format!("{e}，正在等待重新监听"));
                }
            }
        });
        let status = if sender {
            "正在连接…"
        } else {
            "已开启接收，等待控制端连接"
        };
        publish(m, Some(status));
        if !sender {
            s.show_bar()?;
        }
        Ok(())
    }

    fn index(&self, key: Key) -> Option<usize> {
        self.links
            .borrow()
            .iter()
            .position(|l| l.key() == Some(key))
    }

    fn data_peer(&self, key: Key) -> Option<std::sync::Arc<clipboard::Peer>> {
        self.links.borrow()[self.index(key)?]
            .live
            .clipboard
            .get()
            .filter(|p| !p.closed.load(Relaxed))
            .cloned()
    }

    fn add(&self, target: Target) -> Result<()> {
        if !self.sender || self.stage.get() != 4 {
            return Err("请先完成当前连接".into());
        }
        let new = Link::start(Some(target), &self.links.borrow())?;
        self.links.borrow_mut().push(new);
        self.status(1, "正在连接…");
        Ok(())
    }

    fn remove(&self, i: usize, reason: &str) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let len = self.links.borrow().len();
        if len == 1 {
            return stop(&m, reason);
        }
        let desk = i + 1;
        if let Some((active, pos)) = self.pointer.get() {
            if active == desk {
                self.unlock();
                #[cfg(windows)]
                let _ = self.set_suspended(false);
            } else if active > desk {
                self.pointer.set(Some((active - 1, pos)));
            }
        }
        if let Some(key) = self.links.borrow()[i].key() {
            self.cancel_drag_for(key);
            self.remove_audio(key);
        }
        if self.links.borrow_mut().remove(i).remote.is_some() {
            self.layout.borrow_mut().remove(desk);
        }
        if !self
            .links
            .borrow()
            .iter()
            .any(|l| l.remote.is_some() && l.live.clipboard.get().is_some())
        {
            self.clipboard.take();
        }
        if self.stage.get() != 4 && desk == len {
            self.reply.take();
            self.stage.set(4);
        }
        publish(
            &m,
            (self.stage.get() == 4 || !reason.is_empty()).then_some(reason),
        );
    }

    fn status(&self, stage: i32, text: &str) {
        self.stage.set(stage);
        if let Some(m) = self.manager.upgrade() {
            publish(&m, Some(text));
        }
    }

    fn show_bar(self: &Rc<Self>) -> Result<()> {
        let weak = Rc::downgrade(self);
        let bar = self.bar.clone_strong();
        bar.set_fixed_height(cfg!(target_os = "linux"));
        #[cfg(windows)]
        let edge = self.edge.clone_strong();
        slint::spawn_local(async move {
            let window = bar.window();
            let native = window.winit_window().await;
            #[cfg(windows)]
            let control = edge.window().winit_window().await;
            let Some(s) = weak.upgrade() else { return };
            let result = (|| -> Result<()> {
                let w = native?;
                #[cfg(target_os = "linux")]
                linux::show_bar(&bar, &w)?;
                #[cfg(windows)]
                {
                    let handle = prepare_window(&w, platform::ToolWindow::Popup)?;
                    s.edge_hwnd
                        .set(prepare_window(&*control?, platform::ToolWindow::Cursor)?);
                    edge.window().set_size(slint::PhysicalSize::new(1, 1));
                    // 只显示一次，闲置时停在虚拟桌面外，避免首次命中依赖异步显隐和 DPI 初始化。
                    s.park_edge();
                    edge.show()?;
                    window.set_size(slint::LogicalSize::new(
                        bar.get_bar_width(),
                        bar.get_strip_height(),
                    ));
                    bar.show()?;
                    let p = utils::cursor_position(window);
                    if let Some(info) = platform::display::monitor_at(p.x, p.y) {
                        let r = info.rcMonitor;
                        window.set_position(PhysicalPosition::new(
                            r.left + (r.right - r.left - w.outer_size().width as i32) / 2,
                            r.top,
                        ));
                    }
                    s.bar_hwnd.set(handle);
                }
                if s.sender {
                    slint::winit_030::invoke_from_active_event_loop(|e| {
                        e.listen_device_events(DeviceEvents::Always)
                    })?;
                    ACTIVE.set(Rc::downgrade(&s));
                    s.ready(0)?;
                }
                Ok(())
            })();
            s.check(result);
        })?;
        Ok(())
    }

    fn ready(&self, i: usize) -> Result<()> {
        self.links.borrow_mut()[i].ready()?;
        let links = self.links.borrow();
        self.status(
            4,
            if links[i].live.clipboard.get().is_some() {
                ""
            } else {
                "键鼠已连接，剪贴板同步失败"
            },
        );
        Ok(())
    }

    fn place(&self, i: usize, dx: f32, dy: f32, fine: bool) -> Result<()> {
        let mut layout = self.layout.borrow_mut();
        if layout.place(i, dx, dy, fine) {
            let mut data = Data::load()?;
            for (index, link) in self.links.borrow().iter().enumerate() {
                if let Some(key) = link.key() {
                    data.kvm.device(key, true).ok_or("设备未配对")?.layout =
                        layout.saved(index + 1);
                }
            }
            data.save()?;
        }
        Ok(())
    }

    fn check(&self, result: Result<()>) {
        if let Err(e) = result
            && let Some(m) = self.manager.upgrade()
        {
            stop(&m, &e.to_string());
        }
    }

    fn send(&self, desk: usize, packet: Packet) {
        let result = self.links.borrow()[desk - 1].send(packet);
        if let Err(e) = result {
            self.remove(desk - 1, &e.to_string());
        }
    }

    fn clear_links(&self) {
        self.drag.take();
        if let Some(dialog) = self.consent.take().upgrade() {
            dialog
                .window()
                .dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
        self.clipboard.take();
        self.links.borrow_mut().clear();
        self.close_audio();
    }

    pub(super) fn close(&self) {
        self.timer.stop();
        self.reply.take();
        if let Some(m) = self.manager.upgrade() {
            let _ = m.keys.borrow().kvm_shortcut(false);
        }
        self.unlock();
        if self.sender {
            ACTIVE.take();
            let _ = slint::winit_030::invoke_from_active_event_loop(|e| {
                e.listen_device_events(DeviceEvents::WhenFocused)
            });
        }
        #[cfg(windows)]
        let _ = self.edge.hide();
        self.clear_links();
        let _ = self.bar.hide();
    }

    #[cfg(windows)]
    fn set_suspended(&self, suspended: bool) -> Result<()> {
        let m = self.manager.upgrade().ok_or("设置已关闭")?;
        if self.suspended.replace(suspended) == suspended {
            return Ok(());
        }
        if HELPER.get() != 0 {
            let helper = HELPER.get();
            unsafe {
                PostThreadMessageW(helper, super::input::KVM_ACTIVE, suspended.into(), 0);
            }
            return Ok(());
        }
        if suspended {
            m.keys.borrow_mut().suspend();
        } else {
            m.sync_input(m.window.borrow().upgrade().as_ref(), true);
        }
        Ok(())
    }

    fn pause_listener(&self, reason: &str) {
        self.restore_cursor();
        self.clear_links();
        self.bar.set_ip("".into());
        self.addresses.borrow_mut().clear();
        self.status(1, reason);
    }

    fn listen(&self, reason: &str) -> Result<()> {
        self.pause_listener(&format!("{}，等待下次连接", reason));
        self.links.borrow_mut().push(Link::start(None, &[])?);
        Ok(())
    }

    fn tick(self: &Rc<Self>) -> Result<()> {
        let active = input::desktop_active();
        #[cfg(windows)]
        let paused = !self.sender && !active && input::session_unlocked();
        #[cfg(not(windows))]
        let paused = false;
        if self.sender && !active {
            return Err("桌面已锁定".into());
        }
        if !self.sender {
            let has_link = !self.links.borrow().is_empty();
            match listener_action(active, paused, has_link, self.retry_after.get()) {
                Listener::Pause => {
                    self.pause_listener("桌面已锁定，解锁后继续等待连接");
                    return Ok(());
                }
                Listener::Resume => {
                    self.retry_after.take();
                    self.links.borrow_mut().push(Link::start(None, &[])?);
                    self.status(1, "已开启接收，等待控制端连接");
                    return Ok(());
                }
                Listener::Wait => return Ok(()),
                Listener::Poll => {}
            }
        }
        if let Some((desk, _)) = self.pointer.get()
            && self
                .keyboard
                .borrow()
                .as_ref()
                .is_some_and(input::Keyboard::stopped)
        {
            self.remove(desk - 1, "键盘输入中断");
            return Ok(());
        }
        let sender = self.sender;
        if !sender && !self.bar.window().is_visible() {
            return Ok(());
        }
        let count = self.links.borrow().len();
        for i in (0..count).rev() {
            if let Err(e) = self.poll(i) {
                if !sender {
                    return Err(e);
                }
                self.remove(i, &e.to_string());
                if !self.timer.running() {
                    return Ok(());
                }
            }
        }
        self.poll_audio();
        self.poll_drag();
        if paused || !self.bar.window().is_visible() {
            return Ok(());
        }
        if !sender {
            self.bar.set_grade(self.links.borrow()[0].grade());
        }
        #[cfg(target_os = "linux")]
        let p = self.update_bar()?;
        if self.pointer.get().is_some() {
            // 切换活动窗口时系统可能释放光标限制。
            #[cfg(windows)]
            self.sync_pointer_lock()?;
        } else if !sender {
            // 被控端只遮住离开时的一个像素，不锁定本机鼠标。
            let link = &self.links.borrow()[0];
            if !link.cursor_away() {
                self.restore_cursor();
            } else {
                #[cfg(windows)]
                let p = utils::cursor_position(self.bar.window());
                if let Some(origin) = self.origin.get() {
                    if p != origin {
                        link.cancel_cursor_hide();
                        self.restore_cursor();
                    }
                } else if !self.hide_away_cursor(p)? {
                    link.cancel_cursor_hide();
                }
            }
        }
        Ok(())
    }

    fn poll(self: &Rc<Self>, i: usize) -> Result<()> {
        let sender = self.sender;
        let Some(notice) = self.links.borrow()[i].poll()? else {
            return Ok(());
        };
        match notice {
            Notice::Listening(addresses) => {
                self.bar
                    .set_ip(addresses.lines().next().unwrap_or("").into());
                self.addresses.replace(addresses);
                if let Some(m) = self.manager.upgrade() {
                    publish(&m, None);
                }
            }
            Notice::Peer(ip, local) => {
                self.bar.set_ip(local.to_string().into());
                self.links.borrow_mut()[i].ip = Some(ip);
                self.status(1, "正在验证设备身份…");
            }
            Notice::Code(reply) if sender => {
                self.reply.set(Some(reply));
                self.status(2, "请在 60 秒内输入被控端的配对密钥");
            }
            Notice::Code(reply) => {
                reply
                    .send(self.code.replace(identity::code()?))
                    .map_err(|_| "配对已取消")?;
                self.status(1, "正在验证配对密钥…");
            }
            Notice::Waiting => self.status(3, "身份验证成功，等待被控端授权…"),
            Notice::Blocked => {
                if self.pointer.get().is_some_and(|(desk, _)| desk == i + 1) {
                    self.leave(i + 1)?;
                    utils::notify("键鼠已返回本机", "请检查被控端的桌面状态和输入权限。");
                }
            }
            Notice::Approve(reply) => {
                self.status(3, "请确认是否授权这台控制端");
                let dialog = super::themed(crate::Prompt::new()?);
                let ip = self.links.borrow()[i].ip.ok_or("连接已断开")?;
                dialog.set_heading(format!("授权 {ip}？").into());
                let scope = if cfg!(windows) {
                    "管理员窗口"
                } else {
                    "X11桌面"
                };
                dialog.set_message(format!("可控{scope}，共享剪贴板、文件、扬声器和麦克风").into());
                dialog.set_accept_label("配对并允许控制".into());
                dialog.set_warning(true);
                dialog.on_accepted(move || {
                    let _ = reply.try_send(());
                });
                self.consent.set(dialog.as_weak());
                super::show_child(None::<&Settings>, dialog)?;
            }
            Notice::Authorized(desktops, key, computer, peer, new) => {
                if self.index(key).is_some() {
                    return Err("该设备已连接".into());
                }
                // 重新读取最新授权，避免等待连接期间已删除的设备被旧快照写回。
                let mut data = Data::load()?;
                if data.kvm.remember(key, sender, computer, peer, new)? {
                    data.save()?;
                }
                if !sender && self.stage.get() != 3 {
                    self.code.set(identity::code()?);
                }
                let Some((local, remote)) = desktops else {
                    if sender {
                        self.remove(i, "");
                    } else {
                        self.links.borrow()[i].send(Packet::Paired)?;
                    }
                    return Ok(());
                };
                {
                    let link = &mut self.links.borrow_mut()[i];
                    link.remote = Some((key, remote));
                    if sender {
                        let device = data.kvm.device(key, true).ok_or("设备未配对")?;
                        link.configure(device.speed, device.prevent_sleep)?;
                    }
                }
                if let Some(peer) = self.links.borrow()[i].live.clipboard.get() {
                    let mut service = self.clipboard.borrow_mut();
                    let clip = service.get_or_insert_with(|| {
                        clipboard::Service::new(sender, data.kvm.clipboard_mb)
                    });
                    clip.attach(peer);
                }
                if sender {
                    let links = self.links.borrow();
                    let mut peers = Vec::with_capacity(links.len());
                    for (key, desktop) in links.iter().filter_map(|l| l.remote.as_ref()) {
                        let device = data
                            .kvm
                            .paired()
                            .find(|d| d.key == *key)
                            .ok_or("设备未配对")?;
                        peers.push((desktop, device.layout.as_slice()));
                    }
                    self.layout.replace(Layout::new(&local, &peers));
                    if !self.bar.window().is_visible() {
                        return self.show_bar();
                    }
                }
                // 被控端保留本机热键注册，转入的按键沿用本机的快捷键和动作。
                self.ready(i)?;
            }
            Notice::End(reason) if !sender && self.links.borrow()[i].ip.is_some() => {
                self.listen(&reason)?
            }
            Notice::End(reason) => return Err(reason.into()),
        }
        Ok(())
    }

    #[cfg(windows)]
    fn park_edge(&self) {
        self.edge.window().set_position(PhysicalPosition::new(
            self.desktop.0 - 2,
            self.desktop.1 - 2,
        ));
    }

    #[cfg(windows)]
    fn enter(&self, delta: Point, carrying: bool) -> Result<()> {
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return Ok(());
        }
        let at = (p.x - self.desktop.0, p.y - self.desktop.1);
        let Some((desk, pos)) = self.layout.borrow().enter(at, delta) else {
            return Ok(());
        };
        if !input::desktop_active()
            || !native::can_switch_screen(p)
            || unsafe { WindowFromPoint(p) } == self.bar_hwnd.get()
        {
            return Ok(());
        }
        if input::busy() && !carrying {
            if input::left_drag() {
                self.probe_drag(desk, pos, delta);
            }
            return Ok(());
        }
        // 内移一个物理像素，让系统将鼠标命中和光标交给接收窗口，避开任务栏边缘。
        p.x -= delta.0.signum();
        p.y -= delta.1.signum();
        if !self.hide_cursor(p)? {
            return Ok(());
        }
        self.set_suspended(true)?;
        self.pointer.set(Some((desk, pos)));
        self.sync_pointer_lock()?;
        let link = &self.links.borrow()[desk - 1];
        let keys = input::Keyboard::install(self.bar_hwnd.get(), link, link.position(pos))?;
        self.keyboard.replace(Some(keys));
        self.bar.set_expanded(false);
        self.bar.set_controlling(true);
        Ok(())
    }

    #[cfg(windows)]
    fn hide_away_cursor(&self, p: PhysicalPosition) -> Result<bool> {
        self.hide_cursor(POINT { x: p.x, y: p.y })
    }

    #[cfg(windows)]
    fn hide_cursor(&self, p: POINT) -> Result<bool> {
        let hwnd = self.edge_hwnd.get();
        if unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                p.x,
                p.y,
                1,
                1,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { WindowFromPoint(p) } != hwnd {
            self.park_edge();
            return Ok(false);
        }
        self.origin.set(Some(PhysicalPosition::new(p.x, p.y)));
        unsafe {
            ShowCursor(0);
            SetCursor(std::ptr::null_mut());
        }
        Ok(true)
    }

    #[cfg(windows)]
    fn restore_cursor(&self) {
        if self.origin.take().is_some() {
            self.park_edge();
            restore_edge_cursor(self.edge_hwnd.get());
        }
    }

    #[cfg(windows)]
    fn sync_pointer_lock(&self) -> Result<()> {
        let Some(p) = self.origin.get() else {
            return Ok(());
        };
        let clip = RECT {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        };
        let remote = self.pointer.get().is_some();
        let mut current = RECT::default();
        unsafe {
            if GetClipCursor(&mut current) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            // 只在状态变化时调用 ClipCursor，返回时不解除其他窗口设置的限制。
            let locked = EqualRect(&current, &clip) != 0;
            if locked != remote && ClipCursor(if remote { &clip } else { std::ptr::null() }) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(())
    }

    fn unlock(&self) {
        if self.pointer.take().is_some() {
            self.keyboard.take();
            self.bar.set_controlling(false);
            #[cfg(windows)]
            let _ = self.sync_pointer_lock();
        }
        self.restore_cursor();
    }

    fn leave(&self, desk: usize) -> Result<()> {
        self.unlock();
        #[cfg(windows)]
        self.set_suspended(false)?;
        self.links.borrow()[desk - 1].send(Packet::Leave)
    }

    #[cfg(windows)]
    fn event(event: &WindowEvent, send: impl Fn(Packet)) -> EventResult {
        match event {
            WindowEvent::KeyboardInput { .. } => {} // 键盘由独立钩子转发。
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                    _ => return EventResult::PreventDefault,
                };
                send(Packet::Button(b, state.is_pressed()));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x * 120., y * 120.),
                    MouseScrollDelta::PixelDelta(p) => (-p.x as f32, p.y as f32),
                };
                for (amount, horizontal) in [(y, false), (x, true)] {
                    let d = amount.round() as i16;
                    if d != 0 {
                        send(Packet::Wheel(d, horizontal));
                    }
                }
            }
            _ => return EventResult::Propagate,
        }
        EventResult::PreventDefault
    }
}

fn scale(pixel: i32, from: i32, to: i32) -> i32 {
    // Windows 将绝对坐标向下取整，反算时向上取整才能命中原像素。
    let n = pixel.clamp(0, from - 1) as u64 * to as u64;
    (n.div_ceil(from as u64) as i32).min(to - 1)
}

pub(crate) fn motion(delta: (f64, f64)) {
    let Some(s) = ACTIVE.with_borrow(Weak::upgrade) else {
        return;
    };
    let delta = (delta.0 as i32, delta.1 as i32);
    match s.pointer.get() {
        None => s.check(s.enter(delta, false)),
        #[cfg(windows)]
        Some((desk, at)) => travel(&s, desk, at, delta),
        // Linux 抓取期间只处理同一 X 连接上的有序事件。
        #[cfg(target_os = "linux")]
        Some(_) => {}
    }
}

fn travel(s: &Session, desk: usize, at: Point, delta: Point) {
    let (locked, delta) = {
        let link = &mut s.links.borrow_mut()[desk - 1];
        (link.live.locked(), link.speed.apply(delta))
    };
    let Some((to, pos)) = s.layout.borrow().travel(desk, at, delta, locked) else {
        return;
    };
    if to == desk {
        if pos != at {
            s.pointer.set(Some((desk, pos)));
            let packet = s.links.borrow()[desk - 1].position(pos);
            s.send(desk, packet);
        }
    } else if input::dragging() || s.drag_in_progress() {
        s.probe_drag(to, pos, delta);
    } else {
        switch_desk(s, desk, to, pos);
    }
}

fn switch_desk(s: &Session, desk: usize, to: usize, pos: Point) {
    if to == 0 {
        if let Err(e) = s.leave(desk) {
            s.remove(desk - 1, &e.to_string());
        }
        #[cfg(target_os = "linux")]
        s.check(s.return_pointer(pos));
        #[cfg(windows)]
        unsafe {
            SetCursorPos(s.desktop.0 + pos.0, s.desktop.1 + pos.1);
        }
    } else {
        let result = {
            let link = &s.links.borrow()[to - 1];
            s.keyboard
                .borrow()
                .as_ref()
                .unwrap()
                .switch(link, link.position(pos))
        };
        if matches!(result, Ok(false)) {
            return;
        }
        s.pointer.set(Some((to, pos)));
        if let Err(e) = result {
            s.remove(to - 1, &e.to_string());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.timer.running() {
            self.close();
        }
    }
}

#[cfg(test)]
#[path = "kvm/tests/kvm.rs"]
mod tests;
