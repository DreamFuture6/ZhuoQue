//! 使用系统 FFmpeg。暂停时封口当前片段，恢复时另起片段，避免暂停期间继续采集。
use crate::Result;
pub(crate) use crate::platform::{media::*, scroll::show_window};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicU8, AtomicU16, AtomicU64, Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

#[path = "stream.rs"]
pub(crate) mod stream;

fn ffmpeg() -> Command {
    let mut c = Command::new("ffmpeg");
    c.args(["-hide_banner", "-nostats", "-loglevel", "error", "-y"]);
    c
}
fn finish(c: &mut Command) -> Result<()> {
    let output = c
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("请安装 FFmpeg：{e}"))?;
    if !output.status.success() {
        return Err(format!("FFmpeg：{}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(())
}
fn duration(path: &Path) -> Result<f64> {
    let o = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()?;
    let n = std::str::from_utf8(&o.stdout)?.trim().parse::<f64>()?;
    if n.is_finite() && n > 0. {
        Ok(n)
    } else {
        Err("录制时长无效".into())
    }
}

fn source(video: Option<Spec>, system: bool, mic: bool) -> Result<Command> {
    let mut c = ffmpeg();
    if let Some(s) = video {
        if s.crop[2] > s.screen.0 || s.crop[3] > s.screen.1 {
            return Err("选区超出屏幕".into());
        }
        let display = std::env::var("DISPLAY")?;
        let x = s.origin.0 + s.crop[0] as i32;
        let y = s.origin.1 + s.crop[1] as i32;
        c.args([
            "-thread_queue_size",
            "16",
            "-f",
            "x11grab",
            "-framerate",
            &s.fps.to_string(),
            "-video_size",
            &format!("{}x{}", s.width(), s.height()),
            "-i",
            &format!("{display}+{x},{y}"),
        ]);
    } else if !system && !mic {
        return Err("请至少选择一路音频".into());
    }
    for input in [
        system.then_some("@DEFAULT_MONITOR@"),
        mic.then_some("default"),
    ]
    .into_iter()
    .flatten()
    {
        c.args(["-thread_queue_size", "256", "-f", "pulse", "-i", input]);
    }
    if let Some(s) = video {
        c.args([
            "-map",
            "0:v",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-r",
            &s.fps.to_string(),
        ]);
    }
    if system || mic {
        let a = usize::from(video.is_some());
        let mut chain = format!("[{a}:a]");
        if system && mic {
            chain.push_str(&format!("[{}:a]amix=inputs=2,", a + 1));
        }
        chain.push_str("aresample=48000:async=1:first_pts=0");
        if video.is_none() {
            chain.push_str(",astats=metadata=1:reset=1:measure_perchannel=none:measure_overall=Peak_level,ametadata=print:key=lavfi.astats.Overall.Peak_level:file='pipe\\:2':direct=1");
        }
        chain.push_str("[out]");
        c.args([
            "-filter_complex",
            &chain,
            "-map",
            "[out]",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
        ]);
    }
    Ok(c)
}
fn capture(
    video: Option<Spec>,
    system: bool,
    mic: bool,
    path: &Path,
    mode: &AtomicU8,
    elapsed: &AtomicU64,
    peak: Option<&AtomicU16>,
) -> Result<bool> {
    let tmp = tempfile::tempdir()?;
    let ext = if video.is_some() { "mp4" } else { "m4a" };
    let mut list = String::new();
    let mut index = 0;
    let mut total = Duration::ZERO;
    loop {
        match mode.load(Relaxed) {
            CANCELLED => return Ok(false),
            STOPPED => break,
            PAUSED => {
                thread::park_timeout(Duration::from_millis(40));
                continue;
            }
            _ => {}
        }
        let name = format!("part{index}.{ext}");
        let part = tmp.path().join(&name);
        let mut child = source(video, system, mic)?
            .arg(&part)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("请安装 FFmpeg：{e}"))?;
        let stderr = child.stderr.take().unwrap();
        let started = Instant::now();
        thread::scope(|scope| -> Result<()> {
            let reader = scope.spawn(move || {
                let mut message = String::new();
                for line in BufReader::new(stderr)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    if let Some(peak) = peak
                        && let Some(db) = line
                            .strip_prefix("lavfi.astats.Overall.Peak_level=")
                            .and_then(|v| v.parse::<f32>().ok())
                    {
                        peak.fetch_max((32768. * 10f32.powf(db / 20.)) as u16, Relaxed);
                    } else if !line.starts_with("frame:") && message.len() < 1024 {
                        message.push_str(&line);
                    }
                }
                message
            });
            while mode.load(Relaxed) == RUNNING && child.try_wait()?.is_none() {
                elapsed.store((total + started.elapsed()).as_millis() as u64, Relaxed);
                thread::park_timeout(Duration::from_millis(40));
            }
            total += started.elapsed();
            let cancelled = mode.load(Relaxed) == CANCELLED;
            if cancelled {
                let _ = child.kill();
            } else if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"q");
            }
            let deadline = Instant::now() + Duration::from_secs(6);
            while child.try_wait()?.is_none() {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let status = child.wait()?;
            let message = reader.join().unwrap_or_default();
            if !cancelled && !status.success() {
                return Err(format!("FFmpeg 录制失败：{message}").into());
            }
            Ok(())
        })?;
        if mode.load(Relaxed) == CANCELLED {
            return Ok(false);
        }
        if duration(&part).is_ok() {
            list.push_str(&format!("file '{name}'\n"));
            index += 1;
        }
    }
    if index == 0 {
        return Err("没有录制到有效内容".into());
    }
    if index == 1 {
        fs::copy(tmp.path().join(format!("part0.{ext}")), path)?;
    } else {
        let manifest = tmp.path().join("parts.txt");
        fs::write(&manifest, list)?;
        finish(
            ffmpeg()
                .args(["-f", "concat", "-i"])
                .arg(manifest)
                .args(["-c", "copy"])
                .arg(path),
        )?;
    }
    Ok(true)
}
pub fn record(s: Spec, path: &Path, mode: &AtomicU8, elapsed: &AtomicU64) -> Result<Option<f64>> {
    if !capture(
        Some(s),
        s.system_audio,
        s.microphone,
        path,
        mode,
        elapsed,
        None,
    )? {
        return Ok(None);
    }
    Ok(Some(duration(path)?))
}
pub mod audio {
    use super::*;
    #[derive(Default)]
    pub struct Recording {
        pub mode: AtomicU8,
        pub elapsed_ms: AtomicU64,
        pub peak: AtomicU16,
    }
    impl Recording {
        pub fn record(&self, system: bool, mic: bool) -> Result<Option<tempfile::TempPath>> {
            let path = tempfile::Builder::new()
                .suffix(".m4a")
                .tempfile()?
                .into_temp_path();
            Ok(capture(
                None,
                system,
                mic,
                &path,
                &self.mode,
                &self.elapsed_ms,
                Some(&self.peak),
            )?
            .then_some(path))
        }
    }
}

pub fn export_video(
    src: &Path,
    dest: &Path,
    start: f64,
    end: f64,
    quality: i32,
    speed: u32,
) -> Result<()> {
    if !(2..=40).contains(&speed) || !(0.0..end).contains(&start) || !end.is_finite() {
        return Err("无效的导出范围或倍速".into());
    }
    let tmp = tempfile::Builder::new()
        .suffix(".mp4")
        .tempfile_in(dest.parent().ok_or("保存路径无效")?)?;
    if speed == 10 && quality == 0 && start == 0. && end >= duration(src)? - 0.001 {
        fs::copy(src, tmp.path())?;
    } else {
        let (crf, limit, fps) = match quality {
            1 => (20, 1080, 60),
            2 => (23, 720, 30),
            3 => (26, 540, 24),
            4 => (29, 360, 20),
            5 => (32, 240, 15),
            _ => (18, 65535, 60),
        };
        let factor = speed as f64 / 10.;
        let scale = format!("min(1,{limit}/min(iw,ih))");
        let vf = format!(
            "setpts=(PTS-STARTPTS)/{factor},scale='trunc(iw*{scale}/2)*2':'trunc(ih*{scale}/2)*2'"
        );
        let mut tempo = factor;
        let mut af = String::new();
        while tempo < 0.5 {
            af.push_str("atempo=0.5,");
            tempo *= 2.;
        }
        while tempo > 2. {
            af.push_str("atempo=2,");
            tempo /= 2.;
        }
        af.push_str(&format!("atempo={tempo}"));
        finish(
            ffmpeg()
                .args([
                    "-ss",
                    &start.to_string(),
                    "-t",
                    &(end - start).to_string(),
                    "-i",
                ])
                .arg(src)
                .args([
                    "-vf",
                    &vf,
                    "-fpsmax",
                    &fps.to_string(),
                    "-af",
                    &af,
                    "-c:v",
                    "libx264",
                    "-crf",
                    &crf.to_string(),
                    "-c:a",
                    "aac",
                    "-movflags",
                    "+faststart",
                ])
                .arg(tmp.path()),
        )?;
    }
    tmp.persist(dest)?;
    Ok(())
}

pub mod player {
    use super::*;
    use crate::platform::x11::X;
    use serde_json::{Value, json};
    use std::{
        cell::{Cell, RefCell},
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::Child,
    };
    use x11rb::{connection::Connection, protocol::xproto::*};

    // 使用私有 socketpair 控制内嵌播放器，不在文件系统创建 IPC 端口。
    pub struct Player {
        _connection: X,
        child: RefCell<Child>,
        socket: RefCell<BufReader<UnixStream>>,
        ready: Cell<bool>,
        playing: Cell<bool>,
        position: Cell<f64>,
    }
    impl Player {
        pub fn new(parent: u32, path: &Path, [l, t, r, b]: [u32; 4]) -> Result<Self> {
            let x = X::open()?;
            let w = x.generate_id()?;
            x.create_window(
                0,
                w,
                parent,
                l.try_into()?,
                t.try_into()?,
                (r - l).try_into()?,
                (b - t).try_into()?,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )?
            .check()?;
            x.map_window(w)?.check()?;
            let (client, server) = UnixStream::pair()?;
            client.set_nonblocking(true)?;
            let child = Command::new("mpv")
                .args([
                    "--no-config",
                    "--no-terminal",
                    "--no-osc",
                    "--pause",
                    "--keep-open=yes",
                    "--vo=x11",
                    "--input-ipc-client=fd://0",
                    &format!("--wid={w}"),
                    "--",
                ])
                .arg(path)
                .stdin(Stdio::from(OwnedFd::from(server)))
                .spawn()
                .map_err(|e| format!("预览需要 mpv：{e}"))?;
            let p = Self {
                _connection: x,
                child: RefCell::new(child),
                socket: RefCell::new(BufReader::new(client)),
                ready: Cell::new(false),
                playing: Cell::new(false),
                position: Cell::new(0.),
            };
            p.send(json!(["observe_property", 1, "time-pos"]))?;
            Ok(p)
        }
        fn send(&self, command: Value) -> Result<()> {
            writeln!(
                self.socket.borrow_mut().get_mut(),
                "{}",
                json!({"command":command})
            )?;
            Ok(())
        }
        pub fn failed(&self) -> bool {
            let mut reader = self.socket.borrow_mut();
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => return true,
                    Ok(_) => {}
                    Err(e) => return e.kind() != std::io::ErrorKind::WouldBlock,
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v["event"].as_str() {
                    Some("file-loaded") => self.ready.set(true),
                    Some("property-change") if v["name"] == "time-pos" => {
                        if let Some(n) = v["data"].as_f64() {
                            self.position.set(n);
                        }
                    }
                    Some("end-file") => self.playing.set(false),
                    _ => {}
                }
            }
        }
        pub fn ready(&self) -> bool {
            self.ready.get()
        }
        pub fn playing(&self) -> bool {
            self.playing.get()
        }
        pub fn position(&self) -> f64 {
            self.position.get()
        }
        pub fn set_rate(&self, rate: f64) -> Result<()> {
            self.send(json!(["set_property", "speed", rate]))
        }
        pub fn play(&self, rate: f64) -> Result<()> {
            self.set_rate(rate)?;
            self.send(json!(["set_property", "pause", false]))?;
            self.playing.set(true);
            Ok(())
        }
        pub fn pause(&self) -> Result<()> {
            self.send(json!(["set_property", "pause", true]))?;
            self.playing.set(false);
            Ok(())
        }
        pub fn seek(&self, n: f64) -> Result<()> {
            self.send(json!(["seek", n, "absolute+exact"]))?;
            self.position.set(n);
            Ok(())
        }
    }
    impl Drop for Player {
        fn drop(&mut self) {
            let child = self.child.get_mut();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "仅在隔离 Xvfb 中运行，需要 ffmpeg 和 mpv"]
    fn x11_record_pause_preview_and_trim() -> Result<()> {
        assert_eq!(std::env::var("ZHUOQUE_TEST_X11").as_deref(), Ok("1"));
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("record.mp4");
        let s = Spec {
            origin: (0, 0),
            screen: (1280, 800),
            crop: [20, 20, 340, 260],
            fps: 24,
            system_audio: false,
            microphone: false,
        };
        let mode = AtomicU8::new(RUNNING);
        let elapsed = AtomicU64::new(0);
        let n = thread::scope(|scope| -> Result<f64> {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(1050));
                mode.store(PAUSED, Relaxed);
                thread::sleep(Duration::from_millis(550));
                mode.store(RUNNING, Relaxed);
                thread::sleep(Duration::from_millis(1050));
                mode.store(STOPPED, Relaxed);
            });
            Ok(record(s, &path, &mode, &elapsed)?.unwrap())
        })?;
        assert!((1.0..2.6).contains(&n), "{n}");
        let out = dir.path().join("trim.mp4");
        export_video(&path, &out, 0.1, 1., 2, 15)?;
        assert!((0.45..0.85).contains(&duration(&out)?));
        let x = crate::platform::x11::X::open()?;
        let p = player::Player::new(x.root, &out, s.crop)?;
        let t = Instant::now();
        while !p.ready() && t.elapsed() < Duration::from_secs(3) {
            assert!(!p.failed());
            thread::sleep(Duration::from_millis(30));
        }
        assert!(p.ready());
        p.play(1.)?;
        thread::sleep(Duration::from_millis(300));
        assert!(!p.failed() && p.position() > 0.);
        p.pause()?;
        p.seek(0.1)?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
#[ignore = "使用独立的 PulseAudio 空设备测试双路混音"]
fn isolated_audio() -> Result<()> {
    assert_eq!(std::env::var("ZHUOQUE_TEST_PULSE").as_deref(), Ok("1"));
    let r = audio::Recording::default();
    let path = thread::scope(|scope| -> Result<_> {
        scope.spawn(|| {
            thread::sleep(Duration::from_secs(3));
            r.mode.store(STOPPED, Relaxed);
        });
        r.record(true, true)
    })?
    .unwrap();
    assert!(duration(&path)? > 0.1);
    Ok(())
}
