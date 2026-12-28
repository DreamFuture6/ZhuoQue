use crate::platform::pin as pin_native;
use crate::utils::{focus_window, image_for_ui, notify, notify_error};
use crate::{PinnedImage, Result};

use serde::{Deserialize, Serialize};
use slint::winit_030::{CustomApplicationHandler, EventResult, WinitWindowAccessor, winit};
use slint::{
    ComponentHandle, Image, PhysicalPosition, PhysicalSize, Timer, TimerMode, WindowPosition,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use winit::{
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{Key, ModifiersState, NamedKey},
    window::WindowId,
};
use xcap::image::{ImageFormat, RgbaImage};

mod history;

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    id: String,
    width: u32,
    height: u32,
    zoom: Cell<i32>,
    opacity: Cell<i32>,
}

impl Record {
    fn clamp_zoom(&self, zoom: i32) -> i32 {
        let minimum = 10.max(3000u32.div_ceil(self.width.min(self.height)) as i32);
        zoom.clamp(minimum, 200)
    }

    fn size(&self) -> PhysicalSize {
        let pixels = |n: u32| ((n as u64 * self.zoom.get() as u64 + 50) / 100) as u32;

        PhysicalSize::new(pixels(self.width).max(1), pixels(self.height).max(1))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index<Closed = Vec<Record>, Active = Vec<Record>> {
    closed: Closed, // 末尾为栈顶
    active: Active, // 按打开顺序保存
}

type PinWindows = Rc<RefCell<HashMap<WindowId, Weak<Pin>>>>;

struct RenderHandler(PinWindows);

impl CustomApplicationHandler for RenderHandler {
    #[cfg(any(windows, target_os = "linux"))]
    fn device_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> EventResult {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event {
            crate::settings::kvm::motion(delta);
        }
        #[cfg(windows)]
        if let winit::event::DeviceEvent::Key(key) = event
            && key.state == ElementState::Released
        {
            crate::settings::editor_key(key.physical_key);
        }
        EventResult::Propagate
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        id: WindowId,
        _: Option<&winit::window::Window>,
        window: Option<&slint::Window>,
        event: &WindowEvent,
    ) -> EventResult {
        let (WindowEvent::RedrawRequested | WindowEvent::ScaleFactorChanged { .. }, Some(window)) =
            (event, window)
        else {
            return EventResult::Propagate;
        };

        let drawn_size = window.size();

        // 先由 Slint 更新缩放比例或提交画面。此调用不会递归进入当前处理器。
        if let Err(_e) = window.dispatch_winit_window_event(event_loop, event) {
            debug_log!("窗口事件处理失败：{_e}");
            return EventResult::PreventDefault;
        }

        // 首个窗口事件可能刚在 init_native 中登记了贴图句柄。
        let Some(pin) = self.0.borrow().get(&id).and_then(Weak::upgrade) else {
            return EventResult::PreventDefault;
        };
        if let WindowEvent::ScaleFactorChanged {
            inner_size_writer, ..
        } = event
        {
            let size = pin.record.size();
            let _ = inner_size_writer
                .clone()
                .request_inner_size(winit::dpi::PhysicalSize::new(size.width, size.height));
            sync_pin_size(window);
        } else if let Some(target) = pin.target.get()
            && (window.size() == target || pin.anchor.get().is_none())
        {
            if drawn_size == window.size() {
                pin.target.set(None);
                pin.anchor.set(None);
            } else {
                // 如果绘制内部修正了尺寸，再绘制一帧确认
                window.request_redraw();
            }
        }

        // 已转发给 Slint，避免再次处理同一事件。
        EventResult::PreventDefault
    }
}

// 固定物理尺寸跨屏时系统可能不发 Resized。按当前绘图缓冲区重算逻辑尺寸，
// 即使原生窗口仍在处理缩放请求，也不能用新 DPI 绘制旧布局。
fn sync_pin_size(window: &slint::Window) {
    let size = window.size().to_logical(window.scale_factor());
    if let Err(_e) =
        window.dispatch_event_with_result(slint::platform::WindowEvent::Resized { size })
    {
        debug_log!("贴图布局更新失败：{_e}");
    }
    window.request_redraw();
}

#[derive(Default)]
pub struct Manager {
    dir: PathBuf,
    history_limit: Cell<usize>,
    history: RefCell<slint::Weak<crate::PinHistory>>,
    closed: RefCell<Vec<Record>>,
    active: RefCell<Vec<Rc<Pin>>>,
    windows: PinWindows,
    save_timer: Timer,
}

pub struct Pin {
    ui: PinnedImage,
    record: Record,
    target: Cell<Option<PhysicalSize>>,
    anchor: Cell<Option<PhysicalPosition>>,
    native_id: Cell<Option<WindowId>>,
    windows: PinWindows,
    modifiers: Cell<ModifiersState>,
    drag_offset: Cell<Option<(f64, f64)>>,
    remember: Cell<bool>,
    hint_timer: Timer,
    bubble: RefCell<Option<Rc<crate::PinHint>>>,
}

fn cursor() -> Result<(f64, f64, bool)> {
    Ok(match pin_native::cursor_position()? {
        WindowPosition::Physical(p) => (p.x as f64, p.y as f64, false),
        WindowPosition::Logical(p) => (p.x as f64, p.y as f64, true),
    })
}

fn pin_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("pin-{id}.png"))
}

fn load_image(dir: &Path, id: &str) -> Result<RgbaImage> {
    Ok(xcap::image::open(pin_path(dir, id))?.into_rgba8())
}

impl Manager {
    pub fn new() -> Result<Rc<Self>> {
        let dir = std::env::current_exe()?
            .parent()
            .ok_or("无法确定程序目录")?
            .join("cache");

        Self::load(dir)
    }

    fn load(dir: PathBuf) -> Result<Rc<Self>> {
        fs::create_dir_all(&dir)?;
        let file = dir.join("pins.json");

        let mut index: Index = if file.exists() {
            serde_json::from_slice(&fs::read(file)?)?
        } else {
            Index::default()
        };

        // 上次退出时仍打开的贴图进入恢复栈
        // 启动时只读取元数据，不解码全部图片
        index.closed.append(&mut index.active);

        let mut seen = HashSet::new();
        index.closed.retain(|r| {
            !r.id.is_empty()
                && r.id.bytes().all(|c| c.is_ascii_digit() || c == b'-')
                && r.width.min(r.height) >= 15
                && pin_path(&dir, &r.id).is_file()
                && seen.insert(r.id.clone())
        });

        for r in &index.closed {
            r.zoom.set(r.clamp_zoom(r.zoom.get()));
            r.opacity.set(r.opacity.get().clamp(10, 100));
        }

        Ok(Rc::new(Self {
            dir,
            history_limit: Cell::new(usize::MAX),
            closed: RefCell::new(index.closed),
            ..Default::default()
        }))
    }

    // 必须在创建任何 Slint 窗口前调用
    pub fn install_backend(&self) -> Result<()> {
        crate::platform::backend()
            .with_winit_custom_application_handler(RenderHandler(self.windows.clone()))
            .select()?;

        Ok(())
    }

    pub fn set_history_limit(&self, limit: usize) -> Result<()> {
        let previous = self.history_limit.replace(limit);
        if previous == limit {
            return Ok(());
        }
        self.save()
            .inspect_err(|_| self.history_limit.set(previous))
    }

    fn save(&self) -> Result<()> {
        self.save_timer.stop();
        let mut closed = self.closed.borrow_mut();
        let excess = closed.len().saturating_sub(self.history_limit.get());
        // 写入时借用记录，只在关闭贴图、移入历史时复制。
        let active = self.active.borrow();
        let records = active.iter().filter_map(|p| p.remembered()).collect();
        self.write_index(&closed[excess..], records)?;
        // 索引写入成功后再移除最早关闭的贴图，保留原有保存失败时的回滚逻辑。
        for record in closed.drain(..excess) {
            if let Err(_e) = fs::remove_file(pin_path(&self.dir, &record.id)) {
                debug_log!("删除过期贴图失败：{_e}");
            }
        }
        drop(closed);
        self.refresh_history();
        Ok(())
    }

    pub(crate) fn index_path(&self) -> PathBuf {
        self.dir.join("pins.json")
    }

    fn write_index(&self, closed: &[Record], active: Vec<&Record>) -> Result<()> {
        let mut out = std::io::BufWriter::new(tempfile::NamedTempFile::new_in(&self.dir)?);
        serde_json::to_writer(&mut out, &Index { closed, active })?;
        let temp = out.into_inner()?;
        temp.as_file().sync_all()?;
        crate::storage::persist(temp, &self.index_path())
    }

    fn save_later(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);

        // 连续滚轮只合并保存小型状态文件，不反复写 PNG
        self.save_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(200),
            move || {
                if let Some(m) = weak.upgrade()
                    && let Err(_e) = m.save()
                {
                    debug_log!("保存贴图状态失败：{_e}");
                }
            },
        );
    }

    // 先准备缓存和隐藏窗口，成功后由 capture 调用 show_new
    pub fn prepare(self: &Rc<Self>, image: RgbaImage) -> Result<Rc<Pin>> {
        if image.width().min(image.height()) < 15 {
            return Err("贴图宽高均需至少 15 像素".into());
        }

        let id = format!(
            "{}-{}",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
            std::process::id(),
        );

        let record = Record {
            id,
            width: image.width(),
            height: image.height(),
            zoom: Cell::new(100),
            opacity: Cell::new(100),
        };
        let path = pin_path(&self.dir, &record.id);
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;

        image.write_to(&mut temp, ImageFormat::Png)?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;

        Pin::new(self, record, image).inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
    }

    pub fn show_new(&self, pin: Rc<Pin>, position: WindowPosition) -> Result<()> {
        self.show(&pin, position, None).inspect_err(|_| {
            let _ = fs::remove_file(pin_path(&self.dir, &pin.record.id));
        })
    }

    pub fn reopen(self: &Rc<Self>) -> Result<()> {
        let Some(index) = self.closed.borrow().len().checked_sub(1) else {
            notify("恢复贴图", "没有可恢复的截图");
            return Ok(());
        };
        self.restore(index)
    }

    fn restore(self: &Rc<Self>, index: usize) -> Result<()> {
        let mut record = self.closed.borrow()[index].clone();
        let image = load_image(&self.dir, &record.id)?;

        if image.width().min(image.height()) < 15 {
            return Err("缓存图片尺寸无效".into());
        }

        (record.width, record.height) = image.dimensions();
        let position = pin_native::cursor_position()?;
        let pin = Pin::new(self, record, image)?;
        self.show(&pin, position, Some(index))
    }

    fn show(
        &self,
        pin: &Rc<Pin>,
        position: WindowPosition,
        restoring: Option<usize>,
    ) -> Result<()> {
        pin.show(position).inspect_err(|_| pin.dispose())?;
        // 恢复贴图时，窗口显示成功后才移出历史。
        let old = restoring.map(|i| (i, self.closed.borrow_mut().remove(i)));
        self.active.borrow_mut().push(pin.clone());

        self.save().inspect_err(|_| {
            self.active.borrow_mut().pop();
            if let Some((i, record)) = old {
                self.closed.borrow_mut().insert(i, record);
            }
            pin.dispose();
        })
    }

    fn close(&self, pin: &Rc<Pin>, destroy: bool) -> Result<()> {
        let index = self.active.borrow().iter().position(|p| Rc::ptr_eq(p, pin));
        let Some(i) = index else { return Ok(()) };
        self.close_range(i..i + 1, destroy)
    }

    pub fn close_all(&self) -> Result<()> {
        let count = self.active.borrow().len();
        self.close_range(0..count, false)
    }

    fn close_range(&self, range: std::ops::Range<usize>, destroy: bool) -> Result<()> {
        let start = range.start;
        let pins: Vec<_> = self.active.borrow_mut().drain(range).collect();
        let old_len = self.closed.borrow().len();
        if !destroy {
            // 按打开顺序入栈，最后打开的最先恢复。
            self.closed
                .borrow_mut()
                .extend(pins.iter().filter_map(|p| p.remembered()).cloned());
        }

        if let Err(e) = self.save() {
            self.closed.borrow_mut().truncate(old_len);
            self.active.borrow_mut().splice(start..start, pins);
            return Err(e);
        }

        for pin in pins {
            pin.dispose();
            if destroy && pin.remember.get() {
                fs::remove_file(pin_path(&self.dir, &pin.record.id))?;
            }
        }
        Ok(())
    }

    pub fn confirm_clear(self: &Rc<Self>, parent: Option<&crate::Settings>) {
        let pins = self.clone();
        crate::settings::prompt(
            parent,
            "清理截图记录",
            "清除已关闭的贴图记录？保留桌面贴图。",
            "清理记录",
            true,
            move || match pins.clear_history() {
                Ok(()) => notify("清理记录", "已清理所有已关闭的贴图记录"),
                Err(e) => notify("清理记录失败", &e.to_string()),
            },
        );
    }

    fn clear_history(&self) -> Result<()> {
        let closed = self.closed.take();
        if let Err(e) = self.save() {
            self.closed.replace(closed);
            return Err(e);
        }
        for record in closed {
            fs::remove_file(pin_path(&self.dir, &record.id))?;
        }

        Ok(())
    }

    pub fn bind_callbacks(self: &Rc<Self>, app: &crate::AppTray) {
        let p = self.clone();
        app.on_close_all_request(move || {
            if p.active.borrow().is_empty() {
                notify("ZhuoQue", "当前没有可关闭的贴图");
            } else if let Err(_e) = p.close_all() {
                debug_log!("关闭全部贴图失败：{_e}");
            }
        });

        let p = self.clone();
        app.on_reopen_last_pin(move || {
            if let Err(_e) = p.reopen() {
                debug_log!("恢复贴图失败：{_e}");
            }
        });

        let p = self.clone();
        app.on_show_history(move || notify_error("打开历史贴图失败", p.show_history()));
        let p = self.clone();
        app.on_clear_history_request(move || p.confirm_clear(None));
    }
}

impl Pin {
    fn remembered(&self) -> Option<&Record> {
        self.remember.get().then_some(&self.record)
    }

    fn new(manager: &Rc<Manager>, record: Record, image: RgbaImage) -> Result<Rc<Self>> {
        record.zoom.set(record.clamp_zoom(record.zoom.get()));
        let ui = crate::settings::themed(PinnedImage::new()?);
        ui.set_picture(image_for_ui(&image));

        let pin = Rc::new(Self {
            ui,
            record,
            target: Cell::new(None),
            anchor: Cell::new(None),
            native_id: Cell::new(None),
            windows: manager.windows.clone(),
            modifiers: Cell::new(ModifiersState::empty()),
            drag_offset: Cell::new(None),
            remember: Cell::new(true),
            hint_timer: Timer::default(),
            bubble: RefCell::default(),
        });

        let weak = Rc::downgrade(&pin);
        let owner = Rc::downgrade(manager);

        pin.ui.window().on_winit_window_event(move |window, event| {
            let (Some(pin), Some(manager)) = (weak.upgrade(), owner.upgrade()) else {
                return EventResult::Propagate;
            };

            if let Err(_e) = pin.init_native() {
                debug_log!("初始化贴图窗口失败：{_e}");
            }

            match event {
                WindowEvent::ModifiersChanged(m) => {
                    pin.modifiers.set(m.state());
                }

                WindowEvent::Focused(focused) => {
                    pin.ui.set_focused(*focused);
                    if !focused {
                        pin.modifiers.set(ModifiersState::empty());
                        pin.drag_offset.set(None);
                    }
                }

                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } if event.logical_key == Key::Named(NamedKey::Escape) => {
                    let focused = window.with_winit_window(|w| w.has_focus()).unwrap_or(false);
                    if focused
                        && !*is_synthetic
                        && !event.repeat
                        && event.state == ElementState::Pressed
                        && let Err(_e) = manager.close(&pin, false)
                    {
                        debug_log!("关闭贴图失败：{_e}");
                    }
                    return EventResult::PreventDefault;
                }

                WindowEvent::MouseWheel { delta, .. } => {
                    let (x, y) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (*x as f64, *y as f64),
                        MouseScrollDelta::PixelDelta(p) => (p.x, p.y),
                    };
                    let value = if y == 0. && pin.modifiers.get().shift_key() {
                        x
                    } else {
                        y
                    };
                    if value != 0.
                        && let Err(_e) = pin.adjust(&manager, if value > 0. { 1 } else { -1 })
                    {
                        debug_log!("调整贴图失败：{_e}");
                    }
                    return EventResult::PreventDefault;
                }

                WindowEvent::MouseInput {
                    state,
                    button: MouseButton::Left,
                    ..
                } => {
                    if state.is_pressed() {
                        // 首帧或缩放后立即拖动时，不再使用旧锚点。
                        pin.anchor.set(None);
                        if let Err(_e) = pin.start_drag() {
                            debug_log!("拖动贴图失败：{_e}");
                        }
                    } else {
                        pin.drag_offset.set(None);
                    }
                    return EventResult::PreventDefault;
                }

                WindowEvent::CursorMoved { .. } => {
                    let Some(offset) = pin.drag_offset.get() else {
                        return EventResult::Propagate;
                    };
                    if let Err(_e) = pin.move_drag(offset) {
                        debug_log!("拖动贴图失败：{_e}");
                    }
                    return EventResult::PreventDefault;
                }

                WindowEvent::Resized(_) => {
                    if let Some(anchor) = pin.anchor.get() {
                        window.set_position(anchor);
                    }

                    window.request_redraw();
                }

                _ => {}
            }

            EventResult::Propagate
        });

        let weak = Rc::downgrade(&pin);
        let owner = Rc::downgrade(manager);

        pin.ui.on_menu_action(move |action| {
            let (Some(pin), Some(manager)) = (weak.upgrade(), owner.upgrade()) else {
                return;
            };
            // Slint 在菜单回调期间仍借用菜单，等回调返回后再隐藏窗口。
            Timer::single_shot(Duration::ZERO, move || {
                notify_error("贴图操作失败", pin.menu_action(&manager, action));
            });
        });

        let weak = Rc::downgrade(&pin);
        let owner = Rc::downgrade(manager);
        pin.ui.window().on_close_requested(move || {
            if let (Some(pin), Some(manager)) = (weak.upgrade(), owner.upgrade())
                && let Err(_e) = manager.close(&pin, false)
            {
                debug_log!("关闭贴图失败：{_e}");
            }

            // 隐藏及释放由 manager.close() 完成
            slint::CloseRequestResponse::KeepWindowShown
        });

        Ok(pin)
    }

    fn menu_action(self: &Rc<Self>, manager: &Manager, action: i32) -> Result<()> {
        if action >= 2 {
            return manager.close(self, action == 2);
        }
        let image = self.ui.get_picture().to_rgba8().ok_or("无法读取贴图")?;
        let (w, h) = (image.width(), image.height());
        if action == 0 {
            arboard::Clipboard::new()?.set_image(arboard::ImageData {
                width: w as usize,
                height: h as usize,
                bytes: image.as_bytes().into(),
            })?;
        } else {
            let rgba =
                RgbaImage::from_raw(w, h, image.as_bytes().to_vec()).ok_or("无法读取贴图")?;
            crate::utils::save_image_dialog(&rgba)?;
        }
        Ok(())
    }

    fn init_native(self: &Rc<Self>) -> Result<()> {
        self.ui
            .window()
            .with_winit_window(|w| -> Result<()> {
                if self.native_id.get() != Some(w.id()) {
                    #[cfg(not(windows))]
                    pin_native::prepare(w)?;
                    #[cfg(windows)]
                    pin_native::protect(w, self.record.size());

                    pin_native::set_opacity(w, self.record.opacity.get())?;

                    self.native_id.set(Some(w.id()));

                    self.windows
                        .borrow_mut()
                        .insert(w.id(), Rc::downgrade(self));
                }

                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    fn show(self: &Rc<Self>, position: WindowPosition) -> Result<()> {
        let size = self.record.size();

        self.target.set(Some(size));

        self.ui.window().set_size(size);
        self.ui.window().set_position(position);

        #[cfg(windows)]
        {
            // 新建贴图时原生窗口尚未就绪，等句柄可用后再显示。
            let weak = Rc::downgrade(self);
            let ui = self.ui.clone_strong();
            slint::spawn_local(async move {
                if let Ok(w) = ui.window().winit_window().await {
                    crate::platform::prepare_tool_window(&w);
                } else {
                    notify("显示贴图失败", "无法创建原生窗口");
                    return;
                }
                if let Some(pin) = weak.upgrade() {
                    notify_error("显示贴图失败", pin.present());
                }
            })?;
            Ok(())
        }
        #[cfg(not(windows))]
        self.present()
    }

    fn present(self: &Rc<Self>) -> Result<()> {
        self.ui.show()?;
        // Windows 在无边框样式生效前会把小贴图撑到系统窗口的最小尺寸。
        #[cfg(windows)]
        if let Some(size) = self.target.get() {
            self.ui.window().set_size(size);
        }
        self.ui.set_focused(true);
        self.init_native()?;

        // show() 可能更新原生窗口样式，因此显示后再应用一次透明度
        self.ui
            .window()
            .with_winit_window(|w| pin_native::set_opacity(w, self.record.opacity.get()))
            .transpose()?;

        self.ui.window().request_redraw();

        Ok(())
    }

    fn hide_hint(&self) {
        self.ui.set_hint("".into());
        if let Some(bubble) = self.bubble.take() {
            let _ = bubble.hide();
        }
    }

    fn hint(self: &Rc<Self>, text: String) {
        let window = self.ui.window();
        let scale = window.scale_factor() * self.ui.global::<crate::Theme>().get_unit();
        let size = self.record.size().to_logical(scale);
        if size.width >= 108. && size.height >= 34. {
            self.hide_hint();
            self.ui.set_hint(text.into());
        } else {
            self.ui.set_hint("".into());
            let mut slot = self.bubble.borrow_mut();
            if slot.is_none() {
                let Ok(bubble) = crate::PinHint::new().map(crate::settings::themed) else {
                    return;
                };
                let bubble = Rc::new(bubble);
                *slot = Some(bubble.clone());
                let _ = slint::spawn_local(async move {
                    if let Ok(w) = bubble.window().winit_window().await
                        && Rc::strong_count(&bubble) > 1
                    {
                        #[cfg(windows)]
                        crate::platform::prepare_tool_window(&w);
                        let _ = w.set_cursor_hittest(false);
                        // 穿透会启用分层窗口，Windows 需要显式设置透明度才能显示。
                        #[cfg(windows)]
                        let _ = pin_native::set_opacity(&w, 100);
                        let _ = crate::platform::show_tool(&*bubble);
                    }
                });
            }
            let bubble = slot.as_ref().unwrap();
            bubble.set_text(text.into());
            let mut pos = window.position();
            let offset = (30. * scale) as i32;
            window.with_winit_window(|w| {
                if let Some(m) = w.current_monitor() {
                    let origin = m.position();
                    pos.x = pos.x.clamp(
                        origin.x,
                        (origin.x + m.size().width as i32 - (108. * scale) as i32).max(origin.x),
                    );
                    pos.y = if pos.y >= origin.y + offset {
                        pos.y - offset
                    } else {
                        (pos.y + (size.height * scale) as i32 + 2)
                            .min(origin.y + m.size().height as i32 - offset)
                    };
                }
            });
            bubble.window().set_position(pos);
        }
        let weak = Rc::downgrade(self);
        self.hint_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(700),
            move || {
                if let Some(pin) = weak.upgrade() {
                    pin.hide_hint();
                }
            },
        );
    }

    fn start_drag(&self) -> Result<()> {
        let (x, y, logical) = cursor()?;

        let window = self.ui.window();
        let p = window.position();

        let origin = if logical {
            let p = p.to_logical(window.scale_factor());
            (p.x as f64, p.y as f64)
        } else {
            (p.x as f64, p.y as f64)
        };

        // 只记录相对光标的偏移量，保留当前平台的坐标单位。
        self.drag_offset.set(Some((origin.0 - x, origin.1 - y)));

        focus_window(window);

        Ok(())
    }

    fn move_drag(&self, (dx, dy): (f64, f64)) -> Result<()> {
        let (x, y, logical) = cursor()?;
        let (x, y) = (x + dx, y + dy);
        let position: WindowPosition = if logical {
            slint::LogicalPosition::new(x as f32, y as f32).into()
        } else {
            PhysicalPosition::new(x.round() as i32, y.round() as i32).into()
        };

        let window = self.ui.window();

        // 不把位置限制在屏幕范围内
        if position.to_physical(window.scale_factor()) != window.position() {
            window.set_position(position);
        }

        Ok(())
    }

    fn adjust(self: &Rc<Self>, manager: &Rc<Manager>, direction: i32) -> Result<()> {
        // 绘制或拖动期间不响应调整
        if self.target.get().is_some() || self.drag_offset.get().is_some() {
            return Ok(());
        }

        let mods = self.modifiers.get();
        let step = direction * if mods.shift_key() { 1 } else { 5 };

        let (label, old, next) = if mods.control_key() {
            let value = self.record.opacity.get();
            ("透明度", value, (value + step).clamp(10, 100))
        } else {
            let value = self.record.zoom.get();
            ("缩放", value, self.record.clamp_zoom(value + step))
        };
        let hint = format!("{label}：{next}%");
        if old == next {
            self.hint(hint);
            return Ok(());
        }

        let window = self.ui.window();
        if mods.control_key() {
            // 原生窗口设置成功后再更新记录。
            window
                .with_winit_window(|w| pin_native::set_opacity(w, next))
                .ok_or("贴图原生窗口尚未就绪")??;
            self.record.opacity.set(next);
            self.hint(hint);
        } else {
            self.record.zoom.set(next);
            let size = self.record.size();
            self.target.set(Some(size));
            self.hint(hint);
            // 百分比变化仍需保存，仅在实际尺寸变化时移动窗口。
            if window.size() != size {
                let anchor = window.position();
                self.anchor.set(Some(anchor));
                #[cfg(windows)]
                window.with_winit_window(|w| pin_native::protect(w, size));
                window.set_size(size);
                window.set_position(anchor);
            }
            window.request_redraw();
        }
        manager.save_later();
        Ok(())
    }

    fn dispose(&self) {
        self.hint_timer.stop();
        self.hide_hint();

        if let Some(id) = self.native_id.take() {
            self.windows.borrow_mut().remove(&id);
        }

        let _ = self.ui.hide();

        // 清空图像，并在活动列表移除后释放整个窗口
        self.ui.set_picture(Image::default());
    }
}

#[cfg(test)]
#[path = "pin/tests/pin.rs"]
mod tests;
