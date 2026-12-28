//! 由现有 KVM 音频线程驱动 libpulse，收发音频时不等设备或其他入口。
use crate::Result;
use libpulse_binding::{
    context::{self, Context},
    def::{BufferAttr, INVALID_INDEX},
    mainloop::standard::Mainloop,
    operation, sample,
    stream::{self, PeekResult, SeekMode},
    time::MicroSeconds,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

struct Client {
    context: Context,
    mainloop: Mainloop,
    modules: Vec<u32>,
}

impl Client {
    // 一帧可能对应多次 I/O。收发时批量处理已就绪事件，给停止和混音留出执行机会。
    fn step(&mut self, timeout: u64) -> Result<()> {
        for _ in 0..32 {
            self.mainloop.prepare(Some(MicroSeconds(timeout)))?;
            self.mainloop.poll()?;
            if self.mainloop.dispatch()? == 0 || timeout != 0 {
                break;
            }
        }
        if !self.context.get_state().is_good() {
            return Err(format!("音频服务已断开：{}", self.context.errno()).into());
        }
        Ok(())
    }

    // 仅设备初始化和模块装卸需要等服务确认。限制等待时间，避免退出时卡住。
    fn wait(&mut self, limit_ms: u64, done: impl Fn(&Context) -> bool) -> Result<()> {
        let start = Instant::now();
        while !done(&self.context) {
            if start.elapsed() >= Duration::from_millis(limit_ms) {
                return Err("等待音频服务超时".into());
            }
            self.step(20_000)?;
        }
        Ok(())
    }

    fn load(&mut self, name: &str, args: &str) -> Result<()> {
        let index = Rc::new(Cell::new(INVALID_INDEX));
        let result = index.clone();
        let op = self
            .context
            .introspect()
            .load_module(name, args, move |id| result.set(id));
        self.wait(2000, |_| op.get_state() != operation::State::Running)?;
        if index.get() == INVALID_INDEX {
            return Err(format!("创建虚拟麦克风失败（{name}）：{}", self.context.errno()).into());
        }
        self.modules.push(index.get());
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // 先卸载虚拟输入，再卸载其依赖的输出。初始化中途失败也走这里。
        while self.context.get_state() == context::State::Ready
            && let Some(id) = self.modules.pop()
        {
            let op = self.context.introspect().unload_module(id, |_| {});
            let _ = self.wait(200, |_| op.get_state() != operation::State::Running);
        }
        self.context.disconnect();
    }
}

struct Stream {
    io: stream::Stream,
    client: Client,
}

impl Stream {
    fn open(record: bool, mic: bool) -> Result<Self> {
        let mainloop = Mainloop::new().ok_or("无法初始化音频服务")?;
        let mut context = Context::new(&mainloop, "ZhuoQue KVM").ok_or("无法创建音频连接")?;
        context
            .connect(None, context::FlagSet::NOAUTOSPAWN, None)
            .map_err(|_| format!("无法连接 PulseAudio 或 PipeWire：{}", context.errno()))?;
        let mut client = Client {
            context,
            mainloop,
            modules: Vec::new(),
        };
        client.wait(2000, |c| c.get_state() == context::State::Ready)?;

        let name;
        let device = match (record, mic) {
            (true, false) => Some("@DEFAULT_MONITOR@"),
            (false, true) => {
                name = format!("zhuoque_{:x}", getrandom::u64()?);
                client.load("module-null-sink", &format!(
                    "sink_name={name} rate=48000 channels=2 sink_properties=device.description=ZhuoQue_KVM"
                ))?;
                client.load("module-remap-source", &format!(
                    "master={name}.monitor source_name={name}_mic source_properties=device.description=ZhuoQue_KVM_Mic"
                ))?;
                Some(name.as_str())
            }
            _ => None,
        };
        let spec = sample::Spec {
            format: sample::Format::S16le,
            rate: 48000,
            channels: 2,
        };
        let chunk = spec.usec_to_bytes(MicroSeconds(10_000)) as u32;
        // 播放端的缓冲独立于设备延迟，额外留出一帧供整帧写入。
        let attr = BufferAttr {
            maxlength: if record { 8 } else { 12 } * chunk,
            tlength: 10 * chunk,
            prebuf: 6 * chunk,
            minreq: chunk,
            fragsize: chunk,
        };
        let mut io =
            stream::Stream::new(&mut client.context, "KVM", &spec, None).ok_or("无法创建音频流")?;
        if record {
            io.connect_record(device, Some(&attr), stream::FlagSet::ADJUST_LATENCY)?;
        } else {
            io.connect_playback(device, Some(&attr), stream::FlagSet::empty(), None, None)?;
        }
        client.wait(2000, |_| io.get_state() != stream::State::Creating)?;
        let mut stream = Self { io, client };
        stream.poll()?;
        Ok(stream)
    }

    fn poll(&mut self) -> Result<()> {
        self.client.step(0)?;
        if self.io.get_state() != stream::State::Ready {
            return Err(format!("音频设备不可用：{}", self.client.context.errno()).into());
        }
        Ok(())
    }
}

pub(crate) struct Source {
    stream: Stream,
    offset: usize,
}

impl Source {
    pub fn open(mic: bool) -> Result<Self> {
        Ok(Self {
            stream: Stream::open(true, mic)?,
            offset: 0,
        })
    }

    pub fn read(&mut self, mut buf: &mut [u8]) -> Result<bool> {
        self.stream.poll()?;
        let io = &mut self.stream.io;
        if io.readable_size().ok_or("无法读取音频")? < self.offset + buf.len() {
            return Ok(false);
        }
        // libpulse 的片段不一定与 20 ms 帧对齐。保留未读尾部，空洞按静音处理。
        while !buf.is_empty() {
            let (data, len) = match io.peek()? {
                PeekResult::Empty => return Ok(false),
                PeekResult::Hole(len) => (None, len),
                PeekResult::Data(data) => (Some(data), data.len()),
            };
            let n = buf.len().min(len - self.offset);
            if let Some(data) = data {
                buf[..n].copy_from_slice(&data[self.offset..self.offset + n]);
            } else {
                buf[..n].fill(0);
            }
            buf = &mut buf[n..];
            self.offset += n;
            if self.offset == len {
                io.discard()?;
                self.offset = 0;
            }
        }
        Ok(true)
    }
}

pub(crate) struct Sink(Stream);

impl Sink {
    pub fn open(microphone: bool) -> Result<Self> {
        Ok(Self(Stream::open(false, microphone)?))
    }

    pub fn write(&mut self, pcm: &[u8]) -> Result<()> {
        self.0.poll()?;
        // 设备请求的字节数可能小于一帧。队列已满时丢弃整帧，不累积延迟。
        let io = &mut self.0.io;
        let writable = io.writable_size().ok_or("无法播放音频")?;
        if writable > 0 {
            // 与 WASAPI 一样仅在空队列前补静音，两帧可吸收 40 ms 的到达抖动。
            if io
                .get_buffer_attr()
                .is_some_and(|a| writable >= a.tlength as usize)
            {
                io.write_copy(&vec![0; 2 * pcm.len()], 0, SeekMode::Relative)?;
            }
            io.write_copy(pcm, 0, SeekMode::Relative)?;
            self.0.poll()?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
#[ignore = "使用独立的 PulseAudio 兼容服务，仅配置一个空输出，无物理设备"]
fn isolated_kvm_audio() -> Result<()> {
    assert_eq!(std::env::var("ZHUOQUE_TEST_PULSE").as_deref(), Ok("1"));
    for mic in [false, true] {
        let mut sink = Sink::open(mic)?;
        let mut source = Source::open(mic)?;
        let name = sink.0.io.get_device_name().unwrap();
        let suffix = if mic { "_mic" } else { ".monitor" };
        assert_eq!(
            source.stream.io.get_device_name().unwrap(),
            format!("{name}{suffix}")
        );
        let mut buf = [0; 3840];
        let mut last = 0;
        let start = Instant::now();
        for n in 0..50 {
            // 每 200 ms 让一帧晚到 22 ms，下一帧随即到达。
            let ms = n * 20 + if n % 10 == 5 { 22 } else { 0 };
            std::thread::sleep(Duration::from_millis(ms).saturating_sub(start.elapsed()));
            sink.write(&[n as u8 + 1; 3840])?;
            while source.read(&mut buf)? {
                for sample in buf.chunks_exact(4) {
                    let marker = sample[1];
                    if marker != last {
                        assert_eq!(marker, last + 1, "{name} 播放中断或跳帧");
                        last = marker;
                    }
                }
            }
        }
        assert!(last >= 44, "回采 {name} 只到第 {last} 帧");
    }
    Ok(())
}
