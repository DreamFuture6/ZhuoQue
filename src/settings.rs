use crate::platform::{file_dialog, set_autostart};
use crate::utils::{focus_window, notify, notify_error};
use crate::{AppTray, Capture, Result, Settings, Theme};

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use serde::{Deserialize, Serialize};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};
#[cfg(windows)]
use winit::platform::windows::WindowExtWindows;
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

pub fn prompt(
    parent: Option<&(impl ComponentHandle + 'static)>,
    title: &str,
    message: &str,
    accept: &str,
    warning: bool,
    yes: impl FnOnce() + 'static,
) {
    let Ok(d) = crate::Prompt::new().map(themed) else {
        return;
    };
    d.set_heading(title.into());
    d.set_message(message.into());
    d.set_accept_label(accept.into());
    d.set_warning(warning);
    let yes = Cell::new(Some(yes));
    d.on_accepted(move || {
        if let Some(yes) = yes.take() {
            yes();
        }
    });
    if show_child(parent, d).is_err() {
        notify(title, message);
    }
}

fn enable(_ui: &impl ComponentHandle, _on: bool) {
    #[cfg(windows)]
    {
        _ui.window().with_winit_window(|w| w.set_enable(_on));
    }
}

// 以当前窗口中心和用户调整过的尺寸为基准，避开旧的最小、最大尺寸限制。
fn resize_settings(ui: &Settings, ratio: f32) {
    let window = ui.window();
    if window.is_maximized() || !window.is_visible() {
        return;
    }
    let size = window.size();
    let scaled = |n: u32| (n as f32 * ratio).round() as u32;
    let target = slint::PhysicalSize::new(scaled(size.width), scaled(size.height));
    // X11 窗口管理器按中心调整尺寸，再手动移位会重复偏移。
    #[cfg(not(target_os = "linux"))]
    let pos = {
        let mut pos = window.position();
        pos.x += (size.width as i32 - target.width as i32) / 2;
        pos.y += (size.height as i32 - target.height as i32) / 2;
        pos
    };
    let weak = ui.as_weak();
    // Slint 通过零延时任务更新原生窗口约束，同一时刻的任务不保证先后顺序。
    slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
        let Some(ui) = weak.upgrade() else { return };
        let window = ui.window();
        #[cfg(not(target_os = "linux"))]
        window.with_winit_window(|w| {
            if let Some(area) = crate::utils::work_area(w, window.position()) {
                window.set_position(crate::utils::fit_position(pos, target, area));
            }
        });
        window.set_size(target);
    });
}

#[cfg(windows)]
fn settings_window(w: &winit::window::Window) {
    if let Ok(hwnd) = crate::platform::win32_handle(w) {
        crate::platform::exclude_global_mouse(hwnd);
    }
    w.set_skip_taskbar(false);
}

pub(crate) async fn show_window(ui: &impl ComponentHandle) -> Result<()> {
    let window = ui.window();
    let w = window.winit_window().await?;
    crate::utils::center_window(window, &w);
    #[cfg(target_os = "linux")]
    crate::platform::display::prepare_position(&w, None);
    ui.show()?;
    #[cfg(windows)]
    settings_window(&w);
    Ok(())
}

fn show_child(
    parent: Option<&(impl ComponentHandle + 'static)>,
    d: impl ComponentHandle + 'static,
) -> Result<()> {
    let owner = parent.map(ComponentHandle::as_weak);
    // 显示后只由 Slint 持有弹窗，关闭时释放窗口和所有回调。
    slint::spawn_local(async move {
        let window = d.window();
        let result = window.winit_window().await.and_then(|native| {
            let parent = owner
                .and_then(|w| w.upgrade())
                .filter(|ui| ui.window().is_visible() && !ui.window().is_minimized());
            #[cfg(windows)]
            let settings_dialog = parent.as_ref().is_some_and(|p| {
                let owner = p as &dyn std::any::Any;
                owner.is::<Settings>() || owner.is::<crate::PinHistory>()
            });
            #[cfg(windows)]
            if !settings_dialog {
                crate::platform::prepare_tool_window(&native);
            }
            let owner = parent.as_ref().map(ComponentHandle::window);
            crate::utils::center_dialog(window, &native, owner);
            #[cfg(target_os = "linux")]
            crate::platform::display::prepare_position(&native, owner);
            if let Some(ui) = &parent {
                let weak = ui.as_weak();
                window.on_close_requested(move || {
                    if let Some(ui) = weak.upgrade() {
                        enable(&ui, true);
                        if ui.window().is_visible() && !ui.window().is_minimized() {
                            focus_window(ui.window());
                        }
                    }
                    slint::CloseRequestResponse::HideWindow
                });
            }
            d.show()?;
            #[cfg(target_os = "linux")]
            if (&d as &dyn std::any::Any).is::<crate::Prompt>() {
                crate::platform::display::keep_above(&native);
            }
            #[cfg(windows)]
            if settings_dialog {
                settings_window(&native);
            }
            if let Some(ui) = &parent {
                enable(ui, false);
            }
            focus_window(window);
            Ok(())
        });
        notify_error("打开弹窗失败", result);
    })?;
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
mod data;
mod gestures;
#[cfg(windows)]
#[path = "platform/windows/input.rs"]
pub mod input;
#[cfg(target_os = "linux")]
#[path = "platform/linux/input.rs"]
pub mod input;
mod keys;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod kvm;
use keys::{Bindings, Shortcuts};

// 各窗口共享用户模式、强调色、缩放和系统模式。系统模式不写回用户配置。
thread_local! {
    static APPEARANCE: ModelRc<i32> = ModelRc::from([0, 0, 100, 0]);
    #[cfg(any(windows, target_os = "linux"))]
    static OWNER: RefCell<std::rc::Weak<Manager>> = RefCell::default();
    #[cfg(any(windows, target_os = "linux"))]
    static CLEAR_ON_EXIT: Cell<Option<PathBuf>> = const { Cell::new(None) };
    #[cfg(windows)]
    static EDITOR: RefCell<std::rc::Weak<Manager>> = RefCell::default();
}

#[cfg(target_os = "linux")]
pub(crate) fn system_theme(mode: i32) {
    APPEARANCE.with(|model| {
        if model.row_data(3) != Some(mode) {
            model.set_row_data(3, mode);
        }
    });
}

pub fn themed<T: ComponentHandle>(ui: T) -> T
where
    for<'a> Theme<'a>: slint::Global<'a, T>,
{
    APPEARANCE.with(|model| ui.global::<Theme>().set_appearance(model.clone()));
    ui
}

// 录屏和长截图共用的独立下拉菜单，失焦时收起。
pub(crate) fn tool_menu() -> Result<crate::ToolMenu> {
    let menu = themed(crate::ToolMenu::new()?);
    let weak = menu.as_weak();
    // X11 映射菜单时会先上报当前焦点，只有真正失去焦点才收起。
    let mut focused = false;
    menu.window().on_winit_window_event(move |_window, event| {
        #[cfg(target_os = "linux")]
        if matches!(event, WindowEvent::Occluded(false)) && _window.is_visible() {
            _window.with_winit_window(|w| {
                if w.is_visible() == Some(false) {
                    crate::platform::display::focus_mapped(w);
                }
            });
        }
        if let WindowEvent::Focused(now) = event
            && std::mem::replace(&mut focused, *now)
            && !now
            && let Some(menu) = weak.upgrade()
        {
            let _ = menu.hide();
        }
        EventResult::Propagate
    });
    Ok(menu)
}

const UI_SCALES: [u8; 6] = [80, 90, 100, 110, 125, 150];
const PREVIEW_FPS: [u8; 4] = [5, 10, 15, 30];

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    mode: u8,
    accent: u8,
    ui_scale: u8,
    autostart: bool,
    admin: bool,
    guides: bool,
    magnifier: bool,
    #[serde(default = "default_snap", deserialize_with = "read_snap")]
    snap: u8, // 0=元素，1=窗口，2=无
    #[serde(default = "default_ocr_unload", deserialize_with = "read_ocr_unload")]
    ocr_unload: u8, // 立即、空闲 1 分钟、空闲 5 分钟、关闭
    #[serde(
        default = "default_ocr_threads",
        alias = "ocr_low_cpu",
        deserialize_with = "read_threads"
    )]
    ocr_threads: u8,
    pin_history: u8,
    scroll_level: u8,
    scroll_limit: u8,
    scroll_preview_fps: u8,
    mouse: crate::mouse::Config,
    hotkeys: Vec<crate::mouse::Action>,
    #[serde(deserialize_with = "read_shortcuts")]
    shortcuts: Shortcuts,
}

// 保留截图快捷键原有下标，新增的全局快捷键追加到末尾。
const SHORTCUTS: [&str; 16] = [
    "F1",
    "F2",
    "Shift+F2",
    "F3",
    "Ctrl+C",
    "Ctrl+S",
    "MouseMiddle",
    "Ctrl+Z",
    "Esc",
    "Shift",
    "C",
    "Ctrl+Enter",
    "Alt",
    "F4",
    "Shift+F3",
    "Shift+F1",
];

fn default_snap() -> u8 {
    1
}

pub const fn default_ocr_unload() -> u8 {
    2
}

pub const fn default_ocr_threads() -> u8 {
    4
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: 0,
            accent: 0,
            ui_scale: 100,
            autostart: false,
            admin: true,
            guides: true,
            magnifier: true,
            snap: default_snap(),
            ocr_unload: default_ocr_unload(),
            ocr_threads: default_ocr_threads(),
            pin_history: 100,
            scroll_level: 1,
            scroll_limit: 1,
            scroll_preview_fps: 15,
            mouse: Default::default(),
            hotkeys: vec![],
            shortcuts: SHORTCUTS.map(str::to_owned),
        }
    }
}

pub fn default_action_enabled() -> bool {
    true
}

impl Default for crate::mouse::Config {
    fn default() -> Self {
        let trigger = |enabled, op: &str, args: &[&str]| crate::mouse::Trigger {
            enabled,
            actions: args
                .iter()
                .map(|&arg| {
                    if arg.is_empty() {
                        vec![]
                    } else {
                        vec![vec![op.into(), arg.into()]]
                    }
                })
                .collect(),
        };
        let global = [
            ("UP", "复制", "SendKeys", "Ctrl+C"),
            ("DOWN", "粘贴", "SendKeys", "Ctrl+V"),
            ("LEFT", "后退", "SendKeys", "Back"),
            ("RIGHT", "前进", "SendKeys", "Forward"),
            ("UP-DOWN", "转到顶部", "SendKeys", "Home"),
            ("DOWN-UP", "转到底部", "SendKeys", "End"),
            ("/ UP", "最大化 / 还原", "Window", "Maximize"),
            ("/ DOWN", "最小化", "Window", "Minimize"),
            ("\\ UP", "切换窗口", "Window", "Switch"),
            ("\\ DOWN", "任务视图", "Window", "TaskView"),
            ("C", "计算器", "Execute", "calc.exe"),
            ("O", "文字识别", "Internal", "OCR"),
            ("S", "保存", "SendKeys", "Ctrl+S"),
            ("M", "打开配置界面", "Internal", "Settings"),
        ]
        .into_iter()
        .map(|(sign, name, cmd, param)| crate::mouse::Action {
            sign: sign.into(),
            name: name.into(),
            commands: vec![vec![cmd.into(), param.into()]],
            enabled: default_action_enabled(),
        })
        .collect();
        Self {
            enabled: true,
            arrow: true,
            width: 4,
            font: 26,
            offset: 160,
            timeout: 800,
            distance: 10,
            sensitivity: 50,
            global,
            groups: vec![],
            excluded: vec![],
            zone_enabled: true,
            zone_shake: false,
            zone_rows: 3,
            zone_columns: 3,
            triggers: [
                trigger(true, "System", &["BrightnessUp", "BrightnessDown", ""]),
                trigger(true, "System", &["VolumeUp", "VolumeDown", "Mute"]),
                trigger(false, "SendKeys", &["Ctrl+Shift+Tab", "Ctrl+Tab", ""]),
                trigger(false, "SendKeys", &["PageUp", "PageDown", ""]),
                trigger(false, "Window", &["TaskView"]),
                trigger(false, "Window", &["Switch"]),
                trigger(false, "Internal", &["Capture"]),
                trigger(false, "Internal", &["OCR"]),
            ],
        }
    }
}

// 兼容旧配置中使用开关的选项。
#[derive(Deserialize)]
#[serde(untagged)]
enum OptionValue {
    Number(u8),
    Switch(bool),
}

fn read_snap<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    match OptionValue::deserialize(d)? {
        OptionValue::Number(n @ 0..=2) => Ok(n),
        OptionValue::Number(_) => Err(serde::de::Error::custom("智能吸附模式无效")),
        OptionValue::Switch(true) => Ok(default_snap()),
        OptionValue::Switch(false) => Ok(2),
    }
}

fn read_ocr_unload<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    match OptionValue::deserialize(d)? {
        OptionValue::Number(n @ 0..=3) => Ok(n),
        OptionValue::Number(_) => Err(serde::de::Error::custom("OCR 模型卸载模式无效")),
        OptionValue::Switch(true) => Ok(default_ocr_unload()),
        OptionValue::Switch(false) => Ok(3),
    }
}

fn read_threads<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    Ok(match OptionValue::deserialize(d)? {
        OptionValue::Number(n) => n,
        OptionValue::Switch(true) => 2,
        OptionValue::Switch(false) => default_ocr_threads(),
    })
}

fn read_shortcuts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Shortcuts, D::Error> {
    let mut keys = Vec::<String>::deserialize(d)?;
    // 旧配置没有第 4 个全局快捷键，保留原有的局部按键顺序。
    if keys.len() == keys::SLOW - 1 {
        let quick = std::iter::once(SHORTCUTS[3])
            .chain(["Ctrl+F3", "Alt+F3", "Shift+F3"])
            .find(|key| !keys.iter().any(|k| k.eq_ignore_ascii_case(key)))
            .ok_or_else(|| serde::de::Error::custom("快捷键 F3 及其组合已被占用"))?;
        keys.insert(3, quick.into());
    }
    if keys.len() == keys::SLOW {
        keys.push(SHORTCUTS[keys::SLOW].into());
    }
    if (keys::ZONE..SHORTCUTS.len()).contains(&keys.len()) {
        keys.resize(SHORTCUTS.len(), String::new());
    }
    keys.try_into()
        .map_err(|_| serde::de::Error::custom("快捷键数量无效"))
}

impl Config {
    fn apply_appearance(&self) -> Option<f32> {
        APPEARANCE.with(|model| {
            let previous = model.row_data(2).unwrap();
            let scale = i32::from(self.ui_scale);
            // 同值写回也会使依赖主题的半透明图标重新绘制。
            for (i, value) in [self.mode, self.accent].into_iter().enumerate() {
                if model.row_data(i) != Some(value.into()) {
                    model.set_row_data(i, value.into());
                }
            }
            (scale != previous).then(|| {
                model.set_row_data(2, scale);
                scale as f32 / previous as f32
            })
        })
    }

    fn read(path: &Path) -> Result<Self> {
        Self::validate(serde_json::from_reader(fs::File::open(path)?)?)
    }

    fn validate(mut config: Self) -> Result<Self> {
        if config.mode > 2 || config.accent > 6 {
            return Err("无效的主题配置".into());
        }
        if !UI_SCALES.contains(&config.ui_scale) {
            return Err("无效的 UI 大小".into());
        }
        if config.scroll_level > 2
            || config.scroll_limit > 2
            || !PREVIEW_FPS.contains(&config.scroll_preview_fps)
        {
            return Err("长截图档位无效".into());
        }
        if !(1..=6).contains(&config.ocr_threads)
            || !(10..=200).contains(&config.pin_history)
            || !config.pin_history.is_multiple_of(5)
        {
            return Err("OCR 线程数或贴图记录数量无效".into());
        }
        config.validate_keys()?;
        config.mouse.validate()?;
        Ok(config)
    }

    fn write(&self, path: &Path) -> Result<()> {
        write_json(path, self)
    }

    fn fields(&self) -> Result<Fields> {
        let serde_json::Value::Object(fields) = serde_json::to_value(self)? else {
            unreachable!()
        };
        Ok(fields)
    }
}

type Fields = serde_json::Map<String, serde_json::Value>;

// “其它功能”的拖拽区和屏幕边缘动作也存放在 mouse 下，迁移时归入软件配置。
fn select_fields(fields: &mut Fields, mut include: impl FnMut(usize) -> bool) {
    fields.retain(|name, value| match (name.as_str(), value) {
        ("shortcuts", _) => include(0),
        ("mouse", serde_json::Value::Object(mouse)) => {
            mouse.retain(|key, _| {
                include(if key == "triggers" || key.starts_with("zone_") {
                    3
                } else {
                    1
                })
            });
            !mouse.is_empty()
        }
        ("mouse", _) => include(1),
        ("hotkeys", _) => include(2),
        _ => include(3),
    });
}

fn merge_fields(mut current: Fields, mut incoming: Fields) -> Result<Config> {
    if let Some(legacy) = incoming.remove("ocr_low_cpu") {
        incoming.entry("ocr_threads").or_insert(legacy);
    }
    if let Some(serde_json::Value::Object(mouse)) = incoming.get_mut("mouse")
        && let Some(serde_json::Value::Object(base)) = current.get_mut("mouse")
    {
        base.append(mouse);
        incoming.remove("mouse");
    }
    current.append(&mut incoming);
    Config::validate(serde_json::from_value(current.into())?)
}

fn write_json(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法获取配置目录")?)?;
    serde_json::to_writer_pretty(&mut temp, data)?;
    crate::storage::persist(temp, path)
}

fn transfer_path(ui: &Settings, import: bool) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().add_filter("ZhuoQue 配置", &["json"]);
    ui.window()
        .with_winit_window(|w| {
            let dialog = dialog.set_parent(w);
            let show = || {
                if import {
                    dialog.set_title("导入配置").pick_file()
                } else {
                    dialog
                        .set_title("导出配置")
                        .set_file_name("ZhuoQue.json")
                        .save_file()
                }
            };
            file_dialog(import, show)
        })
        .flatten()
}

pub(crate) struct Manager {
    #[cfg(any(windows, target_os = "linux"))]
    kvm: RefCell<Option<Rc<kvm::Session>>>,
    #[cfg(any(windows, target_os = "linux"))]
    audio_endpoints: RefCell<Vec<kvm::Endpoint>>,
    #[cfg(windows)]
    helper: RefCell<Option<input::Helper>>,
    #[cfg(windows)]
    helper_failed: Cell<bool>,
    #[cfg(any(windows, target_os = "linux"))]
    tray: slint::Weak<AppTray>,
    #[cfg(any(windows, target_os = "linux"))]
    listener: RefCell<Option<crate::mouse::native::Listener>>,
    pins: Rc<crate::pin::Manager>,
    zone: Rc<crate::drop_zone::Zone>,
    path: PathBuf,
    config: RefCell<Config>,
    keys: RefCell<Bindings>,
    capture: slint::Weak<Capture>,
    window: RefCell<slint::Weak<Settings>>,
    recording: RefCell<slint::Weak<crate::GestureDialog>>,
    mods: Cell<ModifiersState>,
}

fn load() -> Result<(PathBuf, Config)> {
    let path = std::env::current_exe()?.with_file_name("settings.json");
    let save = !path.exists();
    let config = if save {
        Config::default()
    } else {
        Config::read(&path).unwrap_or_else(|e| {
            notify("读取配置失败，暂用默认设置", &e.to_string());
            Config::default()
        })
    };
    if save {
        notify_error("保存配置失败", config.write(&path));
    }
    Ok((path, config))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn startup_identity() -> Result<kvm::identity::Identity> {
    let data = data::Data::startup().inspect_err(|e| {
        let title = "桌雀无法启动";
        let message = e.to_string();
        if rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(title)
            .set_description(&message)
            .show()
            == rfd::MessageDialogResult::Cancel
        {
            notify(title, &message);
        }
    })?;
    Ok(data.kvm)
}

// 主进程及输入助手停止写入、文件保护解除后再清除，仍持有单实例锁。
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn clear_on_exit() -> Result<bool> {
    let Some(json) = CLEAR_ON_EXIT.take() else {
        return Ok(false);
    };
    let dat = data::Data::path()?;
    clear_files(&json, &dat, || set_autostart(false))?;
    Ok(true)
}

#[cfg(any(windows, target_os = "linux"))]
fn clear_files(
    json: &Path,
    dat: &Path,
    disable_startup: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // 同目录暂存，任一文件被占用时保留两份数据。
    let stage = |path: &Path| -> Result<_> {
        if !path.symlink_metadata()?.is_file() {
            return Err("配置不是普通文件".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法获取配置目录")?)?
            .into_temp_path();
        fs::rename(path, &tmp)?;
        // 回滚时即使目录权限发生变化，也保留未能移回的原文件。
        tmp.disable_cleanup(true);
        Ok(tmp)
    };
    let config = stage(json)?;
    let restore = |tmp: &Path, path: &Path| {
        fs::rename(tmp, path).map_err(|e| format!("恢复失败，原文件保留在 {}，{e}", tmp.display()))
    };
    let data = match stage(dat) {
        Ok(file) => file,
        Err(e) => {
            restore(&config, json)?;
            return Err(e);
        }
    };
    if let Err(e) = disable_startup() {
        restore(&data, dat).and(restore(&config, json))?;
        return Err(e);
    }
    data.close().and(config.close())?;
    Ok(())
}

pub fn init(
    tray: &AppTray,
    capture: &Capture,
    pins: Rc<crate::pin::Manager>,
    #[cfg(any(windows, target_os = "linux"))] identity: kvm::identity::Identity,
) -> Result<Rc<Manager>> {
    let (path, config) = load()?;
    crate::ocr::set_threads(config.ocr_threads);
    pins.set_history_limit(config.pin_history.into())?;
    crate::storage::watch(path.clone())?;
    crate::storage::watch(pins.index_path())?;
    let manager = create_manager(tray.as_weak(), capture.as_weak(), pins, path, config)?;
    #[cfg(any(windows, target_os = "linux"))]
    kvm::init(&manager, &identity);
    bind_app(tray, capture, manager)
}

fn create_manager(
    _tray: slint::Weak<AppTray>,
    capture: slint::Weak<Capture>,
    pins: Rc<crate::pin::Manager>,
    path: PathBuf,
    config: Config,
) -> Result<Rc<Manager>> {
    let manager = Rc::new(Manager {
        #[cfg(any(windows, target_os = "linux"))]
        kvm: RefCell::default(),
        #[cfg(any(windows, target_os = "linux"))]
        audio_endpoints: RefCell::default(),
        #[cfg(windows)]
        helper: RefCell::default(),
        #[cfg(windows)]
        helper_failed: Cell::default(),
        #[cfg(any(windows, target_os = "linux"))]
        tray: _tray,
        #[cfg(any(windows, target_os = "linux"))]
        listener: RefCell::default(),
        pins,
        zone: Default::default(),
        path,
        config: RefCell::new(config),
        keys: RefCell::new(Bindings::new()?),
        capture,
        window: RefCell::default(),
        recording: RefCell::default(),
        mods: Cell::default(),
    });
    #[cfg(any(windows, target_os = "linux"))]
    OWNER.set(Rc::downgrade(&manager));
    Ok(manager)
}

fn bind_app(tray: &AppTray, capture: &Capture, manager: Rc<Manager>) -> Result<Rc<Manager>> {
    #[cfg(windows)]
    {
        let m = manager.clone();
        tray.on_input_stopped(move || {
            m.input_failed("辅助进程已退出");
            let ui = m.window.borrow().upgrade();
            let register = ui.as_ref().is_none_or(|w| w.get_editing() < 0);
            m.sync_input(ui.as_ref(), register);
        });
    }
    manager.apply(true);
    let conflicts = manager.conflicts(None);
    if !conflicts.is_empty() {
        notify("快捷键已被占用", &conflicts);
    }

    let m = manager.clone();
    crate::capture::init(tray, capture, manager.pins.clone(), move |ui| {
        let m = m.clone();
        let weak = ui.as_weak();
        let mut local = keys::CaptureKeys::default();
        #[cfg(windows)]
        let mut pointer_moved = false;
        ui.window().on_winit_window_event(move |window, event| {
            if matches!(event, WindowEvent::CursorEntered { .. }) {
                #[cfg(target_os = "linux")]
                window.with_winit_window(crate::platform::display::focus_mapped);
                #[cfg(not(target_os = "linux"))]
                focus_window(window);
            }
            #[cfg(target_os = "linux")]
            if let WindowEvent::ScaleFactorChanged {
                inner_size_writer, ..
            } = event
                && let Some(ui) = weak.upgrade()
            {
                let size = ui.get_snapshot().size();
                if size.width > 0 && size.height > 0 {
                    let _ = inner_size_writer
                        .clone()
                        .request_inner_size(winit::dpi::PhysicalSize::new(size.width, size.height));
                }
            }
            if local.precision_move(window, event) {
                return EventResult::PreventDefault;
            }
            #[cfg(windows)]
            match event {
                WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } => {
                    pointer_moved = true
                }
                WindowEvent::RedrawRequested if std::mem::take(&mut pointer_moved) => {
                    // Slint 按更新区逐块 BitBlt。横竖线和放大镜必须一次提交，避免桌面合成读到半帧。
                    if let Some(ui) = weak.upgrade()
                        && ui.get_active_tool() == 0
                        && (ui.get_show_guides() || (!ui.get_quick() && ui.get_show_magnifier()))
                    {
                        window.with_winit_window(crate::platform::invalidate);
                    }
                }
                _ => {}
            }
            if let Some(i) = local.action(event, &m.config.borrow().shortcuts)
                && weak.upgrade().is_some_and(|c| c.invoke_shortcut(i as i32))
            {
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        });
    })?;

    let zone = manager.zone.clone();
    tray.on_show_zone(move || zone.show());
    let zone = manager.zone.clone();
    tray.on_toggle_zone(move || zone.toggle());
    let weak = tray.as_weak();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let _ = weak.upgrade_in_event_loop(move |tray| {
            tray.invoke_hotkey(event.id as i32, event.state == HotKeyState::Pressed);
        });
    }));
    let m = manager.clone();
    let weak = tray.as_weak();
    tray.on_hotkey(move |id, down| {
        #[cfg(any(windows, target_os = "linux"))]
        if down && id as u32 == keys::kvm_exit().id() && m.kvm.borrow().is_some() {
            return kvm::stop(&m, "");
        }
        let Some(i) = m.keys.borrow_mut().pressed(id as u32, down) else {
            return;
        };
        // X11 已抓取的组合键由热键线程送回编辑框，不必在编辑前后逐项注销、注册。
        #[cfg(target_os = "linux")]
        if let Some(ui) = m.window.borrow().upgrade()
            && ui.get_editing() >= 0
        {
            let name = {
                let c = m.config.borrow();
                c.shortcuts
                    .get(i)
                    .unwrap_or_else(|| &c.hotkeys[i - SHORTCUTS.len()].sign)
                    .clone()
            };
            if name == "Esc" {
                m.cancel_edit(&ui);
            } else {
                m.finish_edit(&ui, Ok(Some(name)));
            }
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if i >= SHORTCUTS.len() {
            let action = m.config.borrow().hotkeys[i - SHORTCUTS.len()].clone();
            return crate::mouse::native::hotkey(
                crate::mouse::native::Host::App(weak.clone()),
                action,
            );
        }
        if let Some(tray) = weak.upgrade() {
            builtin(&tray, i);
        }
    });
    let m = manager.clone();
    #[cfg(not(target_os = "linux"))]
    let last = Cell::new(None::<std::time::Instant>);
    let icon = tray.as_weak();
    tray.on_tray_click(move || {
        // Linux 托盘宿主已经将双击合并成一次 StatusNotifierItem.Activate。
        #[cfg(not(target_os = "linux"))]
        {
            let ms = crate::platform::double_click_ms();
            let now = std::time::Instant::now();
            if last
                .replace(Some(now))
                .is_none_or(|t| now.duration_since(t) > std::time::Duration::from_millis(ms.into()))
            {
                return;
            }
            last.take();
        }
        if let Some(tray) = icon.upgrade() {
            tray.invoke_settings_request();
        }
    });
    tray.on_settings_request(move || notify_error("打开设置失败", m.open()));
    Ok(manager)
}

fn builtin(tray: &AppTray, index: usize) {
    #[cfg(any(windows, target_os = "linux"))]
    let _lock = kvm::ScreenLock::acquire();
    match index {
        0 => tray.invoke_capture(false),
        1 => tray.invoke_reopen_last_pin(),
        2 => tray.invoke_close_all_request(),
        3 => tray.invoke_capture(true),
        keys::ZONE => tray.invoke_toggle_zone(),
        keys::AUDIO => tray.invoke_open_audio(),
        keys::HISTORY => tray.invoke_show_history(),
        _ => {}
    }
}

impl Manager {
    fn sync_input(&self, ui: Option<&Settings>, register: bool) {
        #[cfg(windows)]
        let register = register
            && !self
                .kvm
                .borrow()
                .as_ref()
                .is_some_and(|s| s.suspended.get());
        #[cfg(windows)]
        if register {
            EDITOR.take();
        }
        #[cfg(windows)]
        let (remote, register) = match self.sync_helper(register, ui.is_some()) {
            Ok(remote) => (remote, register),
            Err(e) => {
                self.input_failed(&e.to_string());
                (false, true)
            }
        };
        #[cfg(not(windows))]
        let remote = false;
        if !remote {
            #[cfg(target_os = "linux")]
            if let Some(ui) = self.capture.upgrade() {
                crate::mouse::native::set_color(ui.global::<Theme>().get_accent().color());
            }
            let c = self.config.borrow();
            #[cfg(any(windows, target_os = "linux"))]
            self.apply_gestures(&c.mouse);
            if register {
                self.keys.borrow_mut().register(&c, ui.is_some());
            }
        }
        if register && let Some(ui) = ui {
            ui.set_conflicts(ModelRc::from(self.keys.borrow().conflicts.as_slice()));
        }
    }

    fn apply(&self, register: bool) {
        let ui = self.window.borrow().upgrade();
        let resize_ratio = self.config.borrow().apply_appearance();
        if register {
            self.sync_input(ui.as_ref(), true);
        }
        let c = self.config.borrow();
        let capture = self.capture.upgrade();
        if register {
            let labels = ModelRc::from(c.shortcuts.each_ref().map(|key| match key.as_str() {
                "MouseMiddle" => "鼠标中键".into(),
                name => name.into(),
            }));
            if let Some(capture) = &capture {
                capture.set_shortcuts(labels.clone());
            }
            if let Some(ui) = &ui {
                ui.set_shortcuts(labels);
            }
        }
        crate::ocr::set_auto_unload(c.ocr_unload);
        self.zone.configure(&c.mouse, resize_ratio.is_some());
        if let Some(capture) = capture {
            capture.set_show_guides(c.guides);
            capture.set_show_magnifier(c.magnifier);
            capture.set_snap_mode(if cfg!(any(windows, target_os = "linux")) {
                c.snap.into()
            } else {
                2
            });
            capture.set_scroll_level(c.scroll_level.into());
            capture.set_scroll_limit(c.scroll_limit.into());
            capture.set_scroll_preview_fps(c.scroll_preview_fps.into());
        }
        self.refresh_settings(resize_ratio);
    }

    fn refresh_settings(&self, resize_ratio: Option<f32>) {
        if let Some(ui) = self.window.borrow().upgrade() {
            let c = self.config.borrow();
            if let Some(ratio) = resize_ratio {
                resize_settings(&ui, ratio);
            }
            gestures::refresh(&ui, &c);
            ui.set_ui_size(UI_SCALES.iter().position(|&n| n == c.ui_scale).unwrap() as i32);
            ui.set_autostart(c.autostart);
            ui.set_admin(c.admin);
            ui.set_guides(c.guides);
            ui.set_magnifier(c.magnifier);
            ui.set_snap(c.snap.into());
            ui.set_zone_enabled(c.mouse.zone_enabled);
            ui.set_zone_shake(c.mouse.zone_shake);
            ui.set_zone_rows(c.mouse.zone_rows.into());
            ui.set_zone_columns(c.mouse.zone_columns.into());
            ui.set_ocr_unload(c.ocr_unload.into());
            ui.set_ocr_threads(c.ocr_threads.into());
            ui.set_pin_history(c.pin_history.into());
            ui.set_scroll_level(c.scroll_level.into());
            ui.set_scroll_limit(c.scroll_limit.into());
            ui.set_scroll_preview_index(
                PREVIEW_FPS
                    .iter()
                    .position(|&n| n == c.scroll_preview_fps)
                    .unwrap() as i32,
            );
        }
    }

    fn conflicts(&self, edited: Option<usize>) -> String {
        let keys = self.keys.borrow();
        let c = self.config.borrow();
        c.shortcuts
            .iter()
            .chain(c.hotkeys.iter().map(|a| &a.sign))
            .enumerate()
            .filter(|(i, _)| keys.conflicts[*i] && edited.is_none_or(|index| *i == index))
            .map(|(_, key)| key.as_str())
            .collect::<Vec<_>>()
            .join("、")
    }

    fn message(&self, title: &str, text: &str) {
        if let Some(ui) = self.window.borrow().upgrade() {
            prompt(Some(&ui), title, text, "", true, || {});
        }
    }

    fn save(&self, mut next: Config, edited: Option<usize>) -> Result<()> {
        let old = self.config.borrow();
        let keys_changed = next.shortcuts != old.shortcuts || next.hotkeys != old.hotkeys;
        if keys_changed {
            next.validate_keys()?;
        }
        let register = keys_changed
            || (edited.is_some() && !cfg!(target_os = "linux"))
            || next.admin != old.admin
            || next.mouse.zone_enabled != old.mouse.zone_enabled;
        let startup = next.autostart != old.autostart;
        if startup {
            set_autostart(next.autostart)?;
        }
        next.write(&self.path).inspect_err(|_| {
            if startup {
                let _ = set_autostart(old.autostart);
            }
        })?;
        let limit = next.pin_history;
        #[cfg(any(windows, target_os = "linux"))]
        let mouse_changed =
            next.mouse != old.mouse || next.mode != old.mode || next.accent != old.accent;
        drop(old);
        self.config.replace(next);
        #[cfg(windows)]
        if !self.config.borrow().admin && self.kvm.borrow().is_some() {
            kvm::stop(self, "增强权限兼容已关闭");
        }
        self.apply(register);
        #[cfg(any(windows, target_os = "linux"))]
        if !register && mouse_changed {
            self.sync_input(None, false);
        }
        self.pins.set_history_limit(limit.into())?;
        if register {
            let taken = self.conflicts(edited);
            if !taken.is_empty() {
                self.message("快捷键已被占用", &format!("{taken}\n设置已保留，请换键。"));
            }
        }
        Ok(())
    }

    fn transfer(self: &Rc<Self>, import: bool) -> Result<()> {
        let Some(ui) = self.window.borrow().upgrade() else {
            return Ok(());
        };
        let mut current = self.config.borrow().fields()?;
        let mut fields = if import {
            let Some(path) = transfer_path(&ui, true) else {
                return Ok(());
            };
            let data: Fields = serde_json::from_reader(fs::File::open(path)?)?;
            if let Some(key) = data
                .keys()
                .find(|k| !current.contains_key(*k) && *k != "ocr_low_cpu")
            {
                return Err(format!("无法识别的配置项「{key}」").into());
            }
            data
        } else {
            std::mem::take(&mut current)
        };
        let mut available = [false; 4];
        select_fields(&mut fields, |i| {
            available[i] = true;
            true
        });
        if fields.is_empty() {
            return Err("文件中没有可导入的配置".into());
        }
        let dialog = themed(crate::Prompt::new()?);
        let action = if import { "导入" } else { "导出" };
        dialog.set_heading(format!("{action}配置").into());
        dialog.set_message(format!("选择要{action}的配置").into());
        dialog.set_accept_label(action.into());
        dialog.set_available(ModelRc::from(available));
        dialog.set_selected(ModelRc::from(available));
        let (weak, parent, m) = (dialog.as_weak(), ui.as_weak(), self.clone());
        dialog.on_accepted(move || {
            let (Some(d), Some(ui)) = (weak.upgrade(), parent.upgrade()) else {
                return;
            };
            let selected = d.get_selected();
            select_fields(&mut fields, |i| selected.row_data(i) == Some(true));
            let result = if import {
                merge_fields(std::mem::take(&mut current), std::mem::take(&mut fields))
                    .and_then(|c| m.save(c, None))
                    .map(|()| m.message("导入配置", "所选配置已导入并生效。"))
            } else if let Some(path) = transfer_path(&ui, false) {
                write_json(&path, &fields)
            } else {
                return;
            };
            if let Err(e) = result {
                m.message("配置操作失败", &e.to_string());
            }
        });
        show_child(Some(&ui), dialog)
    }

    fn open(self: &Rc<Self>) -> Result<()> {
        if let Some(ui) = self.window.borrow().upgrade() {
            ui.window().set_minimized(false);
            focus_window(ui.window());
            return Ok(());
        }

        // show 只在窗口可见期间持有强引用，关闭时连同控件、回调一起释放。
        let ui = themed(Settings::new()?);
        self.window.replace(ui.as_weak());
        ui.set_ui_sizes(ModelRc::from(UI_SCALES.map(|n| format!("{n}%").into())));
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.set_windows_features(cfg!(windows));
        ui.set_desktop_features(cfg!(any(windows, target_os = "linux")));
        let date = chrono::DateTime::from_timestamp(env!("BUILD_TIMESTAMP").parse()?, 0).unwrap();
        ui.set_build_date(
            date.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
                .into(),
        );
        // Linux 注册热键需要同步等待 X11 线程。打开设置时复用现有注册结果，
        // 避免重建输入监听器并阻塞同一事件循环中的 KVM 穿屏。
        #[cfg(target_os = "linux")]
        {
            if let Some(capture) = self.capture.upgrade() {
                ui.set_shortcuts(capture.get_shortcuts());
            }
            ui.set_conflicts(ModelRc::from(self.keys.borrow().conflicts.as_slice()));
            self.refresh_settings(None);
        }
        #[cfg(not(target_os = "linux"))]
        self.apply(true);

        let m = self.clone();
        ui.on_set_option(move |option, value| {
            let mut c = m.config.borrow().clone();
            match option {
                0 => c.mode = value as u8,
                1 => c.accent = value as u8,
                2 => c.autostart = value != 0,
                3 => c.guides = value != 0,
                4 => c.magnifier = value != 0,
                5 => c.ocr_unload = value as u8,
                6 => c.ocr_threads = value as u8,
                7 => c.pin_history = value as u8,
                8 => c.scroll_level = value as u8,
                9 => c.snap = value as u8,
                10 => c.mouse.zone_enabled = value != 0,
                11 => c.mouse.zone_shake = value != 0,
                12 => c.mouse.zone_rows = value as u8,
                13 => c.mouse.zone_columns = value as u8,
                14 => c.admin = value != 0,
                15 => c.scroll_limit = value as u8,
                16 => c.ui_scale = UI_SCALES[value as usize],
                17 => c.scroll_preview_fps = PREVIEW_FPS[value as usize],
                _ => return,
            }
            if let Err(e) = m.save(c, None) {
                m.apply(false);
                m.message("保存配置失败", &e.to_string());
            }
        });
        let m = self.clone();
        ui.on_transfer(move |import| {
            if let Err(e) = m.transfer(import) {
                m.message("配置操作失败", &e.to_string());
            }
        });
        #[cfg(any(windows, target_os = "linux"))]
        {
            let parent = ui.as_weak();
            let path = self.path.clone();
            ui.on_clear_data(move || {
                let Some(ui) = parent.upgrade() else { return };
                let path = path.clone();
                prompt(
                    Some(&ui),
                    "清除配置、本机身份和配对？",
                    "将关闭自启。清除后无法恢复，请先备份。",
                    "清除并退出",
                    true,
                    move || {
                        CLEAR_ON_EXIT.set(Some(path));
                        if slint::quit_event_loop().is_err() {
                            CLEAR_ON_EXIT.take();
                            notify("清除失败", "无法退出程序，未清除数据");
                        }
                    },
                );
            });
        }
        let pins = self.pins.clone();
        let parent = ui.as_weak();
        ui.on_clear_history(move || pins.confirm_clear(parent.upgrade().as_ref()));
        let m = self.clone();
        let weak = ui.as_weak();
        ui.on_reset_keys(move || {
            let m = m.clone();
            prompt(
                weak.upgrade().as_ref(),
                "恢复快捷键",
                "恢复默认值？全局热键不变。",
                "恢复默认值",
                false,
                move || {
                    let mut c = m.config.borrow().clone();
                    c.shortcuts = SHORTCUTS.map(str::to_owned);
                    if let Err(e) = m.save(c, None) {
                        m.message("恢复默认值失败", &e.to_string());
                    }
                },
            );
        });

        #[cfg(any(windows, target_os = "linux"))]
        crate::update::bind(&ui);
        #[cfg(any(windows, target_os = "linux"))]
        kvm::bind(&ui);
        self.bind_editor(&ui);
        crate::ocr::models::bind(&ui);
        self.bind_gestures(&ui);
        slint::spawn_local(async move {
            let result = show_window(&ui).await.map(|_| focus_window(ui.window()));
            notify_error("打开设置失败", result);
        })?;
        Ok(())
    }

    fn cancel_edit(&self, ui: &Settings) {
        if let Some(d) = self.recording.take().upgrade() {
            d.set_pending("".into());
        }
        ui.set_editing(-1);
        #[cfg(not(target_os = "linux"))]
        self.sync_input(Some(ui), true);
        gestures::refresh(ui, &self.config.borrow());
    }

    fn edit_key(&self, ui: &Settings, key: PhysicalKey) {
        if key == PhysicalKey::Code(KeyCode::Escape) {
            self.cancel_edit(ui);
        } else {
            self.finish_edit(ui, keys::input(key, self.mods.get()));
        }
    }

    fn finish_edit(&self, ui: &Settings, input: Result<Option<String>>) {
        let Ok(index) = usize::try_from(ui.get_editing()) else {
            return;
        };
        let Some(key) = input.transpose() else { return };
        if index == SHORTCUTS.len() {
            if let Some(d) = self.recording.borrow().upgrade() {
                match key {
                    Ok(key) => {
                        d.set_hotkey(key.into());
                        d.invoke_validate();
                    }
                    Err(e) => d.set_problem(e.to_string().into()),
                }
            }
            return self.cancel_edit(ui);
        }
        ui.set_editing(-1);
        let result = key.and_then(|key| {
            let mut c = self.config.borrow().clone();
            c.shortcuts[index] = key;
            self.save(c, Some(index))
        });
        if let Err(e) = result {
            #[cfg(not(target_os = "linux"))]
            self.sync_input(Some(ui), true);
            self.message("无法设置快捷键", &e.to_string());
        }
    }

    fn bind_hotkey(self: &Rc<Self>, d: &crate::GestureDialog) {
        let m = self.clone();
        let weak = d.as_weak();
        d.on_record(move || {
            if let Some(ui) = m.window.borrow().upgrade() {
                m.recording.replace(weak.clone());
                ui.invoke_edit(SHORTCUTS.len() as i32);
            }
        });
        self.bind_window_events(d.window(), true);
    }

    fn pending(&self, ui: &Settings) {
        let mut text = keys::prefix(keys::modifiers(self.mods.get()));
        if text.is_empty() {
            text = "请输入快捷键".into();
        }
        if let Some(d) = self.recording.borrow().upgrade() {
            d.set_pending(text.into());
        } else {
            ui.set_pending(text.into());
        }
    }

    fn bind_editor(self: &Rc<Self>, ui: &Settings) {
        self.mods.set(ModifiersState::empty());
        let m = self.clone();
        ui.on_edit(move |i| {
            if let Some(ui) = m.window.borrow().upgrade() {
                #[cfg(target_os = "windows")]
                EDITOR.with(|editor| editor.replace(Rc::downgrade(&m)));
                #[cfg(not(target_os = "linux"))]
                m.keys.borrow_mut().suspend();
                #[cfg(windows)]
                m.suspend_helper();
                ui.set_editing(i);
                m.pending(&ui);
            }
        });
        self.bind_window_events(ui.window(), false);
        let m = self.clone();
        ui.window().on_close_requested(move || {
            #[cfg(any(windows, target_os = "linux"))]
            kvm::settings_closed(&m);
            let _ui = m.window.take();
            #[cfg(not(target_os = "linux"))]
            if _ui.upgrade().is_some_and(|w| w.get_editing() >= 0) {
                m.sync_input(None, true);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn bind_window_events(self: &Rc<Self>, window: &slint::Window, dialog: bool) {
        let m = self.clone();
        window.on_winit_window_event(move |_, event| {
            let Some(ui) = m.window.borrow().upgrade() else {
                return EventResult::Propagate;
            };
            if let WindowEvent::ModifiersChanged(value) = event {
                m.mods.set(value.state());
            }
            if matches!(event, WindowEvent::Focused(false)) {
                m.mods.set(ModifiersState::empty());
            }
            let index = ui.get_editing();
            if index < 0 || dialog != (index as usize == SHORTCUTS.len()) {
                return EventResult::Propagate;
            }
            match event {
                WindowEvent::ModifiersChanged(_) => {
                    m.pending(&ui);
                    return EventResult::Propagate;
                }
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic: false,
                    ..
                } => {
                    if !event.repeat && event.state.is_pressed() {
                        m.edit_key(&ui, event.physical_key);
                    } else if !event.state.is_pressed()
                        && index as usize == keys::SLOW
                        && let Some(name) = keys::modifier_name(event.physical_key)
                    {
                        m.finish_edit(&ui, Ok(Some(name.into())));
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Middle,
                    ..
                } if index as usize == keys::PIN => {
                    m.finish_edit(&ui, Ok(Some(SHORTCUTS[keys::PIN].to_owned())));
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
                | WindowEvent::Focused(false)
                | WindowEvent::CloseRequested => {
                    m.cancel_edit(&ui);
                    return EventResult::Propagate;
                }
                _ => return EventResult::Propagate,
            };
            EventResult::PreventDefault
        });
    }
}

// Windows 截走已注册热键的按下事件，仅在设置框仍等待输入时补收松开事件。
#[cfg(target_os = "windows")]
pub fn editor_key(key: PhysicalKey) {
    let Some(m) = EDITOR.with(|editor| editor.borrow().upgrade()) else {
        return;
    };
    let Some(ui) = m.window.borrow().upgrade() else {
        return;
    };
    let dialog = m.recording.borrow().upgrade();
    let window = dialog.as_ref().map_or(ui.window(), ComponentHandle::window);
    if ui.get_editing() >= 0 && window.with_winit_window(|w| w.has_focus()) == Some(true) {
        m.edit_key(&ui, key);
    }
}

#[cfg(test)]
#[path = "settings/tests/settings.rs"]
mod tests;
