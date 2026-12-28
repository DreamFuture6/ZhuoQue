//! Windows 全局右键手势。钩子线程只收集鼠标点，按帧识别和绘制。
use super::{
    Action, Config,
    recognizer::{self, Point},
};
use crate::{
    AppTray, Result,
    settings::{input, kvm::ScreenLock},
    utils::notify,
};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::w,
};

mod overlay;

pub fn set_color(color: u32) {
    overlay::COLOR.store(color, std::sync::atomic::Ordering::Relaxed);
}

pub enum Input {
    Run(Target, super::Commands, usize),
    Zone,
}

#[derive(Clone)]
pub enum Host {
    App(slint::Weak<AppTray>),
    Helper(input::Output),
}

impl Host {
    fn after(self, ms: u32, task: impl FnOnce(Self) + 'static) {
        match &self {
            Self::App(_) => {
                slint::Timer::single_shot(Duration::from_millis(ms.into()), move || task(self))
            }
            Self::Helper(_) => input::after(ms, move || task(self)),
        }
    }

    pub fn handle(&self, event: Input) {
        // 忽略钩子在框选开始前已经排队、尚未执行的动作。
        if input::Selection::active() {
            return;
        }
        match event {
            Input::Zone => match self {
                Self::App(w) => {
                    if let Some(t) = w.upgrade() {
                        t.invoke_show_zone();
                    }
                }
                Self::Helper(out) => out.show_zone(),
            },
            Input::Run(target, commands, count) => {
                for _ in 1..count {
                    execute(self.clone(), target, commands.clone().into_iter(), None);
                }
                execute(self.clone(), target, commands.into_iter(), None);
            }
        }
    }
}

type Dispatch = Arc<dyn Fn(Input) + Send + Sync>;
type Shared = Arc<Mutex<Arc<Config>>>;
pub struct Listener {
    config: Shared,
    id: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listener {
    pub fn sync(
        slot: &mut Option<Self>,
        c: &Config,
        dispatch: impl Fn(Input) + Send + Sync + 'static,
    ) -> Result<()> {
        if !c.enabled && !c.shake_enabled() && !c.triggers.iter().any(|t| t.enabled) {
            slot.take();
        } else if let Some(active) = slot {
            active.update(c);
        } else {
            *slot = Some(Self::start(c, dispatch)?);
        }
        Ok(())
    }

    fn start(config: &Config, dispatch: impl Fn(Input) + Send + Sync + 'static) -> Result<Self> {
        let selecting = input::Selection::active();
        let dispatch: Dispatch = Arc::new(dispatch);
        let config = Arc::new(Mutex::new(Arc::new(config.clone())));
        let shared = config.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("mouse-gesture".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                let hook =
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), GetModuleHandleW(null()), 0);
                if hook.is_null() {
                    let _ = tx.send(Err(std::io::Error::last_os_error()));
                    return;
                }
                STATE.set(Some(State {
                    config: shared.lock().unwrap().clone(),
                    dispatch: dispatch.clone(),
                    zones: Zones::default(),
                    stroke: None,
                    timer: 0,
                    cancelled: false,
                    selecting,
                }));
                let _ = tx.send(Ok(GetCurrentThreadId()));
                let mut overlay = None;
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.hwnd.is_null() && msg.message == WM_APP + 2 {
                        STATE.with_borrow_mut(|s| s.as_mut().unwrap().selecting(msg.wParam != 0));
                        overlay = None;
                        continue;
                    }
                    if msg.hwnd.is_null() && msg.message == WM_APP + 1 {
                        STATE.with_borrow_mut(|s| {
                            s.as_mut().unwrap().config = shared.lock().unwrap().clone()
                        });
                        continue;
                    }
                    if msg.hwnd.is_null() && (msg.message == WM_TIMER || msg.message == WM_APP) {
                        let event = STATE.with_borrow_mut(|cell| cell.as_mut().unwrap().tick());
                        match event {
                            Event::Draw(frame) => {
                                let view =
                                    overlay.get_or_insert_with(|| overlay::Overlay::new(&frame));
                                view.paint(&frame);
                            }
                            Event::Idle => {}
                            Event::Click(released) => right_click(released),
                            Event::End(action) => {
                                overlay = None;
                                if let Some((target, action)) = action {
                                    dispatch(Input::Run(target, action.commands, 1));
                                }
                            }
                        }
                    } else {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                UnhookWindowsHookEx(hook);
                STATE.take();
            })?;
        let id = rx.recv()??;
        Ok(Self {
            config,
            id,
            worker: Some(worker),
        })
    }

    pub(crate) fn selecting(&self, active: bool) {
        unsafe {
            PostThreadMessageW(self.id, WM_APP + 2, active.into(), 0);
        }
    }

    fn update(&self, c: &Config) {
        let mut stored = self.config.lock().unwrap();
        if stored.as_ref() != c {
            *stored = Arc::new(c.clone());
            unsafe {
                PostThreadMessageW(self.id, WM_APP + 1, 0, 0);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.id, WM_QUIT, 0, 0);
        }
        // 等待钩子卸载，不在应用退出后留下消息循环。
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn program(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let path = process_path(handle);
        CloseHandle(handle);
        Some(path?.file_name()?.to_string_lossy().into_owned())
    }
}

pub fn process_path(handle: HANDLE) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    (unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut n) } != 0)
        .then(|| std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}

fn title(hwnd: HWND) -> String {
    let mut buf = [0; 512];
    // 钩子也处理本进程的窗口，直接读标题，避免同步等待 UI 线程处理 WM_GETTEXT。
    let n = unsafe { InternalGetWindowText(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n as usize])
}

pub fn windows() -> Vec<(String, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            if !ignores_mouse(hwnd)
                && IsWindowVisible(hwnd) != 0
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
                && let Some(exe) = program(hwnd)
            {
                let caption = title(hwnd);
                if !caption.is_empty() {
                    (*(data as *mut Vec<(String, String)>)).push((exe, caption));
                }
            }
        }
        1
    }
    let mut rows: Vec<(String, String)> = vec![];
    unsafe {
        EnumWindows(Some(collect), &mut rows as *mut _ as isize);
    }
    rows.sort_unstable();
    rows.dedup();
    rows
}

fn window_class(hwnd: HWND) -> String {
    let mut class = [0; 64];
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    String::from_utf16_lossy(&class[..n as usize])
}

fn fullscreen(hwnd: HWND, screen: RECT) -> bool {
    unsafe {
        if hwnd.is_null()
            || hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || matches!(window_class(hwnd).as_str(), "WorkerW" | "Progman")
        {
            return false;
        }
        let mut bounds = RECT::default();
        let mut origin = POINT::default();
        GetClientRect(hwnd, &mut bounds) != 0
            && ClientToScreen(hwnd, &mut origin) != 0
            && origin.x <= screen.left
            && origin.y <= screen.top
            && origin.x + bounds.right >= screen.right
            && origin.y + bounds.bottom >= screen.bottom
    }
}

// 按实际移动的弧长采样，屏幕绘制和手势识别共用同一条轨迹。
const SAMPLE_STEP: f32 = 4.;
const MAX_LENGTH: f32 = 4096.;

// 窗口指令作用于目标窗口，亮度指令始终使用触发时的屏幕。
#[derive(Clone, Copy, Default)]
pub struct Target {
    window: isize,
    monitor: isize,
}

struct Stroke {
    config: Arc<Config>,
    target: Target,
    group: Option<usize>,
    screen: RECT,
    points: Vec<Point>,
    cursor: Point,
    length: f32,
    last: Instant,
    dirty: bool,
    released: Option<Instant>,
}

fn monitor(pt: POINT) -> Option<(isize, RECT)> {
    let handle = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    Some((
        handle as isize,
        crate::platform::display::monitor_info(handle)?.rcMonitor,
    ))
}

fn allowed(config: &Config, target: HWND, exe: &str) -> bool {
    if config.excluded.iter().any(|r| r.contains('|')) {
        config.allows(exe, &title(target))
    } else {
        config.allows(exe, "")
    }
}

fn ignores_mouse(hwnd: HWND) -> bool {
    unsafe {
        !GetPropW(hwnd, w!("ZhuoQue.Pin")).is_null()
            || !GetPropW(hwnd, crate::platform::IGNORE_MOUSE).is_null()
    }
}

impl Stroke {
    fn begin(pt: POINT, config: Arc<Config>) -> Option<Self> {
        unsafe {
            let target = GetAncestor(WindowFromPoint(pt), GA_ROOT);
            if ignores_mouse(target) {
                return None;
            }
            let exe = program(target)?;
            if !allowed(&config, target, &exe) {
                return None;
            }
            let (monitor, screen) = monitor(pt)?;
            let foreground = GetForegroundWindow();
            if fullscreen(target, screen) || foreground != target && fullscreen(foreground, screen)
            {
                return None;
            }
            let cursor = (pt.x as f32, pt.y as f32);
            Some(Self {
                target: Target {
                    window: target as isize,
                    monitor,
                },
                group: config.group(&exe),
                config,
                screen,
                points: vec![cursor],
                cursor,
                length: 0.,
                last: Instant::now(),
                dirty: false,
                released: None,
            })
        }
    }

    fn move_to(&mut self, p: Point) {
        if p == self.cursor || self.released.is_some() || self.expired() {
            return;
        }
        let from = self.cursor;
        let distance = recognizer::distance(from, p);
        if self.length == 0. && distance < self.config.distance as f32 {
            return;
        }
        self.cursor = p;
        self.last = Instant::now();
        if self.length >= MAX_LENGTH {
            return;
        }

        // 保留不足一步的余量，快速移动跨过多个采样位置时沿线补点。
        let end = (self.length + distance).min(MAX_LENGTH);
        let next_sample = |length: f32| ((length / SAMPLE_STEP).floor() + 1.) * SAMPLE_STEP;
        // 触发距离可以小于采样间距，短手势也要能起笔。
        let mut next = if self.length == 0. {
            SAMPLE_STEP.min(self.config.distance as f32)
        } else {
            next_sample(self.length)
        };
        while next <= end {
            let t = (next - self.length) / distance;
            let sample = (from.0 + (p.0 - from.0) * t, from.1 + (p.1 - from.1) * t);
            if self.points.last() != Some(&sample) {
                self.points.push(sample);
                self.dirty = true;
            }
            next = next_sample(next);
        }
        self.length = end;
    }

    fn expired(&self) -> bool {
        // 按实际松键时间判断，避免上一帧绘制或消息排队造成误取消。
        self.released
            .unwrap_or_else(Instant::now)
            .duration_since(self.last)
            >= Duration::from_millis(self.config.timeout as u64)
    }

    fn action(&self) -> Option<&Action> {
        let sign = recognizer::recognize(&self.points, self.config.sensitivity)?;
        self.config.find(self.group, sign)
    }
}

struct Shake {
    anchor: POINT,
    direction: i32,
    turns: u8,
    start: Instant,
}

impl Shake {
    fn from_file_view(pt: POINT) -> bool {
        // 仅在识别到摇动后查询窗口，普通左键按下和拖动不访问资源管理器。
        let mut hwnd = unsafe { WindowFromPoint(pt) };
        while !hwnd.is_null() {
            if window_class(hwnd) == "SHELLDLL_DefView" {
                return true;
            }
            hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
        }
        false
    }

    fn moved(&mut self, pt: POINT) -> bool {
        let (x, y) = (pt.x - self.anchor.x, pt.y - self.anchor.y);
        if x.abs().max(y.abs()) < 32 {
            return false;
        }
        let dir = if x.abs() >= y.abs() {
            x.signum()
        } else {
            2 * y.signum()
        };
        self.anchor = pt;
        if self.direction == -dir && self.start.elapsed() <= Duration::from_millis(800) {
            self.turns += 1;
        } else if self.direction != dir || self.turns == 0 {
            self.start = Instant::now();
            self.turns = 0;
        }
        self.direction = dir;
        self.turns >= 3
    }
}

#[derive(Default)]
struct Zones {
    left: Option<POINT>,
    shake: Option<Shake>,
    corner: Option<(i32, i32, usize)>, // 屏幕原点和角落编号
    middle: bool,
    wheel: Option<(usize, i32)>,
}

// 录屏和长截图的全屏覆盖层允许鼠标穿透，不应拦截 KVM 切屏。
fn blocks_switch(hwnd: HWND, screen: RECT) -> bool {
    const OVERLAY: u32 = WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    fullscreen(hwnd, screen)
        && (unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & OVERLAY) != OVERLAY
}

pub(crate) fn fullscreen_active() -> bool {
    use windows_sys::Win32::UI::Shell::{
        QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    let hwnd = unsafe { GetForegroundWindow() };
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if crate::platform::display::monitor_info(monitor)
        .is_some_and(|info| blocks_switch(hwnd, info.rcMonitor))
    {
        return true;
    }
    // 独占游戏切换分辨率时，前台窗口的客户区未必能覆盖当前桌面矩形。
    let mut state = 0;
    unsafe {
        SHQueryUserNotificationState(&mut state) == 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN
    }
}

// 为现有触发角保留相同范围。
pub(crate) fn can_switch_screen(pt: POINT) -> bool {
    monitor(pt)
        .is_some_and(|(_, screen)| Zones::default().hit(screen, pt, WM_MOUSEMOVE, 0).is_none())
        && !fullscreen_active()
}

impl Zones {
    // 左右上下、左上右上左下右下。角落只在进入时触发，离开后重新生效。
    fn hit(&mut self, screen: RECT, pt: POINT, msg: u32, delta: i16) -> Option<(usize, usize)> {
        // 角落放宽到 3×3 像素，滚轮和中键仍需贴边。
        let size = if msg == WM_MOUSEMOVE { 3 } else { 1 };
        let side = |p, min, max| {
            if p < min + size {
                Some(0)
            } else if p >= max - size {
                Some(1)
            } else {
                None
            }
        };
        let x = side(pt.x, screen.left, screen.right);
        let y = side(pt.y, screen.top, screen.bottom);
        if msg == WM_MOUSEMOVE {
            let corner = x
                .zip(y)
                .map(|(x, y)| (screen.left, screen.top, 4 + y * 2 + x));
            if std::mem::replace(&mut self.corner, corner) == corner {
                return None;
            }
            return corner.map(|(_, _, i)| (i, 0));
        }
        let edge = x.or_else(|| y.map(|i| i + 2))?;
        let direction = if msg == WM_MBUTTONDOWN {
            2
        } else {
            usize::from(delta < 0)
        };
        Some((edge, direction))
    }

    fn ticks(&mut self, edge: usize, delta: i16) -> u32 {
        let mut n = i32::from(delta);
        if let Some((last, rest)) = self.wheel
            && last == edge
            && rest.signum() == n.signum()
        {
            n += rest;
        }
        self.wheel = Some((edge, n % WHEEL_DELTA as i32));
        n.unsigned_abs() / WHEEL_DELTA
    }
}

struct State {
    config: Arc<Config>,
    dispatch: Dispatch,
    zones: Zones,
    stroke: Option<Stroke>,
    timer: usize,
    cancelled: bool,
    selecting: bool,
}

thread_local! {
    static STATE:RefCell<Option<State>>=const{RefCell::new(None)};
}

enum Event {
    Idle,
    Click(bool),
    Draw(overlay::Frame),
    End(Option<(Target, Action)>),
}

impl State {
    fn selecting(&mut self, active: bool) {
        self.selecting = active;
        if active {
            self.zones.left = None;
            self.zones.shake = None;
            self.zones.wheel = None;
            if let Some(stroke) = self.stroke.take() {
                unsafe {
                    KillTimer(null_mut(), self.timer);
                }
                // 钩子已经吞掉按下时，配对吞掉松开，绝不补发右键点击。
                self.cancelled = stroke.released.is_none();
            }
        }
    }

    fn tick(&mut self) -> Event {
        let Some(s) = self.stroke.as_mut() else {
            return Event::Idle;
        };
        if s.released.is_some() || s.expired() {
            let s = self.stroke.take().unwrap();
            unsafe {
                KillTimer(null_mut(), self.timer);
            }
            if s.points.len() == 1 {
                // 普通点击补回按下、抬起。长按未移动时先补按下，之后放行抬起。
                return Event::Click(s.released.is_some());
            } else if s.released.is_none() {
                self.cancelled = true;
            } else if !s.expired()
                && let Some(a) = s.action()
            {
                return Event::End(Some((s.target, a.clone())));
            }
            return Event::End(None);
        }
        if s.dirty {
            s.dirty = false;
            return Event::Draw(overlay::Frame::new(s));
        }
        Event::Idle
    }

    fn trigger(&mut self, msg: u32, pt: POINT, delta: i16) -> bool {
        let c = &self.config;
        let range = if msg == WM_MOUSEMOVE { 4..8 } else { 0..4 };
        if !c.triggers[range].iter().any(|t| t.enabled) {
            return false;
        }
        let Some((monitor, screen)) = monitor(pt) else {
            return false;
        };
        let Some((i, dir)) = self.zones.hit(screen, pt, msg, delta) else {
            return false;
        };
        let trigger = &c.triggers[i];
        if !trigger.enabled || trigger.actions[dir].is_empty() {
            return false;
        }
        let target = unsafe { GetForegroundWindow() };
        // 置顶的工具窗口可能位于鼠标下方，但没有前台焦点。
        let hovered = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
        if fullscreen(target, screen)
            || ignores_mouse(target)
            || hovered != target && ignores_mouse(hovered)
            || !c.excluded.is_empty()
                && program(target).is_some_and(|exe| !allowed(c, target, &exe))
        {
            return false;
        }
        let count = if msg == WM_MOUSEWHEEL {
            self.zones.ticks(i, delta)
        } else {
            1
        };
        if count > 0 {
            let target = Target {
                window: target as isize,
                monitor,
            };
            (self.dispatch)(Input::Run(
                target,
                trigger.actions[dir].clone(),
                count as usize,
            ));
        }
        if msg == WM_MBUTTONDOWN {
            self.zones.middle = true;
        }
        msg != WM_MOUSEMOVE
    }

    fn input(&mut self, msg: u32, pt: POINT, delta: i16) -> bool {
        match msg {
            WM_MBUTTONUP => return std::mem::take(&mut self.zones.middle),
            WM_RBUTTONUP if std::mem::take(&mut self.cancelled) => return true,
            _ if self.selecting => return false,
            WM_LBUTTONDOWN => {
                self.zones.left = Some(pt);
                self.zones.shake = self.config.shake_enabled().then(|| Shake {
                    anchor: pt,
                    direction: 0,
                    turns: 0,
                    start: Instant::now(),
                });
            }
            WM_LBUTTONUP => {
                self.zones.left = None;
                self.zones.shake = None;
            }
            WM_MOUSEMOVE if self.zones.left.is_some() => {
                if !self.zones.shake.as_mut().is_some_and(|s| s.moved(pt)) {
                    return false;
                }
                self.zones.shake = None;
                // 文件拖放由 OLE 捕获鼠标，排除文件视图本身的框选操作。
                let mut info = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if self.zones.left.is_some_and(Shake::from_file_view)
                    && unsafe { GetGUIThreadInfo(0, &mut info) } != 0
                    && !info.hwndCapture.is_null()
                    && !matches!(
                        window_class(info.hwndCapture).as_str(),
                        "SysListView32" | "DirectUIHWND" | "SHELLDLL_DefView"
                    )
                {
                    (self.dispatch)(Input::Zone);
                }
            }
            WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MBUTTONDOWN
                if self.stroke.is_none() && !self.cancelled =>
            {
                return self.trigger(msg, pt, delta);
            }
            WM_RBUTTONDOWN => {
                if !self.config.enabled || self.stroke.is_some() {
                    return false;
                }
                self.cancelled = false;
                if let Some(s) = Stroke::begin(pt, self.config.clone()) {
                    self.timer = unsafe { SetTimer(null_mut(), 0, 16, None) };
                    if self.timer != 0 {
                        self.stroke = Some(s);
                        return true;
                    }
                }
            }
            WM_MOUSEMOVE | WM_RBUTTONUP => {
                if let Some(s) = self.stroke.as_mut() {
                    s.move_to((pt.x as f32, pt.y as f32));
                    if msg == WM_RBUTTONUP {
                        s.released = Some(Instant::now());
                        unsafe {
                            PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0);
                        }
                        return true;
                    }
                }
            }
            _ => {}
        }
        false
    }
}

unsafe extern "system" fn mouse_proc(code: i32, msg: WPARAM, data: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32
            && matches!(
                msg as u32,
                WM_MOUSEMOVE
                    | WM_LBUTTONDOWN
                    | WM_LBUTTONUP
                    | WM_RBUTTONDOWN
                    | WM_RBUTTONUP
                    | WM_MOUSEWHEEL
                    | WM_MBUTTONDOWN
                    | WM_MBUTTONUP
            )
        {
            let event = &*(data as *const MSLLHOOKSTRUCT);
            if accepts_mouse(event)
                && STATE.with(|s| {
                    s.try_borrow_mut().ok().is_some_and(|mut state| {
                        state.as_mut().is_some_and(|s| {
                            s.input(msg as u32, event.pt, (event.mouseData >> 16) as i16)
                        })
                    })
                })
            {
                return 1;
            }
        }
        CallNextHookEx(null_mut(), code, msg, data)
    }
}

// Windows 鼠标钩子可能只收到 dwExtraInfo 的低 32 位，零值留给普通点击回放。
static KVM_MOUSE_TAG: LazyLock<usize> =
    LazyLock::new(|| getrandom::u32().unwrap_or(0x5a514b4d).max(1) as usize);

fn accepts_mouse(event: &MSLLHOOKSTRUCT) -> bool {
    event.flags & LLMHF_INJECTED == 0
        || (event.dwExtraInfo == *KVM_MOUSE_TAG && event.flags & LLMHF_LOWER_IL_INJECTED == 0)
}

pub(crate) fn kvm_mouse(mut mi: MOUSEINPUT) -> INPUT {
    mi.dwExtraInfo = *KVM_MOUSE_TAG;
    mouse(mi)
}

fn mouse(mi: MOUSEINPUT) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    }
}

pub(crate) fn inject(events: &[INPUT]) -> bool {
    let n = events.len() as u32;
    n != 0 && unsafe { SendInput(n, events.as_ptr(), size_of::<INPUT>() as i32) == n }
}

fn right_click(released: bool) {
    let input = [MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP].map(|flags| {
        mouse(MOUSEINPUT {
            dwFlags: flags,
            ..Default::default()
        })
    });
    inject(&input[..if released { 2 } else { 1 }]);
}

pub(crate) fn keyboard(key: u16, flags: u32) -> INPUT {
    let scan = flags & (KEYEVENTF_UNICODE | KEYEVENTF_SCANCODE) != 0;
    let flags = if !scan && matches!(key,33..=40|44..=46|91|166..=179) {
        flags | KEYEVENTF_EXTENDEDKEY
    } else {
        flags
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: if scan { 0 } else { key },
                wScan: if scan { key } else { 0 },
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send(arg: &str, text: bool) -> bool {
    let mut events = vec![];
    if text {
        for unit in arg.encode_utf16() {
            events.push(keyboard(unit, KEYEVENTF_UNICODE));
            events.push(keyboard(unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    } else if let Some(keys) = super::keys(arg) {
        let pressed: Vec<_> = keys
            .into_iter()
            .filter(|key| unsafe { GetAsyncKeyState(*key as i32) >= 0 })
            .collect();
        for &k in &pressed {
            events.push(keyboard(k, 0));
        }
        for &k in pressed.iter().rev() {
            events.push(keyboard(k, KEYEVENTF_KEYUP));
        }
    }
    inject(&events)
}

fn sleep_pc() -> Result<()> {
    use windows_sys::Win32::{Security::*, System::Power::SetSuspendState};
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut privilege = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        let mut previous = TOKEN_PRIVILEGES::default();
        privilege.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let mut len = 0;
        let ready =
            LookupPrivilegeValueW(null(), SE_SHUTDOWN_NAME, &mut privilege.Privileges[0].Luid) != 0
                && AdjustTokenPrivileges(
                    token,
                    0,
                    &privilege,
                    size_of::<TOKEN_PRIVILEGES>() as u32,
                    &mut previous,
                    &mut len,
                ) != 0
                && GetLastError() == ERROR_SUCCESS;
        let ok = ready && SetSuspendState(false, false, false);
        let error = std::io::Error::last_os_error();
        if ready {
            AdjustTokenPrivileges(token, 0, &previous, 0, null_mut(), null_mut());
        }
        CloseHandle(token);
        if !ok {
            return Err(error.into());
        }
    }
    Ok(())
}

fn system(arg: &str, monitor: isize) -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    let key = match arg {
        "VolumeUp" => VK_VOLUME_UP,
        "VolumeDown" => VK_VOLUME_DOWN,
        "Mute" => VK_VOLUME_MUTE,
        "Explorer" => {
            Command::new("explorer.exe").spawn()?;
            return Ok(());
        }
        "Sleep" => return sleep_pc(),
        "Lock" => {
            return if unsafe { LockWorkStation() } != 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error().into())
            };
        }
        "BrightnessUp" | "BrightnessDown" => {
            BRIGHTNESS.send((monitor, if arg == "BrightnessUp" { 1 } else { -1 }))?;
            return Ok(());
        }
        _ => {
            let args: &[&str] = match arg {
                "Shutdown" => &["/s", "/t", "0"],
                "Restart" => &["/r", "/t", "0"],
                _ => return Err("未知系统操作".into()),
            };
            let status = Command::new("shutdown.exe")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .status()?;
            return if status.success() {
                Ok(())
            } else {
                Err("无法执行电源操作".into())
            };
        }
    };
    let events = [
        keyboard(key, KEYEVENTF_EXTENDEDKEY),
        keyboard(key, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    if !inject(&events) {
        return Err("无法调整音量".into());
    }
    Ok(())
}

// 每块屏幕合并一轮滚轮刻度，串行读写亮度，避免并发写回旧值。
static BRIGHTNESS: LazyLock<mpsc::Sender<(isize, i32)>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut pending = std::collections::HashMap::new();
        while let Ok(first) = rx.recv() {
            thread::sleep(Duration::from_millis(40));
            for (monitor, step) in std::iter::once(first).chain(rx.try_iter()) {
                *pending.entry(monitor).or_insert(0i32) += step;
            }
            for (monitor, steps) in pending.drain() {
                if steps != 0 {
                    crate::utils::notify_error(
                        "亮度调节失败",
                        brightness(monitor as HMONITOR, steps),
                    );
                }
            }
        }
    });
    tx
});

fn brightness_level(current: u32, min: u32, max: u32, steps: i32) -> u32 {
    let delta = i64::from((max - min).div_ceil(10)) * i64::from(steps);
    (i64::from(current) + delta).clamp(min.into(), max.into()) as u32
}

fn brightness(monitor: HMONITOR, steps: i32) -> Result<()> {
    use crate::platform::display::{DisplayTarget, monitor_info};
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::Devices::Display::{GetVCPFeatureAndVCPFeatureReply as read_vcp, *};
    let screen = monitor_info(monitor).ok_or("显示器已断开")?.rcMonitor;
    let target = DisplayTarget::at((screen.left, screen.top));
    // 内置屏直接调背光。部分驱动会接受白点或 VCP 写入，但面板亮度不变。
    let internal = target.as_ref().is_some_and(DisplayTarget::internal);
    let hdr = target.as_ref().filter(|d| !internal && d.hdr());
    if let Some(display) = hdr
        && let Some(current) = display.white_level()
    {
        let level = brightness_level(current, 1000, 6000, steps);
        if level == current || display.set_white_level(level) {
            return Ok(());
        }
    }
    unsafe {
        let mut count = 0;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) != 0 && count > 0 {
            let mut list = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(monitor, count, list.as_mut_ptr()) != 0 {
                let ok = list.iter().any(|m| {
                    const LUMINANCE: u8 = 0x10;
                    let h = m.hPhysicalMonitor;
                    let (mut min, mut cur, mut max) = (0, 0, 0);
                    let vcp = !internal
                        && hdr.is_none()
                        && read_vcp(h, LUMINANCE, null_mut(), &mut cur, &mut max) != 0
                        && max > 0;
                    if !vcp
                        && (GetMonitorBrightness(h, &mut min, &mut cur, &mut max) == 0
                            || max <= min)
                    {
                        return false;
                    }
                    // 写入失败时用系统接口重试同一目标值，避免重复增减。
                    let value = brightness_level(cur, min, max, steps);
                    value == cur
                        || vcp && SetVCPFeature(h, LUMINANCE, value) != 0
                        || SetMonitorBrightness(h, value) != 0
                });
                DestroyPhysicalMonitors(count, list.as_ptr());
                if ok {
                    return Ok(());
                }
            }
        }
    }
    // 单内屏允许驱动的 WMI 名称与显示路径不同，多屏及外接屏仍须匹配目标实例。
    let single = unsafe { GetSystemMetrics(SM_CMONITORS) } == 1;
    let id = target
        .filter(|_| !internal || !single)
        .and_then(|d| d.instance());
    if id.is_none() && !single {
        return Err("无法确定目标显示器".into());
    }
    let delta = steps.clamp(-10, 10) * 10;
    Command::new("powershell.exe").creation_flags(CREATE_NO_WINDOW)
        .env("ZHUOQUE_MONITOR", id.unwrap_or_default())
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(r#"$ErrorActionPreference='Stop'
$b=@(Get-WmiObject -Namespace root\wmi -Class WmiMonitorBrightness -Filter 'Active=true' |
    Where-Object {{ !$env:ZHUOQUE_MONITOR -or ($_.InstanceName -replace '_\d+$','') -eq $env:ZHUOQUE_MONITOR }})
if ($b.Count -ne 1) {{exit 1}}
$m=Get-WmiObject -Namespace root\wmi -Class WmiMonitorBrightnessMethods -Filter 'Active=true' |
    Where-Object InstanceName -eq $b[0].InstanceName
exit $m.WmiSetBrightness(0,[Math]::Min(100,[Math]::Max(0,[int]$b[0].CurrentBrightness+({delta})))).ReturnValue"#))
        .status()?.success().then_some(()).ok_or_else(|| {
            if internal { "无法调节内置屏幕亮度" } else { "请检查显示器的 DDC/CI 设置" }.into()
        })
}

fn is_app_window(exe: &str, class: &str) -> bool {
    // 资源管理器也承载桌面、任务栏和托盘弹层，只允许操作文件夹窗口。
    if exe.eq_ignore_ascii_case("explorer.exe") {
        return matches!(class, "CabinetWClass" | "ExploreWClass");
    }
    if matches!(
        class,
        "#32768" | "tooltips_class32" | "Xaml_WindowedPopupClass"
    ) {
        return false;
    }
    ![
        "StartMenuExperienceHost.exe",
        "ShellExperienceHost.exe",
        "ShellHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "SearchUI.exe",
        "TextInputHost.exe",
        "Widgets.exe",
    ]
    .iter()
    .any(|name| exe.eq_ignore_ascii_case(name))
}

fn can_manage_window(hwnd: HWND) -> bool {
    unsafe {
        IsWindowVisible(hwnd) != 0
            && !ignores_mouse(hwnd)
            && hwnd != GetShellWindow()
            && hwnd != GetDesktopWindow()
            && program(hwnd).is_some_and(|exe| is_app_window(&exe, &window_class(hwnd)))
    }
}

pub fn hotkey(host: Host, action: Action) {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pt = POINT::default();
    let monitor = unsafe {
        if GetCursorPos(&mut pt) != 0 {
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        }
    };
    run_hotkey(
        host,
        action,
        Target {
            window: hwnd as isize,
            monitor: monitor as isize,
        },
        ScreenLock::acquire(),
    );
}

fn run_hotkey(host: Host, action: Action, target: Target, lock: Option<ScreenLock>) {
    let hwnd = target.window as HWND;
    let screen = crate::platform::display::monitor_info(unsafe {
        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
    })
    .map(|info| info.rcMonitor);
    if screen.is_some_and(|screen| fullscreen(hwnd, screen)) {
        return;
    }

    // 转发按键前等待触发键松开，避免把原组合键的 Ctrl、Alt、Shift 一并发送出去。
    if action.commands.iter().any(|row| {
        matches!(row[0].as_str(), "SendKeys" | "Text")
            || row[0] == "Window" && matches!(row[1].as_str(), "Switch" | "TaskView")
    }) {
        let keys = super::keys(&action.sign).unwrap_or_else(|| vec![VK_CONTROL, VK_SHIFT, VK_MENU]);
        if keys
            .iter()
            .any(|&k| unsafe { GetAsyncKeyState(k as i32) < 0 })
        {
            host.after(20, move |host| {
                if unsafe { GetForegroundWindow() } as isize == target.window {
                    run_hotkey(host, action, target, lock);
                }
            });
            return;
        }
    }
    execute(host, target, action.commands.into_iter(), lock);
}

fn execute(
    host: Host,
    target: Target,
    mut commands: std::vec::IntoIter<Vec<String>>,
    lock: Option<ScreenLock>,
) {
    let hwnd = target.window as HWND;
    if unsafe { !GetPropW(hwnd, w!("ZhuoQue.Pin")).is_null() } {
        return;
    }
    while let Some(row) = commands.next() {
        let arg = row[1].as_str();
        unsafe {
            match row[0].as_str() {
                "Delay" => {
                    host.after(arg.parse().unwrap(), move |host| {
                        execute(host, target, commands, lock)
                    });
                    return;
                }
                "Window" if matches!(arg, "TaskView" | "Switch") => {
                    let keys = if arg == "Switch" {
                        "Alt+Tab"
                    } else {
                        "Win+Tab"
                    };
                    if !send(keys, false) {
                        notify("指令执行失败", &format!("无法发送 {keys}"));
                        return;
                    }
                }
                "Window" if can_manage_window(hwnd) => match arg {
                    "Pin" | "Top" => {
                        let top = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
                        SetWindowPos(
                            hwnd,
                            if top && arg == "Top" {
                                HWND_NOTOPMOST
                            } else {
                                HWND_TOPMOST
                            },
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    "Close" => {
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                    _ if !GetPropW(hwnd, crate::platform::IGNORE_RESIZE).is_null() => {}
                    _ => {
                        let mode = if arg == "Minimize" {
                            SW_MINIMIZE
                        } else if arg == "Restore" || IsZoomed(hwnd) != 0 {
                            SW_RESTORE
                        } else {
                            SW_MAXIMIZE
                        };
                        ShowWindowAsync(hwnd, mode);
                    }
                },
                "SendKeys" | "Text" => {
                    if (GetForegroundWindow() != hwnd && SetForegroundWindow(hwnd) == 0)
                        || !send(arg, row[0] == "Text")
                    {
                        notify("指令执行失败", "无法向目标窗口发送按键");
                        return;
                    }
                }
                "System" if matches!(arg, "VolumeUp" | "VolumeDown" | "Mute") => {
                    if let Err(e) = system(arg, target.monitor) {
                        notify("系统操作失败", &e.to_string());
                        return;
                    }
                }
                "Execute" | "OpenUrl" | "Internal" | "System" => match &host {
                    Host::Helper(out) => {
                        // 最后一条交给主进程的指令也要等执行结束再允许穿屏。
                        let wait = (lock.is_some() || commands.len() != 0)
                            && !(row[0] == "Internal" && arg == "Exit");
                        let next = host.clone();
                        out.command(target.monitor, row, wait, move || {
                            execute(next, target, commands, lock)
                        });
                        return;
                    }
                    Host::App(weak) => {
                        let Some(tray) = weak.upgrade() else { return };
                        if !app_command(&tray, target.monitor, &row) {
                            return;
                        }
                    }
                },
                _ => {}
            }
        }
    }
}

// 只有普通权限主程序负责启动外部程序、系统命令和应用内功能。
pub fn app_command(tray: &AppTray, monitor: isize, row: &[String]) -> bool {
    let arg = row[1].as_str();
    unsafe {
        match row[0].as_str() {
            "Execute" | "OpenUrl" => {
                let file: Vec<_> = arg.encode_utf16().chain([0]).collect();
                let params: Vec<_> = row
                    .get(2)
                    .map_or("", String::as_str)
                    .encode_utf16()
                    .chain([0])
                    .collect();
                if ShellExecuteW(
                    null_mut(),
                    null(),
                    file.as_ptr(),
                    params.as_ptr(),
                    null(),
                    SW_SHOWNORMAL,
                ) as isize
                    <= 32
                {
                    notify("打开失败", arg);
                    return false;
                }
            }
            "System" => {
                if let Err(e) = system(arg, monitor) {
                    notify("系统操作失败", &e.to_string());
                    return false;
                }
            }
            "Internal" => match arg {
                "Capture" | "OCR" => tray.invoke_capture(arg == "OCR"),
                "Audio" => tray.invoke_open_audio(),
                "Settings" => tray.invoke_settings_request(),
                "Reopen" => tray.invoke_reopen_last_pin(),
                "CloseAll" => tray.invoke_close_all_request(),
                "Exit" => {
                    tray.invoke_exit_request();
                    return false;
                }
                _ => {}
            },
            _ => {}
        }
    }
    true
}

#[cfg(test)]
#[path = "tests/native.rs"]
mod tests;
