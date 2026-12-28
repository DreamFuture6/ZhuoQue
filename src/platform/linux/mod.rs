use crate::Result;
use futures_lite::StreamExt;
use std::path::PathBuf;

pub(crate) mod pin;

// 关闭连接持有的文件描述符时，logind 自动解除休眠限制。
pub(crate) fn prevent_sleep() -> Result<zbus::zvariant::OwnedFd> {
    let bus = zbus::blocking::connection::Builder::system()?
        .method_timeout(std::time::Duration::from_millis(500))
        .build()?;
    let reply = bus.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &("sleep", "桌雀", "软件 KVM 已连接", "block"),
    )?;
    Ok(reply.body().deserialize()?)
}

pub(crate) fn data_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME").ok_or("无法获取 HOME")?)
        .join(".local/share/ZhuoQue");
    Ok(dir)
}

pub(super) fn autostart_entry(home: &std::path::Path, exe: &str) -> (PathBuf, String) {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let exe = exe
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('%', "%%")
        .replace('$', r"\\$")
        .replace('`', r"\\`");
    (
        config.join("autostart/ZhuoQue.desktop"),
        format!("[Desktop Entry]\nType=Application\nName=ZhuoQue\nExec=\"{exe}\"\n"),
    )
}

// 登录时托盘和外观服务可能分别晚于应用启动。先订阅再查询，避免漏掉服务上线。
async fn wait_for_tray(bus: &zbus::Connection) -> Result<()> {
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    let dbus = zbus::fdo::DBusProxy::new(bus).await?;
    let mut changes = dbus
        .receive_name_owner_changed_with_args(&[(0, WATCHER)])
        .await?;
    if !dbus.name_has_owner(WATCHER.try_into()?).await? {
        while let Some(change) = changes.next().await {
            if change.args()?.new_owner().is_some() {
                break;
            }
        }
    }
    Ok(())
}

async fn watch_theme(bus: Option<&zbus::Connection>) -> Result<()> {
    // GNOME 登录时 Portal 可能启动超时。先读本地偏好，后续由 Portal 同步变化。
    if std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|s| s.split(':').any(|d| d.eq_ignore_ascii_case("gnome")))
    {
        let (tx, rx) = futures_channel::oneshot::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            if let Ok(out) = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "color-scheme"])
                .output()
                && out.status.success()
            {
                let _ = tx.send(out.stdout);
            }
        });
        if let Ok(value) = rx.await {
            crate::settings::system_theme(match value.trim_ascii() {
                b"'prefer-dark'" => 2,
                b"'prefer-light'" => 1,
                _ => 0,
            });
        }
    }
    let Some(bus) = bus else { return Ok(()) };
    const GROUP: &str = "org.freedesktop.appearance";
    const KEY: &str = "color-scheme";
    let portal = zbus::Proxy::new(
        bus,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .await?;
    // Portal 上线时不一定发送 SettingChanged，服务重新启动也要读一次当前值。
    let owners = portal
        .receive_owner_changed()
        .await?
        .filter(Option::is_some);
    let changes = portal
        .receive_signal_with_args("SettingChanged", &[(0, GROUP), (1, KEY)])
        .await?;
    let mut updates = owners.map(|_| ()).or(changes.map(|_| ()));
    loop {
        let value: zbus::Result<zbus::zvariant::OwnedValue> =
            portal.call("Read", &(GROUP, KEY)).await;
        if let Ok(value) = value
            && let Ok(preference) = value.downcast_ref::<u32>()
        {
            crate::settings::system_theme(match preference {
                1 => 2, // Portal 的深浅色编号与设置页相反。
                2 => 1,
                _ => 0,
            });
        }
        if updates.next().await.is_none() {
            return Ok(());
        }
    }
}

pub(crate) fn show_tray(tray: &crate::AppTray) -> Result<()> {
    let weak = tray.as_weak();
    slint::spawn_local(async move {
        let bus = zbus::Connection::session().await;
        let show = async {
            if let Ok(bus) = &bus
                && let Err(_e) = wait_for_tray(bus).await
            {
                debug_log!("等待托盘服务失败：{_e}");
            }
            if let Some(tray) = weak.upgrade() {
                let _ = tray.show();
            }
        };
        let theme = async {
            if let Err(_e) = watch_theme(bus.as_ref().ok()).await {
                debug_log!("监听系统主题失败：{_e}");
            }
        };
        futures_lite::future::zip(show, theme).await;
    })?;
    Ok(())
}

pub(crate) mod display;
pub(crate) mod http;
pub(crate) mod protection;
pub(crate) mod record;
pub(crate) mod snap;
pub(crate) mod x11;

pub(crate) fn computer_info() -> (String, String) {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let name = name.trim();
    (
        if name.is_empty() { "Linux" } else { name }.into(),
        format!("Linux ({})", std::env::consts::ARCH),
    )
}

pub(crate) fn prepare_tool_window(window: &slint::winit_030::winit::window::Window) {
    set_window_type(window, "_NET_WM_WINDOW_TYPE_UTILITY");
}

pub(crate) fn set_window_type(window: &slint::winit_030::winit::window::Window, kind: &str) {
    use x11rb::{protocol::xproto::*, wrapper::ConnectionExt as _};
    let _ = x11::with(|x| {
        x.change_property32(
            PropMode::REPLACE,
            x11::id(window)?,
            x.atom("_NET_WM_WINDOW_TYPE")?,
            AtomEnum::ATOM,
            &[x.atom(kind)?],
        )?
        .check()?;
        Ok(())
    });
}
