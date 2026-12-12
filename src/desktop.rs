//! Windows 桌面包。应用在启动单实例和 UI 之前调用 run_helper。
use crate::{
    download, invalid,
    transaction::{plain, replace, rollback, safe_name},
    Manifest, Product, MAX_BYTES,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn get(url: &str, secs: u64) -> io::Result<ureq::Body> {
    let agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(secs)))
        .build()
        .new_agent();
    let mut url = url.to_string();
    for _ in 0..6 {
        let uri = url
            .parse::<ureq::http::Uri>()
            .map_err(|_| invalid("无效下载地址"))?;
        if uri.scheme_str() != Some("https")
            || !matches!(
                uri.authority().map(|a| a.as_str()),
                Some(
                    "update.alinko.cc"
                        | "api.github.com"
                        | "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            )
        {
            return Err(invalid("下载地址不在允许范围"));
        }
        let r = agent
            .get(&url)
            .header("User-Agent", "alinko-updater")
            .call()
            .map_err(|_| io::Error::other("更新源请求失败"))?;
        if r.status() == 200 {
            return Ok(r.into_body());
        }
        if !r.status().is_redirection() {
            break;
        }
        url = r
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or(invalid("下载重定向无效"))?
            .to_owned();
    }
    Err(invalid("更新响应无效"))
}

pub fn metadata(url: &str, limit: u64) -> io::Result<Vec<u8>> {
    let mut buf = vec![];
    get(url, 15)?
        .as_reader()
        .take(limit + 1)
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(invalid("版本信息过大"));
    }
    Ok(buf)
}

fn digest(path: &Path) -> io::Result<String> {
    plain(path)?;
    let mut sha = Sha256::new();
    io::copy(&mut File::open(path)?, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

const RAI: &[&str] = &[
    "raishot.exe",
    "raishot-cli.exe",
    "raishot-gpui.exe",
    "manifest.json",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "LICENSE-ONNXRuntime.txt",
    "THIRD-PARTY-ONNXRuntime.txt",
];
const OMNI: &[&str] = &["omnitrigger.exe", "LICENSE", "THIRD_PARTY_NOTICES.md"];

fn required(p: Product) -> io::Result<&'static [&'static str]> {
    match p {
        Product::OmniTrigger => Ok(OMNI),
        Product::RaiShot => Ok(RAI),
        _ => Err(invalid("此产品使用专用安装助手")),
    }
}
fn allowed(p: Product, name: &str) -> bool {
    safe_name(name)
        && (required(p).is_ok_and(|files| files.contains(&name))
            || matches!(name, "LICENSE" | "THIRD_PARTY_NOTICES.md" | "README.txt")
            || match p {
                Product::OmniTrigger => name.starts_with("licenses/") || name == "RELEASE_NOTES.md",
                Product::RaiShot => {
                    matches!(name, "LICENSE-GPUI-APACHE.txt" | "LICENSE-OmniTrigger.txt")
                }
                _ => false,
            })
}
type Files = BTreeMap<String, String>;
fn extract(p: Product, stage: &Path, version: &str) -> io::Result<Files> {
    let mut zip = zip::ZipArchive::new(File::open(stage.join("package.zip"))?)?;
    let mut total = 0;
    let mut seen = BTreeSet::new();
    let mut files = Files::new();
    if zip.len() > 10000 {
        return Err(invalid("文件数量过多"));
    }
    let payload = stage.join("payload");
    fs::create_dir(&payload)?;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = entry.name().to_owned();
        if entry.is_symlink() {
            return Err(invalid("压缩包包含链接"));
        }
        if entry.is_dir() && allowed(p, &format!("{name}directory")) {
            continue;
        }
        let size = entry.size();
        if !allowed(p, &name)
            || !seen.insert(name.to_ascii_lowercase())
            || size > MAX_BYTES
            || total + size > 2 * MAX_BYTES
        {
            return Err(invalid("压缩包包含意外文件、重复路径或超限内容"));
        }
        total += size;
        let path = payload.join(&name);
        plain(&path)?;
        fs::create_dir_all(path.parent().unwrap())?;
        let mut dest = File::create_new(&path)?;
        if io::copy(&mut entry.take(size + 1), &mut dest)? != size {
            return Err(invalid("解压长度不匹配"));
        }
        dest.sync_all()?;
        files.insert(name, digest(&path)?);
    }
    for name in required(p)? {
        if !files.contains_key(*name) {
            return Err(invalid("缺少发行文件"));
        }
    }
    if p == Product::RaiShot {
        let path = payload.join("manifest.json");
        if path.metadata()?.len() > 1024 * 1024 {
            return Err(invalid("构建清单过大"));
        }
        let m: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
        if m["package_name"] != "rustshot"
            || m["package_version"] != version
            || m["architecture"] != "windows-x64"
        {
            return Err(invalid("构建清单不匹配"));
        }
    }
    Ok(files)
}

const ARG: &str = "--alinko-update-helper";
#[derive(Debug)]
pub struct Permit {
    pipe: ChildStdin,
    parent: File,
    cleanup: Cancelled,
}
#[derive(Debug)]
struct Cancelled(Option<(std::process::Child, PathBuf)>);
impl Drop for Cancelled {
    fn drop(&mut self) {
        if let Some((mut child, dir)) = self.0.take() {
            // 许可销毁时管道已关闭。仅清理未获授权、未写入文件的本次会话。
            let _ = thread::Builder::new()
                .name("update-cancel".into())
                .spawn(move || {
                    if child.wait().is_ok()
                        && plain(&dir).is_ok()
                        && matches!(dir.join("journal.jsonl").try_exists(), Ok(false))
                    {
                        let _ = fs::remove_dir_all(dir);
                    }
                });
        }
    }
}
impl Permit {
    /// 退出准备完成后调用。进程结束前保持排他锁。
    pub fn authorize(mut self, tray: bool) -> io::Result<()> {
        self.pipe.write_all(&[if tray { 2 } else { 1 }])?;
        self.cleanup.0.take();
        std::mem::forget(self.parent);
        Ok(())
    }
}
struct Stage(PathBuf, bool);
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.1 && plain(&self.0).is_ok() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

pub fn prepare(
    p: Product,
    m: &Manifest,
    current: &str,
    config: Option<&Path>,
    progress: impl FnMut(u64, Option<u64>) -> io::Result<()>,
) -> io::Result<Permit> {
    let version = p.validate(m)?;
    if version
        .cmp_precedence(&semver::Version::parse(current).map_err(|_| invalid("当前版本无效"))?)
        .is_le()
    {
        return Err(invalid("更新版本不高于当前版本"));
    }
    let exe = env::current_exe()?;
    plain(&exe)?;
    let root = exe.parent().ok_or(invalid("安装路径无效"))?;
    if !cfg!(target_arch = "x86_64")
        || exe.file_name().unwrap()
            != if p == Product::RaiShot {
                "raishot-gpui.exe"
            } else {
                required(p)?[0]
            }
        || root.ends_with("target/debug")
        || root.ends_with("target/release")
    {
        return Err(invalid("请在已发布的程序中安装更新"));
    }
    for name in required(p)? {
        let path = root.join(name);
        plain(&path)?;
        if !path.is_file() {
            return Err(invalid("当前目录不是完整发行包"));
        }
    }
    let path = root.join(format!(
        ".alinko-update-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&path)?;
    let mut stage = Stage(path.clone(), false);
    let parent = File::create_new(path.join("parent"))?;
    parent.try_lock()?;
    let (_, name, _) = p.assets(&m.release)?;
    let sums = if p == Product::RaiShot {
        m.sha256_url.as_ref()
    } else {
        m.sha256_sums_url.as_ref()
    }
    .ok_or(invalid("缺少校验文件"))?;
    let text =
        String::from_utf8(metadata(sums, 65536)?).map_err(|_| invalid("校验文件编码无效"))?;
    let hash = m.sha256.as_deref().ok_or(invalid("缺少摘要"))?;
    let mut rows = text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let h = parts.next()?;
            (parts.next()?.trim_start_matches('*') == name && parts.next().is_none()).then_some(h)
        });
    if !rows.next().is_some_and(|v| v.eq_ignore_ascii_case(hash)) || rows.next().is_some() {
        return Err(invalid("校验文件与清单不一致"));
    }
    download(
        get(&m.download_url, 180)?.as_reader(),
        &path.join("package.zip"),
        m.size,
        hash,
        progress,
    )?;
    let files = extract(p, &path, &m.release)?;
    fs::remove_file(path.join("package.zip"))?;
    let helper = path.join("helper.exe");
    fs::copy(&exe, &helper)?;
    // 独立助手与当前应用使用同一套 app-local VC 运行库。
    if p == Product::RaiShot {
        for name in RAI
            .iter()
            .filter(|n| n.starts_with("msvcp") || n.starts_with("vcruntime"))
        {
            fs::copy(root.join(name), path.join(name))?;
        }
    }
    let mut child = Command::new(helper)
        .arg(ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(&serde_json::to_vec(&(&m.release, config, files))?)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    while !path.join("ready").is_file() {
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("安装助手未就绪或更新已在运行"));
        }
        thread::sleep(Duration::from_millis(50));
    }
    stage.1 = true;
    Ok(Permit {
        pipe,
        parent,
        cleanup: Cancelled(Some((child, path))),
    })
}

pub fn run_helper(p: Product) -> bool {
    if !env::args_os().skip(1).eq([std::ffi::OsString::from(ARG)]) {
        return false;
    }
    let Ok(exe) = env::current_exe() else {
        return true;
    };
    let Some(stage) = exe.parent() else {
        return true;
    };
    if exe.file_name().unwrap() != "helper.exe"
        || !stage
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(".alinko-update-"))
        || plain(stage).is_err()
    {
        return true;
    }
    if let Err(e) = apply(p, stage) {
        if let Ok(mut log) = File::create_new(stage.join("error.txt")) {
            let _ = writeln!(log, "{e}");
        }
    }
    true
}
fn apply(p: Product, stage: &Path) -> io::Result<()> {
    let root = stage.parent().ok_or(invalid("安装目录不存在"))?;
    let lock = root.join(".alinko-update.lock");
    plain(&lock)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)?;
    lock.try_lock()?;
    let parent = File::open(stage.join("parent"))?;
    if parent.try_lock().is_ok() {
        return Err(invalid("父进程已退出"));
    }
    let mut pipe = io::stdin().lock();
    let (version, config, files): (String, Option<PathBuf>, Files) =
        serde::Deserialize::deserialize(&mut serde_json::Deserializer::from_reader(&mut pipe))?;
    p.assets(&version)?;
    let names: BTreeSet<_> = files.keys().cloned().collect();
    if required(p)?.iter().any(|s| !names.contains(*s)) || names.iter().any(|s| !allowed(p, s)) {
        return Err(invalid("安装文件无效"));
    }
    for (name, expected) in &files {
        if digest(&stage.join("payload").join(name))? != *expected {
            return Err(invalid("助手预检未通过"));
        }
    }
    File::create_new(stage.join("ready"))?;
    let mut auth = [0];
    pipe.read_exact(&mut auth)?;
    if !matches!(auth, [1] | [2]) {
        return Err(invalid("未授权"));
    }
    let deadline = Instant::now() + Duration::from_secs(45);
    while parent.try_lock().is_err() {
        if Instant::now() > deadline {
            return Err(invalid("等待原进程退出超时"));
        }
        thread::sleep(Duration::from_millis(100));
    }
    let mut cmd = Command::new(root.join(required(p)?[0]));
    cmd.current_dir(root).stdin(Stdio::null());
    let health = stage.join("healthy");
    let key = if p == Product::RaiShot {
        cmd.arg("--tray");
        "RAISHOT_UPDATE_HEALTH"
    } else {
        cmd.arg("--config")
            .arg(config.ok_or(invalid("缺少配置路径"))?)
            .arg("--settings");
        if auth == [2] {
            cmd.env("OMNITRIGGER_UPDATE_TRAY", "1");
        }
        "OMNITRIGGER_UPDATE_HEALTH"
    };
    let install = || -> io::Result<_> {
        for (name, expected) in files {
            if digest(&stage.join("payload").join(name))? != expected {
                return Err(invalid("暂存内容已变化"));
            }
        }
        replace(root, stage, &BTreeSet::new(), &names)
    };
    let outcome = match install() {
        Err(e) => Err(e),
        Ok(changes) => {
            let start = cmd.env(key, &health).spawn();
            let result = match start {
                Err(e) => Err(e),
                Ok(mut child) => {
                    let deadline = Instant::now() + Duration::from_secs(45);
                    loop {
                        if child.try_wait()?.is_some() {
                            break Err(invalid("新版已退出"));
                        }
                        if fs::read_to_string(&health).is_ok_and(|s| s == version)
                            && child.try_wait()?.is_none()
                        {
                            break Ok(());
                        }
                        if Instant::now() > deadline {
                            child.kill()?;
                            child.wait()?;
                            break Err(invalid("新版就绪超时"));
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            };
            if result.is_err() {
                rollback(root, stage, &changes)?;
            }
            result
        }
    };
    if let Err(e) = outcome {
        cmd.env_remove(key)
            .env("OMNITRIGGER_UPDATE_ERROR", format!("更新失败：{e}"))
            .spawn()?;
        return Err(e);
    }
    File::create_new(stage.join("committed"))?;
    for dir in ["rollback", "payload"] {
        let _ = fs::remove_dir_all(stage.join(dir));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_rejects_unknown_paths_duplicates_and_missing_files() {
        for (extra, valid) in [
            ("licenses/lib/LICENSE", true),
            ("licenses/../x", false),
            ("LICENSE", false),
            ("licenses/con.txt", false),
            ("config.json", false),
            ("licenses/FILE", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let file = File::create_new(dir.path().join("package.zip")).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            for name in OMNI
                .iter()
                .copied()
                .filter(|name| extra != "LICENSE" || *name != "omnitrigger.exe")
                .chain(["licenses/file", extra])
            {
                if extra == "LICENSE" && name == "LICENSE" {
                    continue;
                }
                zip.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"test").unwrap();
            }
            zip.finish().unwrap();
            assert_eq!(
                extract(Product::OmniTrigger, dir.path(), "1.0.0").is_ok(),
                valid,
                "{extra}"
            );
        }
    }

    #[test]
    #[ignore = "通过公开网络下载正式发行包，仅校验解压，不执行"]
    fn published_archives() {
        for p in [Product::OmniTrigger, Product::RaiShot] {
            let m: Manifest =
                serde_json::from_slice(&metadata(&p.endpoint(), 262144).unwrap()).unwrap();
            p.validate(&m).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut body = get(&m.download_url, 180).unwrap();
            download(
                body.as_reader(),
                &dir.path().join("package.zip"),
                m.size,
                m.sha256.as_ref().unwrap(),
                |_, _| Ok(()),
            )
            .unwrap();
            let (_, zip, _) = p.assets(&m.release).unwrap();
            let sums = m
                .sha256_url
                .as_ref()
                .or(m.sha256_sums_url.as_ref())
                .unwrap();
            let text = String::from_utf8(metadata(sums, 65536).unwrap()).unwrap();
            assert!(text.lines().any(|row| row.ends_with(&zip)
                && row.to_lowercase().contains(m.sha256.as_deref().unwrap())));
            let files = extract(p, dir.path(), &m.release).unwrap();
            println!("{p:?} {}: {} files", m.release, files.len());
        }
    }
}
