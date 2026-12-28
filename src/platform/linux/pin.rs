use super::x11;
use crate::Result;
use slint::winit_030::winit::window::Window;
use x11rb::{
    protocol::xproto::{AtomEnum, PropMode},
    wrapper::ConnectionExt as _,
};

pub fn cursor_position() -> Result<slint::WindowPosition> {
    x11::with(|x| {
        let p = x.pointer()?;
        Ok(slint::PhysicalPosition::new(p.root_x.into(), p.root_y.into()).into())
    })
}
pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
    x11::with(|x| {
        let alpha = ((percent.clamp(10, 100) as u64 * u32::MAX as u64 + 50) / 100) as u32;
        x.change_property32(
            PropMode::REPLACE,
            x11::id(window)?,
            x.atom("_NET_WM_WINDOW_OPACITY")?,
            AtomEnum::CARDINAL,
            &[alpha],
        )?
        .check()?;
        Ok(())
    })
}
pub fn prepare(w: &Window) -> Result<()> {
    super::prepare_tool_window(w);
    super::display::keep_above(w);
    Ok(())
}
