//! 每路音频在控制端汇合，沿用各设备的加密连接，只向出口发送一份 PCM。
use super::{Key, Session, clipboard::Peer, publish};
use crate::{
    Result,
    platform::record::stream::{Sink, Source},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// 低位为音源类型。每次开启分配新序号，迟到的帧、确认和停止消息不能影响新任务。
static NEXT: AtomicU64 = AtomicU64::new(2);

const PCM: usize = 48 * 20 * 2 * 2; // 48 kHz，20 ms，双声道 s16le
const POLL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::settings) enum Endpoint {
    Local,
    Remote(Key),
}

use Endpoint::{Local, Remote};

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::settings) struct Route {
    inputs: Vec<Endpoint>,
    output: Option<Endpoint>,
}

impl Route {
    // 与设备列表和顶部图标共用状态值，1 为接收（出口），2 为发送（入口）。
    pub(super) fn role(&self, device: Endpoint) -> i32 {
        if self.output == Some(device) {
            1
        } else if self.inputs.contains(&device) {
            2
        } else {
            0
        }
    }

    fn assign(&mut self, device: Endpoint, role: i32) -> Result<bool> {
        if !(0..=2).contains(&role) {
            return Err("音频设备角色无效".into());
        }
        if self.role(device) == role {
            return Ok(false);
        }
        self.remove_if(|d| d == device);
        match role {
            1 => self.output = Some(device),
            2 => self.inputs.push(device),
            _ => {}
        }
        Ok(true)
    }

    fn remove_if(&mut self, remove: impl Fn(Endpoint) -> bool) -> bool {
        let count = self.inputs.len();
        self.inputs.retain(|&d| !remove(d));
        if self.output.is_some_and(remove) {
            self.output = None;
            return true;
        }
        count != self.inputs.len()
    }
}

pub(super) fn hint(routes: &[Route; 2]) -> String {
    let mut hints = Vec::new();
    for (name, route) in ["扬声器", "麦克风"].into_iter().zip(routes) {
        match (route.inputs.is_empty(), route.output.is_none()) {
            (true, false) => hints.push(format!("{name}待选入口")),
            (false, true) => hints.push(format!("{name}待选出口")),
            _ => {}
        }
    }
    hints.join(" · ")
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Signal {
    Start { id: u64, capture: bool, mode: i32 },
    Ready(u64),
    End(u64, String),
}

#[derive(Default)]
struct Slot {
    id: u64,
    request: Option<bool>,
    ready: bool,
    ended: Option<String>,
    frames: Option<SyncSender<Vec<u8>>>,
}

#[derive(Default)]
pub(super) struct Port([Mutex<Slot>; 2]);

impl Port {
    fn slot(&self, id: u64) -> std::sync::MutexGuard<'_, Slot> {
        self.0[id as usize & 1].lock().unwrap()
    }

    pub fn control(&self, controller: bool, bytes: &[u8]) -> Result<()> {
        if bytes.len() > 1024 {
            return Err("音频消息过长".into());
        }
        match serde_json::from_slice(bytes)? {
            Signal::Start { id, capture, mode }
                if !controller && id >= 2 && mode == (id & 1) as i32 =>
            {
                let mut slot = self.slot(id);
                if id > slot.id {
                    *slot = Slot {
                        id,
                        request: Some(capture),
                        ..Default::default()
                    };
                }
            }
            Signal::Ready(id) if controller => {
                let mut slot = self.slot(id);
                if slot.id == id {
                    slot.ready = true;
                }
            }
            Signal::End(id, reason) => {
                let mut slot = self.slot(id);
                if slot.id == id {
                    slot.request = None;
                    slot.ended = Some(reason);
                    slot.frames = None;
                }
            }
            _ => return Err("音频请求无效".into()),
        }
        Ok(())
    }

    pub fn frame(&self, data: &[u8]) -> Result<()> {
        if data.len() != PCM + 8 {
            return Err("音频帧长度无效".into());
        }
        let id = u64::from_le_bytes(data[..8].try_into().unwrap());
        let slot = self.slot(id);
        if slot.id == id
            && let Some(tx) = &slot.frames
        {
            // 播放跟不上时丢帧，避免阻塞同一通道上的剪贴板。
            let _ = tx.try_send(data.to_vec());
        }
        Ok(())
    }
}

// 多路相加后再限幅，避免先限幅导致结果随设备顺序改变。
fn accumulate(sum: &mut [i32], pcm: &[u8]) {
    for (n, bytes) in sum.iter_mut().zip(pcm.chunks_exact(2)) {
        *n += i32::from(i16::from_le_bytes([bytes[0], bytes[1]]));
    }
}

fn render(pcm: &mut [u8], sum: &[i32]) {
    for (bytes, &n) in pcm.chunks_exact_mut(2).zip(sum) {
        let sample = n.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        bytes.copy_from_slice(&sample.to_le_bytes());
    }
}

struct Transfer {
    controller: bool,
    id: u64,
    sources: Vec<Option<Arc<Peer>>>,
    target: Option<Arc<Peer>>,
    stopped: AtomicBool,
    active: AtomicBool,
}

impl Transfer {
    fn peers(&self) -> impl Iterator<Item = &Peer> {
        self.sources
            .iter()
            .flatten()
            .chain(&self.target)
            .map(Arc::as_ref)
    }

    fn running(&self) -> Result<bool> {
        if self.stopped.load(Relaxed) {
            return Ok(false);
        }
        for peer in self.peers() {
            if peer.closed.load(Relaxed) {
                return Err("音频连接已关闭".into());
            }
            let slot = peer.audio.as_ref().unwrap().slot(self.id);
            if slot.id != self.id {
                return Ok(false);
            }
            if let Some(reason) = &slot.ended {
                return if reason.is_empty() {
                    Ok(false)
                } else {
                    Err(reason.clone().into())
                };
            }
        }
        Ok(true)
    }

    fn request(&self, peer: &Peer, capture: bool) -> Result<bool> {
        if !self.controller {
            return Ok(true);
        }
        peer.signal(Signal::Start {
            id: self.id,
            capture,
            // 保留旧版协议字段，扬声器只播放，麦克风只送入虚拟输入。
            mode: (self.id & 1) as i32,
        })?;
        let start = Instant::now();
        while self.running()? {
            if peer.audio.as_ref().unwrap().slot(self.id).ready {
                return Ok(true);
            }
            if start.elapsed() > Duration::from_secs(10) {
                return Err("连接音频设备超时".into());
            }
            thread::sleep(POLL);
        }
        Ok(false)
    }

    fn run(&self) -> Result<()> {
        if !self.running()? {
            return Ok(());
        }
        // 先打开接收设备，缺少虚拟麦克风时无需开始采集。
        let microphone = self.id & 1 == 1;
        let mut sink = if let Some(peer) = &self.target {
            if !self.request(peer, false)? {
                return Ok(());
            }
            None
        } else {
            Some(Sink::open(microphone)?)
        };
        let mut local = None;
        let mut incoming = Vec::new();
        for source in &self.sources {
            let Some(peer) = source else {
                local = Some(Source::open(microphone)?);
                continue;
            };
            let (tx, rx) = mpsc::sync_channel(3);
            {
                let mut slot = peer.audio.as_ref().unwrap().slot(self.id);
                if slot.id != self.id || slot.ended.is_some() {
                    return Ok(());
                }
                slot.frames = Some(tx);
            }
            if !self.request(peer, true)? {
                return Ok(());
            }
            incoming.push(rx);
        }
        if !self.controller {
            self.peers()
                .next()
                .unwrap()
                .signal(Signal::Ready(self.id))?;
        }
        self.active.store(true, Relaxed);
        let mut frame = vec![0; PCM + 8];
        frame[..8].copy_from_slice(&self.id.to_le_bytes());
        let mut capture = [0; PCM];
        let mut next = Instant::now();
        while self.running()? {
            if self.sources.len() == 1 {
                // 单入口保留原采集节奏，不引入混音等待。
                if let Some(source) = &mut local {
                    if !source.read(&mut frame[8..])? {
                        thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                } else if let Ok(data) = incoming[0].recv_timeout(POLL) {
                    frame = data;
                } else {
                    continue;
                }
            } else {
                // 每 20 ms 各取一帧。无数据的入口按静音处理，不阻塞其它设备。
                next = (next + POLL).max(Instant::now());
                thread::sleep(next.saturating_duration_since(Instant::now()));
                let mut sum = [0i32; PCM / 2];
                let mut heard = false;
                if let Some(source) = &mut local
                    && source.read(&mut capture)?
                {
                    accumulate(&mut sum, &capture);
                    heard = true;
                }
                for rx in &incoming {
                    if let Ok(data) = rx.try_recv() {
                        accumulate(&mut sum, &data[8..]);
                        heard = true;
                    }
                }
                if !heard {
                    continue;
                }
                render(&mut frame[8..], &sum);
            }
            if self.stopped.load(Relaxed) {
                break;
            }
            if let Some(sink) = &mut sink {
                sink.write(&frame[8..])?;
            } else {
                self.target.as_ref().unwrap().send_audio(&frame)?;
            }
        }
        Ok(())
    }

    fn finish(&self, reason: &str) {
        let reason = if self.controller { "" } else { reason };
        for peer in self.peers() {
            {
                let mut slot = peer.audio.as_ref().unwrap().slot(self.id);
                if slot.id == self.id {
                    slot.frames = None;
                }
            }
            if !peer.closed.load(Relaxed) && (self.controller || !reason.is_empty()) {
                let _ = peer.signal(Signal::End(self.id, reason.chars().take(120).collect()));
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Lane {
    pub route: Route,
    job: Option<Job>,
}

impl Lane {
    pub fn status(&self) -> i32 {
        if self.job.as_ref().is_some_and(|j| j.running) {
            self.route.role(Local)
        } else {
            0
        }
    }

    pub fn waiting(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.running)
    }

    fn stop(&mut self) -> Option<JoinHandle<String>> {
        let job = self.job.take()?;
        job.transfer.stopped.store(true, Relaxed);
        Some(job.worker)
    }
}

struct Job {
    running: bool,
    transfer: Arc<Transfer>,
    worker: JoinHandle<String>,
}

impl Session {
    pub(super) fn close_audio(&self) {
        // 此时链路已关闭，等待正在使用的设备和临时模块释放后再退出。
        for mut lane in self.audio.take() {
            if let Some(worker) = lane.stop() {
                let _ = worker.join();
            }
        }
    }

    fn audio_peer(&self, device: Endpoint) -> Result<Option<Arc<Peer>>> {
        let Remote(key) = device else { return Ok(None) };
        let peer = self
            .data_peer(key)
            .filter(|p| p.audio.is_some())
            .ok_or("该设备不支持音频传输，请检查版本和连接")?;
        Ok(Some(peer))
    }

    fn start_audio(&self, lane: &mut Lane, id: u64) -> Result<()> {
        let previous = lane.stop();
        let Some(output) = lane.route.output.filter(|_| !lane.route.inputs.is_empty()) else {
            return Ok(());
        };
        let transfer = Arc::new(Transfer {
            controller: self.sender,
            id,
            sources: lane
                .route
                .inputs
                .iter()
                .map(|&d| self.audio_peer(d))
                .collect::<Result<_>>()?,
            target: self.audio_peer(output)?,
            stopped: AtomicBool::default(),
            active: AtomicBool::default(),
        });
        if self.sender {
            for peer in transfer.peers() {
                *peer.audio.as_ref().unwrap().slot(id) = Slot {
                    id,
                    ..Default::default()
                };
            }
        }
        lane.job = Some(Job {
            running: false,
            transfer: transfer.clone(),
            worker: thread::Builder::new()
                .name("kvm-audio".into())
                .spawn(move || {
                    // 更换入口时先释放旧的本机设备，避免重复创建同名虚拟麦克风。
                    if let Some(old) = previous {
                        let _ = old.join();
                    }
                    let reason = transfer
                        .run()
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                    transfer.finish(&reason);
                    reason
                })?,
        });
        Ok(())
    }

    pub(super) fn set_audio(&self, index: usize, device: Endpoint, role: i32) -> Result<()> {
        let mut lanes = self.audio.borrow_mut();
        let lane = lanes.get_mut(index).ok_or("音频通道无效")?;
        if role != 0 {
            self.audio_peer(device)?;
        }
        if lane.route.assign(device, role)? {
            self.restart_audio(lane, index)?;
        }
        Ok(())
    }

    fn restart_audio(&self, lane: &mut Lane, index: usize) -> Result<()> {
        self.start_audio(lane, NEXT.fetch_add(2, Relaxed) | index as u64)
            .inspect_err(|_| lane.route = Route::default())
    }

    pub(super) fn remove_audio(&self, key: Key) {
        for index in 0..2 {
            if let Err(e) = self.set_audio(index, Remote(key), 0) {
                crate::utils::notify("无法继续传输音频", &e.to_string());
            }
        }
    }

    pub(super) fn poll_audio(&self) {
        let mut changed = false;
        let mut status = String::new();
        for (index, lane) in self.audio.borrow_mut().iter_mut().enumerate() {
            if !self.sender
                && let Some(link) = self.links.borrow().first()
                && let Some(key) = link.key()
                && let Some(peer) = link.live.clipboard.get()
                && let Some(port) = &peer.audio
            {
                let request = {
                    let mut state = port.0[index].lock().unwrap();
                    state.request.take().map(|r| (state.id, r))
                };
                if let Some((id, capture)) = request {
                    let (source, target) = if capture {
                        (Local, Remote(key))
                    } else {
                        (Remote(key), Local)
                    };
                    lane.route = Route {
                        inputs: vec![source],
                        output: Some(target),
                    };
                    if let Err(e) = self.start_audio(lane, id) {
                        lane.route = Route::default();
                        status = e.to_string();
                        let peer = peer.clone();
                        let reason = status.clone();
                        thread::spawn(move || {
                            let _ = peer.signal(Signal::End(id, reason));
                        });
                    }
                    changed = true;
                }
            }
            let Some(job) = &mut lane.job else { continue };
            if job.worker.is_finished() {
                let error = lane
                    .stop()
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| "音频传输中断".into());
                // 数据通道可能先于控制连接关闭，单个入口失败时保留其余入口。
                let failed = |d| match self.audio_peer(d) {
                    Err(_) => true,
                    Ok(None) => false,
                    Ok(Some(p)) => p.audio.as_ref().unwrap().0[index]
                        .lock()
                        .unwrap()
                        .ended
                        .is_some(),
                };
                if !error.is_empty() {
                    status = error;
                }
                if self.sender && lane.route.remove_if(failed) {
                    if let Err(e) = self.restart_audio(lane, index) {
                        status = e.to_string();
                    }
                } else {
                    lane.route = Route::default();
                }
                changed = true;
            } else if !job.running && job.transfer.active.load(Relaxed) {
                job.running = true;
                changed = true;
            }
        }
        if changed && let Some(m) = self.manager.upgrade() {
            publish(&m, (!status.is_empty()).then_some(status.as_str()));
        }
    }
}

#[cfg(test)]
#[path = "tests/audio.rs"]
mod tests;
