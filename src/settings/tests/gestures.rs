use super::*;

#[test]
fn recording_explorer_delay_and_settings_gesture() {
    assert!(
        mouse::choices("Internal")
            .windows(2)
            .any(|p| p == [("OCR", "文字识别"), ("Audio", "录音")])
    );
    assert!(mouse::choices("System").contains(&("Explorer", "打开资源管理器")));
    assert!(
        OPS.windows(2)
            .any(|p| p[0].0 == "Text" && p[1].0 == "Delay")
    );
    let c = crate::settings::Config::default();
    let action = c.mouse.global.last().unwrap();
    assert_eq!(action.sign, "M");
    assert_eq!(action.name, "打开配置界面");
    assert_eq!(action.commands, [["Internal", "Settings"]]);
    assert_eq!(c.mouse.global.iter().filter(|a| a.sign == "M").count(), 1);
}

#[test]
fn available_gestures_follow_the_edited_list() {
    let all = icons();
    let mut c = crate::settings::Config::default();
    let actions = &mut c.mouse.global;
    actions[0].enabled = false;
    let free = available_icons(&all, actions, -1);
    assert_eq!(free.row_count() + actions.len(), all.row_count());
    let assigned = |icon: GestureIcon| icon.name.as_str() == actions[0].sign;
    assert!(!free.iter().any(assigned));
    let editing = available_icons(&all, actions, 0);
    assert_eq!(editing.row_count(), free.row_count() + 1);
    assert!(editing.iter().any(assigned));

    c.mouse.groups.push(Group {
        actions: actions.clone(),
        ..Default::default()
    });
    let removed = list_mut(&mut c, 0, Some(0)).remove(0);
    let freed = available_icons(&all, c.mouse.list(Some(0)), -1);
    assert!(freed.iter().any(|icon| icon.name == removed.sign.as_str()));
    assert!(c.mouse.global[0] == removed);
}

#[test]
fn editor_steps_keep_defaults_choices_and_launch_arguments() -> Result<()> {
    for (op, &(cmd, _, default)) in OPS.iter().enumerate() {
        assert_eq!(step(op as i32, &[]).arg, default);
        assert_eq!(step(op as i32, &[]).command, cmd);
        for (i, &(value, label)) in mouse::choices(cmd).iter().enumerate() {
            let row = step(op as i32, &[value.into()]);
            assert_eq!(row.choice, i as i32);
            assert_eq!(row.options.row_data(i).unwrap(), label);
        }
    }
    let execute = OPS.iter().position(|op| op.0 == "Execute").unwrap();
    let row = step(execute as i32, &["app.exe".into(), "--test".into()]);
    assert_eq!(row.arg, "app.exe");
    assert_eq!(row.extra, "--test");

    let _adapter = crate::platform::offscreen_window()?;
    let d = GestureDialog::new()?;
    bind_steps(&d, |_, _| Ok(()));
    d.set_kind(2);
    d.invoke_mode(true);
    assert!(d.get_raw_mode() && d.invoke_save());
    d.set_kind(3);
    assert!(!d.invoke_save());
    d.invoke_mode(false);
    assert!(d.get_raw_mode());
    assert_eq!(d.get_problem(), "至少需要一条指令");
    d.set_raw(r#"[["Delay",120],["Screenshot","OCR"],["Execute","app.exe","--test"]]"#.into());
    d.invoke_mode(false);
    assert!(!d.get_raw_mode() && d.get_problem().is_empty());
    let rows = commands(&d)?;
    assert_eq!(rows[0], ["Delay", "120"]);
    assert_eq!(rows[1], ["Internal", "OCR"]);
    assert_eq!(rows[2], ["Execute", "app.exe", "--test"]);
    Ok(())
}
