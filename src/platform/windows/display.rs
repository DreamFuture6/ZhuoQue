//! Windows 虚拟桌面与显示器工作区，均为物理像素。
use windows_sys::Win32::{
    Devices::Display::*, Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*,
};

type Bounds = (i32, i32, i32, i32); // 左、上、宽、高

pub(crate) fn desktop() -> Bounds {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub(crate) fn monitors() -> Vec<Bounds> {
    unsafe extern "system" fn add(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> i32 {
        unsafe {
            let r = *rect;
            (*(data as *mut Vec<Bounds>)).push((r.left, r.top, r.right - r.left, r.bottom - r.top));
        }
        1
    }
    let mut monitors = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(add),
            (&raw mut monitors) as LPARAM,
        );
    }
    monitors
}

pub(crate) fn monitor_info(handle: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(handle, &mut info) } != 0).then_some(info)
}

pub(crate) fn monitor_at(x: i32, y: i32) -> Option<MONITORINFO> {
    monitor_info(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
}

// 截图和亮度调节都按桌面原点定位同一条显示路径，显示器切换后重新查询。
pub(crate) struct DisplayTarget(DISPLAYCONFIG_PATH_TARGET_INFO);

impl DisplayTarget {
    pub fn at(origin: (i32, i32)) -> Option<Self> {
        unsafe {
            let (mut count, mut modes) = (0, 0);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut count, &mut modes) != 0 {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
            let mut info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut count,
                paths.as_mut_ptr(),
                &mut modes,
                info.as_mut_ptr(),
                std::ptr::null_mut(),
            ) != 0
            {
                return None;
            }
            let target = paths[..count as usize].iter().find_map(|path| {
                let mode = info.get(path.sourceInfo.Anonymous.modeInfoIdx as usize)?;
                let pos = mode.Anonymous.sourceMode.position;
                ((pos.x, pos.y) == origin).then_some(path.targetInfo)
            })?;
            Some(Self(target))
        }
    }

    fn header<T>(&self, kind: i32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: kind,
            size: size_of::<T>() as u32,
            adapterId: self.0.adapterId,
            id: self.0.id,
        }
    }

    pub fn internal(&self) -> bool {
        matches!(
            self.0.outputTechnology,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        )
    }

    pub fn hdr(&self) -> bool {
        // SDK 的 GET_ADVANCED_COLOR_INFO_2 在旧结构后附加 activeColorMode，2 表示 HDR。
        #[repr(C)]
        #[derive(Default)]
        struct ColorMode {
            info: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
            mode: u32,
        }
        let mut color = ColorMode::default();
        color.info.header = self.header::<ColorMode>(15);
        unsafe {
            if DisplayConfigGetDeviceInfo(&mut color.info.header) == 0 {
                return color.mode == 2;
            }
            color.info.header = self.header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            );
            DisplayConfigGetDeviceInfo(&mut color.info.header) == 0
                && color.info.Anonymous.value & 2 != 0
        }
    }

    pub fn white_level(&self) -> Option<u32> {
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: self.header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            ),
            ..Default::default()
        };
        (unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0
            && white.SDRWhiteLevel >= 1000)
            .then_some(white.SDRWhiteLevel)
    }

    pub fn set_white_level(&self, level: u32) -> bool {
        // Windows 未公开 SDR 白点写入包。-18 使用 1000 = 80 尼特，最后一项提交变更。
        #[repr(C)]
        struct SetWhite {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
            level: u32,
            commit: u32,
        }
        let request = SetWhite {
            header: self.header::<SetWhite>(-18),
            level,
            commit: 1,
        };
        unsafe { DisplayConfigSetDeviceInfo(&request.header) == 0 }
    }

    pub fn instance(&self) -> Option<String> {
        let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: self.header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            ),
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } != 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&name.monitorDevicePath);
        let (id, _) = path.strip_prefix(r"\\?\")?.split_once("#{")?;
        Some(id.replace('#', "\\"))
    }
}

#[test]
fn embedded_panels_use_backlight_instead_of_external_display_controls() {
    for (output, internal) in [
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, true),
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, true),
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, true),
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, true),
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL, false),
        (DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI, false),
    ] {
        let target = DisplayTarget(DISPLAYCONFIG_PATH_TARGET_INFO {
            outputTechnology: output,
            ..Default::default()
        });
        assert_eq!(target.internal(), internal);
    }
}
