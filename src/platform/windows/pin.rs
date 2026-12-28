use crate::Result;
use slint::winit_030::winit::window::Window;

pub fn cursor_position() -> Result<slint::WindowPosition> {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(slint::PhysicalPosition::new(point.x, point.y).into())
}

pub fn protect(window: &Window, size: slint::PhysicalSize) {
    if let Ok(hwnd) = crate::platform::win32_handle(window) {
        window.set_enabled_buttons(slint::winit_030::winit::window::WindowButtons::CLOSE);
        protect_hwnd(hwnd.0, size);
    }
}

fn protect_hwnd(hwnd: windows_sys::Win32::Foundation::HWND, size: slint::PhysicalSize) {
    use windows_sys::{
        Win32::{
            Foundation::*,
            UI::{Shell::*, WindowsAndMessaging::*},
        },
        core::w,
    };
    // 每次主动缩放更新允许的尺寸，外部窗口管理器仍可移动贴图。
    unsafe extern "system" fn guard(
        h: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _: usize,
        size: usize,
    ) -> LRESULT {
        let (width, height) = ((size & 65535) as i32, (size >> 16) as i32);
        unsafe {
            match msg {
                WM_SYSCOMMAND if matches!(wp as u32 & 0xfff0, SC_MAXIMIZE | SC_MINIMIZE) => {
                    return 0;
                }
                WM_WINDOWPOSCHANGING => {
                    let p = &mut *(lp as *mut WINDOWPOS);
                    if IsIconic(h) != 0
                        || IsZoomed(h) != 0
                        || (p.flags & SWP_NOSIZE == 0 && (p.cx, p.cy) != (width, height))
                    {
                        p.flags |= SWP_NOMOVE | SWP_NOSIZE;
                    }
                }
                WM_SIZE if wp == SIZE_MINIMIZED as usize || wp == SIZE_MAXIMIZED as usize => {
                    ShowWindowAsync(h, SW_RESTORE);
                    return 0;
                }
                // SWP_NOSENDCHANGING 会跳过上面的预检查。
                WM_WINDOWPOSCHANGED => {
                    let p = &*(lp as *const WINDOWPOS);
                    if p.flags & (SWP_NOSENDCHANGING | SWP_NOSIZE) == SWP_NOSENDCHANGING
                        && (p.cx, p.cy) != (width, height)
                    {
                        SetWindowPos(
                            h,
                            std::ptr::null_mut(),
                            0,
                            0,
                            width,
                            height,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        return 0;
                    }
                }
                WM_NCDESTROY => {
                    RemovePropW(h, w!("ZhuoQue.Pin"));
                }
                _ => {}
            }
            DefSubclassProc(h, msg, wp, lp)
        }
    }
    unsafe {
        SetPropW(hwnd, w!("ZhuoQue.Pin"), hwnd);
        SetWindowSubclass(
            hwnd,
            Some(guard),
            1,
            size.width as usize | (size.height as usize) << 16,
        );
    }
}

pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{GetLastError, SetLastError},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes,
            SetWindowLongPtrW, WS_EX_LAYERED,
        },
    };

    let hwnd = crate::platform::win32_handle(window)?.0;
    let alpha = ((percent.clamp(10, 100) * 255 + 50) / 100) as u8;

    unsafe {
        SetLastError(0);

        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as isize;

        if style == 0 && GetLastError() != 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        if style & WS_EX_LAYERED as isize == 0 {
            SetLastError(0);

            if SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_LAYERED as isize) as _) == 0
                && GetLastError() != 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }

        if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "tests/pin.rs"]
mod tests;
