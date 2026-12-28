//! 本机凭据只通过 Windows 当前账户的 DPAPI 保护。
use crate::Result;
use std::{ptr::null, sync::LazyLock};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
use zeroize::{Zeroize, Zeroizing};

// MachineGuid 只读一次，仅作为 DPAPI 附加熵，不写入文件或参与联网。
pub(crate) fn machine() -> Result<&'static [u8]> {
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY},
    };
    static GUID: LazyLock<Option<String>> = LazyLock::new(|| {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Cryptography",
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            )
            .ok()?
            .get_value::<String, _>("MachineGuid")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    Ok(GUID
        .as_deref()
        .ok_or("无法读取本机 Windows 安装标识")?
        .as_bytes())
}

pub(crate) fn protect(bytes: &[u8], seal: bool, entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if bytes.is_empty() {
        return Err("本机数据文件已损坏".into());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let binding = CRYPT_INTEGER_BLOB {
        cbData: entropy.len().try_into()?,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let extra = if entropy.is_empty() { null() } else { &binding };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                null(),
                extra,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                extra,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err("本机数据文件与当前电脑或 Windows 账户不匹配，或文件已损坏".into());
        }
        let buf = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let result = Zeroizing::new(buf.to_vec());
        buf.zeroize();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}
