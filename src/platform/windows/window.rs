use crate::Result;
use slint::winit_030::winit::window::Window;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

pub(crate) fn double_click_ms() -> u32 {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
}

pub(crate) fn invalidate(window: &Window) {
    if let Ok(hwnd) = win32_handle(window) {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd.0, std::ptr::null(), 0);
        }
    }
}

// 窗口属性让独立运行的输入助手也能识别需要放行的窗口。
pub(crate) const IGNORE_MOUSE: *const u16 = windows_sys::core::w!("ZhuoQue.IgnoreMouse");
pub(crate) const IGNORE_RESIZE: *const u16 = windows_sys::core::w!("ZhuoQue.IgnoreResize");

pub(crate) fn exclude_global_mouse(window: HWND) {
    mark_window(window, IGNORE_MOUSE);
}

pub(crate) fn mark_window(window: HWND, property: *const u16) {
    use windows_sys::Win32::{
        Foundation::*,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    };

    unsafe extern "system" fn cleanup(
        h: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        property: usize,
        _: usize,
    ) -> LRESULT {
        unsafe {
            if msg == WM_NCDESTROY {
                RemovePropW(h, property as *const u16);
            }
            DefSubclassProc(h, msg, wp, lp)
        }
    }
    unsafe {
        SetWindowSubclass(window.0, Some(cleanup), property as usize, 0);
        SetPropW(window.0, property, window.0);
    }
}

// 工具窗口不显示任务栏图标和系统阴影。
pub(crate) fn prepare_tool_window(window: &Window) {
    let _ = configure_tool_window(window, ToolWindow::Plain);
}

#[derive(Copy, Clone, PartialEq)]
pub(crate) enum ToolWindow {
    Plain,
    Popup,
    Cursor,
}

pub(crate) fn configure_tool_window(window: &Window, kind: ToolWindow) -> Result<HWND> {
    use slint::winit_030::winit::platform::windows::WindowExtWindows;
    use windows_sys::Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    };

    // winit 会在显隐时重写样式。小型弹出窗口必须同时去掉原生标题栏和窗口边缘。
    fn tool_style(index: i32, style: u32, popup: bool) -> u32 {
        match index {
            GWL_STYLE if popup => (style & !WS_OVERLAPPEDWINDOW) | WS_POPUP,
            GWL_EXSTYLE => {
                let style = (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW;
                if popup {
                    (style | WS_EX_NOACTIVATE)
                        & !(WS_EX_WINDOWEDGE
                            | WS_EX_CLIENTEDGE
                            | WS_EX_STATICEDGE
                            | WS_EX_DLGMODALFRAME)
                } else {
                    style
                }
            }
            _ => style,
        }
    }
    unsafe extern "system" fn keep_style(
        h: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _: usize,
        kind: usize,
    ) -> LRESULT {
        unsafe {
            let popup = kind != ToolWindow::Plain as usize;
            if popup {
                // 无边框窗口没有非客户区。保留 winit 的激活通知，避免系统重画标题栏。
                match msg {
                    WM_SETCURSOR if kind == ToolWindow::Cursor as usize => {
                        SetCursor(std::ptr::null_mut());
                        return 1;
                    }
                    WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
                    WM_NCPAINT => return 0,
                    WM_NCACTIVATE => return DefSubclassProc(h, msg, wp, -1),
                    _ => {}
                }
            }
            if msg == WM_STYLECHANGING {
                let style = &mut *(lp as *mut STYLESTRUCT);
                style.styleNew = tool_style(wp as i32, style.styleNew, popup);
            }
            DefSubclassProc(h, msg, wp, lp)
        }
    }

    window.set_undecorated_shadow(false);
    let popup = kind != ToolWindow::Plain;
    let hwnd = win32_handle(window)?;
    unsafe {
        let style = GetWindowLongW(hwnd.0, GWL_EXSTYLE) as u32;
        let extended = tool_style(GWL_EXSTYLE, style, popup);
        if popup || style != extended {
            if SetWindowSubclass(hwnd.0, Some(keep_style), 1, kind as usize) == 0 && popup {
                return Err("无法初始化工具窗口".into());
            }
            SetWindowLongW(hwnd.0, GWL_EXSTYLE, extended as i32);
        }
        if popup {
            let style = GetWindowLongW(hwnd.0, GWL_STYLE) as u32;
            SetWindowLongW(hwnd.0, GWL_STYLE, tool_style(GWL_STYLE, style, true) as i32);
            if SetWindowPos(
                hwnd.0,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            ) == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        DwmSetWindowAttribute(
            hwnd.0,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&1i32 as *const i32).cast(),
            4,
        );
    }
    Ok(hwnd)
}

pub(crate) fn wide_path(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(crate) fn win32_handle(window: &Window) -> Result<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        return Err("无法获取 Win32 窗口句柄".into());
    };
    Ok(HWND(handle.hwnd.get() as *mut _))
}

// 文件对话框仍排除全局鼠标。只有配置导入保留独立任务栏入口。
pub(crate) fn file_dialog(import: bool, show: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::*, System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::*,
    };
    unsafe extern "system" fn init<const IMPORT: bool>(
        code: i32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        unsafe {
            if code == HC_ACTION as i32 {
                let msg = &*(lp as *const CWPSTRUCT);
                let h = msg.hwnd;
                if msg.message == WM_INITDIALOG && GetAncestor(h, GA_ROOT) == h {
                    exclude_global_mouse(windows::Win32::Foundation::HWND(h));
                    let style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
                    SetWindowLongW(
                        h,
                        GWL_EXSTYLE,
                        (if IMPORT {
                            (style & !WS_EX_TOOLWINDOW) | WS_EX_APPWINDOW
                        } else {
                            (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW
                        }) as i32,
                    );
                }
            }
            CallNextHookEx(null_mut(), code, wp, lp)
        }
    }
    let hook = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(if import { init::<true> } else { init::<false> }),
            null_mut(),
            GetCurrentThreadId(),
        )
    };
    let path = show();
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
    path
}
