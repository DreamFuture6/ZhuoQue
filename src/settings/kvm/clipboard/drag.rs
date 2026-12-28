//! 拖放只在实际穿屏的两端传清单，文件内容沿用剪贴板的分块读取，互不覆盖。
use super::super::{self as kvm, Key, Point, Session, input};
use super::*;
use std::{
    collections::VecDeque,
    sync::atomic::AtomicU8,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
pub(super) enum Message {
    Probe(u64),
    Files(Offer),
    End(u64, bool),
}

#[derive(Default)]
pub(in crate::settings::kvm) struct Port {
    queue: Mutex<VecDeque<Message>>,
    files: Mutex<Option<Arc<Source>>>,
}

impl Port {
    pub(super) fn receive(&self, controller: bool, message: Message) -> Result<()> {
        let mut queue = self.queue.lock().unwrap();
        if queue.len() >= 8
            || controller && matches!(message, Message::Probe(_) | Message::End(_, true))
        {
            return Err("拖放请求无效".into());
        }
        queue.push_back(message);
        Ok(())
    }

    fn clear(&self, id: u64) {
        self.files.lock().unwrap().take_if(|s| s.offer.id == id);
    }

    pub(super) fn source(&self, id: u64) -> Option<Arc<Source>> {
        self.files
            .lock()
            .unwrap()
            .as_ref()
            .filter(|s| s.offer.id == id)
            .cloned()
    }
}

impl Peer {
    fn send_files(&self, source: &Arc<Source>) -> Result<()> {
        let port = self.drag.as_ref().ok_or("对端不支持跨屏拖放")?;
        port.files.lock().unwrap().replace(source.clone());
        self.send_drag(&Message::Files(source.offer.clone()))
    }
}

struct Crossing {
    id: u64,
    from: Option<Key>,
    to: Option<Key>,
    pos: Point,
    delta: Point,
    started: Instant,
}

struct Probe {
    id: u64,
    owner: usize,
    at: Point,
}

fn cursor() -> Option<Point> {
    let slint::WindowPosition::Physical(p) = crate::platform::pin::cursor_position().ok()? else {
        return None;
    };
    Some((p.x, p.y))
}

impl Crossing {
    fn still_at_edge(&self, id: u64, layout: &kvm::Layout, at: Point, desk: usize) -> bool {
        self.id == id
            && self.from.is_none()
            && layout.enter(at, self.delta).is_some_and(|(d, _)| d == desk)
    }

    // 交接前原生拖放已结束，切屏被拒绝时仍需在原屏恢复文件。
    fn landed(&mut self, actual: Option<Key>, previous_held: bool) -> bool {
        if actual == self.to {
            return true;
        }
        if actual != self.from || previous_held {
            return false;
        }
        self.to = actual;
        true
    }
}

pub(super) const HELD: u8 = 0;
pub(super) const DROP: u8 = 1;
pub(super) const CANCEL: u8 = 2;

struct Native {
    id: u64,
    action: Arc<AtomicU8>,
    #[cfg(windows)]
    thread: u32,
    // 目标程序可能在 Drop 返回后才读取路径。
    _files: Arc<Files>,
}

impl Native {
    fn finish(&self, drop: bool) {
        if self
            .action
            .compare_exchange(HELD, if drop { DROP } else { CANCEL }, Relaxed, Relaxed)
            .is_ok()
        {
            #[cfg(windows)]
            ole::wake_drag(self.thread, false);
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.finish(false);
    }
}

#[derive(Default)]
pub(in crate::settings::kvm) struct State {
    pending: Option<Crossing>,
    probe: Option<Probe>,
    preparing: Option<thread::JoinHandle<std::result::Result<Arc<Source>, String>>>,
    ready: Option<Arc<Source>>,
    active: Option<(Crossing, Arc<Source>)>,
    native: Option<Native>,
    tried: bool,
    retry_after: Option<Instant>,
}

impl State {
    // 只重试未命中的探测。已取得清单、超限或用户取消时不重复读取文件。
    fn missed(&mut self, id: u64) {
        self.probe.take_if(|p| p.id == id);
        if let Some(c) = self.pending.take_if(|c| c.id == id) {
            self.retry_after = Some(c.started + Duration::from_millis(250));
            self.tried = false;
        }
    }

    fn can_probe(&self) -> bool {
        !self.tried && self.retry_after.is_none_or(|t| Instant::now() >= t)
    }
}

// 只有要求实际路径的应用才需要暂存副本。文件名和总大小在接收清单时统一验证。
#[derive(Default)]
pub(super) struct Files {
    cache: Mutex<Option<(tempfile::TempDir, Vec<PathBuf>)>>,
}

impl Files {
    pub(super) fn paths(&self, source: &Source, action: &AtomicU8) -> Result<Vec<PathBuf>> {
        if let Origin::Local(local) = &source.origin {
            return Ok(local
                .files
                .iter()
                .zip(&source.offer.items)
                .filter_map(|((p, _), item)| (!item.name.contains('\\')).then(|| p.clone()))
                .collect());
        }
        let mut cache = self.cache.lock().unwrap();
        if let Some((_, paths)) = &*cache {
            return Ok(paths.clone());
        }
        let (dir, paths) = source.write_files("zhuoque-drop-", || {
            if action.load(Relaxed) == CANCEL {
                return Err("已取消拖放".into());
            }
            Ok(())
        })?;
        *cache = Some((dir, paths.clone()));
        Ok(paths)
    }
}

fn collect(hub: &Hub, id: u64, paths: Vec<PathBuf>) -> Result<Arc<Source>> {
    let mut local = Local::default();
    let mut items = Vec::new();
    let mut remaining = hub.limit;
    for path in paths {
        #[cfg(windows)]
        if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        {
            return Err("只能拖放本地文件".into());
        }
        if !path.is_absolute() {
            return Err("文件路径无效".into());
        }
        local.collect(
            &path,
            path.parent().ok_or("不能拖放根目录")?,
            &mut items,
            &mut remaining,
        )?;
    }
    hub.source(Offer { id, items }, Origin::Local(local))
        .ok_or_else(|| "文件清单无效".into())
}

// Windows 的资源管理器与普通权限的主进程处于同一桌面权限级别。
pub(in crate::settings::kvm) fn probe(id: u64, at: Point) {
    thread::spawn(move || {
        let paths = ole::probe_drag(at).unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(m) = kvm::OWNER.with_borrow(std::rc::Weak::upgrade) {
                let _ = kvm::dispatch(&m, kvm::Command::DragFiles(id, paths));
            }
        });
    });
}

impl Session {
    fn drag_peer(&self, key: Key) -> Option<Arc<Peer>> {
        self.data_peer(key).filter(|p| p.drag.is_some())
    }

    fn desk_key(&self, desk: usize) -> Option<Key> {
        self.links.borrow().get(desk.checked_sub(1)?)?.key()
    }

    fn drag_pointer(&self) -> Option<Key> {
        self.pointer.get().and_then(|(d, _)| self.desk_key(d))
    }

    pub(in crate::settings::kvm) fn drag_in_progress(&self) -> bool {
        self.drag.borrow().active.is_some()
    }

    fn missed_probe(&self, id: u64) {
        self.drag.borrow_mut().missed(id);
        if !self.sender
            && let Some(peer) = self.desk_key(1).and_then(|k| self.drag_peer(k))
        {
            let _ = peer.send_drag(&Message::End(id, false));
        }
    }

    fn local_probe(&self, id: u64) {
        let (Some(owner), Some(at)) = (input::drag_owner(), cursor()) else {
            self.missed_probe(id);
            return;
        };
        self.drag.borrow_mut().probe = Some(Probe { id, owner, at });
        #[cfg(windows)]
        if kvm::REPORT.with(|r| {
            if let Some(send) = r.get() {
                send(kvm::State {
                    drag_probe: Some((id, at)),
                    receiving: !self.sender,
                    ..Default::default()
                });
                true
            } else {
                false
            }
        }) {
            return;
        }
        probe(id, at);
    }

    pub(in crate::settings::kvm) fn probe_drag(&self, desk: usize, pos: Point, delta: Point) {
        if !input::left_drag() {
            return;
        }
        let from = self.drag_pointer();
        let to = self.desk_key(desk);
        if from == to
            || [from, to]
                .into_iter()
                .flatten()
                .any(|k| self.drag_peer(k).is_none())
        {
            return;
        }
        // 在同一次按压中继续穿过下一条屏幕边，不重新探测或改写系统剪贴板。
        let mut drag = self.drag.borrow_mut();
        let active = drag.active.as_ref().map(|(_, s)| s.clone());
        let id = if let Some(source) = &active {
            source.offer.id
        } else {
            if !drag.can_probe() {
                return;
            }
            let Ok(id) = getrandom::u64() else { return };
            for link in self.links.borrow().iter() {
                link.live.escape.store(false, Relaxed);
            }
            drag.tried = true;
            id
        };
        drag.pending = Some(Crossing {
            id,
            from,
            to,
            pos,
            delta,
            started: Instant::now(),
        });
        drop(drag);
        if let Some(source) = active {
            #[cfg(target_os = "linux")]
            if from.is_none()
                && let Some(native) = &self.drag.borrow().native
            {
                // X11 的键鼠抓取与拖放互斥，先让原生循环释放指针。
                native.finish(false);
            }
            if let Err(e) = self.cross_files(source) {
                self.finish_drag(false);
                crate::utils::notify("无法继续拖放", &e.to_string());
            }
        } else if let Some(peer) = from.and_then(|k| self.drag_peer(k)) {
            let _ = peer.send_drag(&Message::Probe(id));
        } else {
            self.local_probe(id);
        }
    }

    pub(in crate::settings::kvm) fn drag_files(&self, id: u64, paths: Vec<PathBuf>) {
        if self.drag.borrow().probe.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        if paths.is_empty() || !self.can_handoff(id) {
            self.missed_probe(id);
            return;
        }
        let Some(hub) = self.clipboard.borrow().as_ref().map(|s| s.0.clone()) else {
            return;
        };
        self.drag.borrow_mut().preparing = Some(thread::spawn(move || {
            collect(&hub, id, paths).map_err(|e| e.to_string())
        }));
    }

    fn can_handoff(&self, id: u64) -> bool {
        let drag = self.drag.borrow();
        let (Some(probe), Some(p)) = (&drag.probe, cursor()) else {
            return false;
        };
        if probe.id != id
            || input::drag_owner() != Some(probe.owner)
            || !input::left_drag()
            || !input::desktop_active()
            || input::escape_down()
        {
            return false;
        }
        if !self.sender {
            // 等待交接时控制端不再向旧设备发送位移，指针移动说明拖动已折返。
            return p == probe.at
                && self
                    .links
                    .borrow()
                    .first()
                    .is_some_and(|l| l.live.left.load(Relaxed))
                && self.desk_key(1).and_then(|k| self.drag_peer(k)).is_some();
        }
        let Some(c) = &drag.pending else { return false };
        let Some(key) = c.to else { return false };
        let Some(i) = self.index(key) else {
            return false;
        };
        if self.pointer.get().is_some() || self.drag_peer(key).is_none() {
            return false;
        }
        let at = (p.0 - self.desktop.0, p.1 - self.desktop.1);
        #[cfg(windows)]
        let pos = kvm::POINT { x: p.0, y: p.1 };
        #[cfg(target_os = "linux")]
        let pos = at;
        c.still_at_edge(id, &self.layout.borrow(), at, i + 1) && kvm::native::can_switch_screen(pos)
    }

    fn native_drag(&self, source: Arc<Source>) {
        #[cfg(windows)]
        {
            // 文件清单和进入屏幕的通知走不同通道，先交还光标再由 Shell 接管。
            if !self.sender
                && let Some(link) = self.links.borrow().first()
            {
                link.cancel_cursor_hide();
            }
            self.restore_cursor();
        }
        let id = source.offer.id;
        let action = Arc::new(AtomicU8::new(HELD));
        let files = Arc::new(Files::default());
        let (signal, cache) = (action.clone(), files.clone());
        let _worker = thread::spawn(move || {
            if let Err(e) = ole::start_drag(source, cache, signal.clone()) {
                crate::utils::notify("跨屏拖放失败", &e.to_string());
            }
            let _ = signal.compare_exchange(HELD, CANCEL, Relaxed, Relaxed);
        });
        self.drag.borrow_mut().native = Some(Native {
            id,
            action,
            #[cfg(windows)]
            thread: {
                use std::os::windows::io::AsRawHandle;
                unsafe {
                    windows_sys::Win32::System::Threading::GetThreadId(_worker.as_raw_handle())
                }
            },
            _files: files,
        });
    }

    fn cross_files(&self, source: Arc<Source>) -> Result<()> {
        let Some(mut pending) = self.drag.borrow_mut().pending.take() else {
            return Ok(());
        };
        if pending.id != source.offer.id
            || pending.from != self.drag_pointer()
            || !input::left_drag()
        {
            return Ok(());
        }
        let to = pending.to;
        let desk = if let Some(k) = to {
            self.index(k).ok_or("目标已断开")? + 1
        } else {
            0
        };
        let continuing = self.drag_in_progress();
        if let Some((from, _)) = self.pointer.get() {
            kvm::switch_desk(self, from, desk, pending.pos);
        } else {
            self.enter(pending.delta, true)?;
        }
        let actual = self.drag_pointer();
        let previous_held = continuing
            && (pending.from.is_some()
                || self
                    .drag
                    .borrow()
                    .native
                    .as_ref()
                    .is_some_and(|n| n.action.load(Relaxed) == HELD));
        if !pending.landed(actual, previous_held) {
            return Ok(());
        }
        if actual == to && continuing {
            // 切屏成功后才结束旧目标，不销毁源端文件清单。
            self.end_target(pending.from, pending.id, false);
        }
        self.drag.borrow_mut().active = Some((pending, source.clone()));
        if let Some(key) = actual {
            let peer = self.drag_peer(key).ok_or("目标已断开")?;
            peer.send_files(&source)?;
        } else {
            self.native_drag(source);
        }
        Ok(())
    }

    fn end_target(&self, target: Option<Key>, id: u64, dropped: bool) {
        if let Some(peer) = target.and_then(|k| self.drag_peer(k)) {
            let _ = peer.send_drag(&Message::End(id, dropped));
        } else if let Some(native) = &self.drag.borrow().native {
            native.finish(dropped);
        }
    }

    fn finish_drag(&self, dropped: bool) {
        let mut drag = self.drag.borrow_mut();
        drag.pending.take();
        drag.probe.take();
        drag.preparing.take();
        drag.ready.take();
        let Some((c, source)) = drag.active.take() else {
            return;
        };
        drop(drag);
        self.end_target(c.to, c.id, dropped);
        // 投放后仍可能有延迟读取，只有取消时才清理源端和中转清单。
        if dropped {
            return;
        }
        for link in self.links.borrow().iter() {
            if let Some(peer) = link.live.clipboard.get()
                && let Some(port) = &peer.drag
            {
                if source.originates_at(peer) {
                    let _ = peer.send_drag(&Message::End(c.id, false));
                }
                port.clear(c.id);
            }
        }
    }

    pub(in crate::settings::kvm) fn cancel_drag_for(&self, key: Key) {
        let involved = |c: &Crossing| [c.from, c.to].contains(&Some(key));
        let drag = self.drag.borrow();
        if drag.pending.as_ref().is_some_and(involved)
            || drag.active.as_ref().is_some_and(|(c, _)| involved(c))
        {
            drop(drag);
            self.finish_drag(false);
        }
    }

    fn message(&self, key: Key, peer: &Arc<Peer>, msg: Message) -> Result<()> {
        let port = peer.drag.as_ref().unwrap();
        let pending = |id| {
            self.drag
                .borrow()
                .pending
                .as_ref()
                .is_some_and(|c| c.id == id && c.from == Some(key))
        };
        match msg {
            Message::Probe(id) => {
                if self.links.borrow()[0].live.left.load(Relaxed) && input::left_drag() {
                    self.local_probe(id);
                } else {
                    self.missed_probe(id);
                }
            }
            Message::Files(offer) => {
                if self.sender && !pending(offer.id) {
                    return Ok(());
                }
                let Some(hub) = self.clipboard.borrow().as_ref().map(|s| s.0.clone()) else {
                    return Ok(());
                };
                let id = offer.id;
                let Some(source) = hub
                    .source(offer, Origin::Remote(Arc::downgrade(peer)))
                    .filter(|s| s.offer.items[0].kind.is_path())
                else {
                    let _ = peer.send_drag(&Message::End(id, false));
                    return Err("文件清单无效或超过剪贴板同步上限".into());
                };
                if self.sender {
                    self.cross_files(source)?;
                } else {
                    self.native_drag(port.source(id).unwrap_or(source));
                }
            }
            Message::End(id, drop) => {
                if self.sender && pending(id) {
                    self.missed_probe(id);
                } else if let Some(native) = &self.drag.borrow().native
                    && native.id == id
                {
                    native.finish(drop);
                } else if !drop {
                    port.clear(id);
                }
            }
        }
        Ok(())
    }

    fn drag_tick(&self) -> Result<()> {
        let mut events = Vec::new();
        for link in self.links.borrow().iter() {
            if let Some(key) = link.key()
                && let Some(peer) = link.live.clipboard.get()
                && let Some(port) = &peer.drag
            {
                let mut queue = port.queue.lock().unwrap();
                while let Some(msg) = queue.pop_front() {
                    events.push((key, peer.clone(), msg));
                }
            }
        }
        for (key, peer, msg) in events {
            self.message(key, &peer, msg)?;
        }
        let mut drag = self.drag.borrow_mut();
        drag.native.take_if(|n| n.action.load(Relaxed) == CANCEL);
        #[cfg(windows)]
        if let Some(native) = &drag.native
            && native.action.load(Relaxed) == HELD
        {
            ole::wake_drag(native.thread, true);
        }
        if self.sender && drag.tried {
            let escape = self
                .links
                .borrow()
                .iter()
                .any(|l| l.live.escape.swap(false, Relaxed))
                || self.pointer.get().is_none() && input::escape_down();
            let lost = drag.active.as_ref().is_some_and(|(c, source)| {
                c.to != self.drag_pointer()
                    || c.to.is_some_and(|k| self.drag_peer(k).is_none())
                    || !source.usable()
            });
            let held = input::left_drag();
            let timed_out = drag
                .pending
                .as_ref()
                .is_some_and(|p| p.started.elapsed() > Duration::from_secs(8));
            if escape || lost || !held || timed_out {
                drag.tried = held;
                drop(drag);
                self.finish_drag(!held && !escape && !lost && input::desktop_active());
                return Ok(());
            }
        } else if !self.sender
            && self.links.borrow().first().is_none_or(|l| {
                l.live
                    .clipboard
                    .get()
                    .is_none_or(|p| p.closed.load(Relaxed))
            })
        {
            *drag = State::default();
            return Ok(());
        }
        // 先让原应用结束拖放、释放鼠标捕获，再由目标系统接管。
        let handoff = drag.ready.take();
        let ready = drag.preparing.take_if(|worker| worker.is_finished());
        drop(drag);
        if let Some(source) = handoff
            && input::left_drag()
            && input::desktop_active()
        {
            if self.sender {
                self.cross_files(source)?;
            } else if let Some(peer) = self.desk_key(1).and_then(|k| self.drag_peer(k)) {
                peer.send_files(&source)?;
            }
        }
        if let Some(worker) = ready {
            let source = worker.join().map_err(|_| "拖放文件准备中断")??;
            if !self.can_handoff(source.offer.id) {
                self.missed_probe(source.offer.id);
                return Ok(());
            }
            if !input::cancel_native_drag() {
                self.finish_drag(false);
                return Ok(());
            }
            let mut drag = self.drag.borrow_mut();
            drag.probe = None;
            drag.ready = Some(source);
        }
        Ok(())
    }

    pub(in crate::settings::kvm) fn poll_drag(&self) {
        if let Err(e) = self.drag_tick() {
            self.finish_drag(false);
            crate::utils::notify("无法跨屏拖放", &e.to_string());
        }
    }
}

#[cfg(test)]
#[path = "../tests/drag.rs"]
mod tests;
