use crate::Capture;
use slint::winit_030::{WinitWindowAccessor, winit::window::Window};
use slint::{Image, ModelRc, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer, VecModel};
use xcap::image::{RgbaImage, imageops};

mod export;
pub(crate) use export::save_image_dialog;

pub(crate) fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

// 将 RGBA 图像转换为 Slint 图像
pub(crate) fn image_for_ui(image: &RgbaImage) -> Image {
    Image::from_rgba8(pixels_for_ui(image))
}

pub(crate) fn pixels_for_ui(image: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height())
}

// 截图、标注、长截图和录屏共用相同的选区取整规则。
pub(crate) fn capture_bounds(capture: &Capture, (width, height): (u32, u32)) -> [u32; 4] {
    let edge = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32).round() as u32;
    [
        edge(capture.get_crop_left(), width),
        edge(capture.get_crop_top(), height),
        edge(capture.get_crop_right(), width),
        edge(capture.get_crop_bottom(), height),
    ]
}

pub(crate) fn crop_image(image: &RgbaImage, [left, top, right, bottom]: [u32; 4]) -> RgbaImage {
    imageops::crop_imm(image, left, top, right - left, bottom - top).to_image()
}

// 获取系统本地时间
pub(crate) fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

// 将显示器内的逻辑坐标转换为桌面物理坐标。
pub(crate) fn screen_position(
    origin: PhysicalPosition,
    scale: f32,
    x: f32,
    y: f32,
) -> PhysicalPosition {
    PhysicalPosition::new(
        origin.x + (x * scale).round() as i32,
        origin.y + (y * scale).round() as i32,
    )
}

pub(crate) fn focus_window(window: &slint::Window) {
    window.with_winit_window(|w| w.focus_window());
}

pub(crate) fn cursor_position(window: &slint::Window) -> PhysicalPosition {
    match crate::platform::pin::cursor_position() {
        Ok(slint::WindowPosition::Physical(p)) => p,
        Ok(slint::WindowPosition::Logical(p)) => p.to_physical(window.scale_factor()),
        Err(_) => window.position(),
    }
}

fn monitor_at(
    w: &Window,
    pos: PhysicalPosition,
) -> Option<slint::winit_030::winit::monitor::MonitorHandle> {
    w.available_monitors()
        .find(|m| {
            let (p, s) = (m.position(), m.size());
            (p.x..p.x + s.width as i32).contains(&pos.x)
                && (p.y..p.y + s.height as i32).contains(&pos.y)
        })
        .or_else(|| w.current_monitor())
}

// 桌面物理坐标下的可用区域和所在屏幕的缩放比例。
pub(crate) fn work_area(w: &Window, pos: PhysicalPosition) -> Option<(i32, i32, i32, i32, f32)> {
    let m = monitor_at(w, pos)?;
    let scale = m.scale_factor() as f32;
    #[cfg(windows)]
    if let Some(info) = crate::platform::display::monitor_at(pos.x, pos.y) {
        let r = info.rcWork;
        return Some((r.left, r.top, r.right - r.left, r.bottom - r.top, scale));
    }
    let (p, s) = (m.position(), m.size());
    Some((p.x, p.y, s.width as i32, s.height as i32, scale))
}

// 浮窗在工作区边缘展开时，保留完整的操作区域。
pub(crate) fn fit_position(
    mut pos: PhysicalPosition,
    size: slint::PhysicalSize,
    (x, y, width, height, _): (i32, i32, i32, i32, f32),
) -> PhysicalPosition {
    pos.x = pos.x.clamp(x, x + (width - size.width as i32).max(0));
    pos.y = pos.y.clamp(y, y + (height - size.height as i32).max(0));
    pos
}

// 按鼠标所在屏幕的工作区和缩放比例居中。
pub(crate) fn center_window(window: &slint::Window, native: &Window) {
    if let Some((x, y, width, height, scale)) = work_area(native, cursor_position(window)) {
        let size = native
            .outer_size()
            .to_logical::<f64>(native.scale_factor())
            .to_physical::<i32>(scale.into());
        window.set_position(PhysicalPosition::new(
            x + (width - size.width).max(0) / 2,
            y + (height - size.height).max(0) / 2,
        ));
    }
}

pub(crate) fn center_dialog(
    window: &slint::Window,
    native: &Window,
    parent: Option<&slint::Window>,
) {
    // 父窗口的位置和尺寸都包含原生边框。后台弹窗按整块屏幕居中。
    let target = parent
        .and_then(|p| {
            let origin = p.position();
            p.with_winit_window(|w| (origin, w.outer_size(), w.scale_factor()))
        })
        .or_else(|| {
            let m = monitor_at(native, cursor_position(window))?;
            let p = m.position();
            Some((PhysicalPosition::new(p.x, p.y), m.size(), m.scale_factor()))
        });
    let Some((origin, size, scale)) = target else {
        return;
    };
    let child = native
        .outer_size()
        .to_logical::<f64>(native.scale_factor())
        .to_physical::<u32>(scale);
    let mut pos = PhysicalPosition::new(
        origin.x + (size.width as i32 - child.width as i32) / 2,
        origin.y + (size.height as i32 - child.height as i32) / 2,
    );
    if parent.is_some() {
        let center = PhysicalPosition::new(
            origin.x + size.width as i32 / 2,
            origin.y + size.height as i32 / 2,
        );
        if let Some(area) = work_area(native, center) {
            pos = fit_position(
                pos,
                slint::PhysicalSize::new(child.width, child.height),
                area,
            );
        }
    }
    window.set_position(pos);
}

pub(crate) fn notify_error(title: &str, result: std::result::Result<(), impl std::fmt::Display>) {
    if let Err(e) = result {
        notify(title, &e.to_string());
    }
}

pub(crate) fn notify(title: &str, body: &str) {
    if let Err(_e) = crate::platform::notify(title, body) {
        debug_log!("系统通知发送失败：{_e}");
    }
}
