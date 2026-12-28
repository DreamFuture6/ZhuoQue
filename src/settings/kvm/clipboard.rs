//! 剪贴板只公布清单。控制端保留源链路，按需转发指定条目的字节区间。
pub(super) mod drag;
#[cfg_attr(target_os = "linux", path = "../../platform/linux/clipboard.rs")]
mod ole;
mod wire;

use crate::Result;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
};
pub(super) use wire::Peer;

const BLOCK: usize = 60 * 1024;
const MAX_ITEMS: usize = 16384;
const MAX_LIST: usize = 4 * 1024 * 1024;

// 跨设备只传错误类别，不发送源机路径或系统错误文本。
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum ReadError {
    Expired,
    Changed,
    Disconnected,
    Timeout,
    Unavailable,
}

impl std::error::Error for ReadError {}
impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Expired => "原文件清单已失效",
            Self::Changed => "源文件已改变",
            Self::Disconnected => "文件传输连接已断开",
            Self::Timeout => "读取文件时网络超时",
            Self::Unavailable => "源文件不可读，请检查权限或文件是否被占用",
        })
    }
}
#[cfg(windows)]
const REPARSE: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
enum Kind {
    Text,
    Rtf,
    Html,
    Png,
    Dib,
    File,
    Folder,
}

impl Kind {
    fn is_image(self) -> bool {
        matches!(self, Self::Png | Self::Dib)
    }

    fn is_path(self) -> bool {
        matches!(self, Self::File | Self::Folder)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Item {
    kind: Kind,
    size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Offer {
    id: u64,
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
struct Request {
    id: u64,
    item: u32,
    offset: u64,
    len: u32,
}

fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
}

impl Offer {
    // 独立核算各格式或整棵目录树的总字节数，不能信任发送端声明的合计。
    fn size(&self, limit: u64) -> Option<u64> {
        let paths = self.items.first()?.kind.is_path();
        if self.items.len() > MAX_ITEMS {
            return None;
        }
        let mut names = HashSet::new();
        let mut folders = HashSet::new();
        let mut formats = HashSet::new();
        let mut size = 0u64;
        for item in &self.items {
            size = size.checked_add(item.size)?;
            if size > limit || paths != item.kind.is_path() {
                return None;
            }
            if paths {
                let name = &item.name;
                let (parent, leaf) = name.rsplit_once('\\').unwrap_or(("", name));
                if name.starts_with('\\')
                    || !valid_name(leaf)
                    || name.encode_utf16().count() >= 260
                    || (!parent.is_empty() && !folders.contains(parent))
                    || !names.insert(name.to_lowercase())
                {
                    return None;
                }
                if item.kind == Kind::Folder {
                    if item.size != 0 {
                        return None;
                    }
                    folders.insert(name.as_str());
                }
            } else if !item.name.is_empty()
                || item.size == 0
                || !formats.insert(item.kind)
                || (item.kind == Kind::Text && item.size % 2 != 0)
            {
                return None;
            }
        }
        Some(size)
    }
}

// 绝对路径和文件句柄仅留在源机。读取请求只能引用当次复制的条目编号。
#[derive(Default)]
struct Local {
    data: Vec<Vec<u8>>,
    #[cfg(windows)]
    sequence: u32,
    files: Vec<(PathBuf, Stamp)>,
    open: Mutex<Option<(usize, File)>>,
}

#[cfg(windows)]
type Stamp = u64;
#[cfg(target_os = "linux")]
type Stamp = (u64, u64, i64, i64);

fn stamp(meta: &fs::Metadata) -> Result<Stamp> {
    #[cfg(windows)]
    {
        if meta.file_attributes() & REPARSE != 0 {
            return Err("不跟随重解析点".into());
        }
        Ok(meta.last_write_time())
    }
    #[cfg(target_os = "linux")]
    {
        if !meta.is_dir() && !meta.is_file() {
            return Err("不共享符号链接或特殊文件".into());
        }
        Ok((meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec()))
    }
}

impl Local {
    fn collect(
        &mut self,
        path: &Path,
        base: &Path,
        items: &mut Vec<Item>,
        remaining: &mut u64,
    ) -> Result<()> {
        let name = path.strip_prefix(base)?.to_str().ok_or("文件名无效")?;
        if items.len() >= MAX_ITEMS || name.encode_utf16().count() >= 260 {
            return Err("超出虚拟文件描述范围".into());
        }
        #[cfg(target_os = "linux")]
        let name = {
            if name.contains('\\') || path.canonicalize()? != path {
                return Err("不支持该文件路径".into());
            }
            name.replace('/', "\\")
        };
        #[cfg(windows)]
        let name = name.to_owned();
        let meta = fs::symlink_metadata(path)?;
        let modified = stamp(&meta)?;
        let (kind, size) = if meta.is_dir() {
            (Kind::Folder, 0)
        } else {
            (Kind::File, meta.len())
        };
        *remaining = remaining.checked_sub(size).ok_or("超过剪贴板同步上限")?;
        items.push(Item { kind, size, name });
        self.files.push((path.to_owned(), modified));
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                self.collect(&entry?.path(), base, items, remaining)?;
            }
        }
        Ok(())
    }

    fn read(&self, index: usize, item: &Item, offset: u64, buf: &mut [u8]) -> Result<()> {
        #[cfg(windows)]
        if item.kind == Kind::Dib {
            return ole::read_dib(self.sequence, offset as usize, buf);
        }
        if !item.kind.is_path() {
            let at = offset as usize;
            buf.copy_from_slice(&self.data[index][at..at + buf.len()]);
            return Ok(());
        }
        let (path, modified) = &self.files[index];
        let mut open = self.open.lock().unwrap();
        if !matches!(&*open, Some((i,_)) if *i==index) {
            #[cfg(target_os = "linux")]
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            #[cfg(windows)]
            let file = File::options()
                .read(true)
                .custom_flags(0x00200000)
                .open(path)?; // FILE_FLAG_OPEN_REPARSE_POINT
            let meta = file.metadata()?;
            if meta.len() != item.size || stamp(&meta)? != *modified {
                return Err(ReadError::Changed.into());
            }
            *open = Some((index, file));
        }
        let file = &open.as_ref().unwrap().1;
        let mut done = 0;
        while done < buf.len() {
            #[cfg(target_os = "linux")]
            let n = file.read_at(&mut buf[done..], offset + done as u64)?;
            #[cfg(windows)]
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(ReadError::Changed.into());
            }
            done += n;
        }
        if offset + done as u64 == item.size {
            open.take();
        }
        Ok(())
    }
}

enum Origin {
    Local(Local),
    Remote(Weak<Peer>),
}

struct Source {
    offer: Offer,
    origin: Origin,
}

impl Source {
    fn originates_at(&self, p: &Arc<Peer>) -> bool {
        matches!(&self.origin,Origin::Remote(w) if w.as_ptr()==Arc::as_ptr(p))
    }

    fn usable(&self) -> bool {
        match &self.origin {
            Origin::Local(_) => true,
            Origin::Remote(w) => w.upgrade().is_some_and(|p| !p.closed.load(Relaxed)),
        }
    }

    fn read_at(&self, index: usize, mut offset: u64, buf: &mut [u8]) -> Result<()> {
        for part in buf.chunks_mut(BLOCK) {
            let request = Request {
                id: self.offer.id,
                item: index as u32,
                offset,
                len: part.len() as u32,
            };
            self.read(request, part)?;
            offset += part.len() as u64;
        }
        Ok(())
    }

    // 拖放和 X11 粘贴都只向应用交付顶层路径。清单已由 Offer::size 验证。
    fn write_files(
        &self,
        prefix: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<(tempfile::TempDir, Vec<PathBuf>)> {
        use std::io::Write;
        let mut builder = tempfile::Builder::new();
        builder.prefix(prefix);
        #[cfg(target_os = "linux")]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let dir = builder.tempdir()?;
        let mut paths = Vec::new();
        let mut buf = vec![0; BLOCK];
        for (i, item) in self.offer.items.iter().enumerate() {
            check()?;
            let path = dir
                .path()
                .join(item.name.replace('\\', std::path::MAIN_SEPARATOR_STR));
            if item.kind == Kind::Folder {
                fs::create_dir(&path)?;
            } else {
                let mut file = File::create_new(&path)?;
                for offset in (0..item.size).step_by(BLOCK) {
                    check()?;
                    let len = (item.size - offset).min(BLOCK as u64) as usize;
                    self.read_at(i, offset, &mut buf[..len])?;
                    file.write_all(&buf[..len])?;
                }
            }
            if !item.name.contains('\\') {
                paths.push(path);
            }
        }
        Ok((dir, paths))
    }

    fn read(&self, r: Request, buf: &mut [u8]) -> Result<()> {
        let index = r.item as usize;
        let item = self.offer.items.get(index).ok_or("剪贴板条目不存在")?;
        if self.offer.id != r.id
            || item.kind == Kind::Folder
            || r.len as usize != buf.len()
            || buf.is_empty()
            || buf.len() > BLOCK
            || r.offset
                .checked_add(u64::from(r.len))
                .is_none_or(|n| n > item.size)
        {
            return Err("无效的剪贴板范围".into());
        }
        match &self.origin {
            Origin::Local(local) => local.read(index, item, r.offset, buf),
            Origin::Remote(w) => w.upgrade().ok_or(ReadError::Disconnected)?.fetch(r, buf),
        }
    }
}

struct Hub {
    controller: bool,
    limit: u64,
    peers: Mutex<Vec<Weak<Peer>>>,
    current: Mutex<Option<Arc<Source>>>,
    incoming: Mutex<Option<Arc<Source>>>,
    #[cfg(windows)]
    thread: std::sync::atomic::AtomicU32,
    #[cfg(target_os = "linux")]
    worker: std::sync::OnceLock<thread::Thread>,
    stopped: AtomicBool,
}

impl Hub {
    fn new(controller: bool, mb: u16) -> Arc<Self> {
        let mb = if controller {
            mb.clamp(16, 10240)
        } else {
            10240
        };
        Arc::new(Self {
            controller,
            limit: u64::from(mb) << 20,
            peers: Mutex::default(),
            current: Mutex::default(),
            incoming: Mutex::default(),
            #[cfg(windows)]
            thread: Default::default(),
            #[cfg(target_os = "linux")]
            worker: Default::default(),
            stopped: AtomicBool::default(),
        })
    }

    // 会话期间上限不变，本机和远端清单都在这里校验一次。
    fn source(&self, offer: Offer, origin: Origin) -> Option<Arc<Source>> {
        offer.size(self.limit)?;
        Some(Arc::new(Source { offer, origin }))
    }

    fn receive(&self, peer: &Arc<Peer>, offer: Offer) {
        if let Some(source) = self.source(offer, Origin::Remote(Arc::downgrade(peer)))
            && self.incoming.lock().unwrap().replace(source).is_none()
        {
            ole::wake(self);
        }
    }

    fn publish(&self, source: Arc<Source>) -> Result<()> {
        let send = self.controller || matches!(source.origin, Origin::Local(_));
        let bytes = if send {
            serde_json::to_vec(&source.offer)?
        } else {
            Vec::new()
        };
        if bytes.len() > MAX_LIST {
            return Err("剪贴板清单超限".into());
        }
        self.current.lock().unwrap().replace(source.clone());
        if send {
            let peers = self.peers.lock().unwrap().clone();
            let image = source.offer.items.iter().any(|i| i.kind.is_image());
            for peer in peers.iter().filter_map(Weak::upgrade) {
                if (!image || peer.images)
                    && !source.originates_at(&peer)
                    && peer.announce(&bytes).is_err()
                {
                    peer.close();
                }
            }
        }
        Ok(())
    }

    fn serve(&self, peer: &Arc<Peer>, request: Request, buf: &mut [u8]) -> Result<()> {
        // 拖放和普通复制分别按清单编号解析，拖放不会改变系统剪贴板。
        let source = peer
            .drag
            .as_ref()
            .and_then(|p| p.source(request.id))
            .or_else(|| {
                self.current
                    .lock()
                    .unwrap()
                    .clone()
                    .filter(|s| s.offer.id == request.id)
            })
            .or_else(|| peer.reading(request.id))
            .ok_or(ReadError::Expired)?;
        if source.originates_at(peer)
            || (!self.controller && !matches!(source.origin, Origin::Local(_)))
        {
            return Err("不能回读此剪贴板".into());
        }
        source.read(request, buf)?;
        if source.offer.items[request.item as usize].kind == Kind::File {
            peer.keep_reading(source);
        }
        Ok(())
    }
}

pub(super) struct Service(Arc<Hub>);

impl Service {
    #[cfg(test)]
    pub fn without_system_clipboard(controller: bool) -> Self {
        Self(Hub::new(controller, 16))
    }

    pub fn new(controller: bool, mb: u16) -> Self {
        let hub = Hub::new(controller, mb);
        let worker = hub.clone();
        if let Err(e) = thread::Builder::new()
            .name("kvm-clipboard".into())
            .spawn(move || {
                if let Err(e) = ole::run(&worker) {
                    crate::utils::notify("剪贴板同步不可用", &e.to_string());
                }
            })
        {
            crate::utils::notify("剪贴板同步不可用", &e.to_string());
        }
        Self(hub)
    }

    pub fn attach(&self, peer: &Arc<Peer>) {
        let mut peers = self.0.peers.lock().unwrap();
        peers.retain(|p| p.strong_count() > 0);
        peers.push(Arc::downgrade(peer));
        let hub = self.0.clone();
        let link = peer.clone();
        if let Err(e) = thread::Builder::new()
            .name("kvm-data".into())
            .spawn(move || {
                let _ = link.listen(&hub);
                link.close();
                ole::wake(&hub);
            })
        {
            peer.close();
            crate::utils::notify("剪贴板连接失败", &e.to_string());
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.0.stopped.store(true, Relaxed);
        ole::wake(&self.0);
    }
}

#[cfg(test)]
#[path = "tests/clipboard.rs"]
mod tests;
