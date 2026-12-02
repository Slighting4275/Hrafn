//! Shared by the `hrafn` CLI and the `hrafn-host` native messaging host.

pub mod host;
pub mod paths;
pub mod transport;
#[cfg(windows)]
mod windows;
