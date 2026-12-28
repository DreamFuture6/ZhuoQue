use crate::{
    Result, Settings,
    platform::http::{GITHUB_REPO, get},
    settings::prompt,
    utils::notify,
};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::{fs, io::Write, path::Path, process::Command};
use tempfile::NamedTempFile;

const APP_NAME: &str = env!("CARGO_PKG_NAME");

#[derive(Clone)]
struct Release {
    tag: String,
    name: String,
    #[cfg(target_os = "linux")]
    sha256: String,
}

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static PROGRESS: Cell<i32> = const { Cell::new(-1) };
    static AVAILABLE: RefCell<Option<Release>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<slint::Weak<Settings>> = Default::default();
    static PENDING: Cell<Option<NamedTempFile>> = const { Cell::new(None) };
}

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut parts = tag.trim_start_matches('v').split('.');
    let v = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(v)
}

// 发布订阅包含预发布版本，不占用 GitHub API 的匿名请求额度。
fn latest(feed: &str) -> Result<String> {
    feed.split("<entry>")
        .skip(1)
        .filter_map(|entry| {
            let id = entry.split_once("<id>")?.1.split_once("</id>")?.0;
            let tag = id.rsplit_once('/')?.1;
            Some((version(tag)?, tag))
        })
        .max_by_key(|r| r.0)
        .map(|(_, tag)| tag.to_owned())
        .ok_or_else(|| "没有可用的发布版本".into())
}

fn text(path: &str) -> Result<String> {
    let mut data = Vec::new();
    get("github.com", path, 2 << 20, |chunk, _, _| {
        data.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(String::from_utf8(data)?)
}

// 优先匹配本机架构，其次使用 Cargo 生成的无后缀文件，最后兼容旧的 -linux 命名。
#[cfg(target_os = "linux")]
fn linux_asset(tag: &str, html: &str) -> Result<Option<Release>> {
    let arch = std::env::consts::ARCH;
    let names = [
        format!("{APP_NAME}-linux-{arch}"),
        format!("{APP_NAME}-{arch}-unknown-linux-gnu"),
        APP_NAME.to_owned(),
        format!("{APP_NAME}-linux"),
    ];
    let prefix = format!("href=\"{GITHUB_REPO}/releases/download/{tag}/");
    for name in names {
        let Some((_, entry)) = html
            .split(&prefix)
            .skip(1)
            .filter_map(|s| s.split_once('"'))
            .find(|(file, _)| *file == name)
        else {
            continue;
        };
        let sha256 = entry
            .split_once("sha256:")
            .and_then(|(_, d)| d.get(..64))
            .filter(|d| d.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or("更新包 SHA-256 校验值无效")?;
        return Ok(Some(Release {
            tag: tag.to_owned(),
            name,
            sha256: sha256.to_ascii_lowercase(),
        }));
    }
    Ok(None)
}

fn release() -> Result<Option<Release>> {
    let tag = latest(&text(&format!("{GITHUB_REPO}/releases.atom"))?)?;
    if version(&tag) <= version(env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    #[cfg(windows)]
    return Ok(Some(Release {
        tag,
        name: format!("{APP_NAME}.exe"),
    }));
    #[cfg(target_os = "linux")]
    linux_asset(
        &tag,
        &text(&format!("{GITHUB_REPO}/releases/expanded_assets/{tag}"))?,
    )
}

fn progress(percent: i32) {
    PROGRESS.set(percent);
    if let Some(ui) = SETTINGS.with_borrow(slint::Weak::upgrade) {
        ui.set_update_progress(percent);
    }
}

#[cfg(target_os = "linux")]
fn verify_linux(header: &[u8; 20], current: &[u8; 20], hash: &[u8], expected: &str) -> Result<()> {
    if &header[..4] != b"\x7fELF"
        || header[4..7] != current[4..7]
        || header[18..20] != current[18..20]
        || !matches!(u16::from_ne_bytes([header[16], header[17]]), 2 | 3)
    {
        return Err("更新程序格式或处理器架构不匹配".into());
    }
    let actual: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected {
        return Err("更新文件 SHA-256 校验失败".into());
    }
    Ok(())
}

fn download(release: &Release) -> Result<NamedTempFile> {
    #[cfg(target_os = "linux")]
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek};
    #[cfg(target_os = "linux")]
    let mut digest = Sha256::new();
    let exe = std::env::current_exe()?;
    let mut file = NamedTempFile::new_in(exe.parent().unwrap())?;
    let path = format!(
        "{GITHUB_REPO}/releases/download/{}/{}",
        release.tag, release.name
    );
    let mut last = 0;
    get("github.com", &path, 128 << 20, |data, received, total| {
        file.write_all(data)?;
        #[cfg(target_os = "linux")]
        digest.update(data);
        if let Some(total) = total.filter(|&n| n > 0) {
            let percent = (received * 100 / total).min(99) as i32;
            if percent > last {
                last = percent;
                let _ = slint::invoke_from_event_loop(move || progress(percent));
            }
        }
        Ok(())
    })?;
    file.rewind()?;
    let mut header = [0; 20];
    file.read_exact(&mut header)?;
    #[cfg(windows)]
    if &header[..2] != b"MZ" {
        return Err("下载的程序格式无效".into());
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut current = [0; 20];
        fs::File::open(&exe)?.read_exact(&mut current)?;
        verify_linux(&header, &current, &digest.finalize(), &release.sha256)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(
            exe.metadata()?.permissions().mode() & 0o777,
        ))?;
    }
    file.as_file().sync_all()?;
    Ok(file)
}

fn background<T: Send + 'static>(
    manual: bool,
    job: impl FnOnce() -> Result<T> + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
) {
    if BUSY.with(|b| b.replace(true)) {
        if manual {
            notify(APP_NAME, "正在检查或下载更新");
        }
        return;
    }
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let result = job().map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            BUSY.set(false);
            match result {
                Ok(data) => done(data),
                Err(e) if manual => {
                    progress(-1);
                    let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
                    prompt(ui.as_ref(), "更新失败", &e, "", true, || {});
                }
                _ => {}
            }
        });
    }) {
        BUSY.set(false);
        if manual {
            progress(-1);
            notify("更新失败", &e.to_string());
        }
    }
}

pub fn bind(ui: &Settings) {
    SETTINGS.with_borrow_mut(|slot| *slot = ui.as_weak());
    ui.set_can_update(true);
    ui.set_update_progress(PROGRESS.get());
    ui.set_update_version(AVAILABLE.with_borrow(|v| {
        v.as_ref()
            .map_or_else(Default::default, |r| r.tag.as_str().into())
    }));
    ui.on_check_update(|| {
        let Some(release) = AVAILABLE.with_borrow(Clone::clone) else {
            check(true);
            return;
        };
        let tag = &release.tag;
        let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
        prompt(
            ui.as_ref(),
            &format!("更新至 {tag}？"),
            "请先保存工作，更新后桌雀将自动重启。",
            "确认更新",
            false,
            move || {
                progress(0);
                background(
                    true,
                    move || download(&release),
                    |file| {
                        progress(100);
                        PENDING.set(Some(file));
                        let _ = slint::quit_event_loop();
                    },
                );
            },
        );
    });
}

fn check(manual: bool) {
    background(manual, release, move |available| report(manual, available));
}

fn report(manual: bool, available: Option<Release>) {
    let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
    if let Some(release) = available {
        let tag = &release.tag;
        if let Some(ui) = &ui {
            ui.set_update_version(tag.as_str().into());
        }
        let message = format!("{tag} 已发布，请到「关于」更新。");
        AVAILABLE.replace(Some(release));
        if manual {
            prompt(ui.as_ref(), "发现新版本", &message, "", false, || {});
        } else {
            notify("发现新版本", &message);
        }
    } else if manual {
        prompt(
            ui.as_ref(),
            "检查更新",
            "暂无适用于当前系统的新版本。",
            "",
            false,
            || {},
        );
    }
}

fn updated_pid() -> Option<u32> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == "--updated").then_some(())?;
    args.next()?.to_str()?.parse().ok()
}

pub fn init() {
    if let Some(_pid) = updated_pid() {
        #[cfg(windows)]
        if let Ok(exe) = std::env::current_exe() {
            slint::Timer::single_shot(std::time::Duration::from_secs(2), move || {
                let _ = fs::remove_file(exe.with_extension(format!("exe.{_pid}.old")));
            });
        }
        notify(
            "更新完成",
            &format!("已更新至 {APP_NAME} v{}", env!("CARGO_PKG_VERSION")),
        );
    } else {
        check(false);
    }
}

// Windows 允许运行中的 EXE 改名。Linux 保留同目录硬链接以便原子替换及回滚。
fn install(exe: &Path, file: NamedTempFile) -> Result<()> {
    let pid = std::process::id();
    #[cfg(windows)]
    let old = exe.with_extension(format!("exe.{pid}.old"));
    #[cfg(target_os = "linux")]
    let old = exe.with_extension(format!("{pid}.old"));
    if old.exists() {
        return Err("旧版备份已存在，请稍后重试".into());
    }
    #[cfg(windows)]
    fs::rename(exe, &old)?;
    #[cfg(target_os = "linux")]
    fs::hard_link(exe, &old)?;
    let result = file
        .persist(exe)
        .map(drop)
        .map_err(|e| e.error)
        .and_then(|_| {
            Command::new(exe)
                .arg("--updated")
                .arg(pid.to_string())
                .spawn()
        });
    if let Err(e) = result {
        fs::rename(&old, exe)?;
        #[cfg(target_os = "linux")]
        let _ = fs::remove_file(&old);
        return Err(e.into());
    }
    #[cfg(target_os = "linux")]
    fs::remove_file(old)?;
    Ok(())
}

pub fn restart() -> Result<()> {
    if let Some(file) = PENDING.with(Cell::take) {
        install(&std::env::current_exe()?, file)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "update/tests/update.rs"]
mod tests;
