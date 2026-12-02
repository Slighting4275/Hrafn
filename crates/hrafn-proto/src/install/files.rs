use super::PACKAGE_LIMIT;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub struct Change {
    target: PathBuf,
    bytes: Vec<u8>,
    executable: bool,
}

impl Change {
    pub fn new(target: PathBuf, bytes: Vec<u8>, executable: bool) -> Self {
        Self {
            target,
            bytes,
            executable,
        }
    }
}

/// Check every destination and remember the changed files before swapping any.
/// On an ordinary write failure restore the files already changed. The saved
/// release still allows recovery after a process or machine interruption.
pub(super) fn install(changes: Vec<Change>) -> Result<(), String> {
    let mut writes = Vec::new();
    let mut remaining = PACKAGE_LIMIT;
    for change in changes {
        let previous = snapshot(&change.target, remaining)
            .map_err(|e| format!("check {}: {e}", change.target.display()))?;
        if previous.as_deref() == Some(change.bytes.as_slice()) {
            continue;
        }
        remaining -= previous.as_ref().map_or(0, |bytes| bytes.len() as u64);
        writes.push((change, previous));
    }
    for (index, (change, _)) in writes.iter().enumerate() {
        if let Err(error) = replace(&change.target, &change.bytes, change.executable) {
            let mut failure = error;
            for (changed, previous) in writes[..=index].iter().rev() {
                if let Err(error) = restore(changed, previous.as_deref()) {
                    failure.push_str(&format!("; rollback: {error}"));
                }
            }
            return Err(failure);
        }
    }
    Ok(())
}

fn snapshot(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => read_limited(path, limit).map(Some),
        Ok(_) => Err(io::Error::other("destination is not a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn restore(change: &Change, previous: Option<&[u8]>) -> Result<(), String> {
    if let Some(bytes) = previous {
        replace(&change.target, bytes, change.executable)
    } else if matches(&change.target, &change.bytes).unwrap_or(false) {
        remove_if_present(&change.target)
            .map_err(|e| format!("remove {}: {e}", change.target.display()))
    } else {
        Ok(())
    }
}

pub fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("file exceeds size limit"));
    }
    Ok(bytes)
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn matches(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(io::Error::other("destination is not a regular file")),
        Ok(meta) if meta.len() == bytes.len() as u64 => {
            Ok(read_limited(path, bytes.len() as u64)? == bytes)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.file_name().expect("fixed update filename"));
    name.push(suffix);
    path.with_file_name(name)
}

pub fn replace(target: &Path, bytes: &[u8], executable: bool) -> Result<(), String> {
    let apply = || -> io::Result<()> {
        if matches(target, bytes)? {
            return Ok(());
        }
        fs::create_dir_all(
            target
                .parent()
                .ok_or_else(|| io::Error::other("missing installation directory"))?,
        )?;
        let staged = with_suffix(target, ".hrafn-part");
        remove_if_present(&staged)?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if executable { 0o755 } else { 0o600 });
        }
        #[cfg(windows)]
        let _ = executable;
        let mut file = options.open(&staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        swap(&staged, target)?;
        #[cfg(unix)]
        File::open(target.parent().unwrap())?.sync_all()?;
        Ok(())
    };
    apply().map_err(|e| format!("replace {}: {e}", target.display()))
}

#[cfg(unix)]
fn swap(staged: &Path, target: &Path) -> io::Result<()> {
    fs::rename(staged, target)
}

#[cfg(windows)]
fn swap(staged: &Path, target: &Path) -> io::Result<()> {
    let previous = with_suffix(target, ".hrafn-prev");
    match fs::rename(staged, target) {
        Ok(()) => {
            let _ = remove_if_present(&previous);
            return Ok(());
        }
        Err(e)
            if !matches!(e.kind(), io::ErrorKind::PermissionDenied)
                && e.raw_os_error() != Some(32) =>
        {
            return Err(e);
        }
        Err(e) if !target.is_file() => return Err(e),
        Err(_) => {}
    }
    // Windows may let an in-use executable move aside even when it cannot be
    // overwritten. If an open handle blocks the rename, keep the verified ZIP
    // and retry when it is released.
    remove_if_present(&previous)?;
    fs::rename(target, &previous)?;
    if let Err(error) = fs::rename(staged, target) {
        fs::rename(&previous, target).map_err(|restore| {
            io::Error::other(format!("{error}; restore previous file: {restore}"))
        })?;
        return Err(error);
    }
    let _ = remove_if_present(&previous);
    Ok(())
}
