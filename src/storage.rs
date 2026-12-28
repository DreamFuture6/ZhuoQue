//! 只保护程序自己的运行文件。内部保存仍用同目录临时文件原子替换。
use crate::Result;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tempfile::NamedTempFile;

static FILES: Mutex<Vec<(PathBuf, Protected)>> = Mutex::new(Vec::new());

#[derive(Default)]
pub struct Guard {
    #[cfg(unix)]
    timer: slint::Timer,
}

impl Guard {
    pub fn new() -> Self {
        let guard = Self::default();
        #[cfg(unix)]
        guard.timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(500),
            Self::restore,
        );
        guard
    }

    #[cfg(unix)]
    fn restore() {
        for (path, file) in FILES.lock().unwrap().iter_mut() {
            if let Err(_e) = file.restore(path) {
                debug_log!("恢复受保护文件失败：{_e}");
            }
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(unix)]
        Self::restore();
        let mut files = FILES.lock().unwrap();
        #[cfg(unix)]
        for (_, file) in files.iter() {
            if let Err(_e) = file.handle.set_permissions(file.original.clone()) {
                debug_log!("恢复文件权限失败：{_e}");
            }
        }
        files.clear();
    }
}

pub fn watch(path: PathBuf) -> Result<()> {
    let mut files = FILES.lock().unwrap();
    if !files.iter().any(|(p, _)| p == &path) {
        let file = Protected::open(&path)?;
        files.push((path, file));
    }
    Ok(())
}

#[cfg(windows)]
pub fn release(path: &Path) {
    FILES.lock().unwrap().retain(|(p, _)| p != path);
}

#[cfg(windows)]
struct Protected(Option<File>);

#[cfg(windows)]
impl Protected {
    fn open(path: &Path) -> Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ 允许主程序和输入助手同时读取，拒绝写入和删除。
        Ok(Self(Some(
            File::options().read(true).share_mode(1).open(path)?,
        )))
    }
}

#[cfg(unix)]
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

#[cfg(unix)]
struct Protected {
    handle: File,
    original: fs::Permissions,
    bytes: Vec<u8>,
    stamp: (u64, u64, i64, i64),
}

#[cfg(unix)]
impl Protected {
    fn stamp(m: &fs::Metadata) -> (u64, u64, i64, i64) {
        (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
    }

    fn open(path: &Path) -> Result<Self> {
        use std::io::Read;
        let mut options = File::options();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut handle = options.read(true).open(path)?;
        let meta = handle.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err("无法保护链接或特殊文件".into());
        }
        handle.try_lock()?;
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes)?;
        let original = meta.permissions();
        handle.set_permissions(fs::Permissions::from_mode(original.mode() & !0o222))?;
        let stamp = Self::stamp(&handle.metadata()?);
        Ok(Self {
            handle,
            original,
            bytes,
            stamp,
        })
    }

    // 有目录写权限的编辑器可以直接重命名覆盖只读文件。正常情况下只比较元数据。
    fn restore(&mut self, path: &Path) -> Result<()> {
        if fs::symlink_metadata(path).is_ok_and(|m| Self::stamp(&m) == self.stamp) {
            return Ok(());
        }
        use std::io::Write;
        let mut temp = NamedTempFile::new_in(path.parent().ok_or("无效的配置目录")?)?;
        temp.as_file().try_lock()?;
        temp.write_all(&self.bytes)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(self.original.mode() & !0o222))?;
        self.handle = temp.persist(path)?;
        self.stamp = Self::stamp(&self.handle.metadata()?);
        Ok(())
    }
}

// 连接线程不能读到刚被外部替换、尚未恢复的身份或配对记录。
#[cfg(any(windows, target_os = "linux"))]
pub fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(unix)]
    if let Some((_, file)) = FILES.lock().unwrap().iter().find(|(p, _)| p == path) {
        return Ok(file.bytes.clone());
    }
    std::fs::read(path)
}

pub fn persist(temp: NamedTempFile, path: &Path) -> Result<()> {
    let mut files = FILES.lock().unwrap();
    let Some((_, file)) = files.iter_mut().find(|(p, _)| p == path) else {
        temp.persist(path)?;
        return Ok(());
    };
    #[cfg(unix)]
    {
        let mut next = Protected::open(temp.path())?;
        temp.persist(path)?;
        next.stamp = Protected::stamp(&next.handle.metadata()?);
        *file = next;
    }
    #[cfg(windows)]
    {
        file.0.take();
        let result = temp.persist(path).map(drop);
        *file = Protected::open(path)?;
        result?;
    }
    Ok(())
}

#[cfg(all(test, any(windows, target_os = "linux")))]
#[test]
fn guarded_files_reject_external_edits_but_allow_saves() -> Result<()> {
    use std::{fs, io::Write};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.dat");
    fs::write(&path, b"first")?;
    let guard = Guard::new();
    watch(path.clone())?;
    assert!(fs::write(&path, b"outside").is_err());

    let mut temp = NamedTempFile::new_in(dir.path())?;
    temp.write_all(b"saved")?;
    persist(temp, &path)?;
    assert!(fs::write(&path, b"outside").is_err());
    let other = dir.path().join("other");
    fs::write(&other, b"replacement")?;
    #[cfg(windows)]
    assert!(fs::rename(&other, &path).is_err());
    #[cfg(unix)]
    {
        fs::rename(&other, &path)?;
        assert_eq!(read(&path)?, b"saved");
        Guard::restore();
        assert!(fs::write(&path, b"outside").is_err());
    }
    assert_eq!(fs::read(&path)?, b"saved");
    drop(guard);
    fs::write(&path, b"after exit")?;
    Ok(())
}
