//! 按目标系统编译一套桌面接口，调用方只依赖 crate::platform。
//! Linux 使用 X11，和 macOS 共用 unix.rs 中的自启动文件管理、通知与对话框。
//! 截图选区、贴图缩放、录制流程和 KVM 布局规则归各自功能模块。
//! 需要访问功能私有状态的鼠标、拖拽区和输入助手通过 #[path] 在原模块内编译，
//! 这样无需向整个平台层公开配置、拖拽内容或管理器内部状态。
#[cfg(any(windows, target_os = "linux"))]
use slint::winit_030::winit;

#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_os = "linux", path = "linux/mod.rs")]
#[cfg_attr(target_os = "macos", path = "macos/mod.rs")]
mod os;
pub(crate) use os::*;

#[cfg(not(windows))]
mod unix;
#[cfg(not(windows))]
pub(crate) use unix::*;

#[cfg(any(windows, target_os = "linux"))]
mod media;
pub(crate) mod scroll;

pub(crate) fn backend() -> slint::BackendSelector {
    let selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into());

    #[cfg(any(windows, target_os = "linux"))]
    let selector = {
        let mut builder =
            winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
        #[cfg(windows)]
        winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut builder, true);
        #[cfg(target_os = "linux")]
        winit::platform::x11::EventLoopBuilderExtX11::with_x11(&mut builder);
        selector.with_winit_event_loop_builder(builder)
    };
    // winit 创建隐藏窗口时也会注册任务栏按钮，设置窗口及其弹窗在显示后单独启用。
    #[cfg(windows)]
    let selector = selector.with_winit_window_attributes_hook(|attrs| {
        use winit::platform::windows::WindowAttributesExtWindows;
        attrs.with_skip_taskbar(true)
    });
    selector
}

// X11 要在窗口映射后发送置顶请求。下拉菜单等窗口每次重新显示时也需要设置。
pub(crate) fn show_tool(ui: &impl slint::ComponentHandle) -> Result<(), slint::PlatformError> {
    ui.show()?;
    #[cfg(target_os = "linux")]
    {
        use slint::winit_030::WinitWindowAccessor;
        ui.window().with_winit_window(display::keep_above);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn offscreen_window()
-> crate::Result<std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>> {
    use slint::platform::{self, Platform, PlatformError, WindowAdapter, software_renderer::*};
    use std::rc::Rc;
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    platform::set_platform(Box::new(Offscreen(adapter.clone())))?;
    Ok(adapter)
}
