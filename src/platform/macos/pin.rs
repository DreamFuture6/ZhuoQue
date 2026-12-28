use crate::Result;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::Window;

pub fn cursor_position() -> Result<slint::WindowPosition> {
    use std::ffi::c_void;

    #[repr(C)]
    struct Point {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const c_void) -> *const c_void;
        fn CGEventGetLocation(event: *const c_void) -> Point;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
    }

    // Quartz 返回逻辑坐标，不能直接当成 Retina 物理像素
    let point = unsafe {
        let event = CGEventCreate(std::ptr::null());

        if event.is_null() {
            return Err("无法读取 macOS 鼠标位置".into());
        }

        let point = CGEventGetLocation(event);
        CFRelease(event);

        point
    };

    Ok(slint::LogicalPosition::new(point.x as f32, point.y as f32).into())
}

pub fn prepare(window: &Window) -> Result<()> {
    let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
        return Err("贴图没有 AppKit 窗口句柄".into());
    };

    // 从 Slint 主线程调用，原生窗口在调用期间保持存活
    let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

    let ns_window = view.window().ok_or("贴图尚未关联 NSWindow")?;

    ns_window.setHasShadow(false);

    Ok(())
}

pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
    let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
        return Err("贴图没有 AppKit 窗口句柄".into());
    };

    let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

    let ns_window = view.window().ok_or("贴图尚未关联 NSWindow")?;

    ns_window.setAlphaValue(percent.clamp(10, 100) as f64 / 100.0);

    Ok(())
}
