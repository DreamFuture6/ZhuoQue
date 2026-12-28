use crate::Result;
use slint::winit_030::WinitWindowAccessor;
use xcap::{Monitor, image::RgbaImage};

// 录屏和长截图的遮罩、工具栏、菜单都必须与选区使用相同的屏幕坐标。
pub(crate) fn show_window(ui: &impl slint::ComponentHandle, through: bool) -> Result<()> {
    let window = ui.window();
    #[cfg(target_os = "linux")]
    window.with_winit_window(|w| {
        if through {
            // 避免窗口管理器把整屏遮罩缩到工作区，导致选框偏移一个系统面板的高度。
            super::set_window_type(w, "_NET_WM_WINDOW_TYPE_DOCK");
        } else {
            super::display::prepare_position(w, None);
        }
    });
    super::show_tool(ui)?;
    window
        .with_winit_window(|w| -> Result<()> {
            w.set_cursor_hittest(!through)?;

            #[cfg(target_os = "windows")]
            crate::platform::prepare_tool_window(w);

            #[cfg(target_os = "macos")]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};

                if let RawWindowHandle::AppKit(h) = w.window_handle()?.as_raw() {
                    let view = unsafe { h.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

                    view.window()
                        .ok_or("长截图尚未关联 NSWindow")?
                        .setHasShadow(false);
                }
            }

            Ok(())
        })
        .ok_or("长截图原生窗口尚未就绪")?
}

// 显示器只在采集线程内获取和使用。
pub(crate) struct Source {
    #[cfg(windows)]
    hdr: Option<crate::platform::record::hdr::HdrCapture>,
    monitor: Monitor,
    screen: (u32, u32),
    crop: [u32; 4],
}

impl Source {
    pub(crate) fn new(id: u32, screen: (u32, u32), crop: [u32; 4]) -> Result<Self> {
        let monitor = Monitor::all()?
            .into_iter()
            .find(|m| m.id().ok() == Some(id))
            .ok_or("找不到原截图显示器")?;

        Ok(Self {
            #[cfg(windows)]
            hdr: crate::platform::record::hdr::HdrCapture::open(
                (monitor.x()?, monitor.y()?),
                screen,
                crop,
            ),
            monitor,
            screen,
            crop,
        })
    }

    pub(crate) fn capture(&self) -> Result<RgbaImage> {
        let [left, top, right, bottom] = self.crop;
        let (width, height) = (right - left, bottom - top);

        // Windows 直接读取选区。
        #[cfg(target_os = "windows")]
        let frame = {
            if let Some(source) = &self.hdr {
                return source.capture();
            }
            if (self.monitor.width()?, self.monitor.height()?) != self.screen {
                return Err("显示器尺寸已改变".into());
            }

            self.monitor.capture_region(left, top, width, height)?
        };

        // 其他平台先采集整屏再按物理像素裁剪，避免 Retina 和显示缩放影响坐标。
        #[cfg(not(target_os = "windows"))]
        let frame = {
            let image = self.monitor.capture_image()?;
            if image.dimensions() != self.screen {
                return Err("显示器尺寸已改变".into());
            }

            crate::utils::crop_image(&image, self.crop)
        };

        if frame.dimensions() != (width, height) {
            return Err("长截图选区尺寸已改变".into());
        }

        Ok(frame)
    }
}
