//! Packaging: the Firefox add-on, zip files, and the Windows release folder.

#[cfg(unix)]
use hrafn_proto::install::{self, PackagePaths, Platform};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use hrafn_proto::install::{CHROMIUM, FIREFOX, XPI};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

/// Write `files` (archive name, contents) as a zip without compression. Plenty
/// for an add-on of a few hundred KiB, and it needs no compression library.
pub fn write_zip(out: &Path, files: &[(String, Vec<u8>)]) -> io::Result<()> {
    let mut body = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let crc = crc32fast::hash(data);
        let size = u32::try_from(data.len()).map_err(|_| io::Error::other("file too large for a zip"))?;
        let offset = body.len() as u32;
        // Fixed time stamp (1980-01-01): builds stay byte-for-byte reproducible.
        let (time, date) = (0u16, (1 << 5) | 1u16);
        let header = |sig: u32, central_entry: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central_entry {
                h.extend(20u16.to_le_bytes()); // made by
            }
            h.extend(20u16.to_le_bytes()); // version needed
            h.extend(0x0800u16.to_le_bytes()); // UTF-8 names
            h.extend(0u16.to_le_bytes()); // stored
            h.extend(time.to_le_bytes());
            h.extend(date.to_le_bytes());
            h.extend(crc.to_le_bytes());
            h.extend(size.to_le_bytes());
            h.extend(size.to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes()); // extra
            if central_entry {
                h.extend(0u16.to_le_bytes()); // comment
                h.extend(0u16.to_le_bytes()); // disk
                h.extend(0u16.to_le_bytes()); // internal attributes
                h.extend(0u32.to_le_bytes()); // external attributes
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        body.extend(header(0x0403_4b50, false));
        body.extend(data);
        central.extend(header(0x0201_4b50, true));
    }
    let mut end = Vec::new();
    end.extend(0x0605_4b50u32.to_le_bytes());
    end.extend([0u8; 4]); // disk numbers
    end.extend((files.len() as u16).to_le_bytes());
    end.extend((files.len() as u16).to_le_bytes());
    end.extend((central.len() as u32).to_le_bytes());
    end.extend((body.len() as u32).to_le_bytes());
    end.extend(0u16.to_le_bytes());
    let mut f = std::fs::File::create(out)?;
    f.write_all(&body)?;
    f.write_all(&central)?;
    f.write_all(&end)
}

/// Every file under `dir`, as (path relative to `dir` with '/' separators, contents).
pub fn read_tree(dir: &Path, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            out.extend(read_tree(&entry.path(), &format!("{name}/"))?);
        } else {
            out.push((name, std::fs::read(entry.path())?));
        }
    }
    Ok(out)
}

/// The Firefox build of the extension: the same code, with Firefox's manifest
/// (an add-on ID instead of a key, a background page instead of a service worker,
/// no debugger permission because Firefox has no such API).
///
/// It is Manifest V2, which Firefox keeps supporting. Under V3, Firefox never
/// counts `<all_urls>` as the API permission `tabs.captureVisibleTab` checks, so
/// screenshots would need a click on the add-on's own button every time; and V3
/// site access is opt-in, a step people miss. V2 grants both at install, and its
/// background page stays alive, which keeps the native connection steady.
pub fn package_firefox(chromium_dist: &Path, out: &Path) {
    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out).unwrap();
    for entry in std::fs::read_dir(chromium_dist).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "manifest.json" {
            std::fs::copy(entry.path(), out.join(entry.file_name())).unwrap();
        }
    }
    let manifest = serde_json::json!({
        "manifest_version": 2,
        "name": "Hrafn",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Lets the hrafn command drive this browser from your terminal. Everything stays on your computer.",
        // 128: scripting.executeScript into the page's own world.
        "browser_specific_settings": { "gecko": { "id": hrafn_proto::browsers::FIREFOX_EXTENSION_ID, "strict_min_version": "128.0" } },
        "permissions": ["<all_urls>", "nativeMessaging", "tabs", "cookies", "alarms", "scripting"],
        "background": { "scripts": ["background.js"], "type": "module" },
        "content_security_policy": "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'"
    });
    std::fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    let xpi = xpi_path(out);
    write_zip(&xpi, &read_tree(out, "").unwrap()).unwrap();
    eprintln!("Firefox add-on {} -> {}", hrafn_proto::browsers::FIREFOX_EXTENSION_ID, xpi.display());
}

/// The add-on file beside a Firefox extension folder.
pub fn xpi_path(firefox_dist: &Path) -> PathBuf {
    firefox_dist.with_extension("xpi")
}

/// Shell wrappers that make zig a Windows C compiler, linker and dlltool for cargo.
#[cfg(unix)]
fn zig_wrappers(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cc = dir.join("cc-windows.sh");
    // Drops what zig rejects (cc-rs's Rust-style target, .def export lists, GNU
    // runtime libraries zig's own mingw provides) and uses libunwind for libgcc's.
    std::fs::write(
        &cc,
        "#!/bin/sh\nfor a in \"$@\"; do\n  shift\n  case \"$a\" in\n    \
         --target=*|-Wl,*.def|-lgcc|-l:libpthread.a|-lmsvcrt|-lmingwex|-lmingw32) ;;\n    \
         -lgcc_eh) set -- \"$@\" -lunwind ;;\n    *) set -- \"$@\" \"$a\" ;;\n  esac\ndone\n\
         exec zig cc -target x86_64-windows-gnu \"$@\"\n",
    )
    .unwrap();
    std::fs::write(bin.join("x86_64-w64-mingw32-dlltool"), "#!/bin/sh\nexec zig dlltool \"$@\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    for f in [cc.clone(), bin.join("x86_64-w64-mingw32-dlltool")] {
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    cc
}

#[cfg(unix)]
pub const WINDOWS_TARGET: &str = "x86_64-pc-windows-gnu";

/// Point a cargo command at zig for the Windows target.
#[cfg(unix)]
pub fn windows_cross_env(cmd: &mut Command, root: &Path) {
    let dir = root.join("target/zig-windows");
    let cc = zig_wrappers(&dir);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.join("bin")];
    paths.extend(std::env::split_paths(&path));
    cmd.env("PATH", std::env::join_paths(paths).unwrap())
        .env("CC_x86_64_pc_windows_gnu", &cc)
        .env("AR_x86_64_pc_windows_gnu", "zig ar")
        .env("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER", &cc)
        .env("ZIG_GLOBAL_CACHE_DIR", dir.join("cache"));
}

/// What Windows users read first.
#[cfg(unix)]
const WINDOWS_README: &str = "Hrafn for Windows
=================

Hrafn lets the `hrafn` command drive your web browser: Brave, Chrome, Chromium,
Edge, Vivaldi, Opera, Firefox or LibreWolf. Browser data stays on your computer.

To install, double-click setup.cmd (no administrator rights needed). It:

  1. copies Hrafn to %LOCALAPPDATA%\\Programs\\hrafn and adds it to your PATH,
  2. registers Hrafn with your browsers,
  3. opens your browser's extensions page and shows the few clicks that load the
     Hrafn extension, then waits until your browser connects.

For another browser later, open a new terminal and run:  hrafn setup edge
(or brave, chrome, chromium, vivaldi, opera, firefox, librewolf).

To check the install at any time:  hrafn doctor
To install without opening a browser:  hrafn setup --install-only
To enable updates from successful main builds:  hrafn update enable
";

/// The Windows release: a folder with both programs, both extension builds and a
/// double-click installer, zipped beside it.
#[cfg(unix)]
pub fn windows_release(root: &Path, chromium_dist: &Path, firefox_dist: &Path) -> PathBuf {
    let release = root.join(format!("target/{WINDOWS_TARGET}/release"));
    let out = root.join("target/hrafn-windows");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let sources = PackagePaths::unpacked(&release, Platform::Windows);
    let targets = PackagePaths::unpacked(&out, Platform::Windows);
    std::fs::copy(sources.cli, targets.cli).unwrap();
    std::fs::copy(sources.host, targets.host).unwrap();
    copy_tree(chromium_dist, &targets.chromium);
    copy_tree(firefox_dist, &targets.firefox);
    std::fs::copy(xpi_path(firefox_dist), targets.xpi).unwrap();
    std::fs::write(out.join("README.txt"), WINDOWS_README.replace('\n', "\r\n")).unwrap();
    std::fs::write(
        out.join("setup.cmd"),
        "@echo off\r\ncd /d \"%~dp0\"\r\nhrafn.exe setup\r\necho.\r\npause\r\n",
    )
    .unwrap();
    let zip = root.join("target").join(Platform::Windows.archive());
    write_zip(&zip, &read_tree(&out, &format!("{}/", install::ARCHIVE_ROOT)).unwrap()).unwrap();
    eprintln!("Windows release: {}\n             zip: {}", out.display(), zip.display());
    zip
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn linux_release(root: &Path, chromium_dist: &Path, firefox_dist: &Path) -> io::Result<()> {
    let [cli, host] = Platform::Linux.programs();
    let archive = install::ARCHIVE_ROOT;
    let mut files = vec![
        (format!("{archive}/{cli}"), std::fs::read(crate::cli_binary())?),
        (format!("{archive}/{host}"), std::fs::read(crate::host_binary())?),
        (format!("{archive}/{XPI}"), std::fs::read(xpi_path(firefox_dist))?),
    ];
    files.extend(read_tree(chromium_dist, &format!("{archive}/{CHROMIUM}/"))?);
    files.extend(read_tree(firefox_dist, &format!("{archive}/{FIREFOX}/"))?);
    let zip = root.join("target").join(Platform::Linux.archive());
    write_zip(&zip, &files)?;
    eprintln!("Linux update ZIP: {}", zip.display());
    Ok(())
}

#[cfg(unix)]
fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dst.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_round_trips_through_unzip() {
        let work = std::env::temp_dir().join(format!("hrafn-zip-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let zip = work.join("t.zip");
        write_zip(&zip, &[("a.txt".into(), b"raven".to_vec()), ("d/b.bin".into(), vec![0, 1, 2, 255])]).unwrap();
        // `python -m zipfile` is not assumed; check the structure by hand instead.
        let bytes = std::fs::read(&zip).unwrap();
        assert_eq!(&bytes[..4], &0x0403_4b50u32.to_le_bytes());
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]), 2);
        let central = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[central..central + 4], &0x0201_4b50u32.to_le_bytes());
        // The first entry's data follows its 30-byte header and name.
        assert_eq!(&bytes[30 + 5..30 + 5 + 5], b"raven");
        std::fs::remove_dir_all(work).unwrap();
    }
}
