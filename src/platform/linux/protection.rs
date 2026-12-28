//! 用户私有密钥与 settings.dat 分开存放，machine-id 只作为认证附加数据。
use crate::Result;
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};
use std::sync::OnceLock;
use zeroize::Zeroizing;

pub(crate) fn machine() -> Result<&'static [u8]> {
    static ID: OnceLock<Vec<u8>> = OnceLock::new();
    let id = ID.get_or_init(|| std::fs::read("/etc/machine-id").unwrap_or_default());
    if id.is_empty() {
        return Err("无法读取 /etc/machine-id".into());
    }
    Ok(id)
}

#[cfg(not(test))]
fn key() -> Result<Zeroizing<[u8; 32]>> {
    use std::{
        fs,
        io::{Read, Write},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(
            std::path::PathBuf::from(std::env::var_os("HOME").ok_or("无法获取 HOME")?)
                .join(".config"),
        )
        .join("ZhuoQue");
    fs::create_dir_all(&dir)?;
    let path = dir.join("kvm.key");
    let mut bytes = Zeroizing::new([0; 32]);
    if !path.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        getrandom::fill(&mut *bytes)?;
        tmp.write_all(&*bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path)?;
    }
    let mut f = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file()
        || meta.len() != 32
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "本机密钥无效或权限不安全",
        )
        .into());
    }
    f.read_exact(&mut *bytes)?;
    Ok(bytes)
}

pub(crate) fn protect(bytes: &[u8], seal: bool, entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(test)]
    let key = Zeroizing::new([7; 32]);
    #[cfg(not(test))]
    let key = key()?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let invalid = "本机数据与当前电脑或账户不匹配，或文件已损坏";
    if seal {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce)?;
        let mut blob = nonce.to_vec();
        blob.extend(
            cipher
                .encrypt(
                    (&nonce).into(),
                    Payload {
                        msg: bytes,
                        aad: entropy,
                    },
                )
                .map_err(|_| invalid)?,
        );
        Ok(Zeroizing::new(blob))
    } else {
        let (nonce, msg) = bytes.split_first_chunk::<24>().ok_or(invalid)?;
        Ok(Zeroizing::new(
            cipher
                .decrypt(nonce.into(), Payload { msg, aad: entropy })
                .map_err(|_| invalid)?,
        ))
    }
}
