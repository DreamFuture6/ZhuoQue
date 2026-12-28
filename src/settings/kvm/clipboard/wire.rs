//! 每条链路只允许一次在途读取。逐块应答产生背压，慢速粘贴不积压文件内容。
use super::super::audio;
use super::*;
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpStream},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

const MORE: u8 = 0;
const OFFER: u8 = 1;
const READ: u8 = 2;
const DATA: u8 = 3;
const AUDIO_CONTROL: u8 = 4;
const AUDIO_FRAME: u8 = 5;
const DRAG: u8 = 6;
const FAILED: u8 = 7;

pub(in crate::settings::kvm) struct Peer {
    tcp: TcpStream,
    cipher: Mutex<snow::TransportState>,
    writer: Mutex<(Vec<u8>, Vec<u8>)>,
    reply: SyncSender<Vec<u8>>,
    response: Mutex<Receiver<Vec<u8>>>,
    pub(in crate::settings::kvm) closed: AtomicBool,
    pub(super) images: bool,
    pub(in crate::settings::kvm) audio: Option<audio::Port>,
    pub(in crate::settings::kvm) drag: Option<drag::Port>,
    reading: Mutex<Option<(Arc<Source>, Instant)>>,
}

impl Peer {
    pub(in crate::settings::kvm) fn new(
        tcp: TcpStream,
        noise: snow::TransportState,
        images: bool,
        audio: bool,
        drag: bool,
    ) -> Arc<Self> {
        let (reply, response) = mpsc::sync_channel(1);
        Arc::new(Self {
            tcp,
            cipher: Mutex::new(noise),
            writer: Mutex::default(),
            reply,
            response: Mutex::new(response),
            closed: AtomicBool::default(),
            images,
            audio: audio.then(audio::Port::default),
            drag: drag.then(drag::Port::default),
            reading: Mutex::default(),
        })
    }

    // 资源管理器可在剪贴板更新后继续读取已打开的流。每个接收端只保留最近一次读取的文件清单。
    pub(super) fn keep_reading(&self, source: Arc<Source>) {
        *self.reading.lock().unwrap() = Some((source, Instant::now()));
    }

    pub(super) fn reading(&self, id: u64) -> Option<Arc<Source>> {
        let mut slot = self.reading.lock().unwrap();
        let (source, last) = slot.as_ref()?;
        if last.elapsed() > Duration::from_secs(30) {
            slot.take();
            return None;
        }
        (source.offer.id == id).then(|| source.clone())
    }

    pub(super) fn send_drag(&self, msg: &drag::Message) -> Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        if self.drag.is_none() || bytes.len() > MAX_LIST {
            return Err("无法发送拖放清单".into());
        }
        self.send(DRAG, &bytes).inspect_err(|_| self.close())
    }

    pub(in crate::settings::kvm) fn signal(&self, signal: audio::Signal) -> Result<()> {
        self.send(AUDIO_CONTROL, &serde_json::to_vec(&signal)?)
            .inspect_err(|_| self.close())
    }

    pub(in crate::settings::kvm) fn send_audio(&self, frame: &[u8]) -> Result<()> {
        self.send(AUDIO_FRAME, frame).inspect_err(|_| self.close())
    }

    pub(in crate::settings::kvm) fn close(&self) {
        if !self.closed.swap(true, Relaxed) {
            let _ = self.tcp.shutdown(Shutdown::Both);
            let _ = self.reply.try_send(Vec::new());
        }
    }

    fn send(&self, kind: u8, bytes: &[u8]) -> Result<()> {
        let (plain, frame) = &mut *self.writer.lock().unwrap();
        let mut left = bytes;
        loop {
            let n = left.len().min(BLOCK);
            plain.clear();
            plain.push(if left.len() > n { MORE } else { kind });
            plain.extend_from_slice(&left[..n]);
            frame.resize(n + 19, 0);
            let count = self
                .cipher
                .lock()
                .unwrap()
                .write_message(plain, &mut frame[2..])?;
            frame[..2].copy_from_slice(&(count as u16).to_le_bytes());
            (&self.tcp).write_all(&frame[..count + 2])?;
            left = &left[n..];
            if left.is_empty() {
                return Ok(());
            }
        }
    }

    pub(super) fn announce(&self, bytes: &[u8]) -> Result<()> {
        self.send(OFFER, bytes)
    }

    pub(super) fn fetch(&self, request: Request, buf: &mut [u8]) -> Result<()> {
        let rx = self.response.lock().unwrap();
        if self.closed.load(Relaxed) {
            return Err(ReadError::Disconnected.into());
        }
        self.send(READ, &serde_json::to_vec(&request)?)
            .map_err(|_| {
                self.close();
                ReadError::Disconnected
            })?;
        let bytes = rx.recv_timeout(Duration::from_secs(30)).map_err(|_| {
            self.close();
            ReadError::Timeout
        })?;
        if bytes.is_empty() {
            return Err(ReadError::Disconnected.into());
        }
        if bytes[0] == FAILED {
            return Err(serde_json::from_slice::<ReadError>(&bytes[1..])?.into());
        }
        if bytes.len() != buf.len() + 1 {
            return Err("剪贴板已失效".into());
        }
        buf.copy_from_slice(&bytes[1..]);
        Ok(())
    }

    pub(super) fn listen(self: &Arc<Self>, hub: &Hub) -> Result<()> {
        let mut list = Vec::new();
        let mut frame = Vec::new();
        let mut plain = Vec::new();
        loop {
            let mut len = [0; 2];
            (&self.tcp).read_exact(&mut len)?;
            let n = u16::from_le_bytes(len) as usize;
            if !(17..=BLOCK + 17).contains(&n) {
                return Err("剪贴板帧长度无效".into());
            }
            frame.resize(n, 0);
            (&self.tcp).read_exact(&mut frame)?;
            plain.resize(n - 16, 0);
            self.cipher
                .lock()
                .unwrap()
                .read_message(&frame, &mut plain)?;
            let kind = plain[0];
            match kind {
                AUDIO_CONTROL | AUDIO_FRAME if list.is_empty() => {
                    let port = self.audio.as_ref().ok_or("未协商音频传输")?;
                    if kind == AUDIO_CONTROL {
                        port.control(hub.controller, &plain[1..])?;
                    } else {
                        port.frame(&plain[1..])?;
                    }
                }
                MORE | OFFER | DRAG => {
                    if plain.len() == 1 || list.len() + plain.len() - 1 > MAX_LIST {
                        return Err("清单过长".into());
                    }
                    list.extend_from_slice(&plain[1..]);
                    if kind == DRAG {
                        self.drag
                            .as_ref()
                            .ok_or("未协商拖放")?
                            .receive(hub.controller, serde_json::from_slice(&list)?)?;
                        list = Vec::new();
                    } else if kind == OFFER {
                        hub.receive(self, serde_json::from_slice(&list)?);
                        list = Vec::new();
                    }
                }
                READ if list.is_empty() => {
                    let r: Request = serde_json::from_slice(&plain[1..])?;
                    if !(1..=BLOCK).contains(&(r.len as usize)) {
                        return Err("读取长度无效".into());
                    }
                    plain.resize(r.len as usize, 0);
                    if let Err(e) = hub.serve(self, r, &mut plain) {
                        debug_log!("文件读取失败：{e}");
                        if self.drag.is_some() {
                            let fault = e
                                .downcast_ref::<ReadError>()
                                .unwrap_or(&ReadError::Unavailable);
                            self.send(FAILED, &serde_json::to_vec(fault)?)?;
                            continue;
                        }
                        plain.clear();
                    }
                    self.send(DATA, &plain)?;
                }
                DATA | FAILED if list.is_empty() => self
                    .reply
                    .try_send(std::mem::take(&mut plain))
                    .map_err(|_| "剪贴板应答异常")?,
                _ => return Err("剪贴板消息无效".into()),
            }
        }
    }
}
