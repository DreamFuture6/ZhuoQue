use super::*;

#[test]
fn crossing_dpi_keeps_the_image_aligned_with_the_pixel_buffer() -> Result<()> {
    use slint::platform::{self, WindowEvent};
    let adapter = crate::platform::offscreen_window()?;
    let ui = PinnedImage::new()?;
    let image = |blue| {
        image_for_ui(&RgbaImage::from_fn(241, 161, |x, y| {
            image::Rgba([
                if x < 120 { 255 } else { 0 },
                if y < 80 { 255 } else { 0 },
                blue,
                255,
            ])
        }))
    };
    ui.show()?;
    let window = ui.window();
    let size = PhysicalSize::new(241, 161);
    window.set_size(size);
    let mut pixels = vec![slint::Rgb8Pixel::default(); 241 * 161];
    let mut blue = 80;
    for scale_factor in [1., 1.5, 1., 2., 1.25, 1.75, 1.] {
        // 仅改变 DPI，不再调用 set_size，模拟跨屏但物理尺寸未变化的窗口。
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        sync_pin_size(window);
        // 每帧改变蓝色通道，避免上一块屏幕的残留像素误通过校验。
        blue = 255 - blue;
        ui.set_picture(image(blue));
        platform::update_timers_and_animations();
        assert!(adapter.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 241);
        }));
        assert_eq!(window.size(), size);
        for (x, y) in [(108, 72), (132, 72), (108, 88), (132, 88), (220, 140)] {
            let pixel = pixels[y * 241 + x];
            assert_eq!(
                (pixel.r > 128, pixel.g > 128),
                (x < 120, y < 80),
                "DPI {scale_factor} at {x},{y}"
            );
            assert!(pixel.b.abs_diff(blue) <= 1);
        }
    }
    ui.hide()?;
    Ok(())
}

#[test]
fn history_keeps_newest_records_and_images() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pins = Manager::load(dir.path().into())?;
    for i in 0..16 {
        let id = i.to_string();
        fs::write(pin_path(&pins.dir, &id), [])?;
        pins.closed.borrow_mut().push(Record {
            id,
            width: 20,
            height: 20,
            zoom: Cell::new(100),
            opacity: Cell::new(100),
        });
    }
    let index = dir.path().join("pins.json");
    // 用目录阻止索引替换，失败时不得提前丢弃记录或 PNG。
    fs::create_dir(&index)?;
    assert!(pins.clear_history().is_err());
    let limit = pins.history_limit.get();
    assert!(pins.set_history_limit(10).is_err());
    assert_eq!(pins.history_limit.get(), limit);
    assert!(pins.delete_record("7").is_err());
    assert_eq!(pins.closed.borrow()[7].id, "7");
    assert!(pin_path(&pins.dir, "7").exists());
    assert_eq!(pins.closed.borrow().len(), 16);
    assert!(pin_path(&pins.dir, "0").exists());
    fs::remove_dir(&index)?;
    pins.set_history_limit(15)?;
    pins.set_history_limit(10)?;
    let expected: Index = Index {
        closed: pins.closed.borrow().clone(),
        active: vec![],
    };
    assert_eq!(fs::read(&index)?, serde_json::to_vec(&expected)?);
    assert!(!pin_path(&pins.dir, "5").exists());
    assert!(pin_path(&pins.dir, "6").exists());
    // 模拟退出前仍有贴图，活动记录应接在已关闭的记录之后。
    let (closed, active) = expected.closed.split_at(8);
    pins.write_index(closed, active.iter().collect())?;
    let saved: Index = serde_json::from_slice(&fs::read(index)?)?;
    assert_eq!(saved.active.len(), 2);
    let restored = Manager::load(dir.path().into())?;
    let records = restored.closed.borrow();
    assert_eq!(records.len(), 10);
    assert_eq!(records[0].zoom.get(), 150);
    assert_eq!(records.last().unwrap().id, "15");
    Ok(())
}
