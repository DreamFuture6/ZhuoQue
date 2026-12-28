use crate::Result;
use std::{fs, path::PathBuf};

#[cfg(not(target_os = "linux"))]
pub(crate) const fn double_click_ms() -> u32 {
    500
}

pub(crate) fn file_dialog(
    _import: bool,
    show: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    show()
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("无法获取用户目录")?);
    let exe = std::env::current_exe()?.display().to_string();
    let (file, content) = super::os::autostart_entry(&home, &exe);
    if enabled {
        fs::create_dir_all(file.parent().ok_or("无法获取自启目录")?)?;
        fs::write(file, content)?;
    } else if let Err(e) = fs::remove_file(file)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn notify(title: &str, body: &str) -> Result<()> {
    notify_rust::Notification::new()
        .appname("ZhuoQue")
        .summary(title)
        .body(body)
        .timeout(5000)
        .show()?;
    Ok(())
}
