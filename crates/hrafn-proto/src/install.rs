//! The package paths and replacement rules shared by setup and automatic updates.

mod files;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

pub use files::{Change, matches, read_limited, remove_if_present, replace};

pub const ARCHIVE_ROOT: &str = "hrafn";
pub const CHROMIUM: &str = "extension";
pub const FIREFOX: &str = "extension-firefox";
pub const XPI: &str = "hrafn.xpi";
pub const PACKAGE_LIMIT: u64 = 32 * 1024 * 1024;
pub const INSTALLED: &str = "installed.json";
pub const PENDING: &str = "pending.json";
pub const ARCHIVE: &str = "pending.zip";
pub const LAST_RESULT: &str = "last-result";

#[derive(Clone, Copy)]
pub enum Platform {
    Linux,
    Windows,
}

impl Platform {
    pub fn programs(self) -> [&'static str; 2] {
        match self {
            Self::Linux => ["hrafn", "hrafn-host"],
            Self::Windows => ["hrafn.exe", "hrafn-host.exe"],
        }
    }

    pub fn archive(self) -> &'static str {
        match self {
            Self::Linux => "hrafn-linux-x64.zip",
            Self::Windows => "hrafn-windows.zip",
        }
    }
}

pub struct PackagePaths {
    pub cli: PathBuf,
    pub host: PathBuf,
    pub chromium: PathBuf,
    pub firefox: PathBuf,
    pub xpi: PathBuf,
}

impl PackagePaths {
    /// The layout inside a release ZIP and a Windows installation directory.
    pub fn unpacked(root: &Path, platform: Platform) -> Self {
        let [cli, host] = platform.programs();
        Self {
            cli: root.join(cli),
            host: root.join(host),
            chromium: root.join(CHROMIUM),
            firefox: root.join(FIREFOX),
            xpi: root.join(XPI),
        }
    }
}

pub struct InstallLayout {
    pub state: PathBuf,
    pub package: PackagePaths,
    platform: Platform,
}

impl InstallLayout {
    pub fn linux(home: &Path) -> Self {
        let state = home.join(".local/state/hrafn");
        // The extension folder must be visible to sandboxed browser pickers.
        let downloads = home.join("Downloads");
        Self {
            package: PackagePaths {
                cli: home.join(".local/bin/hrafn"),
                host: state.join("system-host/hrafn-host"),
                chromium: downloads.join("Hrafn-Extension"),
                firefox: downloads.join("Hrafn-Extension-Firefox"),
                xpi: downloads.join("Hrafn-Extension-Firefox.xpi"),
            },
            state,
            platform: Platform::Linux,
        }
    }

    pub fn windows(dir: &Path) -> Self {
        Self {
            state: dir.join("updates"),
            package: PackagePaths::unpacked(dir, Platform::Windows),
            platform: Platform::Windows,
        }
    }

    pub fn lock(&self) -> Result<InstallTransaction<'_>, String> {
        let acquire = || -> std::io::Result<File> {
            fs::create_dir_all(&self.state)?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.state.join("lock"))?;
            file.try_lock()?;
            Ok(file)
        };
        let lock = acquire().map_err(|e| format!("lock Hrafn installation: {e}"))?;
        Ok(InstallTransaction {
            layout: self,
            _lock: lock,
        })
    }
}

pub struct InstallTransaction<'a> {
    layout: &'a InstallLayout,
    _lock: File,
}

impl InstallTransaction<'_> {
    pub fn layout(&self) -> &InstallLayout {
        self.layout
    }

    pub fn save_state(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        replace(&self.layout.state.join(name), bytes, false)
    }

    pub fn clear_state(&self, name: &str) -> Result<(), String> {
        remove_if_present(&self.layout.state.join(name)).map_err(|e| format!("remove {name}: {e}"))
    }

    pub fn stage_update(&self, manifest: &[u8], archive: &[u8]) -> Result<(), String> {
        self.save_state(ARCHIVE, archive)?;
        self.save_state(PENDING, manifest)
    }

    pub fn clear_pending(&self) -> Result<(), String> {
        self.clear_state(PENDING)?;
        self.clear_state(ARCHIVE)
    }

    pub fn install_update(&self, changes: Vec<Change>, manifest: &[u8]) -> Result<(), String> {
        files::install(changes, false)?;
        self.save_state(INSTALLED, manifest)?;
        self.clear_pending()
    }

    /// All source files are checked before replacement. Manual installation
    /// preserves scheduling and supersedes any previously staged update.
    pub fn install_manual(&self, source: &PackagePaths) -> Result<(), String> {
        let dest = &self.layout.package;
        let mut changes = Vec::new();
        if matches!(self.layout.platform, Platform::Windows) {
            changes.push(copy(&source.host, &dest.host, true)?);
        }
        changes.push(copy(&source.xpi, &dest.xpi, false)?);
        collect_extension(&source.chromium, &dest.chromium, &mut changes)?;
        collect_extension(&source.firefox, &dest.firefox, &mut changes)?;
        changes.push(copy(&source.cli, &dest.cli, true)?);
        files::install(changes, true)?;

        self.clear_pending()?;
        self.clear_state(INSTALLED)?;
        self.clear_state(LAST_RESULT)?;
        if matches!(self.layout.platform, Platform::Linux) {
            remove_if_present(&dest.host).map_err(|e| format!("reset staged system host: {e}"))?;
        }
        Ok(())
    }
}

fn copy(source: &Path, target: &Path, executable: bool) -> Result<Change, String> {
    let bytes = read_limited(source, PACKAGE_LIMIT)
        .map_err(|e| format!("read packaged file {}: {e}", source.display()))?;
    Ok(Change::new(target.to_path_buf(), bytes, executable))
}

fn collect_extension(
    source: &Path,
    target: &Path,
    changes: &mut Vec<Change>,
) -> Result<(), String> {
    let entries = fs::read_dir(source).map_err(|e| format!("open {}: {e}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("list {}: {e}", source.display()))?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|e| format!("read type {}: {e}", from.display()))?;
        if kind.is_dir() {
            collect_extension(&from, &to, changes)?;
        } else if kind.is_file() {
            changes.push(copy(&from, &to, false)?);
        } else {
            return Err(format!(
                "packaged extension asset is not a regular file: {}",
                from.display()
            ));
        }
    }
    Ok(())
}
