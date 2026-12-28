use super::*;

#[test]
fn reject_unusable_device_labels() {
    for text in ["", "   ", "PC\n名称", "PC\u{202e}X", &"a".repeat(193)] {
        let computer = Computer {
            name: text.into(),
            system: "Windows 11".into(),
        };
        assert!(computer.validate().is_err());
    }
}

#[test]
fn device_alias_validates_display_text_and_resets_to_original() {
    assert_eq!(checked_alias(" PC ", "PC").unwrap(), "");
    assert_eq!(checked_alias(" 客厅 ", "PC").unwrap(), "客厅");
    for bad in ["a\nb", "a\u{202e}b", &"字".repeat(65)] {
        assert!(checked_alias(bad, "PC").is_err());
    }
}

#[test]
fn names_are_updated_without_granting_new_permissions() -> Result<()> {
    let mut id = Identity::new()?;
    let mut info = Computer {
        name: "PC".into(),
        system: "Windows 10".into(),
    };
    let key = [8; 32];
    let ip = Ipv4Addr::new(192, 168, 1, 11);
    for role in [true, false] {
        assert!(id.remember(key, role, info.clone(), ip, true)?);
    }
    assert_eq!(id.paired().next().unwrap().last_ip, None);
    id.sender = true;
    assert_eq!(id.paired().next().unwrap().last_ip, Some(ip));
    let device = id.device(key, true).unwrap();
    device.speed = 18;
    device.alias = checked_alias("  书房  ", &device.computer.name)?.into();
    info.name = "改名后的电脑".into();
    info.system = "Windows 11".into();
    assert!(id.remember(key, true, info.clone(), ip, false)?);
    assert!(!id.remember(key, true, info.clone(), ip, false)?);
    let changed = Ipv4Addr::new(192, 168, 1, 20);
    assert!(id.remember(key, true, info.clone(), changed, false)?);
    assert_eq!(id.paired().next().unwrap().last_ip, Some(changed));
    assert_eq!(id.devices.len(), 2);
    let device = id.device(key, true).unwrap();
    assert_eq!(device.speed, 18);
    assert_eq!(device.name(), "书房");
    assert_eq!(device.computer.name, info.name);
    device.alias = checked_alias("  ", &device.computer.name)?.into();
    assert_eq!(device.name(), info.name);
    assert_eq!(id.device(key, false).unwrap().name(), "PC");
    assert_eq!(id.device(key, false).unwrap().speed, 10);
    assert!(id.trusted(key, true, Some(key))?);
    assert!(id.trusted(key, true, Some([9; 32])).is_err());
    id.forget(key, true);
    assert!(id.trusted(key, true, Some(key)).is_err());
    assert!(!id.trusted(key, true, None)?);
    assert!(id.remember(key, true, info, ip, false).is_err());
    assert!(id.device(key, false).is_some());
    Ok(())
}
