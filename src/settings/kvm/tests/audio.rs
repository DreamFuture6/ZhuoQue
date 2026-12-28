use super::super::{clipboard::Service, link::tests::clipboard_pair};
use super::*;

#[test]
fn audio_routes_allow_multiple_inputs_and_one_exclusive_output() -> Result<()> {
    let mut route = Route::default();
    let a = Remote([1; 32]);
    let b = Remote([2; 32]);
    assert!(route.assign(a, 2)?);
    assert!(!route.assign(a, 2)?);
    route.assign(b, 2)?;
    assert_eq!(route.output, None);
    route.assign(Local, 1)?;
    assert_eq!(route.inputs, [a, b]);
    assert_eq!(route.output, Some(Local));
    route.assign(a, 1)?;
    assert_eq!(route.inputs, [b]);
    assert_eq!(route.output, Some(a));
    assert_eq!(route.role(Local), 0);
    route.assign(Local, 2)?;
    route.assign(b, 0)?;
    assert_eq!(route.inputs, [Local]);
    assert_eq!(route.output, Some(a));
    assert!(route.assign(b, 3).is_err());
    route.assign(a, 0)?;
    assert_eq!(route.inputs, [Local]);
    assert_eq!(route.output, None);
    let restored: Route = serde_json::from_slice(&serde_json::to_vec(&route)?)?;
    assert_eq!(restored, route);
    Ok(())
}

#[test]
fn failed_audio_input_keeps_remaining_route() {
    let mut route = Route {
        inputs: vec![Local, Remote([1; 32]), Remote([2; 32])],
        output: Some(Remote([3; 32])),
    };
    assert!(route.remove_if(|d| d == Remote([1; 32])));
    assert_eq!(route.inputs, [Local, Remote([2; 32])]);
    assert_eq!(route.output, Some(Remote([3; 32])));
    assert!(!route.remove_if(|_| false));
    assert!(route.remove_if(|d| d == Remote([3; 32])));
    assert_eq!(route.output, None);
    assert_eq!(route.inputs, [Local, Remote([2; 32])]);
}

#[test]
fn audio_mixing_preserves_stereo_and_limits_after_summing() {
    let mut sum = [0; 4];
    for samples in [
        [30000i16, -30000, 20000, -20000],
        [30000, -30000, 20000, -20000],
        [-30000, 30000, 0, 0],
    ] {
        accumulate(&mut sum, &samples.map(i16::to_le_bytes).concat());
    }
    let mut out = [0; 8];
    render(&mut out, &sum);
    assert_eq!(
        out.as_slice(),
        [30000, -30000, i16::MAX, i16::MIN]
            .map(i16::to_le_bytes)
            .concat()
    );
}

#[test]
fn audio_bind_tracks_roles_by_key_when_device_order_changes() -> Result<()> {
    use super::super::{State, bind_devices};
    use slint::ComponentHandle;
    let _adapter = crate::platform::offscreen_window()?;
    let ui = crate::Settings::new()?;
    let page = ui.global::<crate::Kvm>();
    page.set_sender(true);
    let mut endpoints = Vec::new();
    let mut state = State {
        devices: vec![
            ([1; 32], "1".into(), true),
            ([2; 32], "2".into(), false),
            ([3; 32], "3".into(), true),
        ],
        ..Default::default()
    };
    state.audio[0].assign(Local, 1)?;
    state.audio[0].assign(Remote([1; 32]), 2)?;
    state.audio[0].assign(Remote([3; 32]), 2)?;
    state.audio[1].assign(Remote([1; 32]), 1)?;
    let computers = bind_devices(&page, &state, &mut endpoints);
    assert_eq!(page.get_local().speaker, 1);
    assert_eq!(computers[1].speaker, 2);
    assert_eq!(computers[3].speaker, 2);
    assert!(!computers[2].audio);
    assert_eq!(computers[1].microphone, 1);
    assert_eq!(page.get_audio_hint(), "麦克风待选入口");
    state.audio_waiting = true;
    bind_devices(&page, &state, &mut endpoints);
    assert_eq!(page.get_audio_hint(), "正在连接音频设备…");
    state.audio_waiting = false;
    state.audio[1].assign(Local, 2)?;
    state.devices.swap(0, 2);
    let computers = bind_devices(&page, &state, &mut endpoints);
    assert_eq!(
        endpoints,
        [Local, Remote([3; 32]), Remote([2; 32]), Remote([1; 32])]
    );
    assert_eq!(computers[3].desk, 3);
    assert_eq!(computers[3].ip, "1");
    assert!(computers[3].audio);
    assert_eq!(page.get_local().microphone, 2);
    assert_eq!(computers[1].microphone, 0);
    assert_eq!(computers[3].microphone, 1);
    assert_eq!(page.get_audio_hint(), "");

    // 本地命令会在点击回调返回前刷新设备列表。
    let weak = ui.as_weak();
    page.on_audio(move |_, desk, _| {
        let ui = weak.upgrade().unwrap();
        bind_devices(&ui.global::<crate::Kvm>(), &state, &mut endpoints);
        assert_eq!(
            endpoints[desk as usize],
            if desk == 0 { Local } else { Remote([3; 32]) }
        );
    });
    page.invoke_audio(0, 0, 2);
    page.invoke_audio(1, 1, 1);
    Ok(())
}

#[test]
fn audio_rejects_remote_control_of_controller_and_late_frames() -> Result<()> {
    let port = Port::default();
    let start = |id, mode| {
        serde_json::to_vec(&Signal::Start {
            id,
            capture: true,
            mode,
        })
        .unwrap()
    };
    assert!(port.control(true, &start(3, 1)).is_err());
    assert!(port.control(false, &start(2, 1)).is_err());
    assert!(port.control(false, &start(3, -1)).is_err());
    assert!(port.frame(&[0; 8]).is_err());
    port.control(false, &start(5, 1))?;
    port.control(false, &start(3, 1))?;
    port.control(false, &serde_json::to_vec(&Signal::End(3, "".into()))?)?;
    assert_eq!(port.slot(5).request, Some(true));
    let (tx, rx) = mpsc::sync_channel(1);
    port.slot(5).frames = Some(tx);
    let mut frame = vec![0; PCM + 8];
    for id in [3u64, 5, 5] {
        frame[..8].copy_from_slice(&id.to_le_bytes());
        port.frame(&frame)?;
    }
    assert_eq!(rx.try_recv()?, frame);
    assert!(rx.try_recv().is_err());
    port.control(false, &serde_json::to_vec(&Signal::End(5, "".into()))?)?;
    assert!(port.slot(5).request.is_none());
    assert!(port.slot(5).frames.is_none());
    Ok(())
}

fn wait(check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(3), "没有收到音频消息");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn encrypted_audio_relay_prepares_destination_then_forwards_and_stops() -> Result<()> {
    relay(false)
}

#[test]
fn encrypted_audio_mixes_two_inputs_and_does_not_wait_for_silence() -> Result<()> {
    relay(true)
}

fn relay(multiple: bool) -> Result<()> {
    let center = Service::without_system_clipboard(true);
    let left = Service::without_system_clipboard(false);
    let right = Service::without_system_clipboard(false);
    let (a, source) = clipboard_pair();
    let (b, target) = clipboard_pair();
    for (hub, peer) in [
        (&center, &a),
        (&center, &b),
        (&left, &source),
        (&right, &target),
    ] {
        hub.attach(peer);
    }
    let mut sources = vec![Some(a.clone())];
    let second = multiple.then(|| {
        let extra = Service::without_system_clipboard(false);
        let (c, other) = clipboard_pair();
        center.attach(&c);
        extra.attach(&other);
        sources.push(Some(c.clone()));
        (extra, c, other)
    });
    let id = if multiple { 6 } else { 7 };
    let input = source.audio.as_ref().unwrap();
    let output = target.audio.as_ref().unwrap();
    let transfer = Transfer {
        controller: true,
        id,
        sources,
        target: Some(b.clone()),
        stopped: AtomicBool::default(),
        active: AtomicBool::default(),
    };
    for peer in transfer.peers() {
        peer.audio.as_ref().unwrap().slot(id).id = id;
    }
    let handle = thread::spawn(move || {
        let error = transfer.run().unwrap_err().to_string();
        transfer.finish(&error);
        error
    });
    wait(|| output.slot(id).request == Some(false));
    assert!(input.slot(id).request.is_none());
    let (tx, rx) = mpsc::sync_channel(1);
    output.slot(id).frames = Some(tx);
    target.signal(Signal::Ready(id))?;
    wait(|| input.slot(id).request == Some(true));
    let mut frame = vec![32; PCM + 8];
    frame[..8].copy_from_slice(&id.to_le_bytes());
    source.send_audio(&frame)?;
    source.signal(Signal::Ready(id))?;
    if let Some((_, _, other)) = &second {
        wait(|| other.audio.as_ref().unwrap().slot(id).request == Some(true));
        other.send_audio(&frame)?;
        other.signal(Signal::Ready(id))?;
        let mut mixed = frame.clone();
        mixed[8..].fill(64);
        assert_eq!(rx.recv_timeout(Duration::from_secs(3))?, mixed);
        other.send_audio(&frame)?;
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(3))?, frame);
    source.signal(Signal::End(id, "停止采集".into()))?;
    wait(|| output.slot(id).ended.is_some());
    assert_eq!(handle.join().unwrap(), "停止采集");
    assert!(!a.closed.load(Relaxed) && !b.closed.load(Relaxed));
    if let Some((_, c, other)) = &second {
        wait(|| other.audio.as_ref().unwrap().slot(id).ended.is_some());
        c.close();
    }
    a.close();
    b.close();
    Ok(())
}
