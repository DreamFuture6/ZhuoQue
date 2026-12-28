use super::*;

#[test]
fn machine_binding_rejects_foreign_data_and_preserves_original() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let data = Data::open(&path)?;
    let plain = Zeroizing::new(serde_json::to_vec(&data)?);
    let mut foreign = BOUND.to_vec();
    foreign.extend_from_slice(&protect(&plain, true, b"another-machine")?);
    fs::write(&path, &foreign)?;
    let error = Data::open(&path).err().unwrap().to_string();
    assert!(error.contains("手动删除") && error.contains(&path.display().to_string()));
    assert_eq!(fs::read(&path)?, foreign);

    fs::write(&path, &*protect(&plain, true, &[])?)?;
    assert_eq!(Data::open(&path)?.uuid, data.uuid);
    let upgraded = fs::read(&path)?;
    let blob = upgraded.strip_prefix(BOUND).unwrap();
    assert!(protect(blob, false, b"another-machine").is_err());
    assert!(protect(blob, false, &[]).is_err());
    assert!(Data::open(&path)?.kvm.secret == data.kvm.secret);
    Ok(())
}

#[test]
fn invalid_contents_and_file_access_errors_have_different_recovery_steps() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let mut file = BOUND.to_vec();
    file.extend_from_slice(&protect(b"{}", true, machine()?)?);
    fs::write(&path, &file)?;
    let error = Data::open(&path).err().unwrap().to_string();
    assert!(error.contains("手动删除") && error.contains("重新配对"));
    assert_eq!(fs::read(&path)?, file);

    let error = Data::open(dir.path()).err().unwrap();
    assert!(error.is::<std::io::Error>() && !error.to_string().contains("删除"));
    Ok(())
}

#[test]
fn protected_settings_preserve_groups_and_roles() -> Result<()> {
    use crate::settings::kvm::identity::{Computer, Device};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let mut data = Data::open(&path)?;
    assert_eq!(data.uuid[6] >> 4, 4);
    assert_eq!(data.uuid[8] >> 6, 2);
    assert_ne!(data.uuid, Data::open(&dir.path().join("second.dat"))?.uuid);
    assert!(!data.kvm.sender && !data.kvm.enabled);
    assert_eq!(data.kvm.hz, 500);
    assert_eq!(data.kvm.clipboard_mb, 1024);
    let mut legacy = serde_json::to_value(&data)?;
    legacy["kvm"]
        .as_object_mut()
        .unwrap()
        .remove("clipboard_mb");
    assert_eq!(
        serde_json::from_value::<Data>(legacy)?.kvm.clipboard_mb,
        1024
    );
    data.kvm.clipboard_mb = 10240;
    data.other
        .insert("future".into(), serde_json::json!({"a":5}));
    data.kvm.enabled = true;
    data.kvm.hz = 125;
    data.kvm.devices.push(Device {
        key: [7; 32],
        sender: false,
        last_ip: None,
        alias: String::new(),
        computer: Computer {
            name: "测试电脑".into(),
            system: "Windows 11".into(),
        },
        layout: vec![],
        speed: 15,
        prevent_sleep: false,
    });
    let mut legacy = serde_json::to_value(&data.kvm.devices[0])?;
    legacy.as_object_mut().unwrap().remove("speed");
    legacy.as_object_mut().unwrap().remove("prevent_sleep");
    assert!(legacy.get("alias").is_none());
    let old = serde_json::from_value::<Device>(legacy)?;
    assert_eq!(old.speed, 10);
    assert!(old.prevent_sleep);
    assert_eq!(old.name(), "测试电脑");
    data.write(&path)?;
    let mut loaded = Data::open(&path)?;
    assert_eq!(loaded.kvm.devices[0].speed, 15);
    assert!(!loaded.kvm.devices[0].prevent_sleep);
    assert_eq!(loaded.uuid, data.uuid);
    assert!(loaded.kvm.secret == data.kvm.secret);
    assert!(loaded.kvm.enabled);
    assert_eq!(loaded.kvm.hz, 125);
    assert_eq!(loaded.kvm.clipboard_mb, 10240);
    assert!(loaded.kvm.device([7; 32], true).is_none());
    assert_eq!(
        loaded.kvm.device([7; 32], false).unwrap().computer.name,
        "测试电脑"
    );
    loaded.kvm.sender = true;
    loaded.kvm.enabled = false;
    let ip = "192.168.1.42".parse()?;
    loaded.kvm.remember(
        [8; 32],
        true,
        loaded.kvm.devices[0].computer.clone(),
        ip,
        true,
    )?;
    loaded.kvm.device([8; 32], true).unwrap().alias = "工作站".into();
    loaded.write(&path)?;
    let loaded = Data::open(&path)?;
    assert!(loaded.kvm.sender && !loaded.kvm.enabled);
    let device = loaded.kvm.paired().next().unwrap();
    assert_eq!(device.last_ip, Some(ip));
    assert_eq!(device.name(), "工作站");
    assert!(device.prevent_sleep);
    assert_eq!(loaded.other, data.other);
    assert!(serde_json::from_slice::<Data>(&fs::read(&path)?).is_err());
    fs::write(&path, b"invalid")?;
    let error = Data::open(&path).err().unwrap().to_string();
    assert!(error.contains("校验失败") && error.contains(FILE));
    assert_eq!(fs::read(&path)?, b"invalid");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn migrate_verified_data_once_beside_executable() -> Result<()> {
    assert_eq!(Data::path()?, std::env::current_exe()?.with_file_name(FILE));
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE);
    let old = dir.path().join("legacy.dat");
    fs::write(&old, b"broken")?;
    assert!(Data::open_or_migrate(&path, &old).is_err());
    assert!(!path.exists());
    assert_eq!(fs::read(&old)?, b"broken");
    fs::remove_file(&old)?;
    let data = Data::open(&old)?;
    assert!(Data::open_or_migrate(&dir.path().join("absent/settings.dat"), &old).is_err());
    assert_eq!(Data::open_or_migrate(&path, &old)?.uuid, data.uuid);
    assert!(!old.exists());
    assert!(Data::open(&path)?.kvm.secret == data.kvm.secret);
    let other = Data::open(&old)?;
    assert_eq!(Data::open_or_migrate(&path, &old)?.uuid, data.uuid);
    assert_eq!(Data::open(&old)?.uuid, other.uuid);
    Ok(())
}
