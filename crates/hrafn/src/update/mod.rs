//! The per-user update channel for successful builds of GitHub main.

mod files;
mod schedule;

use crate::paths;
use hrafn_proto::install::{
    self, ARCHIVE, INSTALLED, InstallLayout, InstallTransaction, LAST_RESULT, PACKAGE_LIMIT,
    PENDING, Platform,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

const RELEASES: &str = "https://github.com/Slighting4275/Hrafn/releases";
const MANIFEST: &str = "hrafn-update.json";
const MANIFEST_LIMIT: u64 = 16 * 1024;
const ENABLED: &str = "enabled";

#[cfg(target_os = "linux")]
const PLATFORM: Platform = Platform::Linux;
#[cfg(windows)]
const PLATFORM: Platform = Platform::Windows;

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
            "{RELEASES}/download/main-{}-{}/{}",
            self.build,
            self.commit,
            PLATFORM.archive()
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

fn installed_layout() -> Result<InstallLayout, String> {
    if !cfg!(target_arch = "x86_64") {
        return Err("the automatic update channel currently requires x86-64".into());
    }
    #[cfg(target_os = "linux")]
    {
        if unsafe { libc::geteuid() } == 0 {
            return Err("run Hrafn's updater as your regular user".into());
        }
        Ok(InstallLayout::linux(&absolute_env("HOME")?))
    }
    #[cfg(windows)]
    {
        absolute_env("LOCALAPPDATA")?;
        Ok(InstallLayout::windows(&paths::install_dir()))
    }
}

fn read_release(layout: &InstallLayout, name: &str) -> Result<Option<Release>, String> {
    match install::read_limited(&layout.state.join(name), MANIFEST_LIMIT) {
        Ok(bytes) => Release::parse(&bytes).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {name}: {e}")),
    }
}

fn installed_build(layout: &InstallLayout) -> Result<u64, String> {
    Ok(read_release(layout, INSTALLED)?
        .map_or(binary_build(), |release| release.build.max(binary_build())))
}

fn is_enabled(layout: &InstallLayout) -> bool {
    layout.state.join(ENABLED).is_file()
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

fn current(layout: &InstallLayout, release: &Release) -> Result<bool, String> {
    if let Some(recorded) = read_release(layout, INSTALLED)?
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
    Ok(release.build <= installed_build(layout)?)
}

fn update(
    transaction: &InstallTransaction<'_>,
    release: impl FnOnce() -> Result<Release, String>,
    fetch: impl Fn(&Release) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let layout = transaction.layout();
    // Finish a fully downloaded update first, even when offline. The marker is
    // written after the ZIP and removed after all files and the installed record.
    let blocked = if let Some(pending) = read_release(layout, PENDING)? {
        let installed = read_release(layout, INSTALLED)?;
        if pending.build >= binary_build()
            && installed.is_none_or(|release| pending.build > release.build)
        {
            match resume(transaction, &pending, &fetch) {
                Ok(result) => return Ok(result),
                Err(error) => Some((pending.build, error)),
            }
        } else {
            transaction.clear_pending()?;
            None
        }
    } else {
        None
    };
    if blocked.is_none() && !layout.package.cli.is_file() {
        return Err(format!(
            "install Hrafn at {} first",
            layout.package.cli.display()
        ));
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
            installed_build(layout)?
        ));
    }
    let archive = fetch(&release)?;
    release.verify(&archive)?;
    // Validate every required ZIP entry before recording work or changing files.
    let changes = files::changes(&layout.package, &archive)?;
    let manifest = serde_json::to_vec(&release).map_err(|e| e.to_string())?;
    transaction.stage_update(&manifest, &archive)?;
    transaction.install_update(changes, &manifest)?;
    Ok(format!("Installed {}.", release.label()))
}

fn resume(
    transaction: &InstallTransaction<'_>,
    release: &Release,
    fetch: impl Fn(&Release) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let layout = transaction.layout();
    let archive = match install::read_limited(&layout.state.join(ARCHIVE), PACKAGE_LIMIT) {
        Ok(bytes) if release.verify(&bytes).is_ok() => bytes,
        _ => {
            let bytes = fetch(release)?;
            release.verify(&bytes)?;
            transaction.save_state(ARCHIVE, &bytes)?;
            bytes
        }
    };
    let manifest = serde_json::to_vec(release).map_err(|e| e.to_string())?;
    transaction.install_update(files::changes(&layout.package, &archive)?, &manifest)?;
    Ok(format!("Installed {}.", release.label()))
}

fn print_host_status(layout: &InstallLayout) {
    #[cfg(windows)]
    let _ = layout;
    #[cfg(target_os = "linux")]
    if !layout.state.join(PENDING).exists()
        && let Ok(staged) = install::read_limited(&layout.package.host, PACKAGE_LIMIT)
        && !install::matches(&paths::system_host(), &staged).unwrap_or(false)
    {
        let staged = layout.package.host.to_string_lossy().replace('\'', "'\\''");
        println!("A newer Linux browser host is staged. To update the system host, run:");
        println!(
            "  sudo install -D -m 755 -- '{staged}' '{}'",
            paths::system_host().display()
        );
        println!("Then restart the browser to start the new host.");
    }
}

fn status(layout: &InstallLayout) -> Result<(), String> {
    println!(
        "Automatic updates: {}.",
        if is_enabled(layout) && schedule::is_registered() {
            "enabled"
        } else {
            "disabled"
        }
    );
    if let Some(installed) = read_release(layout, INSTALLED)? {
        println!("Last automatic installation: {}.", installed.label());
    } else if installed_build(layout)? != 0 {
        println!("Installed main build {}.", installed_build(layout)?);
    }
    if let Some(pending) = read_release(layout, PENDING)? {
        println!("Pending: {}.", pending.label());
    }
    if let Ok(result) = fs::read_to_string(layout.state.join(LAST_RESULT)) {
        println!("Last check: {}", result.trim());
    }
    print_host_status(layout);
    Ok(())
}

fn run_command(layout: &InstallLayout, command: &str) -> Result<(), String> {
    match command {
        "status" => status(layout),
        "check" => {
            let release = remote_release()?;
            if current(layout, &release)? {
                println!(
                    "Already up to date (installed main build {}).",
                    installed_build(layout)?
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
            if !layout.package.cli.is_file() {
                return Err(format!(
                    "install Hrafn at {} first",
                    layout.package.cli.display()
                ));
            }
            let transaction = layout.lock()?;
            schedule::enable(layout)?;
            if let Err(error) = transaction.save_state(ENABLED, b"enabled\n") {
                let _ = schedule::disable();
                return Err(error);
            }
            println!(
                "Automatic updates enabled. Hrafn checks every 15 minutes while you are signed in."
            );
            Ok(())
        }
        "disable" => {
            let transaction = layout.lock()?;
            if is_enabled(layout) {
                transaction.clear_state(ENABLED)?;
                schedule::disable().map_err(|e| {
                    format!("updates disabled, but could not remove the schedule: {e}")
                })?;
            }
            println!("Automatic updates disabled.");
            Ok(())
        }
        "now" | "_scheduled" => {
            let transaction = layout.lock()?;
            if command == "_scheduled" && !is_enabled(layout) {
                return Ok(());
            }
            let result = update(&transaction, remote_release, |release| {
                download(&release.package_url(), release.package().size)
            });
            let message = match &result {
                Ok(message) => message.clone(),
                Err(error) => format!("Update failed: {error}"),
            };
            transaction.save_state(LAST_RESULT, message.as_bytes())?;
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
        installed_layout()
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
