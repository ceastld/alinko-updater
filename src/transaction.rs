//! 每次写入前同步日志，失败时只撤销已经执行的步骤。
use crate::invalid;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::Duration,
};

pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 220
        && name.is_ascii()
        && name.split('/').all(|p| {
            let base = p
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            !p.is_empty()
                && !p.ends_with(['.', ' '])
                && !p.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !p.bytes().any(|b| b.is_ascii_control())
                && !matches!(
                    base.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !(base.len() == 4
                    && (base.starts_with("LPT") || base.starts_with("COM"))
                    && base.as_bytes()[3].is_ascii_digit())
        })
}

pub fn plain(path: &Path) -> io::Result<()> {
    for p in path
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|p| !p.as_os_str().is_empty())
    {
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if name.starts_with("onedrive") || name.starts_with("icloud") || name == "dropbox" {
            return Err(invalid("不能在同步目录更新"));
        }
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x441400 != 0 {
                return Err(invalid("路径包含重解析点"));
            }
        }
        if meta.is_symlink() {
            return Err(invalid("路径包含链接"));
        }
    }
    Ok(())
}
#[derive(Debug, Serialize)]
pub struct Change {
    name: String,
    had_original: bool,
}

fn retry(mut op: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..30 {
        match op() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
    op()
}
pub fn replace(
    root: &Path,
    stage: &Path,
    old: &BTreeSet<String>,
    new: &BTreeSet<String>,
) -> io::Result<Vec<Change>> {
    plain(root)?;
    plain(stage)?;
    let mut names = BTreeSet::new();
    for name in old.union(new) {
        if !safe_name(name) || !names.insert(name.to_ascii_lowercase()) {
            return Err(invalid("受管文件路径无效或重复"));
        }
    }
    let backup = stage.join("rollback");
    fs::create_dir(&backup)?;
    let mut journal = File::create_new(stage.join("journal.jsonl"))?;
    let mut changes = vec![];
    let result: io::Result<()> = (|| {
        for name in old.union(new) {
            let target = root.join(name);
            plain(&target)?;
            let had_original = target.try_exists()?;
            if had_original && !target.is_file() {
                return Err(invalid("更新目标不是文件"));
            }
            let incoming = stage.join("payload").join(name);
            let saved = backup.join(name);
            if new.contains(name) {
                plain(&incoming)?;
                if !incoming.is_file() {
                    return Err(invalid("待安装文件不存在"));
                }
                fs::create_dir_all(target.parent().unwrap())?;
            }
            if had_original {
                fs::create_dir_all(saved.parent().unwrap())?;
            }
            let change = Change {
                name: name.clone(),
                had_original,
            };
            serde_json::to_writer(&mut journal, &change)?;
            journal.write_all(b"\n")?;
            journal.sync_all()?;
            if had_original {
                retry(|| fs::rename(&target, &saved))?;
            }
            changes.push(change);
            if new.contains(name) {
                retry(|| fs::rename(&incoming, &target))?;
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        rollback(root, stage, &changes)?;
        return Err(e);
    }
    Ok(changes)
}
pub fn rollback(root: &Path, stage: &Path, changes: &[Change]) -> io::Result<()> {
    let mut errors = vec![];
    for change in changes.iter().rev() {
        let target = root.join(&change.name);
        let result: io::Result<()> = (|| {
            plain(&target)?;
            let saved = stage.join("rollback").join(&change.name);
            if change.had_original {
                plain(&saved)?;
                if !saved.is_file() {
                    return Err(invalid("缺少原始备份"));
                }
            }
            if target.try_exists()? {
                retry(|| fs::remove_file(&target))?;
            }
            if change.had_original {
                retry(|| fs::rename(&saved, &target))?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            errors.push(format!("{}: {e}", change.name))
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "回滚未完成，保留备份 {}: {}",
            stage.display(),
            errors.join(", ")
        )))
    }
}
