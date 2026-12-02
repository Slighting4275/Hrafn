//! `hrafn setup`: install Hrafn (Windows) and walk the user through loading the
//! browser extension, then wait until the browser connects.
//!
//! Browsers only install extensions from their stores on their own, so the last
//! step is always a few clicks by the user. This command opens the right page,
//! shows exactly what to click, and confirms when it worked.

use hrafn::paths;
use hrafn_proto::HOST_NAME;
use hrafn_proto::browsers::{BROWSERS, Browser, Family};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: hrafn setup [BROWSER] [--no-open] [--no-wait]
  BROWSER    brave, chrome, chromium, edge, vivaldi, opera, firefox or librewolf
             (default: the first one installed)
  --no-open  don't open the browser or the folder
  --no-wait  don't wait for the browser to connect
             (combine both flags to print the steps only)";
#[cfg(windows)]
const INSTALL_ONLY: &str = "  --install-only  install and register Hrafn without opening a browser";

/// How long to wait for the user to load the extension.
const WAIT: Duration = Duration::from_secs(600);

pub fn run(args: &[String]) -> i32 {
    #[cfg(windows)]
    if args == ["--install-only"] {
        return match windows_install() {
            Ok(()) => 0,
            Err(error) => fail(format!("setup failed: {error}")),
        };
    }
    let mut open = true;
    let mut wait = true;
    let mut choice = None;
    for a in args {
        match a.as_str() {
            "--no-open" => open = false,
            "--no-wait" => wait = false,
            "-h" | "--help" => {
                println!("{USAGE}");
                #[cfg(windows)]
                println!("{INSTALL_ONLY}");
                return 0;
            }
            name if !name.starts_with('-') && choice.is_none() => match hrafn_proto::browsers::by_name(name) {
                Some(b) => choice = Some(b),
                None => return fail(format!("unknown browser `{name}`\n{USAGE}")),
            },
            other => return fail(format!("unknown option `{other}`\n{USAGE}")),
        }
    }

    let print_only = !open && !wait;
    #[cfg(windows)]
    if !print_only && let Err(e) = windows_install() {
        return fail(format!("setup failed: {e}"));
    }
    #[cfg(not(windows))]
    if !print_only && !BROWSERS.iter().any(|b| home().join(b.linux_hosts).join(format!("{HOST_NAME}.json")).is_file()) {
        return fail("Hrafn isn't registered with any browser yet. In the Hrafn source folder run:\n\n    cargo xtask install\n\n(it builds Hrafn, registers it and then runs this setup).".into());
    }

    // Without a named browser, any connected browser means there's nothing to do.
    if !print_only && choice.is_none()
        && let Ok(r) = crate::cli::probe_status(&paths::client_sockets(), Duration::from_secs(1))
        && r.ok
    {
        println!("Hrafn is already connected: {}", r.result["browser"].as_str().unwrap_or("browser"));
        println!("(To add another browser: hrafn setup BROWSER)");
        return 0;
    }

    let installed: Vec<(&Browser, PathBuf)> = BROWSERS.iter().filter_map(|b| program(b).map(|p| (b, p))).collect();
    let (browser, exe) = match choice {
        Some(b) => (b, program(b)),
        None => match installed.first() {
            Some((b, p)) => (*b, Some(p.clone())),
            None => return fail("No supported browser found. Install one of: Brave, Chrome, Chromium, Edge, Vivaldi, Opera, Firefox, LibreWolf.".into()),
        },
    };
    let others: Vec<&str> = installed.iter().map(|(b, _)| b.name).filter(|n| *n != browser.name).collect();
    if !print_only && let Some(ua) = connected(browser, Duration::from_secs(1)) {
        println!("Hrafn is already connected to {}: {ua}", browser.name);
        return 0;
    }

    let [chromium_dir, firefox_dir, xpi] = paths::extension_packages();
    println!("\nLoad the Hrafn extension in {}:\n", browser.name);
    for (n, step) in steps(browser, &chromium_dir, &firefox_dir, &xpi).iter().enumerate() {
        println!("  {}. {step}", n + 1);
    }
    if !others.is_empty() {
        println!("\n(For another browser: hrafn setup {})", others.join(" | hrafn setup ").to_lowercase());
    }

    if open {
        match &exe {
            Some(exe) => launch(exe, &first_page(browser)),
            None => println!("\n{} isn't installed where Hrafn looks; open it yourself.", browser.name),
        }
        if browser.family == Family::Chromium {
            open_folder(&chromium_dir);
        }
    }
    if !wait {
        return 0;
    }

    println!("\nWaiting for {} to connect (Ctrl+C to stop)...", browser.name);
    let deadline = Instant::now() + WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(Duration::from_secs(2).min(remaining));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Some(ua) = connected(browser, Duration::from_secs(1).min(remaining)) {
            println!("\nConnected: {ua}. Hrafn is ready; try `hrafn tabs`.");
            return 0;
        }
    }
    fail("The browser didn't connect in time. Run `hrafn doctor` to see what's missing, or `hrafn setup` to start over.".into())
}

/// The browser's user agent, if this browser's own host is connected.
fn connected(browser: &Browser, timeout: Duration) -> Option<String> {
    let r = crate::cli::probe_status(&[paths::endpoint(browser)], timeout).ok()?;
    r.ok.then(|| r.result["browser"].as_str().unwrap_or(browser.name).to_owned())
}

/// The clicks that load the extension, for people who have never done it.
fn steps(browser: &Browser, chromium_dir: &Path, firefox_dir: &Path, xpi: &Path) -> Vec<String> {
    match (browser.family, browser.name) {
        (Family::Chromium, _) => vec![
            format!("Open {}.", browser.extensions_page),
            "Switch on \"Developer mode\" (a switch at the top right, or bottom left in Edge).".into(),
            "Click \"Load unpacked\".".into(),
            format!("Pick the {} folder.", chromium_dir.display()),
        ],
        (Family::Firefox, "LibreWolf") => vec![
            "Open about:config and accept the warning.".into(),
            "Search for xpinstall.signatures.required and set it to false (double-click it). Hrafn isn't signed by Mozilla; LibreWolf allows that once this is off.".into(),
            "Open about:addons, click the gear icon, then \"Install Add-on From File...\".".into(),
            format!("Pick this file, then click \"Add\": {}", xpi.display()),
        ],
        (Family::Firefox, _) => vec![
            format!("Open {}.", browser.extensions_page),
            "Click \"Load Temporary Add-on...\".".into(),
            format!("Pick the file manifest.json in this folder: {}", firefox_dir.display()),
            "Firefox forgets temporary add-ons when it closes: run `hrafn setup firefox` again after a restart. (Firefox only keeps add-ons signed by Mozilla; LibreWolf, Firefox ESR, Developer Edition and Nightly can keep this one.)".into(),
        ],
    }
}

/// The page to open first.
fn first_page(browser: &Browser) -> String {
    if browser.name == "LibreWolf" { "about:config".into() } else { browser.extensions_page.into() }
}

/// Where a browser's program is, if it is installed.
fn program(browser: &Browser) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
        roots
            .iter()
            .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
            .flat_map(|root| browser.windows_programs.iter().map(move |p| root.join(p)))
            .find(|p| p.is_file())
    }
    #[cfg(not(windows))]
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        browser
            .linux_programs
            .iter()
            .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
            .find(|p| p.is_file())
    }
}

/// Start a program in the background, its output discarded.
fn launch(exe: &Path, arg: &str) {
    let _ = Command::new(exe).arg(arg).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

fn open_folder(dir: &Path) {
    #[cfg(windows)]
    let opener = "explorer";
    #[cfg(not(windows))]
    let opener = "xdg-open";
    let _ = Command::new(opener).arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

fn fail(msg: String) -> i32 {
    eprintln!("hrafn: {msg}");
    1
}

#[cfg(not(windows))]
fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Windows: put the programs and extension in the user's program folder, register
/// the host with every browser, and put `hrafn` on the user's PATH. Needs no
/// administrator rights: everything is per user.
#[cfg(windows)]
fn windows_install() -> Result<(), String> {
    let here = std::env::current_exe().map_err(|e| e.to_string())?;
    let source = here.parent().ok_or("can't find the folder hrafn.exe runs from")?.to_path_buf();
    let dest = paths::install_dir();
    std::fs::create_dir_all(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let same = std::fs::canonicalize(&source).ok() == std::fs::canonicalize(&dest).ok();
    if !same {
        let update_state = dest.join("updates");
        let _update_lock = hrafn_proto::install::lock_updates(&update_state)
            .map_err(|e| format!("lock Hrafn installation: {e}"))?;
        println!("Installing Hrafn to {}", dest.display());
        for file in ["hrafn.exe", "hrafn-host.exe", "hrafn.xpi"] {
            replace_file(&source.join(file), &dest.join(file))?;
        }
        for dir in ["extension", "extension-firefox"] {
            copy_dir(&source.join(dir), &dest.join(dir))?;
        }
        hrafn_proto::install::record_manual_install(&update_state)
            .map_err(|e| format!("reset Hrafn update state: {e}"))?;
    }

    let id = chromium_extension_id(&dest.join("extension").join("manifest.json"))?;
    let host = paths::system_host();
    let host_str = host.to_string_lossy();
    for family in [Family::Chromium, Family::Firefox] {
        let file = dest.join(format!("{HOST_NAME}.{}.json", if family == Family::Chromium { "chromium" } else { "firefox" }));
        let manifest = hrafn_proto::browsers::host_manifest(family, &host_str, &id);
        std::fs::write(&file, serde_json::to_string_pretty(&manifest).unwrap()).map_err(|e| format!("write {}: {e}", file.display()))?;
        for key in BROWSERS.iter().filter(|b| b.family == family).flat_map(|b| b.windows_keys) {
            reg(&["add", &format!(r"HKCU\{key}\NativeMessagingHosts\{HOST_NAME}"), "/ve", "/t", "REG_SZ", "/d", &file.to_string_lossy(), "/f"])?;
        }
    }
    println!("Registered Hrafn with Brave, Chrome, Chromium, Edge, Vivaldi, Opera, Firefox and LibreWolf.");
    add_to_path(&dest)?;
    Ok(())
}

/// Copy over an existing file even while it runs: Windows lets a running program
/// be renamed, so the old one moves aside first.
#[cfg(windows)]
fn replace_file(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.is_file() {
        return Err(format!("{} is missing; unpack the whole Hrafn folder and run setup from there", src.display()));
    }
    let old = dst.with_extension("old");
    let _ = std::fs::remove_file(&old);
    if dst.exists() {
        let _ = std::fs::rename(dst, &old);
    }
    std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("copy {} to {}: {e}", src.display(), dst.display()))
}

#[cfg(windows)]
fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &dst.join(entry.file_name()))?;
        } else {
            std::fs::copy(&path, dst.join(entry.file_name())).map_err(|e| format!("copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// Chrome's extension ID from the manifest's public key: the first 128 bits of
/// SHA-256(key), as hex digits written a-p.
#[cfg(windows)]
fn chromium_extension_id(manifest: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let m: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let key = m["key"].as_str().ok_or("the extension manifest has no key")?;
    hrafn_proto::browsers::chromium_extension_id(key).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn reg(args: &[&str]) -> Result<String, String> {
    let out = Command::new("reg").args(args).output().map_err(|e| format!("run reg: {e}"))?;
    if !out.status.success() {
        return Err(format!("reg {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Add `dir` to the user's PATH (new terminals see it).
#[cfg(windows)]
fn add_to_path(dir: &Path) -> Result<(), String> {
    let dir = dir.to_string_lossy().into_owned();
    let current = reg(&["query", r"HKCU\Environment", "/v", "Path"])
        .ok()
        .and_then(|out| out.lines().find_map(|l| l.split_once("REG_").and_then(|(_, rest)| rest.split_once("    ").map(|(_, v)| v.trim().to_string()))))
        .unwrap_or_default();
    if current.split(';').any(|p| p.trim_end_matches('\\').eq_ignore_ascii_case(dir.trim_end_matches('\\'))) {
        return Ok(());
    }
    let new = if current.is_empty() { dir.clone() } else { format!("{};{dir}", current.trim_end_matches(';')) };
    reg(&["add", r"HKCU\Environment", "/v", "Path", "/t", "REG_EXPAND_SZ", "/d", &new, "/f"])?;
    println!("Added {dir} to your PATH: open a new terminal to use `hrafn` anywhere.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_browser_gets_concrete_steps() {
        let (c, f, x) = (Path::new("/c"), Path::new("/f"), Path::new("/x.xpi"));
        for b in BROWSERS {
            let s = steps(b, c, f, x).join("\n");
            match b.family {
                Family::Chromium => assert!(s.contains("Load unpacked") && s.contains("/c"), "{}", b.name),
                Family::Firefox if b.name == "LibreWolf" => assert!(s.contains("xpinstall.signatures.required") && s.contains("/x.xpi")),
                Family::Firefox => assert!(s.contains("Load Temporary Add-on") && s.contains("/f")),
            }
        }
        assert_eq!(first_page(hrafn_proto::browsers::by_name("librewolf").unwrap()), "about:config");
        assert_eq!(first_page(hrafn_proto::browsers::by_name("edge").unwrap()), "edge://extensions");
    }
}
