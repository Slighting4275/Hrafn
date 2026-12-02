use super::*;
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use zip::{ZipWriter, write::SimpleFileOptions};

struct Fixture(Layout);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "hrafn-update-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let layout = Layout {
            state: root.join("state"),
            cli: root.join("bin/hrafn"),
            host: root.join("host/hrafn-host"),
            chromium: root.join("browser/chromium"),
            firefox: root.join("browser/firefox"),
            xpi: root.join("browser/hrafn.xpi"),
        };
        for dir in [
            layout.cli.parent().unwrap(),
            &layout.state,
            &layout.chromium,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(&layout.cli, "old hrafn").unwrap();
        fs::write(layout.chromium.join("user-file"), "keep me").unwrap();
        Self(layout)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.state.parent().unwrap());
    }
}

fn fixture_zip(version: &[u8], include_xpi: bool) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    #[cfg(target_os = "linux")]
    let (cli, host) = ("hrafn", "hrafn-host");
    #[cfg(windows)]
    let (cli, host) = ("hrafn.exe", "hrafn-host.exe");
    for name in [cli, host, "../../outside", "hrafn.xpi"] {
        if !include_xpi && name == "hrafn.xpi" {
            continue;
        }
        zip.start_file(format!("hrafn/{name}"), options).unwrap();
        zip.write_all(version).unwrap();
    }
    for browser in ["extension", "extension-firefox"] {
        for name in [
            "icon.svg",
            "background.js",
            "page.js",
            "hrafn_ext.js",
            "hrafn_ext_bg.wasm",
            "manifest.json",
        ] {
            zip.start_file(format!("hrafn/{browser}/{name}"), options)
                .unwrap();
            zip.write_all(version).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

fn release(build: u64, bytes: &[u8]) -> Release {
    let package = || Package {
        size: bytes.len() as u64,
        sha256: sha256(bytes),
    };
    Release {
        schema: 1,
        build: binary_build() + build,
        commit: format!("{build:040x}"),
        linux_x64: package(),
        windows_x64: package(),
    }
}

#[test]
fn installs_successive_commit_builds_and_skips_current_or_older_builds() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    for (build, name) in [(1, "first 0.1.0 build"), (2, "next 0.1.0 build")] {
        let zip = fixture_zip(name.as_bytes(), true);
        let result = update(layout, || Ok(release(build, &zip)), |_| Ok(zip.clone())).unwrap();
        assert!(result.starts_with("Installed"));
        for file in [
            &layout.cli,
            &layout.host,
            &layout.xpi,
            &layout.chromium.join("manifest.json"),
            &layout.chromium.join("icon.svg"),
        ] {
            assert_eq!(fs::read_to_string(file).unwrap(), name);
        }
        assert!(!layout.state.join(PENDING).exists());
    }

    for old_build in [1, 2] {
        let result = update(
            layout,
            || Ok(release(old_build, b"obsolete")),
            |_| panic!("unnecessary download"),
        )
        .unwrap();
        assert!(result.starts_with("Already up to date"));
    }
    assert_eq!(fs::read_to_string(&layout.cli).unwrap(), "next 0.1.0 build");
    assert_eq!(
        fs::read_to_string(layout.chromium.join("user-file")).unwrap(),
        "keep me"
    );
    assert!(!layout.state.parent().unwrap().join("outside").exists());
}

#[test]
fn rejects_bad_hash_and_incomplete_zip_before_touching_installed_files() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    let zip = fixture_zip(b"incomplete", false);
    let checksum_error = update(
        layout,
        || Ok(release(1, b"bad digest")),
        |_| Ok(zip.clone()),
    )
    .unwrap_err();
    assert!(checksum_error.contains("SHA-256"));
    let zip_error = update(layout, || Ok(release(1, &zip)), |_| Ok(zip.clone())).unwrap_err();
    assert!(zip_error.contains("hrafn.xpi"));
    assert_eq!(fs::read_to_string(&layout.cli).unwrap(), "old hrafn");
    assert!(!layout.host.exists());
    assert!(!layout.state.join(PENDING).exists());
}

#[test]
fn resumes_a_partial_install_from_the_verified_package_without_network() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    let blocked = layout.chromium.join("page.js.hrafn-part");
    fs::create_dir(&blocked).unwrap();
    let zip = fixture_zip(b"retry", true);

    let first = update(layout, || Ok(release(1, &zip)), |_| Ok(zip.clone())).unwrap_err();
    assert!(first.contains("page.js"));
    assert_eq!(fs::read_to_string(&layout.cli).unwrap(), "old hrafn");
    assert!(!layout.host.exists());
    assert!(!layout.chromium.join("background.js").exists());
    assert!(layout.state.join(PENDING).is_file());
    assert!(!layout.state.join(INSTALLED).exists());

    fs::remove_dir(&blocked).unwrap();
    let result = update(
        layout,
        || panic!("offline retry fetched feed"),
        |_| panic!("offline retry fetched ZIP"),
    )
    .unwrap();
    assert!(result.starts_with("Installed"));
    assert_eq!(fs::read_to_string(&layout.cli).unwrap(), "retry");
    assert_eq!(
        fs::read_to_string(layout.chromium.join("page.js")).unwrap(),
        "retry"
    );
    assert!(!layout.state.join(ARCHIVE).exists());
}

#[test]
fn a_new_build_can_replace_a_pending_package_that_can_no_longer_be_downloaded() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    let older = fixture_zip(b"old pending", true);
    layout
        .save(PENDING, &serde_json::to_vec(&release(1, &older)).unwrap())
        .unwrap();
    let newer = fixture_zip(b"newer", true);
    let result = update(
        layout,
        || Ok(release(2, &newer)),
        |release| {
            if release.build == binary_build() + 1 {
                return Err("old package no longer available".into());
            }
            Ok(newer.clone())
        },
    )
    .unwrap();
    assert!(result.starts_with("Installed"));
    assert_eq!(fs::read_to_string(&layout.cli).unwrap(), "newer");
}

#[test]
fn rejects_manifest_build_reuse_with_a_different_commit() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    let zip = fixture_zip(b"installed", true);
    update(layout, || Ok(release(1, &zip)), |_| Ok(zip.clone())).unwrap();

    let mut conflicting = release(1, &zip);
    conflicting.commit = "f".repeat(40);
    let error = update(
        layout,
        || Ok(conflicting),
        |_| panic!("downloaded conflicting build"),
    )
    .unwrap_err();
    assert!(error.contains("different commit"));
}

#[test]
fn concurrent_updates_share_one_lock() {
    let fixture = Fixture::new();
    let layout = &fixture.0;
    let lock = layout.open_state().unwrap();
    assert!(layout.open_state().is_err());
    drop(lock);
    assert!(layout.open_state().is_ok());
}
