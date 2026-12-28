//! 不参与配置迁移的本机数据。由当前账户加密，并绑定本机安装标识。
use super::kvm::identity::Identity;
use crate::{
    Result,
    platform::protection::{machine, protect},
};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::fs;
use std::{io::Write, path::Path};
use zeroize::Zeroizing;

const FILE: &str = "settings.dat";
const BOUND: &[u8] = b"ZQ01";

#[derive(Serialize, Deserialize)]
pub(super) struct Data {
    uuid: [u8; 16],
    pub kvm: Identity,
    // 保留当前版本不识别的其它功能数据。
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl Data {
    pub(super) fn path() -> Result<std::path::PathBuf> {
        Ok(std::env::current_exe()?.with_file_name(FILE))
    }

    pub(super) fn startup() -> Result<Self> {
        let path = Self::path()?;
        #[cfg(target_os = "linux")]
        let data = Self::open_or_migrate(&path, &crate::platform::data_dir()?.join(FILE))?;
        #[cfg(windows)]
        let data = Self::open(&path)?;
        crate::storage::watch(path)?;
        Ok(data)
    }

    #[cfg(target_os = "linux")]
    fn open_or_migrate(path: &Path, old: &Path) -> Result<Self> {
        if path.try_exists()? || !old.try_exists()? {
            return Self::open(path);
        }
        // 旧文件校验成功且程序目录写入完成后，才移除旧副本，避免清空数据后重新导入。
        let data = Self::open(old)?;
        data.write(path)?;
        std::fs::remove_file(old)?;
        Ok(data)
    }

    pub fn load() -> Result<Self> {
        Self::open(&Self::path()?)
    }

    fn open(path: &Path) -> Result<Self> {
        let file = match crate::storage::read(path) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(file) = file {
            let guid = machine()?;
            let bound = file.strip_prefix(BOUND);
            let (blob, entropy) = match bound {
                Some(blob) => (blob, guid),
                None => (file.as_slice(), &[][..]),
            };
            let data = protect(blob, false, entropy)
                .and_then(|plain| Ok(serde_json::from_slice::<Self>(&plain)?))
                .map_err(|e| {
                    // 读取密钥等系统错误不代表数据损坏，不能提示删除。
                    if e.is::<std::io::Error>() {
                        return e;
                    }
                    format!("校验失败。手动删除后需重启并重新配对。\n{}", path.display()).into()
                })?;
            // 旧版数据仅在当前账户校验成功后升级，失败时保留原文件。
            if bound.is_none() {
                data.write(path)?;
            }
            return Ok(data);
        }
        let mut uuid = [0; 16];
        getrandom::fill(&mut uuid)?;
        uuid[6] = (uuid[6] & 0x0f) | 0x40;
        uuid[8] = (uuid[8] & 0x3f) | 0x80;
        let data = Self {
            uuid,
            kvm: Identity::new()?,
            other: Default::default(),
        };
        data.write(path)?;
        Ok(data)
    }

    // 只有主线程提交变更，连接线程只读取身份。
    pub fn save(&self) -> Result<()> {
        self.write(&Self::path()?)
    }

    fn write(&self, path: &Path) -> Result<()> {
        let data = Zeroizing::new(serde_json::to_vec(self)?);
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法访问程序目录")?)?;
        temp.write_all(BOUND)?;
        temp.write_all(&protect(&data, true, machine()?)?)?;
        crate::storage::persist(temp, path)
    }
}

#[cfg(test)]
#[path = "tests/data.rs"]
mod tests;
