use super::*;
use Packet::*;

#[test]
fn mouse_speed_accumulates_signed_motion_per_device() {
    let mut slow = MouseSpeed::new(5);
    let mut fast = MouseSpeed::new(15);
    assert_eq!(slow.apply((1, -1)), (0, 0));
    assert_eq!(fast.apply((-1, 3)), (-1, 4));
    assert_eq!(slow.apply((1, -1)), (1, -1));
    assert_eq!(fast.apply((-1, 1)), (-2, 2));
    assert_eq!(slow.apply((1, 0)), (0, 0));
    assert_eq!(slow.apply((-1, 0)), (0, 0));
    slow = MouseSpeed::new(10);
    assert_eq!(slow.apply((-7, 9)), (-7, 9));
}

#[test]
fn private_peers_must_be_on_link() {
    let lan = Lan {
        ip: Ipv4Addr::new(192, 168, 1, 100),
        prefix: 24,
        index: 1,
    };
    assert!(lan.allows(Ipv4Addr::new(192, 168, 1, 42)));
    for ip in [
        "192.168.1.100",
        "192.168.1.0",
        "192.168.1.255",
        "192.168.2.1",
        "10.0.0.1",
        "127.0.0.1",
        "169.254.1.2",
        "0.0.0.0",
        "8.8.8.8",
        "224.0.0.1",
    ] {
        assert!(!lan.allows(ip.parse().unwrap()), "{ip}");
    }
    assert!(route(Ipv4Addr::LOCALHOST).is_err());
}

// 本机回环只用于测试传输，不注入真实输入。
type Side = (Channel, super::Key, super::Key);
fn pair() -> (Side, Side) {
    pair_with(1)
}

fn pair_with(id: u8) -> (Side, Side) {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let receiver = thread::spawn(move || {
        Channel::open(listener.accept().unwrap().0, false, &[id; 32]).unwrap()
    });
    let sender = Channel::open(TcpStream::connect(addr).unwrap(), true, &[2; 32]).unwrap();
    (sender, receiver.join().unwrap())
}

#[test]
fn six_latency_grades_and_fixed_intervals() {
    assert_eq!(
        [4, 10, 20, 40, 80, 81].map(|ms| Latency::default().sample(Duration::from_millis(ms), 0)),
        [1, 2, 3, 4, 5, 6]
    );
    assert_eq!(interval(0), Duration::from_millis(2));
    for hz in RATES {
        let nanos = interval(hz).as_nanos();
        assert!(
            (nanos - 1) * u128::from(hz) < 1_000_000_000 && nanos * u128::from(hz) >= 1_000_000_000
        );
    }
}

#[test]
fn status_ignores_spikes_and_threshold_jitter() {
    let mut latency = Latency::default();
    let mut grade = 0;
    for ms in [4, 5, 3, 110, 4, 3, 5, 4, 4, 5, 100, 111, 112, 106] {
        grade = latency.sample(Duration::from_millis(ms), grade);
        assert_eq!(grade, 1);
    }
    grade = latency.sample(Duration::from_millis(99), grade);
    assert_eq!(grade, 6);
    for _ in 0..5 {
        grade = latency.sample(Duration::from_millis(1), grade);
    }
    assert_eq!(grade, 1);
}

#[test]
fn new_devices_require_code_and_local_consent() {
    let ((mut a, peer, binding), (mut b, client, other)) = pair();
    assert_eq!(binding, other);
    assert_ne!(peer, client);
    let (post, notices) = mpsc::channel();
    let (tx, rx) = mpsc::sync_channel(1);
    let (tx2, rx2) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        assert!(b.authorize(false, false, &other, &rx, &post).unwrap());
        let (remote, only) = b
            .computer(
                &Computer {
                    name: "测试设备".into(),
                    system: "Ubuntu 24.04".into(),
                },
                false,
            )
            .unwrap();
        assert_eq!(remote, *LOCAL);
        assert!(only);
        b.send(Paired).unwrap();
    });
    let (send, steps) = mpsc::channel();
    let caller = thread::spawn(move || {
        assert!(a.authorize(true, true, &binding, &rx2, &send).unwrap());
        let (remote, only) = a.computer(&LOCAL, true).unwrap();
        assert!(only);
        assert_eq!(remote.name, "测试设备");
        assert_eq!(remote.system, "Ubuntu 24.04");
        assert!(a.read().is_err());
    });
    let Notice::Code(code) = steps.recv().unwrap() else {
        panic!()
    };
    code.send(*b"6TEST9").unwrap();
    let Notice::Code(code) = notices.recv().unwrap() else {
        panic!()
    };
    code.send(*b"6TEST9").unwrap();
    let Notice::Waiting = steps.recv().unwrap() else {
        panic!()
    };
    let Notice::Approve(allow) = notices.recv().unwrap() else {
        panic!()
    };
    assert!(!caller.is_finished());
    allow.send(()).unwrap();
    server.join().unwrap();
    caller.join().unwrap();

    // 使用相同设备私钥的新连接，握手每次不同，两端均认可公钥后才免配对。
    let ((mut a, peer2, first), (mut b, client2, second)) = pair();
    assert_eq!((peer, client), (peer2, client2));
    assert_ne!(binding, first);
    let (post, notices) = mpsc::channel();
    drop((tx, tx2));
    let worker = thread::spawn(move || {
        let (_tx, rx) = mpsc::sync_channel(1);
        assert!(!b.authorize(false, true, &second, &rx, &post).unwrap());
        let (_, only) = b
            .computer(
                &Computer {
                    name: "改名".into(),
                    system: "Ubuntu 24.04".into(),
                },
                false,
            )
            .unwrap();
        assert!(!only);
        b.screens(
            &Desktop::new(
                (3840, 1080),
                vec![(0, 0, 1920, 1080), (1920, 0, 1920, 1080)],
            )
            .unwrap(),
        )
        .unwrap()
    });
    let (post, steps) = mpsc::channel();
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(!a.authorize(true, true, &first, &rx, &post).unwrap());
    let (remote, only) = a.computer(&LOCAL, false).unwrap();
    assert!(!only);
    assert_eq!(remote.name, "改名");
    assert!(notices.try_recv().is_err() && steps.try_recv().is_err());
    let local = Desktop::new((65535, 65535), vec![(0, 0, 65535, 65535)]).unwrap();
    assert_eq!(a.screens(&local).unwrap().screens.len(), 2);
    assert_eq!(worker.join().unwrap(), local);
}

#[test]
fn add_rejects_a_control_handshake_without_pairing_receipt() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    b.send_block::<512>(&*LOCAL).unwrap();
    b.send(Screen(0, 0, 800, 600)).unwrap();
    assert!(a.computer(&LOCAL, true).is_err());
}

#[test]
fn legacy_receiver_can_still_request_confirmation() {
    let ((mut a, _, first), (mut b, _, _)) = pair();
    let (post, notices) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (_tx, rx) = mpsc::sync_channel(1);
        a.authorize(true, true, &first, &rx, &post).unwrap()
    });
    assert_eq!(b.read().unwrap(), Packet::Known(true));
    b.send(Packet::Confirm).unwrap();
    assert!(matches!(notices.recv(), Ok(Notice::Waiting)));
    b.send(Packet::Approved).unwrap();
    assert!(!worker.join().unwrap());
}

#[test]
fn disconnect_invalidates_pending_consent() {
    let ((a, _, _), (b, _, _)) = pair();
    let (post, notices) = mpsc::channel();
    let (_tx, rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || prompt(&b.tcp, Notice::Approve, &rx, &post).is_err());
    let Notice::Approve(allow) = notices.recv().unwrap() else {
        panic!()
    };
    drop(a);
    assert!(worker.join().unwrap());
    assert!(allow.send(()).is_err());
}

#[test]
fn incorrect_code_never_reaches_consent() {
    let ((mut a, _, binding), (mut b, _, other)) = pair();
    let server = thread::spawn(move || b.pair(false, *b"TEST88", &other).is_err());
    assert!(a.pair(true, *b"TEST99", &binding).is_err());
    assert!(server.join().unwrap());
}

#[test]
fn cannot_enter_before_authentication() {
    let ((mut a, _, _), (mut b, _, other)) = pair();
    let (_tx, rx) = mpsc::sync_channel(1);
    let (post, notices) = mpsc::channel();
    a.send(Enter).unwrap();
    assert!(b.authorize(false, true, &other, &rx, &post).is_err());
    assert!(notices.try_recv().is_err());
}

#[test]
fn fullscreen_defers_layout_checks_until_the_desktop_settles() -> Result<()> {
    let local = Desktop::new((1920, 1080), vec![(0, 0, 1920, 1080)])?;
    let changed = || Desktop::new((1280, 720), vec![(0, 0, 1280, 720)]);
    let mut pending = false;
    assert!(!layout_changed(&mut pending, &local, false, changed));
    for _ in 0..5 {
        assert!(!layout_changed(
            &mut pending,
            &local,
            true,
            || unreachable!()
        ));
    }
    assert!(!layout_changed(&mut pending, &local, false, || Err(
        "切换中".into()
    )));
    assert!(!layout_changed(&mut pending, &local, false, || Ok(
        local.clone()
    )));
    assert!(!layout_changed(&mut pending, &local, false, changed));
    assert!(layout_changed(&mut pending, &local, false, changed));
    Ok(())
}

#[test]
fn screen_lock_follows_nested_actions_and_falls_back_for_legacy_peers() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    let receiver = thread::spawn(move || b.computer(&LOCAL, false).unwrap());
    a.computer(&LOCAL, false).unwrap();
    receiver.join().unwrap();
    assert!(a.screen_lock && a.prevent_sleep && a.clipboard && a.images && a.audio && a.drag);
    let mut held = input::Held::default();
    use super::super::{RECEIVING, ScreenLock};
    assert!(ScreenLock::acquire().is_none());
    RECEIVING.set(true);
    use crate::settings::input::Selection;
    assert!(!Selection::active());
    let capture = Selection::begin();
    assert!(Selection::active());
    assert_eq!(held.heartbeat(2, a.screen_lock, false), Ping(2));
    assert_eq!(held.heartbeat(2, a.screen_lock, true), Hold);
    held.apply(Enter).unwrap();
    assert_eq!(held.heartbeat(3, a.screen_lock, false), Hold);
    assert_eq!(held.heartbeat(3, false, true), Ping(3));
    let ocr = Selection::begin();
    drop(capture);
    assert!(Selection::active());
    assert_eq!(held.heartbeat(3, a.screen_lock, false), Hold);
    drop(ocr);
    assert!(!Selection::active());
    assert_eq!(held.heartbeat(4, a.screen_lock, true), Hold);
    assert_eq!(held.heartbeat(4, a.screen_lock, false), Ping(4));
    RECEIVING.set(false);

    let ((mut a, _, _), (mut b, _, _)) = pair();
    b.send_block::<512>(&*LOCAL).unwrap();
    a.computer(&LOCAL, false).unwrap();
    assert!(!a.screen_lock && !a.prevent_sleep && !a.clipboard && !a.images && !a.audio && !a.drag);
    let info: Computer = b.read_block::<512, _>(TIMEOUT).unwrap();
    assert_eq!(info, *LOCAL);
}

#[test]
fn sleep_request_tracks_the_connection_and_live_edits() -> Result<()> {
    struct Request(mpsc::Sender<bool>);
    impl Drop for Request {
        fn drop(&mut self) {
            let _ = self.0.send(false);
        }
    }

    let ((mut a, _, _), (mut b, _, _)) = pair();
    let (state, changes) = mpsc::channel();
    let receiver = thread::spawn(move || {
        let (_tx, rx) = mpsc::sync_channel(1);
        b.computer(&LOCAL, false).unwrap();
        b.receive(
            &rx,
            &Live::default(),
            || {
                state.send(true)?;
                Ok(Request(state.clone()))
            },
            || Ok(false),
        )
        .is_err()
    });
    a.computer(&LOCAL, false)?;
    let (tx, rx) = mpsc::sync_channel(8);
    let (post, notices) = mpsc::channel();
    let mut link = Link {
        tx,
        notices,
        live: Arc::default(),
        ip: None,
        remote: None,
        speed: MouseSpeed::new(10),
        initial_prevent_sleep: Some(true),
        worker: None,
    };
    link.configure(10, false)?;
    link.configure(15, true)?;
    link.ready()?;
    assert_eq!(rx.try_recv()?, Start);
    link.worker = Some(thread::spawn(move || {
        a.forward(&rx, &Live::default(), &post, interval(500), || Ok(()))
            .unwrap();
    }));
    // 尚未穿屏也应保持唤醒，离开被控端或重复保存不应释放或叠加请求。
    assert!(changes.recv_timeout(TIMEOUT)?);
    link.send(Leave)?;
    link.configure(15, true)?;
    link.configure(15, false)?;
    assert!(!changes.recv_timeout(TIMEOUT)?);
    link.configure(15, true)?;
    assert!(changes.recv_timeout(TIMEOUT)?);
    drop(link);
    assert!(receiver.join().unwrap());
    assert!(!changes.recv_timeout(TIMEOUT)?);
    assert!(changes.try_recv().is_err());
    Ok(())
}

#[test]
fn movement_is_flushed_before_clicks_and_link_loss_stops_forwarding() {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    a.screen_lock = true;
    let actions = [
        Enter,
        Move(1, 2),
        Move(3, 4),
        Button(0, true),
        Button(0, false),
        Key(0xe05b, true),
        Key(0xe05b, false),
        Key(0x38, true),
        Key(0x0f, true),
        Key(0x0f, false),
        Key(0x38, false),
        Key(0x1d, true),
        Key(0x39, true),
        Key(0x39, false),
        Key(0x1d, false),
        Leave,
        Enter,
        Move(5, 6),
        Leave,
    ];
    let (tx, rx) = mpsc::sync_channel(actions.len());
    let live = Arc::new(Live::default());
    for p in actions {
        if input::shortcut_press(p) {
            live.pending.fetch_add(1, Ordering::Relaxed);
        }
        tx.send(p).unwrap();
    }
    let (post, notices) = mpsc::channel();
    let status = live.clone();
    let worker = thread::spawn(move || {
        a.forward(&rx, &status, &post, interval(500), || Ok(()))
            .is_err()
    });
    assert_eq!(b.read().unwrap(), Ping(0));
    b.send(Ping(0)).unwrap();
    for p in actions {
        assert_eq!(b.read().unwrap(), p);
    }
    assert!(matches!(b.read().unwrap(), Ping(1..=6)));
    assert_ne!(live.pending.load(Ordering::Acquire), 0);
    b.send(Hold).unwrap();
    let pulse = b.read().unwrap();
    assert_eq!(live.pending.load(Ordering::Acquire), 0);
    assert!(live.locked.load(Ordering::Relaxed));
    b.send(pulse).unwrap();
    assert!(matches!(b.read().unwrap(), Ping(1..=6)));
    assert!(!live.locked.load(Ordering::Relaxed));
    b.send(Leave).unwrap();
    assert!(matches!(notices.recv_timeout(TIMEOUT), Ok(Notice::Blocked)));
    drop(b);
    assert!(worker.join().unwrap());
}

#[cfg(target_os = "linux")]
#[test]
fn motion_bursts_keep_the_last_position_before_each_click() -> Result<()> {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    let (tx, rx) = mpsc::sync_channel(6);
    let (post, notices) = mpsc::channel();
    let link = Link {
        tx,
        notices,
        live: Arc::default(),
        ip: None,
        remote: None,
        speed: MouseSpeed::new(10),
        initial_prevent_sleep: None,
        worker: None,
    };
    // 模拟心跳等待期间连续收到两批位移，六个槽位必须容得下完整的拖动。
    link.send(Enter)?;
    for down in [true, false] {
        for x in 0..4096 {
            link.send(Move(x, down as u16))?;
        }
        link.send(Button(0, down))?;
    }
    link.send(Leave)?;
    let live = link.live.clone();
    let worker = thread::spawn(move || {
        a.forward(&rx, &live, &post, interval(500), || Ok(()))
            .is_ok()
    });
    assert_eq!(b.read()?, Ping(0));
    b.send(Ping(0))?;
    for p in [
        Enter,
        Move(4095, 1),
        Button(0, true),
        Move(4095, 0),
        Button(0, false),
        Leave,
    ] {
        assert_eq!(b.read()?, p);
    }
    drop(link);
    assert!(worker.join().unwrap());
    Ok(())
}

// 在回环端只回送心跳，记录各自解密后的输入，避免注册全局钩子或操作真实桌面。
pub(in crate::settings::kvm) fn loopback(id: u8) -> (Link, Receiver<Packet>) {
    let ((mut a, key, _), (mut b, _, _)) = pair_with(id);
    let w = 100 * u16::from(id);
    let (tx, rx) = mpsc::sync_channel(16);
    let (post, notices) = mpsc::channel();
    let (send, events) = mpsc::channel();
    let live = Arc::new(Live::default());
    live.socket.set(a.tcp.try_clone().unwrap()).unwrap();
    let shared = live.clone();
    let worker = thread::spawn(move || {
        let _ = a.forward(&rx, &shared, &post, interval(500), || Ok(()));
    });
    thread::spawn(move || {
        while let Ok(p) = b.read() {
            if matches!(p, Ping(_)) {
                if b.send(p).is_err() {
                    break;
                }
            } else if send.send(p).is_err() {
                break;
            }
        }
    });
    (
        Link {
            tx,
            notices,
            live,
            worker: Some(worker),
            ip: Some(Ipv4Addr::new(127, 0, 0, id)),
            speed: MouseSpeed::new(10),
            initial_prevent_sleep: None,
            remote: Some((key, Desktop::new((w, 100), vec![(0, 0, w, 100)]).unwrap())),
        },
        events,
    )
}

pub(in crate::settings::kvm) fn clipboard_pair() -> (Arc<clipboard::Peer>, Arc<clipboard::Peer>) {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    let receiver = thread::spawn(move || {
        b.computer(&LOCAL, false).unwrap();
        let peer = b.open_clipboard(false).unwrap();
        b.send(Ping(2)).unwrap();
        peer
    });
    a.computer(&LOCAL, false).unwrap();
    let peer = a.open_clipboard(true).unwrap();
    assert_eq!(a.read().unwrap(), Ping(2));
    (peer, receiver.join().unwrap())
}

#[test]
fn delayed_heartbeat_does_not_disconnect_or_delay_queued_input() -> Result<()> {
    let ((mut a, _, _), (mut b, _, _)) = pair();
    a.tcp.set_read_timeout(Some(TIMEOUT))?;
    let (tx, rx) = mpsc::sync_channel(2);
    let (post, _notices) = mpsc::channel();
    let worker = thread::spawn(move || {
        a.forward(&rx, &Live::default(), &post, interval(500), || Ok(()))
            .is_ok()
    });
    let ping = b.read()?;
    tx.send(PreventSleep(true))?; // 旧版没有声明支持，不发送新报文。
    tx.send(Enter)?;
    thread::sleep(Duration::from_millis(950));
    b.send(ping)?;
    assert_eq!(b.read()?, Enter);
    tx.send(Stop)?;
    assert!(worker.join().unwrap());
    Ok(())
}
