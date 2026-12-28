//! KVM 与录音使用同一 WASAPI 采集格式，每个方向仅在线程内持有设备。
use super::*;
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    System::Com::{
        STGM_READ,
        StructuredStorage::{PropVariantClear, PropVariantToString},
    },
};

pub(crate) struct Source {
    input: Input,
    _runtime: WinRt,
}

impl Source {
    pub fn open(mic: bool) -> Result<Self> {
        let runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
        unsafe {
            let devices = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let input = Input::new(&devices, if mic { eCapture } else { eRender })?;
            input.client.Start()?;
            Ok(Self {
                input,
                _runtime: runtime,
            })
        }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Result<bool> {
        self.input.read()?;
        Ok(take_frame(&mut self.input.samples, buf))
    }
}

fn take_frame(samples: &mut VecDeque<i16>, buf: &mut [u8]) -> bool {
    let count = buf.len() / 2;
    if samples.len() < count {
        return false;
    }
    // 网络阻塞后只保留最近两帧，避免长时间播放过期声音。
    samples.drain(..samples.len().saturating_sub(count * 2));
    for (out, value) in buf.chunks_exact_mut(2).zip(samples.drain(..count)) {
        out.copy_from_slice(&value.to_le_bytes());
    }
    true
}

#[test]
fn stream_keeps_complete_recent_stereo_frames_in_byte_order() {
    let mut samples = VecDeque::from([12, -12]);
    let mut frame = [0; 8];
    assert!(!take_frame(&mut samples, &mut frame));
    assert_eq!(samples.len(), 2);
    samples.extend([256, -1, 255, -256, 3, 4, 5, 6]);
    assert!(take_frame(&mut samples, &mut frame));
    assert_eq!(frame, [0, 1, 255, 255, 255, 0, 0, 255]);
    assert_eq!(samples, [3, 4, 5, 6]);
}

fn is_cable(device: &IMMDevice) -> Result<bool> {
    unsafe {
        let props = device.OpenPropertyStore(STGM_READ)?;
        let mut value = props.GetValue(&PKEY_Device_FriendlyName)?;
        let mut buf = [0; 512];
        let result = PropVariantToString(&value, &mut buf);
        PropVariantClear(&mut value)?;
        result?;
        let name =
            String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
        Ok(name
            .split('(')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("CABLE Input"))
    }
}

// VB-CABLE 的播放端是 CABLE Input，会议软件选择录制端 CABLE Output。
fn cable(devices: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    unsafe {
        let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..list.GetCount()? {
            let device = list.Item(i)?;
            if is_cable(&device).unwrap_or(false) {
                return Ok(device);
            }
        }
    }
    Err("接收电脑未找到 CABLE Input，请安装并启用 VB-CABLE".into())
}

pub(crate) struct Sink {
    render: IAudioRenderClient,
    client: IAudioClient,
    capacity: u32,
    _runtime: WinRt,
}

impl Sink {
    pub fn open(microphone: bool) -> Result<Self> {
        let runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = if microphone {
                cable(&devices)?
            } else {
                devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                800_000,
                0,
                &FORMAT,
                None,
            )?;
            let capacity = client.GetBufferSize()?;
            let render = client.GetService()?;
            client.Start()?;
            Ok(Self {
                render,
                client,
                capacity,
                _runtime: runtime,
            })
        }
    }

    pub fn write(&mut self, pcm: &[u8]) -> Result<()> {
        if pcm.is_empty() || !pcm.len().is_multiple_of(4) {
            return Err("音频采样长度无效".into());
        }
        let frames = u32::try_from(pcm.len() / 4)?;
        unsafe {
            let padding = self.client.GetCurrentPadding()?;
            if self.capacity.saturating_sub(padding) < frames {
                return Ok(());
            }
            // 首帧前预留一帧静音，吸收网络到达时间的轻微波动。
            if padding == 0 && frames <= self.capacity / 2 {
                self.render.GetBuffer(frames)?;
                self.render
                    .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
            let dst = self.render.GetBuffer(frames)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), dst, pcm.len());
            self.render.ReleaseBuffer(frames, 0)?;
        }
        Ok(())
    }
}
