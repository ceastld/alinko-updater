use alinko_updater::{desktop, Product};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn main() {
    if desktop::run_helper(Product::OmniTrigger) {
        return;
    }
    if let Some(path) = env::var_os("OMNITRIGGER_UPDATE_HEALTH") {
        if env::var_os("BREAK_START").is_some() {
            std::process::exit(1)
        }
        fs::write(path, "2.0.0").unwrap();
        std::thread::sleep(Duration::from_millis(800));
        return;
    }
    if env::var_os("OMNITRIGGER_UPDATE_ERROR").is_some() {
        return;
    }
    for mode in ["cancel", "rollback", "ok"] {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join(".alinko-update-test");
        let payload = stage.join("payload");
        fs::create_dir_all(&payload).unwrap();
        let parent = File::create_new(stage.join("parent")).unwrap();
        parent.try_lock().unwrap();
        let helper = stage.join("helper.exe");
        fs::copy(env::current_exe().unwrap(), &helper).unwrap();
        let mut files = BTreeMap::new();
        for name in ["omnitrigger.exe", "LICENSE", "THIRD_PARTY_NOTICES.md"] {
            let dest = payload.join(name);
            if name.ends_with(".exe") {
                fs::copy(&helper, &dest).unwrap();
                fs::copy(&helper, root.path().join(name)).unwrap();
            } else {
                fs::write(&dest, "new").unwrap();
                fs::write(root.path().join(name), "old").unwrap();
            }
            files.insert(
                name,
                format!("{:x}", Sha256::digest(fs::read(dest).unwrap())),
            );
        }
        let mut cmd = Command::new(helper);
        if mode == "rollback" {
            cmd.env("BREAK_START", "1");
        }
        let mut child = cmd
            .arg("--alinko-update-helper")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        serde_json::to_writer(&mut pipe, &("2.0.0", "test", files)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stage.join("ready").exists() {
            assert!(
                Instant::now() < deadline,
                "helper not ready: {:?}",
                fs::read_to_string(stage.join("error.txt"))
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if mode != "cancel" {
            pipe.write_all(&[1]).unwrap();
        }
        drop(pipe);
        std::thread::sleep(Duration::from_millis(150));
        assert!(!stage.join("journal.jsonl").exists());
        drop(parent);
        assert!(child.wait().unwrap().success());
        assert_eq!(
            stage.join("committed").exists(),
            mode == "ok",
            "{mode}: {:?}",
            fs::read_to_string(stage.join("error.txt"))
        );
        assert_eq!(stage.join("journal.jsonl").exists(), mode != "cancel");
        assert_eq!(
            fs::read_to_string(root.path().join("LICENSE")).unwrap(),
            if mode == "ok" { "new" } else { "old" }
        );
        if mode == "ok" {
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("{mode} passed");
    }
}
