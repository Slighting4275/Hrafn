//! The local connection between the CLI and the host: a Unix socket on Linux, a
//! named pipe on Windows. Both carry the same newline-delimited JSON.

use std::io;
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
pub use std::os::unix::net::UnixStream as Stream;

#[cfg(windows)]
pub use std::fs::File as Stream;

#[cfg(unix)]
pub type Client = Stream;

#[cfg(windows)]
pub use crate::windows::PipeClient as Client;

/// Connect to a host's endpoint.
pub fn connect(endpoint: &Path) -> io::Result<Client> {
    connect_first(&[endpoint], Duration::from_secs(2))
}

/// Try every endpoint before waiting on a busy pipe.
pub fn connect_first(endpoints: &[impl AsRef<Path>], wait: Duration) -> io::Result<Client> {
    #[cfg(unix)]
    {
        let _ = wait;
        let mut error = io::Error::from(io::ErrorKind::NotFound);
        for endpoint in endpoints {
            match Client::connect(endpoint) {
                Ok(stream) => return Ok(stream),
                Err(next) => error = next,
            }
        }
        Err(error)
    }
    #[cfg(windows)]
    crate::windows::connect_pipes(endpoints, wait)
}

/// Bound the time spent writing a request and reading its response.
pub fn set_timeout(client: &mut Client, timeout: Duration) -> io::Result<()> {
    let timeout = timeout.max(Duration::from_millis(1));
    #[cfg(unix)]
    {
        client.set_read_timeout(Some(timeout))?;
        client.set_write_timeout(Some(timeout))
    }
    #[cfg(windows)]
    {
        client.set_timeout(timeout);
        Ok(())
    }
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
