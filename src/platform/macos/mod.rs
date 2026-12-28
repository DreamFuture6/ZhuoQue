use crate::Result;
use std::path::PathBuf;

pub(crate) mod pin;

pub(crate) fn data_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME").ok_or("无法获取 HOME")?)
        .join("Library/Application Support/ZhuoQue");
    Ok(dir)
}

pub(super) fn autostart_entry(home: &std::path::Path, exe: &str) -> (PathBuf, String) {
    let exe = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    (
        home.join("Library/LaunchAgents/ZhuoQue.Desktop.plist"),
        format!(
            r#"<plist version="1.0"><dict><key>Label</key><string>ZhuoQue.Desktop</string>
         <key>ProgramArguments</key><array><string>{exe}</string></array>
         <key>RunAtLoad</key><true/></dict></plist>"#
        ),
    )
}
