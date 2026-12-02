//! Shared by the `hrafn` CLI and the `hrafn-host` native messaging host.

pub mod host;
pub mod paths;
pub mod transport;
#[cfg(any(target_os = "linux", windows))]
pub mod update;
#[cfg(windows)]
mod windows;
