use super::{BrowserSession, Interrupt, Kind};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

impl<'a> BrowserSession<'a> {
    pub(in crate::e2e) fn start_firefox(
        base: &Path,
        program: &str,
        page: &'static str,
        interrupt: &'a Interrupt,
    ) -> Result<Self, String> {
        Self::start(
            base,
            Kind::Firefox,
            interrupt,
            move |server| {
                let header = tiny_http::Header::from_bytes("Content-Type", "text/html").unwrap();
                for request in server.incoming_requests() {
                    let _ = request.respond(
                        tiny_http::Response::from_string(page).with_header(header.clone()),
                    );
                }
            },
            |session| session.launch_firefox(program),
        )
    }

    fn launch_firefox(&mut self, program: &str) -> Result<(), String> {
        let (home, profile) = (self.path().join("home"), self.path().join("profile"));
        let host = crate::host_binary();

        // The host registration, for both LibreWolf's and Firefox's folders.
        for dir in [
            ".librewolf/native-messaging-hosts",
            ".mozilla/native-messaging-hosts",
        ] {
            fs::create_dir_all(home.join(dir))
                .map_err(|e| format!("create test host directory: {e}"))?;
            fs::write(
                home.join(dir)
                    .join(format!("{}.json", hrafn_proto::HOST_NAME)),
                crate::host_manifest_for(hrafn_proto::browsers::Family::Firefox, &host),
            )
            .map_err(|e| format!("register test host: {e}"))?;
        }
        // Prefs for a quiet throwaway browser whose debugger server (local only) accepts
        // our connection without a prompt.
        fs::create_dir_all(&profile).map_err(|e| format!("create test profile: {e}"))?;
        fs::write(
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
        .map_err(|e| format!("write test Firefox preferences: {e}"))?;
        // LibreWolf turns remote debugging off at every start, over user.js; its own
        // overrides file (in this test's config folder, not yours) turns it back on.
        // Older LibreWolf reads ~/.librewolf, newer reads $XDG_CONFIG_HOME/librewolf/librewolf.
        let overrides = "pref(\"devtools.debugger.remote-enabled\", true);\npref(\"devtools.chrome.enabled\", true);\npref(\"devtools.debugger.prompt-connection\", false);\n";
        let config_home = home.join(".config");
        for dir in [
            home.join(".librewolf"),
            config_home.join("librewolf/librewolf"),
        ] {
            fs::create_dir_all(&dir).map_err(|e| format!("create test LibreWolf config: {e}"))?;
            fs::write(dir.join("librewolf.overrides.cfg"), overrides)
                .map_err(|e| format!("write test LibreWolf overrides: {e}"))?;
        }
        let debug_port = free_port().map_err(|e| format!("allocate debugger port: {e}"))?;

        eprintln!(
            "browser: {program} (headless, throwaway profile in {})",
            self.path().display()
        );
        let log = File::create(self.log_path()).map_err(|e| format!("create browser log: {e}"))?;
        let mut command = Command::new(program);
        command
            .args([
                "--headless",
                "--no-remote",
                "--start-debugger-server",
                &debug_port.to_string(),
                "--profile",
            ])
            .arg(&profile)
            .arg("about:blank")
            .env("HOME", &home)
            // Keep the browser out of your own config folders too.
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("MOZ_HEADLESS", "1")
            .stdin(Stdio::null())
            .stdout(
                log.try_clone()
                    .map_err(|e| format!("open browser log for stdout: {e}"))?,
            )
            .stderr(log);

        self.spawn(&mut command)
            .map_err(|e| format!("could not start {program}: {e}"))?;
        // Firefox grants a temporary add-on every permission it requests.
        if let Err(e) = install_temporary_addon(debug_port, &crate::dist_firefox(), self) {
            self.keep_profile();
            return Err(format!(
                "FAIL could not load the add-on: {e} (see {})",
                self.log_path().display(),
            ));
        }
        Ok(())
    }
}

fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// One message of Firefox's remote debugging protocol: `<length>:<json>`.
fn rdp_read(stream: &mut TcpStream, interrupt: &Interrupt) -> std::io::Result<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut reader = InterruptReader {
        stream,
        interrupt,
        deadline,
    };
    let mut len = String::new();
    let mut byte = [0u8];
    loop {
        reader.read_exact(&mut byte)?;
        if byte[0] == b':' {
            break;
        }
        len.push(byte[0] as char);
    }
    let len: usize = len
        .trim()
        .parse()
        .map_err(|_| std::io::Error::other(format!("bad frame length {len:?}")))?;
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
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) && Instant::now() < self.deadline => {}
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
fn rdp_request(
    stream: &mut TcpStream,
    message: serde_json::Value,
    interrupt: &Interrupt,
) -> Result<serde_json::Value, String> {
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
fn rdp_connect(port: u16, session: &mut BrowserSession<'_>) -> Result<TcpStream, String> {
    let start = Instant::now();
    let mut stream = loop {
        session.interrupt.checkpoint();
        if session.browser_exited()? {
            return Err("browser exited before its debugger server was ready".into());
        }
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) if start.elapsed() < Duration::from_secs(60) => {
                std::thread::sleep(Duration::from_millis(250))
            }
            Err(e) => return Err(format!("debugger server: {e}")),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(|e| e.to_string())?;
    rdp_read(&mut stream, session.interrupt).map_err(|e| format!("greeting: {e}"))?;
    Ok(stream)
}

/// about:debugging's "Load Temporary Add-on", over the debugger server.
fn install_temporary_addon(
    port: u16,
    dir: &Path,
    session: &mut BrowserSession<'_>,
) -> Result<(), String> {
    let mut stream = rdp_connect(port, session)?;
    let interrupt = session.interrupt;
    let root = rdp_request(
        &mut stream,
        serde_json::json!({"to": "root", "type": "getRoot"}),
        interrupt,
    )?;
    let addons = root["addonsActor"]
        .as_str()
        .ok_or("the browser offers no add-on installer")?
        .to_owned();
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
