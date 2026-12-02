//! End-to-end test of the Firefox build: a throwaway headless LibreWolf or Firefox
//! (temporary add-ons need no signature, so any Firefox works) with its
//! own HOME and profile, the add-on loaded the way people load it (about:debugging,
//! "Load Temporary Add-on", through the debugger server), and the real host and CLI.
//! Your own browser and profile are untouched.
//!
//! `cargo xtask e2e-firefox` (set FIREFOX_BIN to pick the browser program).

use super::{interrupt::Interrupt, session::BrowserSession};

const PAGE: &str = r#"<!doctype html><title>Raven test</title>
<h1>Hrafn fixture</h1>
<input id="q" placeholder="query"><button id="go" onclick="document.getElementById('out').textContent='clicked:'+document.getElementById('q').value">Go</button>
<p id="out">waiting</p>"#;

fn find_browser() -> Option<String> {
    if let Ok(b) = std::env::var("FIREFOX_BIN") {
        return Some(b);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["librewolf", "firefox", "firefox-esr", "firefox-developer-edition", "firefox-nightly"]
        .into_iter()
        .find(|name| std::env::split_paths(&path).any(|d| d.join(name).is_file()))
        .map(String::from)
}

pub fn run() -> i32 {
    crate::build();
    Interrupt::run(run_fixture)
}

fn run_fixture(interrupt: &Interrupt) -> i32 {
    let Some(program) = find_browser() else {
        eprintln!("no browser for the Firefox test: install LibreWolf or Firefox, or set FIREFOX_BIN");
        return 1;
    };
    let base = crate::root().join("target/e2e-firefox");
    let mut browser = match BrowserSession::start_firefox(&base, &program, PAGE, interrupt) {
        Ok(browser) => browser,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let site = format!("{}/", browser.site());

    let failures = std::cell::RefCell::new(Vec::<String>::new());
    let check = |name: &str, args: &[&str], ok: &dyn Fn(&str) -> bool| {
        let out = browser.output(args).expect("run hrafn");
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if ok(&text) {
            eprintln!("PASS {name}");
        } else {
            eprintln!("FAIL {name}: {}", text.trim());
            failures.borrow_mut().push(name.to_string());
        }
    };
    let shot = browser.path().join("shot.png");
    let shot_arg = shot.to_string_lossy().into_owned();
    check("status reports Firefox", &["status"], &|o| o.contains("Firefox/"));
    check("open", &["open", &site], &|o| o.contains("Raven test"));
    check("read page text", &["read"], &|o| o.contains("Hrafn fixture") && o.contains("waiting"));
    check("type by selector", &["type", "#q", "raven"], &|o| o.contains("typed 5 characters"));
    check("click by selector", &["click", "#go"], &|o| o.starts_with("clicked #go"));
    check("wait-for text", &["wait-for", "--text", "clicked:raven"], &|o| o.contains("is there"));
    check("eval", &["eval", "document.getElementById('out').textContent"], &|o| o.trim() == "clicked:raven");
    check("eval awaits promises", &["eval", "Promise.resolve(6*7)"], &|o| o.trim() == "42");
    check("html", &["html", "#out"], &|o| o.contains(r#"<p id="out">clicked:raven</p>"#));
    check("screenshot", &["screenshot", &shot_arg], &|_| {
        std::fs::read(&shot).is_ok_and(|b| b.starts_with(b"\x89PNG"))
    });
    check("tabs", &["tabs"], &|o| o.lines().any(|l| l.starts_with('*') && l.contains("Raven test")));
    check("navigate", &["navigate", &format!("{site}?again")], &|o| o.contains("again"));
    check("debugger-only commands explain themselves", &["console"], &|o| o.contains("needs the debugger") && o.contains("Available here"));
    check("accessibility tree is refused clearly", &["read", "--tree-only"], &|o| o.contains("Firefox gives extensions none"));
    check("detach", &["detach"], &|o| o.contains("nothing to detach"));
    check("tab close", &["tab", "close"], &|o| o.contains("closed tab"));

    // Stop the browser before touching its profile.
    if let Err(error) = browser.stop() {
        eprintln!("{error}");
        return 1;
    }
    let failures = failures.into_inner();
    if failures.is_empty() {
        eprintln!("\nall Firefox checks passed");
        0
    } else {
        browser.keep_profile();
        eprintln!("\n{} failed: {} (files kept in {})", failures.len(), failures.join(", "), browser.path().display());
        1
    }
}
