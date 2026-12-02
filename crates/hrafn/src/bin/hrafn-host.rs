//! The native messaging host the browser starts (kept separate from the CLI so it
//! rarely changes: on Linux it is installed in a root-owned folder sandboxes may run from).

/// Who started us, from the arguments browsers pass native hosts: Chrome and its
/// relatives give the extension origin first (Windows adds `--parent-window=N`);
/// Firefox gives the manifest path, then the extension ID.
fn caller(args: &[String]) -> Option<String> {
    match args {
        [origin, ..] if origin.starts_with("chrome-extension://") => Some(origin.clone()),
        [manifest, id, ..] if manifest.ends_with(".json") && !id.is_empty() => Some(format!("firefox extension {id}")),
        _ => None,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(origin) = caller(&args) else {
        eprintln!("hrafn-host is started by the browser, not by hand. Use `hrafn` instead.");
        std::process::exit(2);
    };
    std::process::exit(hrafn::host::run(&origin));
}

#[cfg(test)]
mod tests {
    use super::caller;

    fn c(args: &[&str]) -> Option<String> {
        caller(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn knows_chromium_and_firefox_callers() {
        assert_eq!(c(&["chrome-extension://abc/"]).as_deref(), Some("chrome-extension://abc/"));
        assert_eq!(c(&["chrome-extension://abc/", "--parent-window=0"]).as_deref(), Some("chrome-extension://abc/"));
        assert_eq!(
            c(&["/etc/example/native-messaging-hosts/com.hrafn.host.json", "hrafn@hrafn.extension"]).as_deref(),
            Some("firefox extension hrafn@hrafn.extension")
        );
        assert_eq!(c(&[]), None);
        assert_eq!(c(&["--help"]), None);
    }
}
