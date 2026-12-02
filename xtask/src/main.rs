//! Build, install and test Hrafn. Run with `cargo xtask <command>`.
//!
//!   build    CLI/host binary + extension (Rust -> WASM) into extension/dist, and the
//!            Firefox build into extension/dist-firefox (+ .xpi)
//!   install  build, copy `hrafn` to ~/.local/bin, register the native host with every
//!            installed browser, copy the extension to ~/Downloads/Hrafn-Extension*,
//!            then run `hrafn setup` to walk through loading it
//!   windows  cross-build the Windows release (target/hrafn-windows.zip) with zig
//!   update-packages  build the Linux and Windows ZIPs for the main update channel
//!   e2e-firefox  end-to-end test of the Firefox build in a throwaway headless LibreWolf
//!   e2e      end-to-end test in a throwaway headless Brave (your browser is untouched),
//!            sandboxed exactly like your Brave (needs the system host installed);
//!            `e2e --unsandboxed` runs Brave without its firejail wrapper
//!   bench    time verified CLI commands in a throwaway headless Brave

mod e2e;
mod pack;

use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use hrafn_proto::browsers::BROWSERS;
use hrafn_proto::browsers::Family;

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

#[cfg(unix)]
fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME is not set"))
}

fn run(cmd: &mut Command) {
    eprintln!("$ {cmd:?}");
    let status = cmd.status().unwrap_or_else(|e| panic!("could not start {cmd:?}: {e}"));
    assert!(status.success(), "command failed: {cmd:?}");
}

/// The extension's public key (fixes its ID, which the native host files allow).
/// It was generated once and lives in the repo; unpacked extensions never need the
/// private half. Changing it would change the extension ID, so a missing key is an
/// error rather than something to regenerate quietly.
fn public_key() -> String {
    let path = root().join("extension/key.pub.b64");
    match std::fs::read_to_string(&path) {
        Ok(k) if !k.trim().is_empty() => k.trim().to_string(),
        _ => panic!(
            "{} is missing. Restore it from git (git checkout extension/key.pub.b64); \
             a new key would give the extension a new ID.",
            path.display()
        ),
    }
}

/// Chrome's extension ID: first 128 bits of SHA-256(public key), hex digits 0-f as a-p.
pub fn extension_id() -> String {
    hrafn_proto::browsers::chromium_extension_id(&public_key()).expect("extension public key")
}

pub fn dist() -> PathBuf {
    root().join("extension/dist")
}

/// The command line client.
#[cfg(unix)]
pub fn cli_binary() -> PathBuf {
    root().join("target/release/hrafn")
}

/// The native messaging host the browser starts.
#[cfg(unix)]
pub fn host_binary() -> PathBuf {
    root().join("target/release/hrafn-host")
}

fn source_digest() -> io::Result<String> {
    fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                collect(&entry.path(), files)?;
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
        Ok(())
    }

    let root = root();
    let mut files: Vec<_> = [".cargo/config.toml", "Cargo.toml", "Cargo.lock",
        "extension/background.js", "extension/page.js", "extension/key.pub.b64", "xtask/Cargo.toml"]
        .into_iter().map(|path| root.join(path)).collect();
    for directory in ["crates", "xtask/src"] {
        collect(&root.join(directory), &mut files)?;
    }
    files.sort();

    let mut digest = Sha256::new();
    for path in files {
        let name = path.strip_prefix(&root).expect("source path under workspace");
        digest.update(name.as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(Sha256::digest(std::fs::read(path)?));
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// The Firefox build of the extension.
pub fn dist_firefox() -> PathBuf {
    root().join("extension/dist-firefox")
}

pub fn build() {
    compile();
    let dist = dist();
    let _ = std::fs::remove_dir_all(&dist);
    package_extension(&dist);
    pack::package_firefox(&dist, &dist_firefox());
}

/// The Windows release, cross-built with zig (needs `zig` and the Rust target
/// x86_64-pc-windows-gnu: `rustup target add x86_64-pc-windows-gnu`).
#[cfg(unix)]
fn windows() {
    build();
    let root = root();
    let mut cmd = Command::new("cargo");
    cmd.current_dir(&root).args(["build", "--locked", "--release", "-p", "hrafn", "--target", pack::WINDOWS_TARGET]);
    pack::windows_cross_env(&mut cmd, &root);
    run(&mut cmd);
    pack::windows_release(&root, &dist(), &dist_firefox());
}

fn compile() {
    let root = root();
    run(Command::new("cargo").current_dir(&root).args(["build", "--locked", "--release", "-p", "hrafn"]));
    run(Command::new("cargo")
        .current_dir(&root)
        .args(["build", "--locked", "--release", "-p", "hrafn-ext", "--target", "wasm32-unknown-unknown"]));
}

fn package_extension(dist: &Path) {
    let root = root();
    std::fs::create_dir_all(dist).unwrap();
    run(Command::new("wasm-bindgen")
        .arg(root.join("target/wasm32-unknown-unknown/release/hrafn_ext.wasm"))
        .args(["--target", "web", "--no-typescript", "--out-dir"])
        .arg(dist));
    for script in ["background.js", "page.js"] {
        std::fs::copy(root.join("extension").join(script), dist.join(script)).unwrap();
    }
    let version = env!("CARGO_PKG_VERSION");
    let manifest = serde_json::json!({
        "manifest_version": 3,
        "name": "Hrafn",
        "version": version,
        "description": "Lets the hrafn command drive this browser from your terminal. Everything stays on your computer.",
        "key": public_key(),
        "minimum_chrome_version": "116",
        "permissions": ["nativeMessaging", "debugger", "tabs", "cookies", "alarms", "scripting"],
        "host_permissions": ["<all_urls>"],
        "background": { "service_worker": "background.js", "type": "module" },
        "content_security_policy": { "extension_pages": "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'" }
    });
    std::fs::write(dist.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    eprintln!("extension ID {}  ->  {}", extension_id(), dist.display());
}

/// Chromium native host manifest pointing the browser at `program`.
pub fn host_manifest(program: &Path) -> String {
    host_manifest_for(Family::Chromium, program)
}

/// Native host manifest for a browser family.
pub fn host_manifest_for(family: Family, program: &Path) -> String {
    let m = hrafn_proto::browsers::host_manifest(family, &program.to_string_lossy(), &extension_id());
    serde_json::to_string_pretty(&m).unwrap()
}

/// Where the browser-side host must live: sandboxes (firejail's AppArmor profile)
/// only let browsers run programs from system folders like this one.
#[cfg(unix)]
pub const SYSTEM_HOST: &str = "/usr/local/libexec/hrafn/hrafn-host";

/// Is the installed system host the same program we just built?
#[cfg(unix)]
pub fn system_host_current() -> bool {
    match (std::fs::read(SYSTEM_HOST), std::fs::read(host_binary())) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(unix)]
pub fn sudo_install_command() -> String {
    format!("sudo install -D -m 755 {} {SYSTEM_HOST}", host_binary().display())
}

/// Copy then rename, so a running host keeps its old file and nothing is half-written.
#[cfg(unix)]
pub fn install_program(src: &Path, dst: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let dir = dst.parent().unwrap();
    std::fs::create_dir_all(dir).unwrap();
    let tmp = dir.join(".hrafn.new");
    std::fs::copy(src, &tmp).unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, dst).unwrap();
    eprintln!("installed {}", dst.display());
}

fn copy_extension(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        std::fs::copy(entry.path(), dst.join(entry.file_name()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn install(run_setup: bool) {
    build();
    let home = home();
    let update_state = hrafn_proto::install::linux_update_dir(&home);
    let update_lock = hrafn_proto::install::lock_updates(&update_state).expect("lock Hrafn installation");
    // The command you type.
    install_program(&cli_binary(), &home.join(".local/bin/hrafn"));

    // Register the system host with each installed browser, and make the socket
    // folder in the browser's config folder (sandboxed browsers can write there; the
    // CLI can reach it).
    for browser in BROWSERS {
        if !home.join(browser.linux_config).is_dir() {
            continue;
        }
        let sd = home.join(browser.linux_socket);
        std::fs::create_dir_all(&sd).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sd, std::fs::Permissions::from_mode(0o700)).unwrap();
        let nm = home.join(browser.linux_hosts);
        std::fs::create_dir_all(&nm).unwrap();
        let file = nm.join(format!("{}.json", hrafn_proto::HOST_NAME));
        std::fs::write(&file, host_manifest_for(browser.family, Path::new(SYSTEM_HOST))).unwrap();
        eprintln!("registered with {}: {}", browser.name, file.display());
    }
    if system_host_current() {
        eprintln!("system host {SYSTEM_HOST} is up to date");
    } else {
        eprintln!("\nONE STEP NEEDS ROOT: install the browser-side host where sandboxed browsers may run it:\n\n    {}\n", sudo_install_command());
    }

    // Brave's folder picker only shows XDG folders, so the extension goes to Downloads.
    // `hrafn setup` looks for these exact names (crates/hrafn/src/paths.rs).
    let downloads = home.join("Downloads");
    let chromium = downloads.join("Hrafn-Extension");
    let firefox = downloads.join("Hrafn-Extension-Firefox");
    copy_extension(&dist(), &chromium).unwrap();
    copy_extension(&dist_firefox(), &firefox).unwrap();
    std::fs::copy(pack::xpi_path(&dist_firefox()), pack::xpi_path(&firefox)).unwrap();
    hrafn_proto::install::record_manual_install(&update_state).expect("reset Hrafn update state");
    drop(update_lock);
    eprintln!("extension copied to {} (Firefox: {} and {})", chromium.display(), firefox.display(), pack::xpi_path(&firefox).display());

    if !run_setup {
        return;
    }
    if !system_host_current() {
        eprintln!("After the sudo step above, run `hrafn setup` to load the extension in your browser.");
        return;
    }
    // Walk the user through loading the extension (prints the clicks, waits for it).
    let _ = Command::new(home.join(".local/bin/hrafn")).arg("setup").status();
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("build") => build(),
        #[cfg(unix)]
        Some("install") => install(!std::env::args().any(|a| a == "--no-setup")),
        #[cfg(unix)]
        Some("windows") => windows(),
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Some("update-packages") => {
            windows();
            pack::linux_release(&root(), &dist(), &dist_firefox()).expect("build Linux update package");
        }
        #[cfg(unix)]
        Some("e2e-firefox") => std::process::exit(e2e::firefox::run()),
        Some("e2e") => {
            let code = e2e::run(std::env::args().any(|a| a == "--unsandboxed"));
            std::process::exit(code);
        }
        Some("bench") => {
            let code = e2e::benchmark(std::env::args().skip(2));
            std::process::exit(code);
        }
        Some("id") => println!("{}", extension_id()),
        _ => eprintln!("usage: cargo xtask <build|install [--no-setup]|windows|update-packages|e2e|e2e-firefox|bench|id>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_extension_updates_package_files_and_preserves_other_files() {
        let work = std::env::temp_dir().join(format!("hrafn-extension-copy-{}", std::process::id()));
        let src = work.join("dist");
        let dst = work.join("install");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("manifest.json"), "new package").unwrap();
        std::fs::write(dst.join("manifest.json"), "old package").unwrap();
        std::fs::write(dst.join("notes.txt"), "local notes").unwrap();

        copy_extension(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("manifest.json")).unwrap(), "new package");
        assert_eq!(std::fs::read_to_string(dst.join("notes.txt")).unwrap(), "local notes");
        std::fs::remove_dir_all(work).unwrap();
    }
}
