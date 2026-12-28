use super::x11;
use crate::Result;
use slint::winit_030::winit::window::Window;
use x11rb::protocol::{
    randr::ConnectionExt as _,
    xproto::{self, ConnectionExt as _},
};

pub type Bounds = (i32, i32, i32, i32);

pub fn desktop() -> Bounds {
    x11::with(|x| {
        let g = x.get_geometry(x.root)?.reply()?;
        Ok((0, 0, g.width.into(), g.height.into()))
    })
    .unwrap_or_default()
}
pub fn monitors() -> Vec<Bounds> {
    x11::with(|x| {
        let monitors = x.randr_get_monitors(x.root, true)?.reply()?.monitors;
        Ok(monitors
            .into_iter()
            .map(|m| (m.x.into(), m.y.into(), m.width.into(), m.height.into()))
            .collect())
    })
    .unwrap_or_else(|_| vec![desktop()])
}
pub fn monitor_at(px: i32, py: i32) -> Option<Bounds> {
    monitors()
        .into_iter()
        .find(|&(x, y, w, h)| (x..x + w).contains(&px) && (y..y + h).contains(&py))
}

pub fn keep_above(window: &Window) {
    window.set_window_level(slint::winit_030::winit::window::WindowLevel::AlwaysOnTop);
}

// X11 下只有坐标还不够，窗口管理器需要明确的位置提示和父窗口关系。
pub fn prepare_position(window: &Window, parent: Option<&slint::Window>) {
    use slint::winit_030::WinitWindowAccessor;
    use x11rb::{
        properties::{WmSizeHints, WmSizeHintsSpecification},
        wrapper::ConnectionExt as _,
    };
    let _ = x11::with(|x| {
        let id = x11::id(window)?;
        if let Some(owner) = parent.and_then(|p| p.with_winit_window(x11::id)) {
            x.change_property32(
                xproto::PropMode::REPLACE,
                id,
                xproto::AtomEnum::WM_TRANSIENT_FOR,
                xproto::AtomEnum::WINDOW,
                &[owner?],
            )?
            .check()?;
        }
        let pos = window.outer_position()?;
        let mut hints = WmSizeHints::get_normal_hints(&**x, id)?
            .reply()?
            .unwrap_or_default();
        hints.position = Some((WmSizeHintsSpecification::UserSpecified, pos.x, pos.y));
        hints.win_gravity = Some(xproto::Gravity::CENTER);
        hints.set_normal_hints(&**x, id)?.check()?;
        Ok(())
    });
}

// 选区和屏幕边缘浮层使用精确的物理坐标，不能让窗口管理器重排或限制到工作区。
pub fn prepare_overlay(window: &Window) -> Result<()> {
    x11::with(|x| {
        x.change_window_attributes(
            x11::id(window)?,
            &xproto::ChangeWindowAttributesAux::new().override_redirect(1),
        )?
        .check()?;
        Ok(())
    })
}

// XCap 的 X11 坐标已按 DPI 缩放，截图使用物理像素。按输出 ID
// 取原始 RandR 矩形，避免在缩放、旋转或非零偏移时发生二次换算。
pub fn prepare_capture(window: &Window, output: u32) -> Result<(i32, i32, u32, u32)> {
    x11::with(|x| {
        let m = x
            .randr_get_monitors(x.root, true)?
            .reply()?
            .monitors
            .into_iter()
            .find(|m| m.outputs.contains(&output))
            .ok_or("截图显示器已断开")?;
        prepare_overlay(window)?;
        Ok((m.x.into(), m.y.into(), m.width.into(), m.height.into()))
    })
}

// 截图层不受窗口管理器管理，刚映射的菜单也还不能用 winit 的 focus_window。
pub fn focus_mapped(window: &Window) {
    let _ = x11::with(|x| {
        x.set_input_focus(xproto::InputFocus::POINTER_ROOT, x11::id(window)?, 0u32)?
            .check()?;
        Ok(())
    });
}
