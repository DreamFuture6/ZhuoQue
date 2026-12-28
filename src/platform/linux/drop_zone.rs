//! Xdnd 代理接收文本及整组 URI。忽略代理的文件管理器仍可走 winit 的文件回调。
use super::{DropZone, Entry, Zone, hover};
use crate::{
    Result,
    platform::x11::{self, X},
};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use url::Url;
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

struct Drag {
    formats: [Atom; 3],
    bytes: Vec<u8>,
    target: Window,
    accepted: bool,
    dropped: Option<Instant>,
}
struct Proxy {
    x: X,
    window: Window,
    proxy: Window,
    selection: Atom,
    copy: Atom,
    files: Atom,
    text: [Atom; 3],
    incoming: Option<(Window, Atom)>,
    outgoing: Option<Drag>,
}

pub(super) fn register(
    w: &slint::winit_030::winit::window::Window,
    ui: &DropZone,
    zone: &Rc<Zone>,
) -> Result<()> {
    let x = X::open()?;
    let window = x11::id(w)?;
    let proxy = x.hidden()?;
    let prop = x.atom("XdndProxy")?;
    let aware = x.atom("XdndAware")?;
    for id in [proxy, window] {
        x.change_property32(PropMode::REPLACE, id, aware, AtomEnum::ATOM, &[5])?
            .check()?;
        x.change_property32(PropMode::REPLACE, id, prop, AtomEnum::WINDOW, &[proxy])?
            .check()?;
    }
    let state = Rc::new(RefCell::new(Proxy::new(x, window, proxy)?));
    let timer = Timer::default();
    let (weak, handle, owner) = (ui.as_weak(), state.clone(), zone.clone());
    timer.start(TimerMode::Repeated, Duration::from_millis(20), move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut proxy = handle.borrow_mut();
        if let Err(_e) = proxy.poll(&ui, &owner) {
            debug_log!("拖放已取消：{_e}");
            ui.set_outgoing(-1);
            ui.set_external(-1);
            proxy.outgoing = None;
        }
    });
    let (weak, owner) = (ui.as_weak(), zone.clone());
    ui.on_drag_out(move |index| {
        let _keep_alive = &timer;
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let mut grid = owner.grid.borrow_mut();
        grid.prune_at(index as usize);
        let Some(entry) = grid.0.get(index as usize).and_then(Option::as_ref) else {
            return false;
        };
        match state.borrow_mut().begin(entry) {
            Ok(()) => {
                ui.set_outgoing(index);
                true
            }
            Err(e) => {
                crate::utils::notify("拖出失败", &e.to_string());
                false
            }
        }
    });
    Ok(())
}

// KVM 从控制通道取得松开或取消状态，沿用拖拽区的 Xdnd 复制协议。
pub(crate) fn drag_files(
    paths: impl Fn() -> Result<Vec<std::path::PathBuf>>,
    finish: impl Fn() -> Option<bool>,
) -> Result<()> {
    let x = X::open()?;
    let proxy = x.hidden()?;
    x.change_property32(
        PropMode::REPLACE,
        proxy,
        x.atom("XdndAware")?,
        AtomEnum::ATOM,
        &[5],
    )?
    .check()?;
    let db = x11rb::resource_manager::new_from_default(&*x)?;
    let theme = x11rb::cursor::Handle::new(&*x, x.screen, &db)?.reply()?;
    let copy = theme.load_cursor(&*x, "copy")?;
    let default = theme.load_cursor(&*x, "default")?;
    let mut cursor = default;
    if x.grab_pointer(
        false,
        x.root,
        EventMask::BUTTON_RELEASE,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
        0u32,
        cursor,
        0u32,
    )?
    .reply()?
    .status
        != GrabStatus::SUCCESS
    {
        return Err("无法接管拖放光标".into());
    }
    let mut state = Proxy::new(x, proxy, proxy)?;
    state.begin(&Entry::Files(Vec::new()))?;
    let mut loaded = false;
    let mut released = None;
    loop {
        while let Some(event) = state.x.poll_for_event()? {
            match event {
                Event::ClientMessage(e) => {
                    let [src, flags, _, _, action] = e.data.as_data32();
                    if let Some(d) = state.outgoing.as_mut()
                        && src == d.target
                    {
                        if e.type_ == state.x.atom("XdndStatus")? {
                            d.accepted = flags & 1 != 0 && action == state.copy;
                        } else if e.type_ == state.x.atom("XdndFinished")? {
                            return Ok(());
                        }
                    }
                }
                Event::SelectionClear(_) => return Ok(()),
                Event::SelectionRequest(r) => {
                    if !loaded && r.target == state.files && r.selection == state.selection {
                        let paths = paths()?;
                        let bytes = file_list(&paths)?;
                        if bytes.len() + 64 > state.x.maximum_request_bytes() {
                            return Err("拖放清单太大".into());
                        }
                        state.outgoing.as_mut().unwrap().bytes = bytes;
                        loaded = true;
                    }
                    state.respond(r)?;
                }
                _ => {}
            }
        }
        let mut d = state.outgoing.take().unwrap();
        let end = finish();
        if end == Some(false) || state.x.query_keymap()?.reply()?.keys[1] & 2 != 0 {
            if d.target != 0 {
                state.send(d.target, "XdndLeave", [proxy, 0, 0, 0, 0])?;
            }
            return Ok(());
        }
        // 快速松开时先给目标一次 XdndStatus 应答机会。
        let drop = end.is_some()
            && (d.accepted
                || released.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_millis(150));
        if !state.position(&mut d, Some(drop))? {
            return Ok(());
        }
        let next = if d.accepted { copy } else { default };
        if cursor != next {
            state
                .x
                .change_active_pointer_grab(next, 0u32, EventMask::BUTTON_RELEASE)?
                .check()?;
            cursor = next;
        }
        state.outgoing = Some(d);
        state.x.wait(12)?;
    }
}

fn file_list(paths: &[std::path::PathBuf]) -> Result<Vec<u8>> {
    let mut list = String::new();
    for path in paths {
        list.push_str(Url::from_file_path(path).map_err(|_| "路径无效")?.as_str());
        list.push_str("\r\n");
    }
    Ok(list.into_bytes())
}

impl Proxy {
    fn new(x: X, window: Window, proxy: Window) -> Result<Self> {
        Ok(Proxy {
            proxy,
            window,
            selection: x.atom("XdndSelection")?,
            copy: x.atom("XdndActionCopy")?,
            files: x.atom("text/uri-list")?,
            text: [
                x.atom("UTF8_STRING")?,
                x.atom("text/plain;charset=utf-8")?,
                x.atom("text/plain")?,
            ],
            x,
            incoming: None,
            outgoing: None,
        })
    }
    fn respond(&self, r: SelectionRequestEvent) -> Result<()> {
        let mut prop = 0;
        if let Some(d) = &self.outgoing
            && r.selection == self.selection
            && d.formats.contains(&r.target)
            && r.target != 0
        {
            prop = if r.property == 0 {
                r.target
            } else {
                r.property
            };
            self.x
                .change_property8(PropMode::REPLACE, r.requestor, prop, r.target, &d.bytes)?
                .check()?;
        }
        self.x.respond(r, prop)?;
        Ok(())
    }
    fn begin(&mut self, entry: &Entry) -> Result<()> {
        let (formats, bytes) = match entry {
            Entry::Text(t) => (self.text, t.as_bytes().to_vec()),
            Entry::Files(paths) => ([self.files, 0, 0], file_list(paths)?),
        };
        if bytes.len() + 64 > self.x.maximum_request_bytes() {
            return Err("拖放内容过大".into());
        }
        self.x
            .set_selection_owner(self.proxy, self.selection, 0u32)?
            .check()?;
        self.outgoing = Some(Drag {
            formats,
            bytes,
            target: 0,
            accepted: false,
            dropped: None,
        });
        Ok(())
    }
    fn send(&self, w: Window, name: &str, words: [u32; 5]) -> Result<()> {
        let target = if matches!(name, "XdndStatus" | "XdndFinished") {
            w
        } else {
            self.x
                .property(w, "XdndProxy")?
                .value32()
                .and_then(|mut v| v.next())
                .filter(|&p| p != 0)
                .unwrap_or(w)
        };
        self.x.send_event(
            false,
            target,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, w, self.x.atom(name)?, words),
        )?;
        self.x.flush()?;
        Ok(())
    }
    fn position(&self, drag: &mut Drag, release: Option<bool>) -> Result<bool> {
        if let Some(at) = drag.dropped {
            return Ok(at.elapsed() < Duration::from_secs(5));
        }
        let p = self.x.pointer()?;
        if release.unwrap_or_else(|| !p.mask.contains(KeyButMask::BUTTON1)) {
            if drag.target == 0 {
                return Ok(false);
            }
            if !drag.accepted {
                self.send(drag.target, "XdndLeave", [self.proxy, 0, 0, 0, 0])?;
                return Ok(false);
            }
            self.send(drag.target, "XdndDrop", [self.proxy, 0, 0, 0, 0])?;
            drag.dropped = Some(Instant::now());
            return Ok(true);
        }
        let mut target = p.child;
        for _ in 0..16 {
            if target == 0 || !self.x.property(target, "XdndAware")?.value.is_empty() {
                break;
            }
            target = self.x.query_pointer(target)?.reply()?.child;
        }
        if target != drag.target {
            if drag.target != 0 {
                self.send(drag.target, "XdndLeave", [self.proxy, 0, 0, 0, 0])?;
            }
            drag.target = target;
            drag.accepted = false;
            if target != 0 {
                let [a, b, c] = drag.formats;
                self.send(target, "XdndEnter", [self.proxy, 5 << 24, a, b, c])?;
            }
        }
        if target != 0 {
            let xy = (u32::from(p.root_x as u16) << 16) | u32::from(p.root_y as u16);
            self.send(target, "XdndPosition", [self.proxy, 0, xy, 0, self.copy])?;
        }
        Ok(true)
    }
    fn poll(&mut self, ui: &DropZone, zone: &Zone) -> Result<()> {
        while let Some(event) = self.x.poll_for_event()? {
            match event {
                Event::ClientMessage(e) => self.message(e, ui, zone)?,
                Event::SelectionClear(_) => {
                    self.outgoing = None;
                    ui.set_outgoing(-1);
                }
                Event::SelectionRequest(r) => {
                    self.respond(r)?;
                }
                _ => {}
            }
        }
        if let Some(mut d) = self.outgoing.take() {
            if self.position(&mut d, None)? {
                self.outgoing = Some(d)
            } else {
                ui.set_outgoing(-1);
                ui.set_drag_index(-1);
                if self.x.get_selection_owner(self.selection)?.reply()?.owner == self.proxy {
                    self.x
                        .set_selection_owner(0u32, self.selection, 0u32)?
                        .check()?;
                }
            }
        }
        Ok(())
    }
    fn message(&mut self, e: ClientMessageEvent, ui: &DropZone, zone: &Zone) -> Result<()> {
        let [src, flags, a, b, c] = e.data.as_data32();
        let x = &self.x;
        if e.type_ == x.atom("XdndStatus")? {
            if let Some(d) = &mut self.outgoing
                && src == d.target
            {
                d.accepted = flags & 1 != 0 && c == self.copy;
            }
        } else if e.type_ == x.atom("XdndFinished")? {
            if self.outgoing.as_ref().is_some_and(|d| src == d.target) {
                self.outgoing = None;
                ui.set_outgoing(-1);
                ui.set_drag_index(-1);
                if x.get_selection_owner(self.selection)?.reply()?.owner == self.proxy {
                    x.set_selection_owner(0u32, self.selection, 0u32)?.check()?;
                }
            }
        } else if e.type_ == x.atom("XdndEnter")? {
            let types = if flags & 1 == 0 {
                vec![a, b, c]
            } else {
                x.property(src, "XdndTypeList")?
                    .value32()
                    .into_iter()
                    .flatten()
                    .collect()
            };
            self.incoming = std::iter::once(self.files)
                .chain(self.text)
                .find(|t| types.contains(t))
                .map(|format| (src, format));
        } else if e.type_ == x.atom("XdndLeave")? {
            self.incoming = None;
            ui.set_external(-1);
            ui.set_drag_index(-1);
        } else if e.type_ == x.atom("XdndPosition")? {
            let allowed = self.incoming.is_some_and(|(id, format)| {
                id == src
                    && hover(
                        ui,
                        (a >> 16) as i16 as i32,
                        a as i16 as i32,
                        format == self.files,
                    ) >= 0
            });
            self.send(
                src,
                "XdndStatus",
                [
                    self.window,
                    2 + u32::from(allowed),
                    0,
                    0,
                    if allowed { self.copy } else { 0 },
                ],
            )?;
        } else if e.type_ == x.atom("XdndDrop")? {
            let mut accepted = false;
            if let Some((id, format)) = self.incoming.take()
                && id == src
            {
                if src == self.proxy {
                    ui.invoke_finish_drag();
                    accepted = true;
                } else if ui.get_external() >= 0 {
                    let request = X::open()?;
                    if let Ok(bytes) =
                        request.convert(request.hidden()?, self.selection, format, 16 << 20)
                        && let Ok(text) = std::str::from_utf8(&bytes)
                    {
                        let entry = if format == self.files {
                            Entry::Files(
                                text.lines()
                                    .filter_map(|s| Url::parse(s).ok())
                                    .filter(|u| u.scheme() == "file")
                                    .filter_map(|u| u.to_file_path().ok())
                                    .collect(),
                            )
                        } else {
                            Entry::Text(text.trim_end_matches('\0').to_owned())
                        };
                        accepted = zone.receive(ui, entry);
                    }
                }
            }
            ui.set_external(-1);
            self.send(
                src,
                "XdndFinished",
                [
                    self.window,
                    accepted.into(),
                    if accepted { self.copy } else { 0 },
                    0,
                    0,
                ],
            )?;
        }
        Ok(())
    }
}
