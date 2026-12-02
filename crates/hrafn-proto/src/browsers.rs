//! The browsers Hrafn supports, and where each one keeps the files Hrafn needs.
//!
//! One table, read by the CLI (`doctor`, which socket to try), the native host
//! (which browser started it) and the installer (where to register the host).

/// Which extension a browser runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Chrome and its relatives: the full extension, driven by `chrome.debugger`.
    Chromium,
    /// Firefox and its relatives: no debugger API, so page scripts do the work.
    Firefox,
}

#[derive(Debug, Clone, Copy)]
pub struct Browser {
    /// Short name shown to people (`doctor`, logs).
    pub name: &'static str,
    pub family: Family,
    /// Lower-case pieces of the browser's program path that identify it. Checked
    /// in table order, so a more specific browser comes before a generic one.
    pub markers: &'static [&'static str],
    /// Linux: the browser's config folder, relative to $HOME. Hrafn registers
    /// itself only with browsers whose folder exists.
    pub linux_config: &'static str,
    /// Linux: where the browser reads native host manifests, relative to $HOME.
    pub linux_hosts: &'static str,
    /// Linux: the socket folder, relative to $HOME. It sits inside the browser's
    /// own config folder because a sandboxed browser can write there.
    pub linux_socket: &'static str,
    /// Windows: the registry keys (under HKEY_CURRENT_USER) whose
    /// `NativeMessagingHosts\com.hrafn.host` value points at the manifest.
    pub windows_keys: &'static [&'static str],
    /// Linux: program names to look for on PATH, first match wins.
    pub linux_programs: &'static [&'static str],
    /// Windows: program paths under Program Files, Program Files (x86) or
    /// %LOCALAPPDATA%.
    pub windows_programs: &'static [&'static str],
    /// The page where people load an extension by hand.
    pub extensions_page: &'static str,
}

impl Browser {
    /// Short lower-case id for pipe and log names.
    pub fn id(&self) -> String {
        self.name.to_ascii_lowercase()
    }
}

/// Every supported browser. Brave and Chrome come first, so the CLI keeps trying
/// their sockets first as it always did.
pub const BROWSERS: &[Browser] = &[
    Browser {
        name: "Brave",
        family: Family::Chromium,
        markers: &["brave"],
        linux_config: ".config/BraveSoftware/Brave-Browser",
        linux_hosts: ".config/BraveSoftware/Brave-Browser/NativeMessagingHosts",
        linux_socket: ".config/BraveSoftware/hrafn",
        windows_keys: &[r"Software\BraveSoftware\Brave-Browser"],
        linux_programs: &["brave", "brave-browser", "brave-browser-stable"],
        windows_programs: &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
        extensions_page: "brave://extensions",
    },
    Browser {
        name: "Chrome",
        family: Family::Chromium,
        // "chrome" is also part of other browsers' paths, so `match_program` checks
        // every other browser first.
        markers: &["chrome"],
        linux_config: ".config/google-chrome",
        linux_hosts: ".config/google-chrome/NativeMessagingHosts",
        linux_socket: ".config/google-chrome/hrafn",
        windows_keys: &[r"Software\Google\Chrome"],
        linux_programs: &["google-chrome-stable", "google-chrome"],
        windows_programs: &[r"Google\Chrome\Application\chrome.exe"],
        extensions_page: "chrome://extensions",
    },
    Browser {
        name: "Chromium",
        family: Family::Chromium,
        markers: &["chromium"],
        linux_config: ".config/chromium",
        linux_hosts: ".config/chromium/NativeMessagingHosts",
        linux_socket: ".config/chromium/hrafn",
        windows_keys: &[r"Software\Chromium"],
        linux_programs: &["chromium", "chromium-browser"],
        windows_programs: &[r"Chromium\Application\chrome.exe"],
        extensions_page: "chrome://extensions",
    },
    Browser {
        name: "Edge",
        family: Family::Chromium,
        markers: &["msedge", "microsoft-edge", "microsoft\\edge"],
        linux_config: ".config/microsoft-edge",
        linux_hosts: ".config/microsoft-edge/NativeMessagingHosts",
        linux_socket: ".config/microsoft-edge/hrafn",
        windows_keys: &[r"Software\Microsoft\Edge"],
        linux_programs: &["microsoft-edge-stable", "microsoft-edge"],
        windows_programs: &[r"Microsoft\Edge\Application\msedge.exe"],
        extensions_page: "edge://extensions",
    },
    Browser {
        name: "Vivaldi",
        family: Family::Chromium,
        markers: &["vivaldi"],
        linux_config: ".config/vivaldi",
        linux_hosts: ".config/vivaldi/NativeMessagingHosts",
        linux_socket: ".config/vivaldi/hrafn",
        // Vivaldi on Windows reads Chrome's key; the installer writes that one too.
        windows_keys: &[r"Software\Vivaldi"],
        linux_programs: &["vivaldi-stable", "vivaldi"],
        windows_programs: &[r"Vivaldi\Application\vivaldi.exe"],
        extensions_page: "vivaldi://extensions",
    },
    Browser {
        name: "Opera",
        family: Family::Chromium,
        markers: &["opera"],
        linux_config: ".config/opera",
        linux_hosts: ".config/opera/NativeMessagingHosts",
        linux_socket: ".config/opera/hrafn",
        // Opera on Windows reads Chrome's key; the installer writes that one too.
        windows_keys: &[r"Software\Opera Software"],
        linux_programs: &["opera"],
        windows_programs: &[r"Programs\Opera\opera.exe", r"Opera\opera.exe"],
        extensions_page: "opera://extensions",
    },
    Browser {
        name: "LibreWolf",
        family: Family::Firefox,
        markers: &["librewolf"],
        linux_config: ".librewolf",
        linux_hosts: ".librewolf/native-messaging-hosts",
        linux_socket: ".librewolf/hrafn",
        windows_keys: &[r"Software\LibreWolf"],
        linux_programs: &["librewolf"],
        windows_programs: &[r"LibreWolf\librewolf.exe"],
        extensions_page: "about:addons",
    },
    Browser {
        name: "Firefox",
        family: Family::Firefox,
        markers: &["firefox"],
        linux_config: ".mozilla",
        linux_hosts: ".mozilla/native-messaging-hosts",
        linux_socket: ".mozilla/hrafn",
        windows_keys: &[r"Software\Mozilla"],
        linux_programs: &["firefox", "firefox-esr"],
        windows_programs: &[r"Mozilla Firefox\firefox.exe"],
        extensions_page: "about:debugging#/runtime/this-firefox",
    },
];

/// The Firefox extension's ID (Firefox names extensions by ID, not by key).
pub const FIREFOX_EXTENSION_ID: &str = "hrafn@hrafn.extension";

/// Chrome's extension ID is the first 128 bits of SHA-256(public key),
/// with hexadecimal digits written as a-p.
#[cfg(feature = "chromium-id")]
pub fn chromium_extension_id(key: &str) -> Result<String, base64::DecodeError> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let der = base64::engine::general_purpose::STANDARD.decode(key)?;
    Ok(Sha256::digest(der)[..16]
        .iter()
        .flat_map(|b| [b >> 4, b & 15])
        .map(|n| (b'a' + n) as char)
        .collect())
}

/// The native host manifest a browser family reads: it names the host program
/// and the only extension allowed to start it.
pub fn host_manifest(family: Family, program: &str, chromium_extension_id: &str) -> serde_json::Value {
    let mut m = serde_json::json!({
        "name": crate::HOST_NAME,
        "description": "Hrafn native host",
        "path": program,
        "type": "stdio",
    });
    match family {
        Family::Chromium => m["allowed_origins"] = serde_json::json!([format!("chrome-extension://{chromium_extension_id}/")]),
        Family::Firefox => m["allowed_extensions"] = serde_json::json!([FIREFOX_EXTENSION_ID]),
    }
    m
}

/// The browser a program path belongs to, if any. Generic markers ("chrome")
/// lose to specific ones ("chromium", "msedge"), whatever the table order.
pub fn match_program(path: &str) -> Option<&'static Browser> {
    let path = path.to_ascii_lowercase();
    let hits = |b: &&Browser| b.markers.iter().any(|m| path.contains(m));
    BROWSERS.iter().filter(|b| b.name != "Chrome").find(hits).or_else(|| BROWSERS.iter().find(hits))
}

pub fn by_name(name: &str) -> Option<&'static Browser> {
    BROWSERS.iter().find(|b| b.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(path: &str) -> Option<&'static str> {
        match_program(path).map(|b| b.name)
    }

    #[test]
    fn recognizes_browser_programs() {
        assert_eq!(name("/opt/brave-bin/brave"), Some("Brave"));
        assert_eq!(name("/usr/lib/chromium/chromium"), Some("Chromium"));
        assert_eq!(name("/opt/google/chrome/chrome"), Some("Chrome"));
        assert_eq!(name("/opt/microsoft/msedge/msedge"), Some("Edge"));
        assert_eq!(name("/opt/vivaldi/vivaldi-bin"), Some("Vivaldi"));
        assert_eq!(name("/usr/lib/x86_64-linux-gnu/opera/opera"), Some("Opera"));
        assert_eq!(name("/usr/lib/firefox/firefox"), Some("Firefox"));
        assert_eq!(name("/usr/lib/librewolf/librewolf"), Some("LibreWolf"));
        assert_eq!(name(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), Some("Chrome"));
        assert_eq!(name(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"), Some("Edge"));
        assert_eq!(name(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"), Some("Brave"));
        assert_eq!(name(r"C:\Program Files\Mozilla Firefox\firefox.exe"), Some("Firefox"));
        assert_eq!(name("/usr/bin/bash"), None);
    }

    #[test]
    fn names_and_folders_are_unique() {
        for (i, a) in BROWSERS.iter().enumerate() {
            for b in &BROWSERS[i + 1..] {
                assert_ne!(a.name, b.name);
                assert_ne!(a.linux_socket, b.linux_socket);
                assert_ne!(a.linux_hosts, b.linux_hosts);
            }
            assert_eq!(by_name(&a.id()).map(|b| b.name), Some(a.name));
        }
    }
}
