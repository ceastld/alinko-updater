//! 更新来源、下载校验和受管文件事务。网络与文件操作需在后台运行。
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod transaction;

pub const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 3600);
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    OmniTrigger,
    RaiShot,
    EaClip,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub product: String,
    pub release: String,
    pub version: String,
    pub download_url: String,
    pub sha256_sums_url: Option<String>,
    pub sha256_url: Option<String>,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub notes: Option<String>,
}

impl Product {
    pub fn id(self) -> &'static str {
        match self {
            Self::OmniTrigger => "omnitrigger",
            Self::RaiShot => "raishot",
            Self::EaClip => "eaclip",
        }
    }
    pub fn endpoint(self) -> String {
        format!("https://update.alinko.cc/{}/version.json", self.id())
    }
    pub fn assets(self, release: &str) -> io::Result<(String, String, String)> {
        let v = Version::parse(release).map_err(|_| invalid("版本号无效"))?;
        if !v.build.is_empty() || (self != Self::OmniTrigger && !v.pre.is_empty()) {
            return Err(invalid("版本渠道不匹配"));
        }
        Ok(match self {
            Self::OmniTrigger => (
                format!("v{v}"),
                format!("OmniTrigger-{v}-windows-x86_64.zip"),
                "SHA256SUMS.txt".into(),
            ),
            Self::RaiShot => (
                format!("v{v}"),
                format!("RaiShot.{v}.0.zip"),
                format!("RaiShot.{v}.0.zip.sha256"),
            ),
            Self::EaClip => (
                format!("rust-v{v}"),
                format!("eaclip-{v}-windows-x64.zip"),
                format!("eaclip-{v}-windows-x64.SHA256SUMS.txt"),
            ),
        })
    }
    pub fn validate(self, m: &Manifest) -> io::Result<Version> {
        let (tag, zip, sums) = self.assets(&m.release)?;
        let v = Version::parse(&m.release).map_err(|_| invalid("版本号无效"))?;
        let display = if v.pre.is_empty() {
            format!("{v}.0")
        } else {
            v.to_string()
        };
        let root = format!(
            "https://github.com/ceastld/{}/releases/download/{tag}",
            self.id()
        );
        let allowed = |url: &str, name: &str| {
            url == format!("{root}/{name}")
                || (self == Self::EaClip
                    && url == format!("https://quicker-pkgs.s3.bitiful.net/eaclip/{tag}/{name}"))
        };
        let checksum = if self == Self::RaiShot {
            &m.sha256_url
        } else {
            &m.sha256_sums_url
        };
        if m.product != self.id()
            || m.version != display
            || !allowed(&m.download_url, &zip)
            || !checksum.as_ref().is_some_and(|url| allowed(url, &sums))
            || m.size.is_some_and(|s| !(1..=MAX_BYTES).contains(&s))
            || m.sha256.as_deref().is_some_and(|h| !valid_hash(h))
            || (self != Self::EaClip && (m.size.is_none() || m.sha256.is_none()))
        {
            return Err(invalid("清单产品、版本、地址、长度或摘要不符"));
        }
        Ok(v)
    }
}
pub fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 只创建新文件。失败或取消时移除本次创建的半包。
pub fn download(
    mut input: impl Read,
    path: &Path,
    size: Option<u64>,
    hash: &str,
    mut progress: impl FnMut(u64, Option<u64>) -> io::Result<()>,
) -> io::Result<()> {
    if !valid_hash(hash) || size.is_some_and(|n| !(1..=MAX_BYTES).contains(&n)) {
        return Err(invalid("摘要或长度无效"));
    }
    let mut file = File::create_new(path)?;
    let result = (|| {
        let mut digest = Sha256::new();
        let mut bytes = 0;
        let mut buf = [0; 65536];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            if bytes > size.unwrap_or(MAX_BYTES) {
                return Err(invalid("更新包过大"));
            }
            file.write_all(&buf[..n])?;
            digest.update(&buf[..n]);
            progress(bytes, size)?;
        }
        if bytes == 0
            || size.is_some_and(|s| bytes != s)
            || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(hash)
        {
            return Err(invalid("更新包 SHA-256 或大小校验失败"));
        }
        file.sync_all()
    })();
    drop(file);
    if result.is_err() {
        std::fs::remove_file(path)?
    }
    result
}
