#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

macro_rules! debug_log {
    ($($arg:tt)*) => {{
        #[cfg(debug_assertions)]
        {
            eprintln!($($arg)*);
        }
    }};
}

use utils::notify;

mod annotation;
mod capture;
mod drop_zone;
mod mouse;
mod ocr;
mod pin;
mod platform;
mod scroll;
mod settings;
mod storage;
#[cfg(any(windows, target_os = "linux"))]
mod update;
mod utils;

#[cfg(any(windows, target_os = "linux"))]
mod record;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

slint::include_modules!();

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("--ocr-worker".as_ref()) {
        return ocr::worker();
    }

    // Windows 通知会复用缓存的 WinRT 工厂，主线程在退出时再统一释放。
    #[cfg(target_os = "windows")]
    let _runtime = platform::WinRt::ui()?;

    #[cfg(windows)]
    if mode.as_deref() == Some("--input-helper".as_ref()) {
        return settings::input::run(args);
    }

    // 单实例检查，整个运行期间保持文件锁
    let Some(_instance_lock) = single_instance()? else {
        notify("ZhuoQue", "程序已在运行，请通过系统托盘访问");
        return Ok(());
    };
    let files = storage::Guard::new();
    // 本机数据通过校验后才能创建托盘、窗口和输入监听器。
    #[cfg(any(windows, target_os = "linux"))]
    let identity = settings::startup_identity()?;
    let pins = pin::Manager::new()?;
    pins.install_backend()?;

    // 注册 Windows 系统通知的应用标识
    #[cfg(target_os = "windows")]
    if let Err(_e) = platform::init_notification() {
        debug_log!("通知注册失败：{_e}");
    }

    let tray = AppTray::new()?;
    pins.bind_callbacks(&tray);
    let capture = settings::themed(Capture::new()?);
    let settings = settings::init(
        &tray,
        &capture,
        pins.clone(),
        #[cfg(any(windows, target_os = "linux"))]
        identity,
    )?;

    // 等待托盘菜单关闭后再截图。
    let weak = tray.as_weak();
    tray.on_capture_request(move |quick| {
        let weak = weak.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            if let Some(tray) = weak.upgrade() {
                tray.invoke_capture(quick);
            }
        });
    });
    tray.on_exit_request(|| {
        let _ = slint::quit_event_loop();
    });
    #[cfg(target_os = "linux")]
    platform::show_tray(&tray)?;
    #[cfg(not(target_os = "linux"))]
    tray.show()?;
    // 部分 Linux 桌面没有 StatusNotifierWatcher，可直接打开配置。
    #[cfg(target_os = "linux")]
    if mode.as_deref() == Some("--settings".as_ref()) {
        tray.invoke_settings_request();
    }
    #[cfg(any(windows, target_os = "linux"))]
    slint::Timer::single_shot(std::time::Duration::ZERO, update::init);

    let result = slint::run_event_loop_until_quit();

    #[cfg(any(windows, target_os = "linux"))]
    settings.stop_input();
    drop(settings);
    drop(tray);
    drop(capture); // 释放截图窗口及其回调，等待仍在运行的录屏任务结束

    pins.close_all()?; // 正常退出时把当前贴图依次关闭并保存
    drop(files);

    result?;
    #[cfg(any(windows, target_os = "linux"))]
    if settings::clear_on_exit().inspect_err(|e| notify("清除软件数据失败", &e.to_string()))?
    {
        return Ok(());
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        drop(_instance_lock);
        if let Err(e) = update::restart() {
            notify("更新失败", &e.to_string());
            return Err(e);
        }
    }
    Ok(())
}

// 确保同一用户只能运行一个 ZhuoQue 实例
fn single_instance() -> Result<Option<std::fs::File>> {
    use std::fs::{OpenOptions, TryLockError};

    let dir = platform::data_dir()?;
    std::fs::create_dir_all(&dir)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("instance.lock"))?;

    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
