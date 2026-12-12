use alinko_updater::{download, transaction::*, Manifest, Product};
use std::{collections::BTreeSet, fs, io};
#[test]
fn contracts() {
    for (p, v, tag, name, sums) in [
        (
            Product::OmniTrigger,
            "0.3.3-beta.1",
            "v0.3.3-beta.1",
            "OmniTrigger-0.3.3-beta.1-windows-x86_64.zip",
            "SHA256SUMS.txt",
        ),
        (
            Product::EaClip,
            "0.32.8",
            "rust-v0.32.8",
            "eaclip-0.32.8-windows-x64.zip",
            "eaclip-0.32.8-windows-x64.SHA256SUMS.txt",
        ),
        (
            Product::RaiShot,
            "0.4.19",
            "v0.4.19",
            "RaiShot.0.4.19.0.zip",
            "RaiShot.0.4.19.0.zip.sha256",
        ),
    ] {
        let root = format!(
            "https://github.com/ceastld/{}/releases/download/{tag}",
            p.id()
        );
        let mut m = Manifest {
            product: p.id().into(),
            release: v.into(),
            version: if v.contains('-') {
                v.into()
            } else {
                format!("{v}.0")
            },
            download_url: format!("{root}/{name}"),
            sha256_url: Some(format!("{root}/{sums}")),
            sha256_sums_url: Some(format!("{root}/{sums}")),
            sha256: Some("a".repeat(64)),
            size: Some(123),
            notes: None,
        };
        assert!(p.validate(&m).is_ok());
        m.download_url.push('?');
        assert!(p.validate(&m).is_err());
    }
    assert!(Product::RaiShot.assets("1.0.0-beta").is_err());
}
#[test]
fn verified_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("x");
    let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    for bytes in ["", "a", "abd", "abcd"] {
        assert!(download(bytes.as_bytes(), &file, Some(3), hash, |_, _| Ok(())).is_err());
        assert!(!file.exists())
    }
    assert!(download("abc".as_bytes(), &file, None, hash, |_, _| Err(
        io::ErrorKind::Interrupted.into()
    ))
    .is_err());
    download("abc".as_bytes(), &file, None, hash, |_, _| Ok(())).unwrap();
    assert!(download("abc".as_bytes(), &file, None, hash, |_, _| Ok(())).is_err());
    assert_eq!(fs::read(file).unwrap(), b"abc");
}
#[test]
fn restore() {
    for bad in ["a/../b", "c:x", "a\\b", "NUL.txt", "con .bat", "/a", "x."] {
        assert!(!safe_name(bad))
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let stage = root.join("stage");
    fs::create_dir_all(stage.join("payload")).unwrap();
    for name in ["a", "b", "user"] {
        fs::write(root.join(name), "old").unwrap()
    }
    for name in ["a", "c"] {
        fs::write(stage.join("payload").join(name), "new").unwrap()
    }
    let set = |names: [&str; 2]| BTreeSet::from(names.map(str::to_owned));
    let changes = replace(root, &stage, &set(["a", "b"]), &set(["a", "c"])).unwrap();
    assert!(!root.join("b").exists());
    rollback(root, &stage, &changes).unwrap();
    assert!(!root.join("c").exists());
    for name in ["a", "b", "user"] {
        assert_eq!(fs::read(root.join(name)).unwrap(), b"old")
    }
}
