use super::*;

#[test]
fn release_selection() {
    let feed = "<entry><id>repo/v4.1.2</id></entry><entry><id>repo/v4.1.10</id></entry><entry><id>repo/bad</id></entry>";
    assert_eq!(latest(feed).unwrap(), "v4.1.10");
    assert!(version("v0.1.1") < version("0.1.2"));
    assert!(latest("<feed/>").is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_release_requires_matching_binary_and_digest() -> Result<()> {
    use sha2::{Digest, Sha256};
    let tag = "v1.2.3";
    let link = |name: &str| format!("href=\"{GITHUB_REPO}/releases/download/{tag}/{name}\"");
    let exe = format!("{}sha256:{}", link("ZhuoQue.exe"), "0".repeat(64));
    let file = link("ZhuoQue");
    assert!(linux_asset(tag, &exe)?.is_none());
    assert!(linux_asset(tag, &format!("{file}{exe}")).is_err());
    use std::io::Read;
    let mut header = [0; 20];
    fs::File::open(std::env::current_exe()?)?.read_exact(&mut header)?;
    let hash = Sha256::digest(header);
    let digest: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let linux = format!("{file}sha256:{digest}");
    assert_eq!(
        linux_asset(tag, &format!("{linux}{exe}"))?.unwrap().name,
        "ZhuoQue"
    );
    let legacy = format!("{}sha256:{}", link("ZhuoQue-linux"), "1".repeat(64));
    let release = linux_asset(tag, &format!("{legacy}{exe}{linux}"))?.unwrap();
    assert_eq!(release.name, "ZhuoQue");
    let arch = format!("{APP_NAME}-linux-{}", std::env::consts::ARCH);
    let both = format!("{linux}{exe}{}sha256:{digest}", link(&arch));
    assert_eq!(linux_asset(tag, &both)?.unwrap().name, arch);
    verify_linux(&header, &header, &hash, &release.sha256)?;
    let mut wrong = header;
    wrong[18] ^= 1;
    assert!(verify_linux(&wrong, &header, &hash, &release.sha256).is_err());
    assert!(verify_linux(&header, &header, &[0; 32], &release.sha256).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn linux_install_restores_original_if_launch_fails() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("ZhuoQue");
    fs::write(&exe, b"original")?;
    let mut bad = NamedTempFile::new_in(&dir)?;
    bad.write_all(b"not executable")?;
    assert!(install(&exe, bad).is_err());
    assert_eq!(fs::read(&exe)?, b"original");
    let mut good = NamedTempFile::new_in(&dir)?;
    good.write_all(b"#!/bin/sh\nprintf '%s' \"$1\" > \"$0.started\"\n")?;
    good.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    install(&exe, good)?;
    let started = exe.with_extension("started");
    for _ in 0..100 {
        if fs::read_to_string(&started).is_ok_and(|s| s == "--updated") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(started)?, "--updated");
    assert_eq!(dir.path().read_dir()?.count(), 2);
    Ok(())
}
