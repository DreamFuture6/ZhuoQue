use super::*;
use crate::settings::kvm::link::tests::clipboard_pair;

fn next(p: &Peer) -> Message {
    let start = Instant::now();
    loop {
        if let Some(m) = p.drag.as_ref().unwrap().queue.lock().unwrap().pop_front() {
            return m;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn local_drop_never_hands_off_after_retreat_or_target_change() {
    use crate::settings::kvm::layout::Desktop;
    let screen = Desktop::new((1920, 1080), vec![(0, 0, 1920, 1080)]).unwrap();
    let map = kvm::Layout::new(&screen, &[(&screen, &[])]);
    let c = Crossing {
        id: 42,
        from: None,
        to: Some([1; 32]),
        pos: (3, 50),
        delta: (4, 0),
        started: Instant::now(),
    };
    assert!(c.still_at_edge(42, &map, (1919, 50), 1));
    assert!(!c.still_at_edge(42, &map, (1918, 50), 1));
    assert!(!c.still_at_edge(42, &map, (1919, 50), 2));
    assert!(!c.still_at_edge(43, &map, (1919, 50), 1));
}

#[test]
fn missed_probe_retries_within_same_press_and_ignores_late_replies() {
    let mut state = State {
        tried: true,
        pending: Some(Crossing {
            id: 3,
            from: Some([1; 32]),
            to: None,
            pos: (3, 40),
            delta: (4, 0),
            started: Instant::now() - Duration::from_secs(1),
        }),
        ..Default::default()
    };
    state.missed(2);
    assert!(!state.can_probe() && state.pending.is_some());
    state.missed(3);
    assert!(state.can_probe() && state.pending.is_none());
    state.retry_after = Some(Instant::now() + Duration::from_secs(1));
    assert!(!state.can_probe());
}

#[test]
fn failed_crossing_preserves_or_restores_the_original_drag() {
    for (from, to) in [
        (None, Some([1; 32])),
        (Some([1; 32]), None),
        (Some([1; 32]), Some([2; 32])),
    ] {
        let mut crossing = Crossing {
            id: 42,
            from,
            to,
            pos: (1, 50),
            delta: (2, 0),
            started: Instant::now(),
        };
        assert!(!crossing.landed(Some([3; 32]), false));
        assert!(!crossing.landed(from, true));
        assert!(crossing.landed(to, true));
        assert_eq!(crossing.to, to);
        assert!(crossing.landed(from, false));
        assert_eq!(crossing.to, from);
    }
}

#[test]
fn drag_limits_apply_to_whole_tree_and_cancel_cleans_partial_files() -> Result<()> {
    let hub = Hub::new(true, 16);
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("目录");
    fs::create_dir(&root)?;
    File::create(root.join("a"))?.set_len(hub.limit)?;
    fs::write(root.join("b"), b"b")?;
    assert!(collect(&hub, 5, vec![root.clone()]).is_err());
    fs::remove_file(root.join("b"))?;
    let local = collect(&hub, 6, vec![root])?;
    let remote = hub
        .source(local.offer.clone(), Origin::Remote(Weak::new()))
        .unwrap();
    let files = Arc::new(Files::default());
    let action = Arc::new(AtomicU8::new(HELD));
    let native = Native {
        id: 6,
        #[cfg(windows)]
        thread: 0,
        action: action.clone(),
        _files: files.clone(),
    };
    native.finish(false);
    native.finish(true);
    assert_eq!(action.load(Relaxed), CANCEL);
    assert_eq!(
        files.paths(&remote, &action).unwrap_err().to_string(),
        "已取消拖放"
    );
    assert!(files.cache.lock().unwrap().is_none());
    // 首块已经读入后取消，不能继续写完整个文件。
    let Origin::Local(data) = &local.origin else {
        unreachable!()
    };
    let partial = local.write_files("zhuoque-drop-", || {
        if data.open.lock().unwrap().is_some() {
            return Err("取消后续分块".into());
        }
        Ok(())
    });
    assert_eq!(partial.unwrap_err().to_string(), "取消后续分块");
    assert!(Port::default().receive(true, Message::Probe(1)).is_err());
    assert!(
        Port::default()
            .receive(true, Message::End(1, true))
            .is_err()
    );
    Ok(())
}

#[test]
fn drag_relays_only_to_target_without_replacing_clipboard() -> Result<()> {
    let center = Service::without_system_clipboard(true);
    let left = Service::without_system_clipboard(false);
    let right = Service::without_system_clipboard(false);
    let (a, source) = clipboard_pair();
    let (b, dest) = clipboard_pair();
    for (hub, peer) in [
        (&center, &a),
        (&center, &b),
        (&left, &source),
        (&right, &dest),
    ] {
        hub.attach(peer);
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("目录");
    fs::create_dir_all(root.join("子目录"))?;
    let bytes: Vec<_> = (0..BLOCK * 2 + 12).map(|i| (i / BLOCK) as u8).collect();
    fs::write(root.join("子目录/a.bin"), &bytes)?;
    fs::write(root.join("空文件"), [])?;
    let id = 61;
    a.send_drag(&Message::Probe(id))?;
    assert!(matches!(next(&source), Message::Probe(61)));
    let local = collect(&left.0, id, vec![root.clone()])?;
    source.send_files(&local)?;
    let Message::Files(offer) = next(&a) else {
        panic!()
    };
    let relay = center
        .0
        .source(offer, Origin::Remote(Arc::downgrade(&a)))
        .unwrap();
    b.send_files(&relay)?;
    let Message::Files(offer) = next(&dest) else {
        panic!()
    };
    let incoming = right
        .0
        .source(offer, Origin::Remote(Arc::downgrade(&dest)))
        .unwrap();
    // 折返时仅取消当前目标，源端要能以原路径重新开始同一场拖动。
    b.send_drag(&Message::End(id, false))?;
    assert!(matches!(next(&dest), Message::End(61, false)));
    a.send_files(&relay)?;
    let Message::Files(back) = next(&source) else {
        panic!()
    };
    let port = source.drag.as_ref().unwrap();
    port.clear(id - 1);
    let original = port.source(back.id).unwrap();
    assert!(Arc::ptr_eq(&original, &local));
    assert_eq!(
        Files::default().paths(&original, &AtomicU8::new(HELD))?,
        [root]
    );
    b.send_files(&relay)?;
    assert!(matches!(next(&dest), Message::Files(o) if o.id == id));
    b.send_drag(&Message::End(id, true))?;
    assert!(matches!(next(&dest), Message::End(61, true)));
    let files = Files::default();
    let paths = files.paths(&incoming, &AtomicU8::new(DROP))?;
    assert_eq!(paths.len(), 1);
    assert_eq!(fs::read(paths[0].join("子目录/a.bin"))?, bytes);
    assert_eq!(fs::metadata(paths[0].join("空文件"))?.len(), 0);
    for service in [&center, &left, &right] {
        assert!(service.0.current.lock().unwrap().is_none());
        assert!(service.0.incoming.lock().unwrap().is_none());
    }
    port.clear(id);
    assert!(port.source(id).is_none());
    drop(files);
    assert!(!paths[0].exists());
    for peer in [a, b, source, dest] {
        peer.close();
    }
    Ok(())
}
