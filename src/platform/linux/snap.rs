//! 冻结截图前按堆叠顺序保存可见窗口，元素模式再向下检查原生子窗口。
use super::x11::{self, X};
use crate::{Capture, Result};
use slint::ComponentHandle;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use x11rb::protocol::xproto::*;

#[derive(Clone, Copy)]
struct Rect(i32, i32, i32, i32);
impl Rect {
    fn clip(self, b: Self) -> Option<Self> {
        let r = Self(
            self.0.max(b.0),
            self.1.max(b.1),
            self.2.min(b.2),
            self.3.min(b.3),
        );
        (r.0 < r.2 && r.1 < r.3).then_some(r)
    }
    fn contains(self, x: i32, y: i32) -> bool {
        (self.0..self.2).contains(&x) && (self.1..self.3).contains(&y)
    }
}

fn visible(x: &X, id: Window) -> Result<Rect> {
    let attrs = x.get_window_attributes(id)?.reply()?;
    if attrs.map_state != MapState::VIEWABLE || attrs.class == WindowClass::INPUT_ONLY {
        return Err("不可见".into());
    }
    let g = x.get_geometry(id)?.reply()?;
    let p = x.translate_coordinates(id, x.root, 0, 0)?.reply()?;
    let (a, b) = (p.dst_x as i32, p.dst_y as i32);
    Ok(Rect(a, b, a + g.width as i32, b + g.height as i32))
}
fn children(x: &X, w: Window) -> Result<Vec<(Window, Rect)>> {
    Ok(x.query_tree(w)?
        .reply()?
        .children
        .into_iter()
        .rev()
        .filter_map(|id| Some((id, visible(x, id).ok()?)))
        .collect())
}

pub(crate) struct Picker {
    windows: Vec<(Window, Rect)>,
    serial: AtomicUsize,
    tx: Option<mpsc::Sender<Query>>,
}
struct Query {
    picker: std::sync::Weak<Picker>,
    ui: slint::Weak<Capture>,
    screen: Rect,
    index: usize,
    point: (i32, i32),
    serial: usize,
}
impl Picker {
    pub fn new(elements: bool) -> Arc<Self> {
        let windows = x11::with(|x| children(x, x.root)).unwrap_or_default();
        let tx = elements.then(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || inspect(rx));
            tx
        });
        Arc::new(Self {
            windows,
            tx,
            serial: AtomicUsize::new(0),
        })
    }
    fn preview(&self, ui: &Capture, index: usize, screen: Rect, bounds: Rect) {
        let Some(r) = bounds.clip(screen) else { return };
        if self.windows[..index]
            .iter()
            .any(|(_, b)| b.clip(r).is_some())
        {
            return ui.invoke_preview(0., 0., 0., 0.);
        }
        let x = |p| (p - screen.0) as f32 / (screen.2 - screen.0) as f32;
        let y = |p| (p - screen.1) as f32 / (screen.3 - screen.1) as f32;
        ui.invoke_preview(x(r.0), y(r.1), x(r.2), y(r.3));
    }
    pub fn bind(self: &Arc<Self>, ui: &Capture, left: i32, top: i32, w: u32, h: u32) {
        let picker = self.clone();
        let weak = ui.as_weak();
        let screen = Rect(left, top, left + w as i32, top + h as i32);
        let last = std::cell::Cell::new(None);
        ui.on_probe(move |u, v| {
            let Some(ui) = weak.upgrade() else { return };
            let serial = picker.serial.fetch_add(1, Relaxed) + 1;
            let px = left + (u * w as f32) as i32;
            let py = top + (v * h as f32) as i32;
            let Some((index, &(_, bounds))) = picker
                .windows
                .iter()
                .enumerate()
                .find(|(_, (_, b))| b.contains(px, py))
            else {
                last.set(None);
                return ui.invoke_preview(0., 0., 0., 0.);
            };
            if last.replace(Some(index)) != Some(index) || !ui.get_over_preview() {
                picker.preview(&ui, index, screen, bounds);
            }
            if let Some(tx) = &picker.tx {
                let _ = tx.send(Query {
                    picker: Arc::downgrade(&picker),
                    ui: weak.clone(),
                    screen,
                    index,
                    point: (px, py),
                    serial,
                });
            }
        });
    }
}

// 控件查询放在截图线程之外。只保留最近一次命中，避免慢应用拖住鼠标。
fn inspect(rx: mpsc::Receiver<Query>) {
    let Ok(x) = X::open() else { return };
    let bus = accessibility().ok();
    let mut cache = HashMap::new();
    while let Ok(mut q) = rx.recv() {
        for newer in rx.try_iter() {
            q = newer;
        }
        let Some(picker) = q.picker.upgrade() else {
            break;
        };
        let (mut target, mut bounds) = picker.windows[q.index];
        let (px, py) = q.point;
        let mut pid = None;
        for _ in 0..20 {
            let (owner, list) = cache.entry(target).or_insert_with(|| {
                let owner = x
                    .property(target, "_NET_WM_PID")
                    .ok()
                    .and_then(|v| v.value32()?.next());
                (owner, children(&x, target).unwrap_or_default())
            });
            pid = owner.or(pid);
            let Some(&(child, r)) = list.iter().find(|(_, r)| r.contains(px, py)) else {
                break;
            };
            let Some(clipped) = r.clip(bounds) else { break };
            bounds = clipped;
            target = child;
        }
        if let (Some((bus, apps)), Some(pid)) = (&bus, pid)
            && let Some(app) = apps.get(&pid)
            && let Ok(rect) = control(bus, app, px, py)
            && let Some(r) = rect.clip(bounds)
        {
            bounds = r;
        }
        let _ = q.ui.upgrade_in_event_loop(move |ui| {
            if let Some(p) = q.picker.upgrade()
                && p.serial.load(Relaxed) == q.serial
            {
                p.preview(&ui, q.index, q.screen, bounds);
            }
        });
    }
}

use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::OwnedObjectPath,
};
type Node = (String, OwnedObjectPath);
fn nodes(bus: &Connection, node: &Node) -> Result<Vec<Node>> {
    Ok(bus
        .call_method(
            Some(node.0.as_str()),
            node.1.as_str(),
            Some("org.a11y.atspi.Accessible"),
            "GetChildren",
            &(),
        )?
        .body()
        .deserialize()?)
}
// 按进程匹配原窗口，避免命中置顶的截图层。未启用 AT-SPI 时只用 X11 窗口树。
fn accessibility() -> Result<(Connection, HashMap<u32, Node>)> {
    let timeout = Duration::from_millis(180);
    let session = Builder::session()?.method_timeout(timeout).build()?;
    let address: String = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )?
        .body()
        .deserialize()?;
    let bus = Builder::address(address.as_str())?
        .method_timeout(timeout)
        .build()?;
    let root = (
        "org.a11y.atspi.Registry".into(),
        OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root")?,
    );
    let mut apps = HashMap::new();
    for node in nodes(&bus, &root)? {
        if let Ok(reply) = bus.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixProcessID",
            &(node.0.as_str(),),
        ) && let Ok(pid) = reply.body().deserialize::<u32>()
        {
            apps.insert(pid, node);
        }
    }
    Ok((bus, apps))
}
fn control(bus: &Connection, app: &Node, px: i32, py: i32) -> Result<Rect> {
    let component = Some("org.a11y.atspi.Component");
    let bounds = |node: &Node| -> Result<Rect> {
        let (x, y, w, h): (i32, i32, i32, i32) = bus
            .call_method(
                Some(node.0.as_str()),
                node.1.as_str(),
                component,
                "GetExtents",
                &(0u32,),
            )?
            .body()
            .deserialize()?;
        Ok(Rect(x, y, x.saturating_add(w), y.saturating_add(h)))
    };
    for mut node in nodes(bus, app)? {
        let Ok(mut r) = bounds(&node) else { continue };
        if !r.contains(px, py) {
            continue;
        }
        for _ in 0..16 {
            let Ok(reply) = bus.call_method(
                Some(node.0.as_str()),
                node.1.as_str(),
                component,
                "GetAccessibleAtPoint",
                &(px, py, 0u32),
            ) else {
                break;
            };
            let next: Node = reply.body().deserialize()?;
            if next == node || next.0.is_empty() {
                break;
            }
            let Ok(child) = bounds(&next) else { break };
            if !child.contains(px, py) {
                break;
            }
            r = child;
            node = next;
        }
        return Ok(r);
    }
    Err("未命中控件".into())
}
