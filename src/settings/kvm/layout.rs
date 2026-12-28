//! 坐标均以本机或对端的虚拟桌面左上角为原点。布局坐标只决定跨屏交界处。
use crate::Result;
use serde::{Deserialize, Serialize};

pub type Tile = (f32, f32, f32, f32, usize, u128);
pub type Point = (i32, i32);
pub type Rect = (u16, u16, u16, u16);
pub const LIMIT: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Desktop {
    pub size: (u16, u16),
    pub screens: Vec<Rect>,
}

impl Desktop {
    pub fn local() -> Result<Self> {
        let monitors = crate::platform::display::monitors();
        let (x, y, w, h) = crate::platform::display::desktop();
        let mut screens = Vec::new();
        for (left, top, width, height) in monitors {
            screens.push((
                (left - x).try_into()?,
                (top - y).try_into()?,
                width.try_into()?,
                height.try_into()?,
            ));
        }
        screens.sort_unstable();
        screens.dedup();
        Self::new((w.try_into()?, h.try_into()?), screens)
    }

    pub fn new(size: (u16, u16), screens: Vec<Rect>) -> Result<Self> {
        if screens.is_empty()
            || screens.len() > LIMIT
            || screens.iter().any(|&(x, y, w, h)| {
                w < 2 || h < 2 || w > size.0 || h > size.1 || x > size.0 - w || y > size.1 - h
            })
        {
            return Err("不支持该显示器布局".into());
        }
        Ok(Self { size, screens })
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    native: Rect,
    #[serde(rename = "remote", with = "side")]
    desk: usize,
    x: i32,
    y: i32,
}

// 设备序号只在本次连接内有效。磁盘上的每份布局仍只有本机与该设备两侧。
mod side {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        desk: &usize,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_bool(*desk != 0)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<usize, D::Error> {
        bool::deserialize(d).map(usize::from)
    }
}

impl Panel {
    fn w(self) -> i32 {
        self.native.2.into()
    }
    fn h(self) -> i32 {
        self.native.3.into()
    }
    fn inside(self, x: i32, y: i32) -> bool {
        (0..self.w()).contains(&x) && (0..self.h()).contains(&y)
    }
    fn shifted(self, (dx, dy): Point) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }
    fn overlap(self, b: Self) -> Point {
        (
            (self.x + self.w()).min(b.x + b.w()) - self.x.max(b.x),
            (self.y + self.h()).min(b.y + b.h()) - self.y.max(b.y),
        )
    }
}

#[derive(Default)]
pub struct Layout {
    panels: Vec<Panel>,
    paths: Vec<u128>,
    scale: f32,
}

impl Layout {
    // 一次放回所有已连接设备，再处理空隙。中间设备重连时不沿用临时补位的坐标。
    pub fn new(local: &Desktop, peers: &[(&Desktop, &[Panel])]) -> Self {
        let local = &local.screens;
        if peers.is_empty() {
            return Self::default();
        }
        // 本机屏幕始终沿用 Windows 虚拟桌面坐标，旧布局只恢复被控屏。
        let native_panel = |desk, &native: &Rect| Panel {
            native,
            desk,
            x: native.0.into(),
            y: native.1.into(),
        };
        let mut map = Self {
            panels: local.iter().map(|r| native_panel(0, r)).collect(),
            scale: 1.,
            ..Self::default()
        };
        for (i, &(remote, saved)) in peers.iter().enumerate() {
            let desk = i + 1;
            let remote = &remote.screens;
            let panels = &mut map.panels;
            let valid = saved.len() == local.len() + remote.len()
                && saved
                    .iter()
                    .zip(local.iter().chain(remote))
                    .enumerate()
                    .all(|(j, (p, &native))| {
                        p.native == native && (p.desk != 0) == (j >= local.len())
                    });
            let start = panels.len();
            if valid {
                let shift = (panels[0].x - saved[0].x, panels[0].y - saved[0].y);
                panels.extend(saved[local.len()..].iter().map(|p| Panel {
                    desk,
                    ..p.shifted(shift)
                }));
                if panels[start..].iter().all(|p| {
                    panels[..start]
                        .iter()
                        .all(|&q| !matches!(p.overlap(q), (1.., 1..)))
                }) {
                    continue;
                }
                panels.truncate(start);
            }
            panels.extend(remote.iter().map(|r| native_panel(desk, r)));
            map.dock_right((1 << start) - 1);
        }
        map.reconnect();
        map
    }

    pub fn saved(&self, desk: usize) -> Vec<Panel> {
        self.panels
            .iter()
            .copied()
            .filter(|p| p.desk == 0 || p.desk == desk)
            .collect()
    }

    pub fn remove(&mut self, desk: usize) {
        self.panels.retain(|p| p.desk != desk);
        for p in &mut self.panels {
            if p.desk > desk {
                p.desk -= 1;
            }
        }
        if self.panels.iter().all(|p| p.desk == 0) {
            self.panels.clear();
        }
        self.reconnect();
    }

    pub fn tiles(&mut self) -> Vec<Tile> {
        if self.panels.is_empty() {
            return Vec::new();
        }
        let mut min = (i32::MAX, i32::MAX);
        let mut max = (i32::MIN, i32::MIN);
        for p in &self.panels {
            min = (min.0.min(p.x), min.1.min(p.y));
            max = (max.0.max(p.x + p.w()), max.1.max(p.y + p.h()));
        }
        let scale = (380. / (max.0 - min.0) as f32).min(198. / (max.1 - min.1) as f32);
        self.scale = scale;
        self.panels
            .iter()
            .zip(&self.paths)
            .map(|(p, &path)| {
                (
                    200. + (p.x - (max.0 + min.0) / 2) as f32 * scale,
                    110. + (p.y - (max.1 + min.1) / 2) as f32 * scale,
                    p.w() as f32 * scale,
                    p.h() as f32 * scale,
                    p.desk,
                    path,
                )
            })
            .collect()
    }

    // 整个分支平移，任意一块随动屏都可以吸附到固定屏的边。
    pub fn place(&mut self, i: usize, dx: f32, dy: f32, fine: bool) -> bool {
        if self.panels.get(i).is_none_or(|p| p.desk == 0) {
            return false;
        }
        let step = if fine { 1. } else { self.scale };
        let delta = ((dx / step).round() as i32, (dy / step).round() as i32);
        if delta == (0, 0) {
            return false;
        }
        let (moving, fixed): (Vec<_>, Vec<_>) =
            (0..self.panels.len()).partition(|&j| self.paths[j] & (1 << i) != 0);
        let mut best = None;
        for &j in &moving {
            let p = self.panels[j];
            let target = p.shifted(delta);
            for &k in &fixed {
                let b = self.panels[k];
                let ax = target.x.clamp(b.x - p.w() + 1, b.x + b.w() - 1);
                let ay = target.y.clamp(b.y - p.h() + 1, b.y + b.h() - 1);
                for (x, y) in [
                    (b.x - p.w(), ay),
                    (b.x + b.w(), ay),
                    (ax, b.y - p.h()),
                    (ax, b.y + b.h()),
                ] {
                    let cost = i64::from(x - target.x).pow(2) + i64::from(y - target.y).pow(2);
                    if (fine && cost != 0) || best.is_some_and(|(d, _)| d <= cost) {
                        continue;
                    }
                    let shift = (x - p.x, y - p.y);
                    if moving.iter().all(|&m| {
                        let a = self.panels[m].shifted(shift);
                        fixed
                            .iter()
                            .all(|&f| !matches!(a.overlap(self.panels[f]), (1.., 1..)))
                    }) {
                        best = Some((cost, shift));
                    }
                }
            }
        }
        let Some((_, shift)) = best else { return false };
        if shift == (0, 0) {
            return false;
        }
        // 整棵子树平移，内部仍连通，吸附边保证它与固定部分相连。
        for j in moving {
            self.panels[j] = self.panels[j].shifted(shift);
        }
        self.rebuild_paths();
        true
    }

    // 本机各屏都是根。按共享边逐层展开，等长路径按屏幕序号确定父节点。
    // 最多 5 × 16 块屏。预览与拖动共用同一份祖先集合，布局改变时才更新。
    fn rebuild_paths(&mut self) -> u128 {
        self.paths.clear();
        self.paths.resize(self.panels.len(), 0);
        let local = self.panels.partition_point(|p| p.desk == 0);
        let mut seen = (1u128 << local) - 1;
        let mut level = seen;
        while level != 0 {
            let mut next = 0;
            while level != 0 {
                let j = level.trailing_zeros() as usize;
                level &= level - 1;
                for (k, &b) in self.panels.iter().enumerate() {
                    let bit = 1 << k;
                    if seen & bit == 0 && matches!(self.panels[j].overlap(b), (0, 1..) | (1.., 0)) {
                        self.paths[k] = self.paths[j] | bit;
                        seen |= bit;
                        next |= bit;
                    }
                }
            }
            level = next;
        }
        seen
    }

    // 中间设备掉线或只恢复了部分配对布局时，按新增屏幕的规则补位。
    fn reconnect(&mut self) {
        loop {
            let seen = self.rebuild_paths();
            if seen.count_ones() as usize == self.panels.len() {
                break;
            }
            self.dock_right(seen);
        }
    }

    fn dock_right(&mut self, fixed: u128) {
        let panels = self.panels.iter().enumerate();
        let (_, first) = panels
            .clone()
            .filter(|(i, _)| fixed & (1 << i) == 0)
            .min_by_key(|(_, p)| p.x)
            .unwrap();
        let (_, edge) = panels
            .filter(|(i, _)| fixed & (1 << i) != 0)
            .max_by_key(|(_, p)| p.x + p.w())
            .unwrap();
        let shift = (edge.x + edge.w() - first.x, edge.y - first.y);
        for (i, p) in self.panels.iter_mut().enumerate() {
            if fixed & (1 << i) == 0 {
                *p = p.shifted(shift);
            }
        }
    }

    // 仅在真实共享的边段穿越。未对齐部分按物理屏幕边界限制指针。
    pub fn travel(
        &self,
        desk: usize,
        at: Point,
        delta: Point,
        locked: bool,
    ) -> Option<(usize, Point)> {
        let p = self.panels.iter().find(|p| {
            p.desk == desk && p.inside(at.0 - i32::from(p.native.0), at.1 - i32::from(p.native.1))
        })?;
        let x = at.0 - i32::from(p.native.0);
        let y = at.1 - i32::from(p.native.1);
        let nx = x.saturating_add(delta.0);
        let ny = y.saturating_add(delta.1);
        let point = |p: &Panel, x: i32, y: i32| {
            (
                p.desk,
                (
                    i32::from(p.native.0) + x.clamp(0, p.w() - 1),
                    i32::from(p.native.1) + y.clamp(0, p.h() - 1),
                ),
            )
        };
        // 锁定时仍可沿边缘移动，但不能进入任何相邻屏幕，包括同一设备的另一块屏。
        if !locked && !p.inside(nx, ny) {
            let sx = nx.clamp(-1, p.w());
            let sy = ny.clamp(-1, p.h());
            for b in &self.panels {
                let dx = p.x - b.x;
                let dy = p.y - b.y;
                if b.inside(dx + sx, dy + sy) {
                    return Some(point(b, dx + nx, dy + ny));
                }
            }
        }
        Some(point(p, nx, ny))
    }

    // 已到达共享边界且仍在向外移动才交接。只沿穿越方向应用首帧位移。
    pub fn enter(&self, at: Point, delta: Point) -> Option<(usize, Point)> {
        for step in [(delta.0, 0), (0, delta.1)] {
            if step != (0, 0)
                && matches!(
                    self.travel(0, at, (step.0.signum(), step.1.signum()), false),
                    Some((1.., _))
                )
            {
                return self.travel(0, at, step, false);
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "tests/layout.rs"]
mod tests;
