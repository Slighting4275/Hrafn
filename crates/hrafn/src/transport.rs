//! The local connection between the CLI and the host: a Unix socket on Linux, a
//! named pipe on Windows. Both carry the same newline-delimited JSON.

use std::io;
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
pub use std::os::unix::net::UnixStream as Stream;

#[cfg(windows)]
pub use std::fs::File as Stream;

/// Connect to a host's endpoint.
#[cfg(unix)]
pub fn connect(endpoint: &Path) -> io::Result<Stream> {
    Stream::connect(endpoint)
}

/// Connect to a host's endpoint, and refuse a pipe served by another user.
#[cfg(windows)]
pub fn connect(endpoint: &Path) -> io::Result<Stream> {
    crate::windows::connect_pipe(endpoint)
}

/// Bound how long a read may wait (Unix only: pipe reads have no timeout, and the
/// host always answers within its own command timeout).
pub fn set_read_timeout(stream: &Stream, timeout: Duration) {
    #[cfg(unix)]
    let _ = stream.set_read_timeout(Some(timeout));
    #[cfg(windows)]
    let _ = (stream, timeout);
}

/// The host side: accepts CLI connections.
pub struct Listener {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixListener,
    #[cfg(unix)]
    inode: Option<u64>,
    #[cfg(windows)]
    inner: crate::windows::PipeServer,
}

impl Listener {
    /// Listen on `endpoint`. The newest host wins: a stale socket from a crashed
    /// host, or one from an older connection, is replaced.
    #[cfg(unix)]
    pub fn bind(endpoint: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if let Some(dir) = endpoint.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::remove_file(endpoint);
        let inner = std::os::unix::net::UnixListener::bind(endpoint)?;
        let _ = std::fs::set_permissions(endpoint, std::fs::Permissions::from_mode(0o600));
        let inode = std::fs::metadata(endpoint).map(|m| m.ino()).ok();
        Ok(Self { inner, inode })
    }

    #[cfg(windows)]
    pub fn bind(endpoint: &Path) -> io::Result<Self> {
        Ok(Self { inner: crate::windows::PipeServer::bind(endpoint)? })
    }

    /// Wait for the next CLI connection.
    pub fn accept(&mut self) -> io::Result<Stream> {
        #[cfg(unix)]
        return self.inner.accept().map(|(s, _)| s);
        #[cfg(windows)]
        return self.inner.accept();
    }

    /// A handle that removes the endpoint when the host is done with it.
    pub fn cleanup(&self, endpoint: &Path) -> Cleanup {
        #[cfg(unix)]
        return Cleanup { endpoint: endpoint.to_path_buf(), inode: self.inode };
        #[cfg(windows)]
        {
            let _ = endpoint;
            Cleanup {}
        }
    }
}

/// Removes a host's endpoint. Can be moved to another thread.
pub struct Cleanup {
    #[cfg(unix)]
    endpoint: std::path::PathBuf,
    #[cfg(unix)]
    inode: Option<u64>,
}

impl Cleanup {
    /// Remove the socket, but only if it is still ours (a newer host may own it).
    /// A Windows pipe disappears by itself when the host exits.
    pub fn remove(&self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if std::fs::metadata(&self.endpoint).map(|m| m.ino()).ok() == self.inode {
                let _ = std::fs::remove_file(&self.endpoint);
            }
        }
    }
}
