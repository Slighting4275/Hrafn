//! Where the host's endpoint (socket or pipe), its log and the host program live.
//!
//! Linux: browsers are often sandboxed (firejail + AppArmor, Flatpak) and only see,
//! and only run programs from, a few places. The host program is therefore installed
//! in a system folder sandboxes allow running from (/usr/local/libexec/hrafn), while
//! its socket and log go in the browser's own config folder, which the sandbox can
//! write and the CLI (outside the sandbox) can reach.
//!
//! Windows: there is no such sandbox. The host lives in the user's own program
//! folder, and the CLI reaches it through a named pipe only this user may open.

use hrafn_proto::browsers::{self, BROWSERS, Browser};
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn env_socket() -> Option<PathBuf> {
    std::env::var_os("HRAFN_SOCKET").filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// Where the installed host program lives.
#[cfg(not(windows))]
pub fn system_host() -> PathBuf {
    // Root installs it, by design: sandboxes may run programs from here.
    PathBuf::from("/usr/local/libexec/hrafn/hrafn-host")
}

/// Where the installed host program lives.
#[cfg(windows)]
pub fn system_host() -> PathBuf {
    install_dir().join("hrafn-host.exe")
}

/// Windows: %LOCALAPPDATA%\Programs\hrafn, home of both programs and the manifests.
#[cfg(windows)]
pub fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join("hrafn")
}

/// The extension as people load it: the Chromium folder, the Firefox folder, and
/// the Firefox add-on file. Linux: in Downloads (Brave's folder picker only shows
/// XDG folders). Windows: beside the installed programs.
pub fn extension_packages() -> [PathBuf; 3] {
    #[cfg(windows)]
    let base = install_dir();
    #[cfg(not(windows))]
    let base = home().join("Downloads");
    #[cfg(windows)]
    let names = ["extension", "extension-firefox", "hrafn.xpi"];
    #[cfg(not(windows))]
    let names = ["Hrafn-Extension", "Hrafn-Extension-Firefox", "Hrafn-Extension-Firefox.xpi"];
    names.map(|n| base.join(n))
}

/// Which browser started us, from our parent processes' program paths.
fn parent_browser() -> Option<&'static Browser> {
    ancestors().iter().find_map(|exe| browsers::match_program(exe))
}

/// Program paths of our parent, grandparent and so on (Chrome on Windows starts the
/// host through cmd.exe, so the browser can be a few steps up).
#[cfg(target_os = "linux")]
fn ancestors() -> Vec<String> {
    let parent_of = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| {
            // Field 4 is the parent pid; field 2 (the name) can contain spaces, so skip past ')'.
            s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1).map(String::from))
        })
    };
    let mut out = Vec::new();
    let mut pid = "self".to_string();
    for _ in 0..3 {
        let Some(ppid) = parent_of(&pid).filter(|p| p != "0" && p != "1") else { break };
        if let Ok(exe) = std::fs::read_link(format!("/proc/{ppid}/exe")) {
            out.push(exe.to_string_lossy().into_owned());
        }
        pid = ppid;
    }
    out
}

#[cfg(windows)]
fn ancestors() -> Vec<String> {
    crate::windows::ancestor_programs(4)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn ancestors() -> Vec<String> {
    Vec::new()
}

/// A browser's endpoint: its socket path on Linux, its pipe name on Windows.
pub fn endpoint(browser: &Browser) -> PathBuf {
    #[cfg(windows)]
    {
        let user: String = std::env::var("USERNAME")
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
            .collect();
        PathBuf::from(format!(r"\\.\pipe\hrafn-{user}-{}", browser.id()))
    }
    #[cfg(not(windows))]
    {
        home().join(browser.linux_socket).join("hrafn.sock")
    }
}

/// The endpoint a host listens on.
pub fn host_socket() -> PathBuf {
    if let Some(s) = env_socket() {
        return s;
    }
    if let Some(b) = parent_browser() {
        return endpoint(b);
    }
    #[cfg(not(windows))]
    {
        // Unknown parent: use the first browser folder that exists (in a sandbox, only
        // the browser's own folder is visible).
        let home = home();
        if let Some(b) = BROWSERS.iter().find(|b| home.join(b.linux_socket).parent().is_some_and(Path::is_dir)) {
            return endpoint(b);
        }
    }
    endpoint(&BROWSERS[0])
}

/// Endpoints the CLI tries, in order.
pub fn client_sockets() -> Vec<PathBuf> {
    if let Some(s) = env_socket() {
        return vec![s];
    }
    BROWSERS.iter().map(endpoint).collect()
}

/// Connection log for an endpoint: start, stop, errors. Never page content.
pub fn log_for(sock: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // A pipe has no folder; logs go beside the installed programs.
        let name = sock.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "hrafn".into());
        install_dir().join("logs").join(format!("{name}.log"))
    }
    #[cfg(not(windows))]
    {
        sock.with_extension("log")
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn every_browser_has_its_own_socket_and_log() {
        let socks = client_sockets();
        if env_socket().is_none() {
            assert_eq!(socks.len(), BROWSERS.len());
            assert!(socks[0].ends_with(".config/BraveSoftware/hrafn/hrafn.sock"));
            assert!(socks[1].ends_with(".config/google-chrome/hrafn/hrafn.sock"));
        }
        assert_eq!(log_for(Path::new("/x/hrafn.sock")), PathBuf::from("/x/hrafn.log"));
    }
}
