//! 仅跟踪连接之后的 CLIPBOARD 所有权变化，绝不读取 PRIMARY 选区。
use super::*;
use crate::platform::x11::X;
use std::{sync::Arc, time::Duration};
use url::Url;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::*,
    },
    wrapper::ConnectionExt as _,
};

const MAX_DATA: usize = 64 << 20;

pub(super) fn probe_drag(_at: (i32, i32)) -> Result<Vec<PathBuf>> {
    let x = X::open()?;
    let selection = x.atom("XdndSelection")?;
    let owner = x.get_selection_owner(selection)?.reply()?.owner;
    if owner == 0 {
        return Ok(Vec::new());
    }
    let data = x.convert(x.hidden()?, selection, x.atom("text/uri-list")?, MAX_LIST)?;
    let mut paths = Vec::new();
    for line in std::str::from_utf8(&data)?.trim_end_matches('\0').lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if paths.len() >= MAX_ITEMS {
            return Err("拖放文件太多".into());
        }
        paths.push(
            Url::parse(line)?
                .to_file_path()
                .map_err(|_| "仅支持本地文件")?,
        );
    }
    if owner != x.get_selection_owner(selection)?.reply()?.owner {
        paths.clear();
    }
    Ok(paths)
}

pub(super) fn start_drag(
    source: Arc<Source>,
    files: Arc<drag::Files>,
    action: Arc<std::sync::atomic::AtomicU8>,
) -> Result<()> {
    crate::drop_zone::drag_files(
        || files.paths(&source, &action),
        || match action.load(Relaxed) {
            drag::HELD => None,
            drag::DROP => Some(true),
            _ => Some(false),
        },
    )
}

fn encode(kind: Kind, mut data: Vec<u8>) -> Result<Vec<u8>> {
    if kind == Kind::Png {
        return Ok(data);
    }
    while data.last() == Some(&0) {
        data.pop();
    }
    match kind {
        Kind::Text => Ok(std::str::from_utf8(&data)?
            .replace("\r\n", "\n")
            .replace('\n', "\r\n")
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()),
        Kind::Html => {
            let header = |a, b, c, d| {
                format!(
                    "Version:1.0\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
                )
            };
            let a = header(0, 0, 0, 0).len();
            let pre = b"<html><body><!--StartFragment-->";
            let post = b"<!--EndFragment--></body></html>";
            let start = a + pre.len();
            let end = start + data.len();
            Ok([
                header(a, end + post.len(), start, end).as_bytes(),
                pre,
                &data,
                post,
                &[0],
            ]
            .concat())
        }
        _ => {
            data.push(0);
            Ok(data)
        }
    }
}
fn decode(kind: Kind, mut data: Vec<u8>) -> Result<Vec<u8>> {
    if kind == Kind::Png {
        return Ok(data);
    }
    if kind == Kind::Text {
        let wide: Vec<_> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|v| u16::from_le_bytes(*v))
            .take_while(|&v| v != 0)
            .collect();
        return Ok(String::from_utf16(&wide)?
            .replace("\r\n", "\n")
            .into_bytes());
    }
    while data.last() == Some(&0) {
        data.pop();
    }
    if kind == Kind::Html && data.starts_with(b"Version:") {
        let html = std::str::from_utf8(&data)?;
        let offset = |name: &str| {
            html.lines()
                .take(10)
                .find_map(|line| line.strip_prefix(name)?.trim().parse::<usize>().ok())
        };
        let start = offset("StartFragment:")
            .or_else(|| offset("StartHTML:"))
            .ok_or("无效 HTML 剪贴板")?;
        let end = offset("EndFragment:")
            .or_else(|| offset("EndHTML:"))
            .unwrap_or(data.len());
        return Ok(data.get(start..end).ok_or("无效 HTML 范围")?.to_vec());
    }
    Ok(data)
}

struct Clipboard {
    x: X,
    window: Window,
    selection: Atom,
    targets: Atom,
    marker: Atom,
    formats: [(Kind, Atom); 8],
    files: Option<(tempfile::TempDir, Vec<String>)>,
}
impl Clipboard {
    fn open() -> Result<Self> {
        let x = X::open()?;
        let window = x.hidden()?;
        let selection = x.atom("CLIPBOARD")?;
        x.xfixes_query_version(5, 0)?.reply()?;
        x.xfixes_select_selection_input(
            window,
            selection,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_CLIENT_CLOSE
                | SelectionEventMask::SELECTION_WINDOW_DESTROY,
        )?
        .check()?;
        Ok(Self {
            window,
            selection,
            targets: x.atom("TARGETS")?,
            marker: x.atom("application/x-zhuoque-kvm")?,
            formats: [
                (Kind::File, x.atom("text/uri-list")?),
                (Kind::File, x.atom("x-special/gnome-copied-files")?),
                (Kind::Text, x.atom("UTF8_STRING")?),
                (Kind::Text, x.atom("text/plain;charset=utf-8")?),
                (Kind::Text, x.atom("text/plain")?),
                (Kind::Html, x.atom("text/html")?),
                (Kind::Rtf, x.atom("text/rtf")?),
                (Kind::Png, x.atom("image/png")?),
            ],
            x,
            files: None,
        })
    }
    fn owner(&self) -> Result<u32> {
        Ok(self.x.get_selection_owner(self.selection)?.reply()?.owner)
    }
    fn local(&self, owner: Window, hub: &Hub) -> Result<bool> {
        // 独立请求窗口，等待数据期间不丢失新复制的事件。
        let x = X::open()?;
        let w = x.hidden()?;
        let read = |target, max| x.convert(w, self.selection, target, max);
        let targets = read(self.targets, 65536)?;
        let has = |target: Atom| targets.as_chunks::<4>().0.contains(&target.to_ne_bytes());
        if has(self.marker) {
            return Ok(self.files.is_some());
        }
        if has(x.atom("x-kde-passwordManagerHint")?)
            || has(x.atom("application/x-kde-passwordManagerHint")?)
            || has(x.atom("application/x-keepassxc")?)
        {
            return Ok(false);
        }
        let mut remaining = hub.limit;
        let mut local = Local::default();
        let mut items: Vec<Item> = vec![];
        for (kind, target) in self.formats {
            if !has(target)
                || items
                    .iter()
                    .any(|item| item.kind == kind || kind.is_image())
            {
                continue;
            }
            if self.owner()? != owner {
                return Ok(false);
            }
            if kind == Kind::File {
                let data = read(target, MAX_LIST)?;
                // 浏览器复制的网页链接也可能带有 URI 清单，只将本地 file: 当作文件。
                let urls = std::str::from_utf8(&data)?
                    .trim_end_matches('\0')
                    .lines()
                    .filter(|s| {
                        !s.is_empty() && !s.starts_with('#') && !matches!(*s, "cut" | "copy")
                    })
                    .take(MAX_ITEMS + 1)
                    .map(Url::parse)
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                if urls.len() > MAX_ITEMS {
                    return Err("超出文件数量上限".into());
                }
                if urls.is_empty() || urls.iter().any(|u| u.scheme() != "file") {
                    continue;
                }
                // 剪贴板管理器接管后可能只保留 URI，粘贴仍依赖这批临时文件。
                if let Some((_, previous)) = &self.files
                    && urls
                        .iter()
                        .map(Url::as_str)
                        .eq(previous.iter().map(String::as_str))
                {
                    return Ok(true);
                }
                for url in urls {
                    let path = url.to_file_path().map_err(|_| "只支持本地文件")?;
                    local.collect(
                        &path,
                        path.parent().ok_or("不能复制根目录")?,
                        &mut items,
                        &mut remaining,
                    )?;
                }
                break;
            }
            let data = encode(kind, read(target, MAX_DATA.min(remaining as usize))?)?;
            if data.len() > MAX_DATA {
                return Err("剪贴板数据过大".into());
            }
            let size = data.len() as u64;
            remaining = remaining.checked_sub(size).ok_or("超过剪贴板上限")?;
            items.push(Item {
                kind,
                name: String::new(),
                size,
            });
            local.data.push(data);
        }
        if self.owner()? == owner
            && let Some(s) = hub.source(
                Offer {
                    id: getrandom::u64()?,
                    items,
                },
                Origin::Local(local),
            )
        {
            hub.publish(s)?;
        }
        Ok(false)
    }
    fn serve(&mut self, r: SelectionRequestEvent, s: &Source) -> Result<()> {
        let property = if r.property == 0 {
            r.target
        } else {
            r.property
        };
        let items = &s.offer.items;
        let available = |kind: Kind| {
            items
                .iter()
                .any(|i| i.kind == kind || kind == Kind::File && i.kind.is_path())
        };
        if r.target == self.targets {
            let mut list = vec![self.targets, self.marker];
            list.extend(
                self.formats
                    .iter()
                    .filter(|(k, _)| available(*k))
                    .map(|v| v.1),
            );
            self.x
                .change_property32(
                    PropMode::REPLACE,
                    r.requestor,
                    property,
                    AtomEnum::ATOM,
                    &list,
                )?
                .check()?;
        } else {
            let &(kind, _) = self
                .formats
                .iter()
                .find(|v| v.1 == r.target && available(v.0))
                .ok_or("格式不可用")?;
            let bytes = if kind == Kind::File {
                if self.files.is_none() {
                    self.files = Some(materialize(s)?);
                }
                let urls = &self.files.as_ref().unwrap().1;
                if r.target == self.formats[1].1 {
                    format!("copy\n{}", urls.join("\n")).into_bytes()
                } else {
                    format!("{}\r\n", urls.join("\r\n")).into_bytes()
                }
            } else {
                let i = items.iter().position(|v| v.kind == kind).unwrap();
                if items[i].size > MAX_DATA as u64 {
                    return Err("剪贴板数据过大".into());
                }
                let mut data = vec![0; items[i].size as usize];
                s.read_at(i, 0, &mut data)?;
                decode(kind, data)?
            };
            if bytes.len() > BLOCK {
                let transfer = X::open()?;
                transfer
                    .change_window_attributes(
                        r.requestor,
                        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                    )?
                    .check()?;
                self.x
                    .change_property32(
                        PropMode::REPLACE,
                        r.requestor,
                        property,
                        self.x.atom("INCR")?,
                        &[bytes.len() as u32],
                    )?
                    .check()?;
                self.x.respond(r, property)?;
                for part in bytes.chunks(BLOCK).chain([&[][..]]) {
                    let limit = std::time::Instant::now() + Duration::from_secs(2);
                    loop {
                        if std::time::Instant::now() > limit {
                            return Err("粘贴超时".into());
                        }
                        let Some(ev) = transfer.poll_for_event()? else {
                            transfer.wait(25)?;
                            continue;
                        };
                        if matches!(ev,Event::PropertyNotify(e) if e.window==r.requestor&&e.atom==property&&e.state==Property::DELETE)
                        {
                            break;
                        }
                    }
                    if self.owner()? != self.window {
                        return Err("剪贴板已更改".into());
                    }
                    self.x
                        .change_property8(PropMode::REPLACE, r.requestor, property, r.target, part)?
                        .check()?;
                }
                return Ok(());
            }
            self.x
                .change_property8(PropMode::REPLACE, r.requestor, property, r.target, &bytes)?
                .check()?;
        }
        self.x.respond(r, property)
    }
}
pub(super) fn materialize(s: &Source) -> Result<(tempfile::TempDir, Vec<String>)> {
    let (dir, paths) = s.write_files("zhuoque-paste-", || Ok(()))?;
    let mut urls = Vec::with_capacity(paths.len());
    for path in paths {
        urls.push(Url::from_file_path(path).map_err(|_| "文件名无效")?.into());
    }
    Ok((dir, urls))
}
pub(super) fn wake(hub: &Hub) {
    if let Some(t) = hub.worker.get() {
        t.unpark();
    }
}
pub(super) fn run(hub: &Arc<Hub>) -> Result<()> {
    let mut clip = Clipboard::open()?;
    let _ = hub.worker.set(thread::current());
    while !hub.stopped.load(Relaxed) {
        while let Some(event) = clip.x.poll_for_event()? {
            match event {
                Event::XfixesSelectionNotify(e)
                    if e.owner != clip.window && e.owner == clip.owner()? =>
                {
                    let previous = hub.current.lock().unwrap().take();
                    if e.owner != 0 && clip.local(e.owner, hub).unwrap_or(false) {
                        *hub.current.lock().unwrap() = previous;
                    } else {
                        clip.files.take();
                    }
                }
                Event::SelectionRequest(r) => {
                    let current = hub.current.lock().unwrap().clone();
                    if !current.is_some_and(|s| {
                        matches!(s.origin, Origin::Remote(_))
                            && clip
                                .serve(r, &s)
                                .inspect_err(|_e| debug_log!("剪贴板请求失败：{_e}"))
                                .is_ok()
                    }) {
                        let _ = clip.x.respond(r, 0);
                    }
                }
                _ => {}
            }
        }
        let next = hub.incoming.lock().unwrap().take();
        if let Some(s) = next
            && s.usable()
            && !hub
                .current
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.offer.id == s.offer.id)
        {
            clip.x
                .set_selection_owner(clip.window, clip.selection, 0u32)?
                .check()?;
            if clip.owner()? == clip.window {
                clip.files.take();
                hub.publish(s)?;
            }
        }
        if hub
            .current
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| !s.usable())
        {
            hub.current.lock().unwrap().take();
            clip.files.take();
            if clip.owner()? == clip.window {
                clip.x
                    .set_selection_owner(0u32, clip.selection, 0u32)?
                    .check()?;
            }
        }
        thread::park_timeout(Duration::from_millis(25));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copied_files_reject_links_and_replacements() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().canonicalize()?;
        let file = base.join("原件");
        let link = base.join("链接");
        fs::write(&file, b"abc")?;
        std::os::unix::fs::symlink(&file, &link)?;
        let mut local = Local::default();
        let mut items = vec![];
        let mut limit = 16;
        assert!(local.collect(&link, &base, &mut items, &mut limit).is_err());
        local.collect(&file, &base, &mut items, &mut limit)?;
        fs::rename(&file, base.join("旧文件"))?;
        fs::write(file, b"xyz")?;
        assert!(local.read(0, &items[0], 0, &mut [0; 3]).is_err());
        Ok(())
    }

    #[test]
    fn windows_formats_round_trip() -> Result<()> {
        for (kind, data) in [
            (Kind::Text, "中文 🍎\ntext"),
            (Kind::Html, "<b>漢字</b>"),
            (Kind::Rtf, "{\\rtf1 hello}"),
            (Kind::Png, "\0PNG\0"),
        ] {
            assert_eq!(
                decode(kind, encode(kind, data.as_bytes().to_vec())?)?,
                data.as_bytes()
            );
        }
        assert_eq!(encode(Kind::Text, b"a\nb".to_vec())?, b"a\0\r\0\n\0b\0\0\0");
        Ok(())
    }
}

#[cfg(test)]
fn wait_for_offer(hub: &Hub, id: u64) -> Result<()> {
    // 桌面可能仍在持有前一份剪贴板，必须等到本次清单安装完成。
    for _ in 0..100 {
        if hub
            .current
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.offer.id == id)
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err("未收到远端剪贴板".into())
}

#[cfg(test)]
#[test]
#[ignore = "仅在隔离 Xvfb 中运行，替换测试剪贴板"]
fn x11_clipboard_bidirectional() -> Result<()> {
    use super::super::link::tests::clipboard_pair;
    assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
    let (a, b) = clipboard_pair();
    let left = Service(Hub::new(true, 16));
    let right = Service::new(false, 16);
    left.attach(&a);
    right.attach(&b);
    let x = X::open()?;
    let w = x.hidden()?;
    let selection = x.atom("CLIPBOARD")?;
    let text = "A中文\n".repeat(16000);
    let data = encode(Kind::Text, text.as_bytes().to_vec())?;
    let offer = Offer {
        id: 234,
        items: vec![Item {
            kind: Kind::Text,
            name: String::new(),
            size: data.len() as u64,
        }],
    };
    let local = Local {
        data: vec![data],
        ..Default::default()
    };
    left.0
        .publish(left.0.source(offer, Origin::Local(local)).unwrap())?;
    wait_for_offer(&right.0, 234)?;
    assert_eq!(
        x.convert(w, selection, x.atom("UTF8_STRING")?, MAX_DATA)?,
        text.as_bytes()
    );
    let mut clip = arboard::Clipboard::new()?;
    clip.set_text("本机\n复制")?;
    for _ in 0..100 {
        if left.0.incoming.lock().unwrap().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let s = left
        .0
        .incoming
        .lock()
        .unwrap()
        .take()
        .ok_or("未收到 X11 剪贴板")?;
    let mut data = vec![0; s.offer.items[0].size as usize];
    s.read_at(0, 0, &mut data)?;
    assert_eq!(decode(Kind::Text, data)?, "本机\n复制".as_bytes());
    a.close();
    b.close();
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "仅在隔离 Xvfb 中运行，接收远端文件剪贴板"]
fn x11_controller_pastes_remote_files() -> Result<()> {
    use super::super::link::tests::clipboard_pair;
    assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
    let (a, b) = clipboard_pair();
    let controller = Service::new(true, 16);
    let peer = Service(Hub::new(false, 16));
    controller.attach(&a);
    peer.attach(&b);
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    fs::create_dir_all(base.join("测试 目录/空目录"))?;
    let content = vec![39; BLOCK + 123];
    fs::write(base.join("测试 目录/文件.txt"), &content)?;
    fs::write(base.join("a #1.txt"), "hello")?;
    let mut local = Local::default();
    let mut items = vec![];
    let mut remaining = peer.0.limit;
    for name in ["测试 目录", "a #1.txt"] {
        local.collect(&base.join(name), &base, &mut items, &mut remaining)?;
    }
    let offer = Offer { id: 235, items };
    peer.0
        .publish(peer.0.source(offer, Origin::Local(local)).unwrap())?;
    let x = X::open()?;
    let w = x.hidden()?;
    let selection = x.atom("CLIPBOARD")?;
    wait_for_offer(&controller.0, 235)?;
    let read = |target| x.convert(w, selection, x.atom(target)?, MAX_LIST);
    let gnome = String::from_utf8(read("x-special/gnome-copied-files")?)?;
    let uris = String::from_utf8(read("text/uri-list")?)?;
    let paths: Vec<_> = uris
        .lines()
        .map(|u| Url::parse(u).unwrap().to_file_path().unwrap())
        .collect();
    assert_eq!(
        gnome,
        format!("copy\n{}", uris.lines().collect::<Vec<_>>().join("\n"))
    );
    assert_eq!(paths.len(), 2);
    assert_eq!(fs::read(paths[0].join("文件.txt"))?, content);
    assert!(paths[0].join("空目录").is_dir());
    assert_eq!(fs::read(&paths[1])?, b"hello");
    // 模拟桌面剪贴板管理器接管同一份 URI 清单，随后再换成新的文本。
    let mut clipboard = arboard::Clipboard::new()?;
    clipboard.set().file_list(&paths)?;
    thread::sleep(Duration::from_millis(150));
    assert_eq!(fs::read(&paths[1])?, b"hello");
    assert!(peer.0.incoming.lock().unwrap().is_none());
    clipboard.set_text("next")?;
    for _ in 0..100 {
        if !paths[0].exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!paths[0].exists());
    a.close();
    b.close();
    Ok(())
}
