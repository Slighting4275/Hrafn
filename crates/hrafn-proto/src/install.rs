//! State shared by Hrafn's manual installers and automatic updater.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub fn linux_update_dir(home: &Path) -> PathBuf {
    home.join(".local/state/hrafn")
}

pub fn lock_updates(state: &Path) -> io::Result<File> {
    fs::create_dir_all(state)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

/// Call while holding the lock. A manual install supersedes the updater's record.
pub fn record_manual_install(state: &Path) -> io::Result<()> {
    for name in [
        "installed.json",
        "pending.json",
        "pending.zip",
        "last-result",
        "system-host/hrafn-host",
    ] {
        match fs::remove_file(state.join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}
