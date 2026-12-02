//! End-to-end test of the Firefox build: a throwaway headless LibreWolf or Firefox
//! (temporary add-ons need no signature, so any Firefox works) with its
//! own HOME and profile, the add-on loaded the way people load it (about:debugging,
//! "Load Temporary Add-on", through the debugger server), and the real host and CLI.
//! Your own browser and profile are untouched.
//!
//! `cargo xtask e2e-firefox` (set FIREFOX_BIN to pick the browser program).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use super::{interrupt::Interrupt, session::{BrowserSession, WorkDir}};
use std::time::{Duration, Instant};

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

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// One message of Firefox's remote debugging protocol: `<length>:<json>`.
fn rdp_read(stream: &mut TcpStream, interrupt: &Interrupt) -> std::io::Result<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut reader = InterruptReader { stream, interrupt, deadline };
    let mut len = String::new();
    let mut byte = [0u8];
    loop {
        reader.read_exact(&mut byte)?;
        if byte[0] == b':' {
            break;
        }
        len.push(byte[0] as char);
    }
    let len: usize = len.trim().parse().map_err(|_| std::io::Error::other(format!("bad frame length {len:?}")))?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(std::io::Error::other)
}

struct InterruptReader<'a> {
    stream: &'a mut TcpStream,
    interrupt: &'a Interrupt,
    deadline: Instant,
}

impl Read for InterruptReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        loop {
            self.interrupt.checkpoint();
            match self.stream.read(bytes) {
                Err(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)
                    && Instant::now() < self.deadline => {}
                result => return result,
            }
        }
    }
}

fn rdp_send(stream: &mut impl Write, message: &serde_json::Value) -> std::io::Result<()> {
    let body = message.to_string();
    stream.write_all(format!("{}:{body}", body.len()).as_bytes())
}

/// Ask `from` and wait for its answer (skipping unrelated notifications).
fn rdp_request(stream: &mut TcpStream, message: serde_json::Value, interrupt: &Interrupt) -> Result<serde_json::Value, String> {
    let to = message["to"].clone();
    rdp_send(stream, &message).map_err(|e| e.to_string())?;
    loop {
        let reply = rdp_read(stream, interrupt).map_err(|e| e.to_string())?;
        if reply["from"] == to {
            if let Some(error) = reply.get("error") {
                return Err(format!("{error}: {}", reply["message"]));
            }
            return Ok(reply);
        }
    }
}

/// A connection to the browser's debugger server, past its greeting.
fn rdp_connect(port: u16, interrupt: &Interrupt) -> Result<TcpStream, String> {
    let start = Instant::now();
    let mut stream = loop {
        interrupt.checkpoint();
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) if start.elapsed() < Duration::from_secs(60) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => return Err(format!("debugger server: {e}")),
        }
    };
    stream.set_read_timeout(Some(Duration::from_millis(100))).map_err(|e| e.to_string())?;
    rdp_read(&mut stream, interrupt).map_err(|e| format!("greeting: {e}"))?;
    Ok(stream)
}

/// about:debugging's "Load Temporary Add-on", over the debugger server.
fn install_temporary_addon(port: u16, dir: &Path, interrupt: &Interrupt) -> Result<(), String> {
    let mut stream = rdp_connect(port, interrupt)?;
    let root = rdp_request(&mut stream, serde_json::json!({"to": "root", "type": "getRoot"}), interrupt)?;
    let addons = root["addonsActor"].as_str().ok_or("the browser offers no add-on installer")?.to_owned();
    let reply = rdp_request(
        &mut stream,
        serde_json::json!({"to": addons, "type": "installTemporaryAddon", "addonPath": dir}),
        interrupt,
    )?;
    match reply["addon"]["id"].as_str() {
        Some(id) if id == hrafn_proto::browsers::FIREFOX_EXTENSION_ID => Ok(()),
        _ => Err(format!("unexpected reply {reply}")),
    }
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
    let root = crate::root();
    let temp = WorkDir::create(&root.join("target/e2e-firefox")).expect("create Firefox test directory");
    let work = temp.path().to_path_buf();
    let (home, profile) = (work.join("home"), work.join("profile"));
    let socket = work.join("hrafn.sock");
    let host = crate::host_binary();

    // The host registration, for both LibreWolf's and Firefox's folders.
    for dir in [".librewolf/native-messaging-hosts", ".mozilla/native-messaging-hosts"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
        std::fs::write(
            home.join(dir).join(format!("{}.json", hrafn_proto::HOST_NAME)),
            crate::host_manifest_for(hrafn_proto::browsers::Family::Firefox, &host),
        )
        .unwrap();
    }
    // Prefs for a quiet throwaway browser whose debugger server (local only) accepts
    // our connection without a prompt.
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("user.js"),
        [
            r#"user_pref("devtools.debugger.remote-enabled", true);"#,
            r#"user_pref("devtools.chrome.enabled", true);"#,
            r#"user_pref("devtools.debugger.prompt-connection", false);"#,
            r#"user_pref("browser.shell.checkDefaultBrowser", false);"#,
            r#"user_pref("datareporting.policy.dataSubmissionEnabled", false);"#,
            r#"user_pref("browser.aboutwelcome.enabled", false);"#,
        ]
        .join("\n"),
    )
    .unwrap();
    // LibreWolf turns remote debugging off at every start, over user.js; its own
    // overrides file (in this test's config folder, not yours) turns it back on.
    // Older LibreWolf reads ~/.librewolf, newer reads $XDG_CONFIG_HOME/librewolf/librewolf.
    let overrides = "pref(\"devtools.debugger.remote-enabled\", true);\npref(\"devtools.chrome.enabled\", true);\npref(\"devtools.debugger.prompt-connection\", false);\n";
    let config_home = home.join(".config");
    for dir in [home.join(".librewolf"), config_home.join("librewolf/librewolf")] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("librewolf.overrides.cfg"), overrides).unwrap();
    }
    let debug_port = free_port();

    // The test page.
    let server = tiny_http::Server::http("127.0.0.1:0").expect("test server");
    let site = format!("http://{}/", server.server_addr().to_ip().unwrap());
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let header = tiny_http::Header::from_bytes("Content-Type", "text/html").unwrap();
            let _ = request.respond(tiny_http::Response::from_string(PAGE).with_header(header));
        }
    });

    eprintln!("browser: {program} (headless, throwaway profile in {})", work.display());
    let log = std::fs::File::create(work.join("browser.log")).unwrap();
    let mut command = Command::new(&program);
    command.args(["--headless", "--no-remote", "--start-debugger-server", &debug_port.to_string(), "--profile"])
        .arg(&profile)
        .arg("about:blank")
        .env("HOME", &home)
        // Keep the browser out of your own config folders too.
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("MOZ_HEADLESS", "1")
        .env("HRAFN_SOCKET", &socket)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut browser = match BrowserSession::spawn_in(temp, &mut command) {
        Ok(browser) => browser,
        Err(e) => {
            eprintln!("could not start {program}: {e}");
            return 1;
        }
    };
    // Load the add-on exactly as people do on about:debugging ("Load Temporary
    // Add-on"): Firefox grants a temporary add-on everything it asks for.
    if let Err(e) = install_temporary_addon(debug_port, &crate::dist_firefox(), interrupt) {
        browser.keep_profile();
        eprintln!("FAIL could not load the add-on: {e} (see {})", work.join("browser.log").display());
        return 1;
    }
    let start = Instant::now();
    while !socket.exists() {
        interrupt.checkpoint();
        if start.elapsed() > Duration::from_secs(60) {
            browser.keep_profile();
            eprintln!("FAIL the add-on never started the host (see {})", work.join("browser.log").display());
            return 1;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let failures = std::cell::RefCell::new(Vec::<String>::new());
    let check = |name: &str, args: &[&str], ok: &dyn Fn(&str) -> bool| {
        let out = interrupt.output(Command::new(crate::cli_binary()).args(args).env("HRAFN_SOCKET", &socket)).unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if ok(&text) {
            eprintln!("PASS {name}");
        } else {
            eprintln!("FAIL {name}: {}", text.trim());
            failures.borrow_mut().push(name.to_string());
        }
    };
    let shot = work.join("shot.png");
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
        eprintln!("\n{} failed: {} (files kept in {})", failures.len(), failures.join(", "), work.display());
        1
    }
}

