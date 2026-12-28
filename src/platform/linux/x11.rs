//! UI 和输入线程各自复用 X 连接。需要 grab 或持有 selection 的任务独占连接。
use crate::Result;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::OnceCell;
use x11rb::{connection::Connection, protocol::xproto::*, rust_connection::RustConnection};

pub(crate) struct X {
    pub root: Window,
    pub screen: usize,
    conn: RustConnection,
    atoms: std::cell::RefCell<std::collections::HashMap<String, Atom>>,
}

impl std::ops::Deref for X {
    type Target = RustConnection;
    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

pub(crate) fn with<T>(f: impl FnOnce(&X) -> Result<T>) -> Result<T> {
    thread_local! {static CONNECTION: OnceCell<X> = const {OnceCell::new()};}
    CONNECTION.with(|c| {
        if c.get().is_none() {
            let _ = c.set(X::open()?);
        }
        f(c.get().unwrap())
    })
}

pub(crate) fn id(w: &slint::winit_030::winit::window::Window) -> Result<Window> {
    match w.window_handle()?.as_raw() {
        RawWindowHandle::Xlib(h) => Ok(h.window.try_into()?),
        RawWindowHandle::Xcb(h) => Ok(h.window.get()),
        _ => Err("此操作需要 X11 桌面".into()),
    }
}

impl X {
    pub fn open() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        Ok(Self {
            root,
            screen,
            conn,
            atoms: Default::default(),
        })
    }
    pub fn atom(&self, name: &str) -> Result<Atom> {
        if let Some(&atom) = self.atoms.borrow().get(name) {
            return Ok(atom);
        }
        let atom = self.intern_atom(false, name.as_bytes())?.reply()?.atom;
        self.atoms.borrow_mut().insert(name.to_owned(), atom);
        Ok(atom)
    }
    pub fn property(&self, w: Window, name: &str) -> Result<GetPropertyReply> {
        Ok(self
            .get_property(false, w, self.atom(name)?, AtomEnum::ANY, 0, 16384)?
            .reply()?)
    }
    pub fn value(&self, w: Window, name: &str) -> Result<Option<u32>> {
        Ok(self.property(w, name)?.value32().and_then(|mut v| v.next()))
    }
    pub fn input_region(&self, w: Window, rects: &[Rectangle]) -> Result<()> {
        use x11rb::protocol::shape::{ConnectionExt, SK, SO};
        self.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, w, 0, 0, rects)?
            .check()?;
        Ok(())
    }
    pub fn pointer(&self) -> Result<QueryPointerReply> {
        Ok(self.query_pointer(self.root)?.reply()?)
    }
    pub fn fake(&self, kind: u8, code: u8, x: i16, y: i16) -> Result<()> {
        use x11rb::protocol::xtest::ConnectionExt;
        self.xtest_fake_input(kind, code, 0, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }

    pub fn wait(&self, millis: i32) -> Result<()> {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: self.stream().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut fd, 1, millis) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e.into());
            }
        }
        Ok(())
    }

    pub fn hidden(&self) -> Result<Window> {
        let w = self.generate_id()?;
        self.create_window(
            0,
            w,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok(w)
    }

    // X11 selection 的 INCR 协议使用删除属性作为下一块的确认。
    pub fn convert(
        &self,
        w: Window,
        selection: Atom,
        target: Atom,
        limit: usize,
    ) -> Result<Vec<u8>> {
        use x11rb::protocol::Event;
        let property = self.atom("_ZHUOQUE_DATA")?;
        let incr = self.atom("INCR")?;
        self.convert_selection(w, selection, target, property, 0u32)?;
        self.flush()?;
        let mut data = vec![];
        let mut chunks = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            match self.poll_for_event()? {
                None => {
                    self.wait(30)?;
                    continue;
                }
                Some(Event::SelectionNotify(e)) if e.requestor == w && e.target == target => {
                    if e.property != property {
                        return Err("无法读取所选格式".into());
                    }
                }
                Some(Event::PropertyNotify(e))
                    if chunks
                        && e.window == w
                        && e.atom == property
                        && e.state == Property::NEW_VALUE => {}
                _ => continue,
            }
            let reply = self
                .get_property(
                    true,
                    w,
                    property,
                    AtomEnum::ANY,
                    0,
                    limit.div_ceil(4) as u32,
                )?
                .reply()?;
            if reply.type_ == incr && !chunks {
                chunks = true;
                continue;
            }
            if reply.bytes_after != 0 || reply.value.len() > limit - data.len() {
                return Err("数据过大".into());
            }
            if !chunks {
                return Ok(reply.value);
            }
            if reply.value.is_empty() {
                return Ok(data);
            }
            data.extend_from_slice(&reply.value);
        }
        Err("读取选择内容超时".into())
    }
    pub fn respond(&self, r: SelectionRequestEvent, property: Atom) -> Result<()> {
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property,
        };
        self.send_event(false, r.requestor, EventMask::NO_EVENT, reply)?;
        self.flush()?;
        Ok(())
    }
}
