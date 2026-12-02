//! The per-user update channel for successful builds of GitHub main.

mod files;
mod schedule;

use crate::paths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

const RELEASES: &str = "https://github.com/Slighting4275/Hrafn/releases";
const MANIFEST: &str = "hrafn-update.json";
const PACKAGE_LIMIT: u64 = 32 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 16 * 1024;
const ENABLED: &str = "enabled";
const INSTALLED: &str = "installed.json";
const PENDING: &str = "pending.json";
const ARCHIVE: &str = "pending.zip";
const LAST_RESULT: &str = "last-result";

#[cfg(target_os = "linux")]
const ASSET: &str = "hrafn-linux-x64.zip";
#[cfg(windows)]
const ASSET: &str = "hrafn-windows.zip";

#[derive(Debug, Deserialize, Serialize)]
struct Release {
    schema: u32,
    build: u64,
    commit: String,
    linux_x64: Package,
    windows_x64: Package,
}

#[derive(Debug, Deserialize, Serialize)]
struct Package {
    size: u64,
    sha256: String,
}

impl Release {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let release: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("invalid update manifest: {e}"))?;
        if release.schema != 1 || release.build == 0 || !valid_hex(&release.commit, 40) {
            return Err("unsupported or invalid update manifest".into());
        }
        for package in [&release.linux_x64, &release.windows_x64] {
            if !(1..=PACKAGE_LIMIT).contains(&package.size) || !valid_hex(&package.sha256, 64) {
                return Err("invalid update package size or checksum".into());
            }
        }
        Ok(release)
    }

    fn package(&self) -> &Package {
        #[cfg(target_os = "linux")]
        return &self.linux_x64;
        #[cfg(windows)]
        return &self.windows_x64;
    }

    fn label(&self) -> String {
        format!("main build {} ({})", self.build, &self.commit[..12])
    }

    fn package_url(&self) -> String {
        format!(
            "{RELEASES}/download/main-{}-{}/{ASSET}",
            self.build, self.commit
        )
    }

    fn verify(&self, bytes: &[u8]) -> Result<(), String> {
        let package = self.package();
        if bytes.len() as u64 != package.size || sha256(bytes) != package.sha256 {
            return Err("update package size or SHA-256 did not match the manifest".into());
        }
        Ok(())
    }
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Layout {
    state: PathBuf,
    cli: PathBuf,
    host: PathBuf,
    chromium: PathBuf,
    firefox: PathBuf,
    xpi: PathBuf,
}

impl Layout {
    fn installed() -> Result<Self, String> {
        if !cfg!(target_arch = "x86_64") {
            return Err("the automatic update channel currently requires x86-64".into());
        }
        #[cfg(target_os = "linux")]
        let (state, cli, host) = {
            if unsafe { libc::geteuid() } == 0 {
                return Err("run Hrafn's updater as your regular user".into());
            }
            let home = absolute_env("HOME")?;
            let state = hrafn_proto::install::linux_update_dir(&home);
            let host = state.join("system-host/hrafn-host");
            (state, home.join(".local/bin/hrafn"), host)
        };
        #[cfg(windows)]
        let (state, cli, host) = {
            absolute_env("LOCALAPPDATA")?;
            let install = paths::install_dir();
            (
                install.join("updates"),
                install.join("hrafn.exe"),
                paths::system_host(),
            )
        };
        let [chromium, firefox, xpi] = paths::extension_packages();
        Ok(Self {
            state,
            cli,
            host,
            chromium,
            firefox,
            xpi,
        })
    }

    fn open_state(&self) -> Result<fs::File, String> {
        hrafn_proto::install::lock_updates(&self.state)
            .map_err(|e| format!("could not lock Hrafn updates: {e}"))
    }

    fn read_release(&self, name: &str) -> Result<Option<Release>, String> {
        match files::read_limited(&self.state.join(name), MANIFEST_LIMIT) {
            Ok(bytes) => Release::parse(&bytes).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read {name}: {e}")),
        }
    }

    fn installed_build(&self) -> Result<u64, String> {
        Ok(self
            .read_release(INSTALLED)?
            .map_or(binary_build(), |release| release.build.max(binary_build())))
    }

    fn save(&self, name: &str, data: &[u8]) -> Result<(), String> {
        files::replace(&self.state.join(name), data, false)
    }

    fn is_enabled(&self) -> bool {
        self.state.join(ENABLED).is_file()
    }
}

fn binary_build() -> u64 {
    option_env!("HRAFN_BUILD_NUMBER")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn absolute_env(name: &str) -> Result<PathBuf, String> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| format!("{name} must be an absolute path"))
}

fn download(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::config::Config::builder()
        .https_only(true)
        .max_redirects(5)
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent("Hrafn updater")
        .build()
        .into();
    let mut response = agent
        .get(url)
        .header("Cache-Control", "no-cache")
        .call()
        .map_err(|e| format!("fetch {url}: {e}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| format!("download update asset: {e}"))
}

fn remote_release() -> Result<Release, String> {
    Release::parse(&download(
        &format!("{RELEASES}/latest/download/{MANIFEST}"),
        MANIFEST_LIMIT,
    )?)
}

fn current(layout: &Layout, release: &Release) -> Result<bool, String> {
    if let Some(recorded) = layout.read_release(INSTALLED)?
        && recorded.build == release.build
        && recorded.commit != release.commit
    {
        return Err("the update channel reused a build number for a different commit".into());
    }
    if release.build == binary_build()
        && option_env!("HRAFN_BUILD_COMMIT").is_some_and(|commit| commit != release.commit)
    {
        return Err("the update channel reused the installed binary's build number".into());
    }
    Ok(release.build <= layout.installed_build()?)
}

fn update(
    layout: &Layout,
    release: impl FnOnce() -> Result<Release, String>,
    fetch: impl Fn(&Release) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    // Finish a fully downloaded update first, even when offline. The marker is
    // written after the ZIP and removed after all files and the installed record.
    let blocked = if let Some(pending) = layout.read_release(PENDING)? {
        let installed = layout.read_release(INSTALLED)?;
        if pending.build >= binary_build()
            && installed.is_none_or(|release| pending.build > release.build)
        {
            match resume(layout, &pending, &fetch) {
                Ok(result) => return Ok(result),
                Err(error) => Some((pending.build, error)),
            }
        } else {
            clear_pending(layout)?;
            None
        }
    } else {
        None
    };
    if blocked.is_none() && !layout.cli.is_file() {
        return Err(format!("install Hrafn at {} first", layout.cli.display()));
    }
    let release = match (release(), blocked) {
        (Ok(release), Some((build, error))) if release.build <= build => return Err(error),
        (Err(check_error), Some((_, error))) => {
            return Err(format!("{error}; latest release check: {check_error}"));
        }
        (result, _) => result?,
    };
    if current(layout, &release)? {
        return Ok(format!(
            "Already up to date (installed main build {}).",
            layout.installed_build()?
        ));
    }
    let archive = fetch(&release)?;
    release.verify(&archive)?;
    // Validate every required ZIP entry before recording work or changing files.
    let changes = files::changes(layout, &archive)?;
    layout.save(ARCHIVE, &archive)?;
    layout.save(
        PENDING,
        &serde_json::to_vec(&release).map_err(|e| e.to_string())?,
    )?;
    install_changes(layout, &release, changes)
}

fn resume(
    layout: &Layout,
    release: &Release,
    fetch: impl Fn(&Release) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let archive = match files::read_limited(&layout.state.join(ARCHIVE), PACKAGE_LIMIT) {
        Ok(bytes) if release.verify(&bytes).is_ok() => bytes,
        _ => {
            let bytes = fetch(release)?;
            release.verify(&bytes)?;
            layout.save(ARCHIVE, &bytes)?;
            bytes
        }
    };
    install_changes(layout, release, files::changes(layout, &archive)?)
}

fn install_changes(
    layout: &Layout,
    release: &Release,
    changes: Vec<files::Change>,
) -> Result<String, String> {
    files::install(changes)?;
    layout.save(
        INSTALLED,
        &serde_json::to_vec(release).map_err(|e| e.to_string())?,
    )?;
    clear_pending(layout)?;
    Ok(format!("Installed {}.", release.label()))
}

fn clear_pending(layout: &Layout) -> Result<(), String> {
    for name in [PENDING, ARCHIVE] {
        files::remove_if_present(&layout.state.join(name))
            .map_err(|e| format!("remove {name}: {e}"))?;
    }
    Ok(())
}

fn print_host_status(layout: &Layout) {
    #[cfg(windows)]
    let _ = layout;
    #[cfg(target_os = "linux")]
    if !layout.state.join(PENDING).exists()
        && let Ok(staged) = files::read_limited(&layout.host, PACKAGE_LIMIT)
        && !files::matches(&paths::system_host(), &staged).unwrap_or(false)
    {
        let staged = layout.host.to_string_lossy().replace('\'', "'\\''");
        println!("A newer Linux browser host is staged. To update the system host, run:");
        println!(
            "  sudo install -D -m 755 -- '{staged}' '{}'",
            paths::system_host().display()
        );
        println!("Then restart the browser to start the new host.");
    }
}

fn status(layout: &Layout) -> Result<(), String> {
    println!(
        "Automatic updates: {}.",
        if layout.is_enabled() && schedule::is_registered() {
            "enabled"
        } else {
            "disabled"
        }
    );
    if let Some(installed) = layout.read_release(INSTALLED)? {
        println!("Last automatic installation: {}.", installed.label());
    } else if layout.installed_build()? != 0 {
        println!("Installed main build {}.", layout.installed_build()?);
    }
    if let Some(pending) = layout.read_release(PENDING)? {
        println!("Pending: {}.", pending.label());
    }
    if let Ok(result) = fs::read_to_string(layout.state.join(LAST_RESULT)) {
        println!("Last check: {}", result.trim());
    }
    print_host_status(layout);
    Ok(())
}

fn run_command(layout: &Layout, command: &str) -> Result<(), String> {
    match command {
        "status" => status(layout),
        "check" => {
            let release = remote_release()?;
            if current(layout, &release)? {
                println!(
                    "Already up to date (installed main build {}).",
                    layout.installed_build()?
                );
            } else {
                println!(
                    "Available: {}. Run `hrafn update now` to install it.",
                    release.label()
                );
            }
            Ok(())
        }
        "enable" => {
            if !layout.cli.is_file() {
                return Err(format!("install Hrafn at {} first", layout.cli.display()));
            }
            let _lock = layout.open_state()?;
            schedule::enable(layout)?;
            if let Err(error) = layout.save(ENABLED, b"enabled\n") {
                let _ = schedule::disable();
                return Err(error);
            }
            println!(
                "Automatic updates enabled. Hrafn checks every 15 minutes while you are signed in."
            );
            Ok(())
        }
        "disable" => {
            let _lock = layout.open_state()?;
            if layout.is_enabled() {
                files::remove_if_present(&layout.state.join(ENABLED)).map_err(|e| e.to_string())?;
                schedule::disable().map_err(|e| {
                    format!("updates disabled, but could not remove the schedule: {e}")
                })?;
            }
            println!("Automatic updates disabled.");
            Ok(())
        }
        "now" | "_scheduled" => {
            let _lock = layout.open_state()?;
            if command == "_scheduled" && !layout.is_enabled() {
                return Ok(());
            }
            let result = update(layout, remote_release, |release| {
                download(&release.package_url(), release.package().size)
            });
            let message = match &result {
                Ok(message) => message.clone(),
                Err(error) => format!("Update failed: {error}"),
            };
            layout.save(LAST_RESULT, message.as_bytes())?;
            if result.is_ok() {
                println!("{message}");
            }
            print_host_status(layout);
            result.map(|_| ())
        }
        _ => Err("usage: hrafn update [status|enable|disable|check|now]".into()),
    }
}

pub fn run(args: &[String]) -> i32 {
    let result = if args.len() > 1 {
        Err("usage: hrafn update [status|enable|disable|check|now]".into())
    } else {
        Layout::installed()
            .and_then(|layout| run_command(&layout, args.first().map_or("status", String::as_str)))
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("hrafn update: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests;
