use crate::Result;
use std::path::PathBuf;
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    System::WinRT::{RO_INIT_TYPE, RoInitialize, RoUninitialize},
};

pub(crate) mod display;
pub(crate) mod http;
pub(crate) mod pin;
pub(crate) mod protection;
pub(crate) mod record;
pub(crate) mod snap;
mod window;
pub(crate) use window::*;

// 请求只绑定被控端的连接线程，不设置 ES_DISPLAY_REQUIRED，允许正常熄屏。
pub(crate) fn prevent_sleep() -> Result<impl Drop> {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    struct Awake;
    impl Drop for Awake {
        fn drop(&mut self) {
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
    if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) } == 0 {
        return Err("系统拒绝了保持唤醒请求".into());
    }
    Ok(Awake)
}

#[test]
fn sleep_guard_keeps_only_the_system_awake_until_drop() -> Result<()> {
    use windows_sys::Win32::System::Power::*;
    let guard = prevent_sleep()?;
    let state = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    assert_eq!(
        state & (ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED),
        ES_SYSTEM_REQUIRED
    );
    drop(guard);
    let state = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    assert_eq!(state, ES_CONTINUOUS);
    Ok(())
}

pub(crate) fn data_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("无法获取 LOCALAPPDATA")?)
        .join("ZhuoQue");
    Ok(dir)
}

// 只在当前线程成功初始化 WinRT 时配对释放，兼容已有的 COM 线程模型。
pub(crate) struct WinRt(bool);

impl WinRt {
    pub(crate) fn ui() -> Result<Self> {
        Self::new(windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED)
    }

    pub(crate) fn new(mode: RO_INIT_TYPE) -> Result<Self> {
        match unsafe { RoInitialize(mode) } {
            Ok(()) => Ok(Self(true)),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(e) => Err(e.into()),
        }
    }
}

impl Drop for WinRt {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

pub(crate) fn computer_info() -> (String, String) {
    use windows_sys::Win32::System::SystemInformation::*;
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    };
    let mut buf = [0; 256];
    let mut len = buf.len() as u32;
    let name = if unsafe {
        GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len)
    } != 0
    {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
    };
    let system = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            KEY_READ | KEY_WOW64_64KEY,
        )
        .and_then(|k| {
            let product: String = k.get_value("ProductName")?;
            let build = k
                .get_value::<String, _>("CurrentBuildNumber")
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            Ok(
                if product.starts_with("Windows 10") || product.starts_with("Windows 11") {
                    if build >= 22000 || product.starts_with("Windows 11") {
                        "Windows 11".into()
                    } else {
                        "Windows 10".into()
                    }
                } else {
                    product
                },
            )
        })
        .unwrap_or_else(|_| "Windows".into());
    (name, system)
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let (run, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        run.set_value(
            "ZhuoQue.Desktop",
            &format!("\"{}\"", std::env::current_exe()?.display()),
        )?;
    } else if let Err(e) = run.delete_value("ZhuoQue.Desktop")
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn init_notification() -> Result<()> {
    use winreg::{RegKey, RegValue, enums::*};

    // 将内嵌图标释放到程序缓存目录
    let dir = std::env::current_exe()?
        .parent()
        .ok_or("无法获取程序目录")?
        .join("cache");
    std::fs::create_dir_all(&dir)?;
    let icon = dir.join("notification-icon.png");
    std::fs::write(
        &icon,
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icon.png")),
    )?;

    // 注册通知应用身份
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Classes\AppUserModelId\ZhuoQue.Desktop")?;

    // 使用 REG_EXPAND_SZ 而不是 REG_SZ
    for (name, value) in [
        ("DisplayName", "ZhuoQue".to_string()),
        ("IconUri", icon.to_string_lossy().into_owned()),
    ] {
        key.set_raw_value(
            name,
            &RegValue {
                vtype: REG_EXPAND_SZ,
                bytes: value
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<u8>>()
                    .into(),
            },
        )?;
    }

    key.set_value("ShowInSettings", &1u32)?;

    Ok(())
}

pub(crate) fn notify(title: &str, body: &str) -> Result<()> {
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::HSTRING,
    };

    let app_id = HSTRING::from("ZhuoQue.Desktop");
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app_id)?;

    // 清除本应用的历史通知
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.ClearWithId(&app_id);
    }

    // 转义 XML 特殊字符
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };

    let xml = XmlDocument::new()?;

    xml.LoadXml(&HSTRING::from(format!(
        r#"<toast duration="short">
            <visual>
                <binding template="ToastGeneric">
                    <text>{}</text>
                    <text>{}</text>
                </binding>
            </visual>
        </toast>"#,
        escape(title),
        escape(body),
    )))?;

    let toast = ToastNotification::CreateToastNotification(&xml)?;

    // 用固定标识替换旧通知，确保通知对象在本次 WinRT 作用域内释放。
    toast.SetTag(&HSTRING::from("notification"))?;
    toast.SetGroup(&HSTRING::from("ZhuoQue"))?;
    toast.SetSuppressPopup(false)?;
    notifier.Show(&toast)?;

    Ok(())
}
