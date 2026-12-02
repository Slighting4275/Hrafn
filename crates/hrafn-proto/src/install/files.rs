use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub struct Change {
    target: PathBuf,
    replacement: Option<(Vec<u8>, bool)>,
}

impl Change {
    pub fn new(target: PathBuf, bytes: Vec<u8>, executable: bool) -> Self {
        Self {
            target,
            replacement: Some((bytes, executable)),
        }
    }

    pub(super) fn remove(target: PathBuf) -> Self {
        Self {
            target,
            replacement: None,
        }
    }

    fn apply(&self) -> io::Result<()> {
        match &self.replacement {
            Some((bytes, executable)) => write_replacement(&self.target, bytes, *executable, None),
            None => remove_if_present(&self.target),
        }
    }

    fn is_current(&self, previous: &Previous) -> bool {
        match (&self.replacement, previous) {
            (Some((bytes, executable)), Previous::File(old_bytes, mode)) => {
                bytes == old_bytes && executable_ready(mode, *executable)
            }
            (None, Previous::Missing) => true,
            _ => false,
        }
    }
}

enum Previous {
    Missing,
    File(Vec<u8>, fs::Permissions),
    #[cfg(unix)]
    Link(PathBuf),
}

/// Check every destination and remember the changed files before swapping any.
/// On an ordinary write failure restore the files already changed. The saved
/// release still allows recovery after a process or machine interruption.
pub(super) fn install(changes: Vec<Change>, manual: bool) -> Result<(), String> {
    let mut writes = Vec::new();
    for change in changes {
        let previous = snapshot(&change.target, manual)
            .map_err(|e| format!("check {}: {e}", change.target.display()))?;
        if change.is_current(&previous) {
            continue;
        }
        writes.push((change, previous));
    }
    for (index, (change, _)) in writes.iter().enumerate() {
        if let Err(error) = change.apply() {
            let mut failure = format!("change {}: {error}", change.target.display());
            for (changed, previous) in writes[..=index].iter().rev() {
                if let Err(error) = restore(changed, previous) {
                    failure.push_str(&format!("; rollback {}: {error}", changed.target.display()));
                }
            }
            return Err(failure);
        }
    }
    Ok(())
}

fn snapshot(path: &Path, _manual: bool) -> io::Result<Previous> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Previous::File(fs::read(path)?, meta.permissions())),
        #[cfg(unix)]
        Ok(meta) if _manual && meta.is_symlink() => Ok(Previous::Link(fs::read_link(path)?)),
        Ok(_) => Err(io::Error::other("destination is not a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Previous::Missing),
        Err(e) => Err(e),
    }
}

fn executable_ready(mode: &fs::Permissions, executable: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        !executable || mode.mode() & 0o100 != 0
    }
    #[cfg(windows)]
    {
        let _ = (mode, executable);
        true
    }
}

fn restore(change: &Change, previous: &Previous) -> io::Result<()> {
    let target = &change.target;
    match previous {
        Previous::Missing => {
            if let Some((bytes, _)) = &change.replacement
                && matches(target, bytes).unwrap_or(false)
            {
                remove_if_present(target)?;
            }
            Ok(())
        }
        Previous::File(bytes, permissions) => {
            if matches(target, bytes).unwrap_or(false)
                && fs::metadata(target)?.permissions() == *permissions
            {
                return Ok(());
            }
            write_replacement(target, bytes, false, Some(permissions))
        }
        #[cfg(unix)]
        Previous::Link(path) => {
            if fs::read_link(target).is_ok_and(|current| current == *path) {
                return Ok(());
            }
            let staged = with_suffix(target, ".hrafn-part");
            remove_if_present(&staged)?;
            std::os::unix::fs::symlink(path, &staged)?;
            swap(&staged, target)
        }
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
        if matches(target, bytes)?
            && executable_ready(&fs::metadata(target)?.permissions(), executable)
        {
            return Ok(());
        }
        write_replacement(target, bytes, executable, None)
    };
    apply().map_err(|e| format!("replace {}: {e}", target.display()))
}

fn write_replacement(
    target: &Path,
    bytes: &[u8],
    executable: bool,
    permissions: Option<&fs::Permissions>,
) -> io::Result<()> {
    let directory = target
        .parent()
        .ok_or_else(|| io::Error::other("missing installation directory"))?;
    fs::create_dir_all(directory)?;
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
    if let Some(mode) = permissions {
        file.set_permissions(mode.clone())?;
    }
    file.sync_all()?;
    drop(file);
    swap(&staged, target)?;
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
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
