//! Owns the process, profile, HTTP worker, and native host endpoint of one E2E run.

mod chromium;
#[cfg(unix)]
mod firefox;
mod site;

use super::interrupt::Interrupt;
use super::process::BrowserProcess;
use site::TestSite;
use std::fs::{self, DirBuilder};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Kind {
    Chromium,
    #[cfg(unix)]
    Firefox,
}

pub(super) struct BrowserSession<'a> {
    browser: Option<BrowserProcess>,
    site: TestSite,
    work: WorkDir,
    socket: PathBuf,
    cli: PathBuf,
    interrupt: &'a Interrupt,
    kind: Kind,
}

impl<'a> BrowserSession<'a> {
    fn start(
        base: &Path,
        kind: Kind,
        interrupt: &'a Interrupt,
        serve: impl FnOnce(&tiny_http::Server) + Send + 'static,
        launch: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<Self, String> {
        interrupt.checkpoint();
        let work =
            WorkDir::create(base).map_err(|e| format!("create browser test directory: {e}"))?;
        let socket = socket_path(&work.path);
        let cli = match kind {
            Kind::Chromium => work
                .path
                .join(format!("hrafn{}", std::env::consts::EXE_SUFFIX)),
            #[cfg(unix)]
            Kind::Firefox => crate::cli_binary(),
        };
        let mut session = Self {
            browser: None,
            site: TestSite::start(serve)?,
            work,
            socket,
            cli,
            interrupt,
            kind,
        };
        launch(&mut session)?;
        session.wait_for_host()?;
        Ok(session)
    }

    fn spawn(&mut self, command: &mut Command) -> io::Result<()> {
        self.browser = Some(BrowserProcess::spawn(
            command.env("HRAFN_SOCKET", &self.socket),
        )?);
        Ok(())
    }

    #[cfg(unix)]
    pub(super) fn keep_profile(&mut self) {
        self.work.keep = true;
    }

    pub(super) fn path(&self) -> &Path {
        &self.work.path
    }

    pub(super) fn site(&self) -> &str {
        self.site.url()
    }

    pub(super) fn output(&self, args: &[&str]) -> io::Result<Output> {
        self.interrupt.output(&mut self.cli_command(args))
    }

    pub(super) fn output_with_first_byte(
        &self,
        args: &[&str],
    ) -> io::Result<(Output, Option<Duration>)> {
        self.interrupt.output_with_first_byte(&mut self.cli_command(args))
    }

    fn cli_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.cli);
        command.args(args).env("HRAFN_SOCKET", &self.socket);
        command
    }

    // Also used by the disconnected CLI check, while the endpoint and CLI are
    // still available in the fixture's work directory.
    pub(super) fn stop(&mut self) -> io::Result<()> {
        if let Some(browser) = self.browser.take() {
            let pid = browser.id();
            if let Err(error) = browser.stop() {
                self.work.keep = true;
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "could not stop the test browser (pid {pid}): {error}. Profile kept at {}",
                        self.path().display(),
                    ),
                ));
            }
        }
        Ok(())
    }

    fn log_path(&self) -> PathBuf {
        self.path().join(match self.kind {
            Kind::Chromium => "brave.log",
            #[cfg(unix)]
            Kind::Firefox => "browser.log",
        })
    }

    fn browser_exited(&mut self) -> Result<bool, String> {
        self.browser
            .as_mut()
            .expect("browser launched")
            .exited()
            .map_err(|e| format!("check test browser: {e}"))
    }

    fn wait_for_host(&mut self) -> Result<(), String> {
        let (timeout, poll_interval) = match self.kind {
            Kind::Chromium => (Duration::from_secs(30), Duration::from_millis(100)),
            #[cfg(unix)]
            Kind::Firefox => (Duration::from_secs(60), Duration::from_millis(200)),
        };
        self.wait_for_host_with(timeout, poll_interval)
    }

    fn wait_for_host_with(
        &mut self,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Result<(), String> {
        let started = Instant::now();
        loop {
            self.interrupt.checkpoint();
            if endpoint_ready(&self.socket) {
                eprintln!("host connected after {:?}", started.elapsed());
                return Ok(());
            }
            let reason = if self.browser_exited()? {
                "browser exited"
            } else if started.elapsed() >= timeout {
                "timed out"
            } else {
                std::thread::sleep(poll_interval);
                continue;
            };
            #[cfg(unix)]
            if matches!(self.kind, Kind::Firefox) {
                self.keep_profile();
                return Err(format!(
                    "FAIL the add-on never started the host ({reason}; see {})",
                    self.log_path().display(),
                ));
            }
            let host_log = host_log(&self.socket);
            let browser_log = fs::read_to_string(self.log_path()).unwrap_or_default();
            let mut tail: Vec<_> = browser_log.lines().rev().take(30).collect();
            tail.reverse();
            return Err(format!(
                "the browser never started the host ({reason})\nhost log:\n{host_log}\nbrowser stderr (tail):\n{}",
                tail.join("\n")
            ));
        }
    }
}

#[cfg(unix)]
fn socket_path(work: &Path) -> PathBuf {
    work.join("hrafn.sock")
}

#[cfg(windows)]
fn socket_path(work: &Path) -> PathBuf {
    PathBuf::from(format!(
        r"\\.\pipe\{}",
        work.file_name().unwrap().to_string_lossy()
    ))
}

#[cfg(unix)]
fn host_log(socket: &Path) -> String {
    fs::read_to_string(socket.with_extension("log")).unwrap_or_default()
}

#[cfg(windows)]
fn host_log(socket: &Path) -> String {
    std::env::var_os("LOCALAPPDATA")
        .and_then(|app_data| {
            let log = format!("{}.log", socket.file_name()?.to_string_lossy());
            fs::read_to_string(
                PathBuf::from(app_data)
                    .join("Programs/hrafn/logs")
                    .join(log),
            )
            .ok()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
fn endpoint_ready(endpoint: &Path) -> bool {
    endpoint.exists()
}

#[cfg(windows)]
fn endpoint_ready(endpoint: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    let name: Vec<_> = endpoint.as_os_str().encode_wide().chain(Some(0)).collect();
    (unsafe { WaitNamedPipeW(name.as_ptr(), 1) }) != 0
}

impl Drop for BrowserSession<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("{error}");
        }
    }
}

struct WorkDir {
    path: PathBuf,
    keep: bool,
}

impl WorkDir {
    fn create(base: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        fs::create_dir_all(base)?;
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("hrafn-e2e-{}-{sequence}", std::process::id()));
            #[cfg(unix)]
            let result = DirBuilder::new().mode(0o700).create(&path);
            #[cfg(windows)]
            let result = DirBuilder::new().create(&path);
            match result {
                Ok(()) => return Ok(Self { path, keep: false }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::net::TcpStream;
    use std::process::Stdio;

    #[test]
    fn timeout_cleans_up_the_browser_and_its_private_registration() {
        let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
        let preserved = outer.path.join("other-registration.json");
        fs::write(&preserved, b"keep this registration").unwrap();
        let mut work = PathBuf::new();
        let mut pid = 0;

        let mut site = String::new();
        let interrupt = Interrupt::default();
        let result = BrowserSession::start(
            &outer.path,
            Kind::Chromium,
            &interrupt,
            site::serve_chromium,
            |session| {
                site = session.site().to_owned();
                work = session.path().into();
                let registration =
                    work.join("config/BraveSoftware/Brave-Browser/NativeMessagingHosts");
                fs::create_dir_all(&registration).unwrap();
                fs::write(
                    registration.join("com.hrafn.host.json"),
                    b"test registration",
                )
                .unwrap();
                session.spawn(Command::new("sleep").arg("60")).unwrap();
                pid = session.browser.as_ref().unwrap().id();
                session.wait_for_host_with(Duration::ZERO, Duration::ZERO)
            },
        );
        assert!(result.err().unwrap().contains("timed out"));
        assert_site_stopped(&site);
        assert!(!work.exists());
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
        assert_eq!(fs::read(&preserved).unwrap(), b"keep this registration");
    }

    #[test]
    fn browser_exit_before_readiness_stops_the_server_and_reports_diagnostics() {
        let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
        let interrupt = Interrupt::default();
        let mut work = PathBuf::new();
        let mut site = String::new();
        let mut pid = 0;
        let result = BrowserSession::start(
            &outer.path,
            Kind::Chromium,
            &interrupt,
            site::serve_chromium,
            |session| {
                work = session.path().to_owned();
                site = session.site().to_owned();
                fs::write(session.log_path(), "browser startup error").unwrap();
                session.spawn(&mut Command::new("true")).unwrap();
                pid = session.browser.as_ref().unwrap().id();
                Ok(())
            },
        );
        let error = result.err().unwrap();
        assert!(error.contains("browser exited"), "{error}");
        assert!(error.contains("browser startup error"), "{error}");
        assert_site_stopped(&site);
        assert!(!work.exists());
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
    }

    #[test]
    fn shutdown_failure_keeps_the_profile_and_stops_the_server() {
        let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
        let interrupt = Interrupt::default();
        let mut session = BrowserSession::start(
            &outer.path,
            Kind::Chromium,
            &interrupt,
            site::serve_chromium,
            |session| {
                fs::write(&session.socket, b"").unwrap();
                fs::write(session.log_path(), "keep this log").unwrap();
                // Keep the process group alive after the leader exits.
                session
                    .spawn(Command::new("sh").args(["-c", "sleep 60 &"]))
                    .unwrap();
                Ok(())
            },
        )
        .unwrap();
        let work = session.path().to_owned();
        let site = session.site().to_owned();
        let log = session.log_path();

        // Reap the leader externally so stopping the child reports a wait error.
        let pid = session.browser.as_ref().unwrap().id() as libc::pid_t;
        assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }, pid);
        let error = session.stop().unwrap_err().to_string();
        assert!(
            error.contains(&format!("Profile kept at {}", work.display())),
            "{error}"
        );
        drop(session);

        assert_site_stopped(&site);
        assert_eq!(fs::read_to_string(log).unwrap(), "keep this log");
    }

    #[test]
    fn cancellation_fixture() {
        let Some(base) = std::env::var_os("HRAFN_CANCEL_TEST_DIR").map(PathBuf::from) else {
            return;
        };
        let code = Interrupt::run(|interrupt| {
            let session = BrowserSession::start(
                &base,
                Kind::Chromium,
                interrupt,
                site::serve_chromium,
                |session| {
                    fs::write(
                        base.join("work-path"),
                        session.path().as_os_str().as_encoded_bytes(),
                    )
                    .unwrap();
                    fs::write(base.join("site"), session.site()).unwrap();
                    std::os::unix::fs::symlink("/bin/sh", &session.cli).unwrap();
                    session.spawn(
                        Command::new("sh")
                            .args([
                                "-c",
                                r#"sleep 60 & printf '%s' "$!" > "$1"; : > "$HRAFN_SOCKET"; wait"#,
                                "fixture-browser",
                            ])
                            .arg(base.join("browser-descendant")),
                    ).unwrap();
                    fs::write(
                        base.join("browser-pid"),
                        session.browser.as_ref().unwrap().id().to_string(),
                    )
                    .unwrap();
                    Ok(())
                },
            )
            .unwrap();

            let cli_pid = base.join("cli-pid");
            let _ = session.output(&[
                "-c",
                r#"test -e "$HRAFN_SOCKET" || exit 1; printf '%s' "$$" > "$1"; exec sleep 60"#,
                "fixture-cli",
                cli_pid.to_str().unwrap(),
            ]);
            0
        });
        std::process::exit(code);
    }

    #[test]
    fn sigint_and_sigterm_stop_the_owned_servers_and_processes_and_remove_the_profile() {
        for signal in [libc::SIGINT, libc::SIGTERM] {
            let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
            let outside = outer.path.join("unrelated-file");
            fs::write(&outside, b"keep this").unwrap();

            let mut runner = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "e2e::session::tests::cancellation_fixture"])
                .env("HRAFN_CANCEL_TEST_DIR", &outer.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();

            let start = Instant::now();
            let cli = loop {
                if let Some(pid) = fs::read_to_string(outer.path.join("cli-pid"))
                    .ok()
                    .and_then(|pid| pid.parse::<u32>().ok())
                {
                    break pid;
                }
                assert!(
                    runner.try_wait().unwrap().is_none(),
                    "fixture exited before opening its test session"
                );
                if start.elapsed() >= Duration::from_secs(5) {
                    unsafe { libc::kill(runner.id() as libc::pid_t, libc::SIGTERM) };
                    let _ = runner.wait();
                    panic!("test command never started");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let work = fs::read_to_string(outer.path.join("work-path")).unwrap();
            let site = fs::read_to_string(outer.path.join("site")).unwrap();
            assert!(TcpStream::connect(site.trim_start_matches("http://")).is_ok());
            let browser: u32 = fs::read_to_string(outer.path.join("browser-pid"))
                .unwrap()
                .parse()
                .unwrap();
            let descendant: u32 = fs::read_to_string(outer.path.join("browser-descendant"))
                .unwrap()
                .parse()
                .unwrap();

            assert_eq!(unsafe { libc::kill(runner.id() as libc::pid_t, signal) }, 0);
            let start = Instant::now();
            let status = loop {
                if let Some(status) = runner.try_wait().unwrap() {
                    break status;
                }
                if start.elapsed() >= Duration::from_secs(5) {
                    unsafe { libc::killpg(browser as libc::pid_t, libc::SIGKILL) };
                    unsafe { libc::kill(cli as libc::pid_t, libc::SIGKILL) };
                    let _ = runner.kill();
                    let _ = runner.wait();
                    panic!("interrupted browser runner did not exit");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(status.code(), Some(128 + signal));
            assert_site_stopped(&site);
            assert!(
                !Path::new(&work).exists(),
                "interrupted runner left its profile"
            );
            assert_eq!(fs::read(&outside).unwrap(), b"keep this");
            assert!(!live_process(browser), "browser survived the interrupt");
            assert!(
                !live_process(descendant),
                "browser subprocess survived the interrupt"
            );
            assert!(!live_process(cli), "CLI survived the interrupt");
        }
    }

    fn assert_site_stopped(site: &str) {
        let address = site.trim_start_matches("http://");
        let deadline = Instant::now() + Duration::from_secs(2);
        while TcpStream::connect(address).is_ok() {
            assert!(
                Instant::now() < deadline,
                "test server at {site} survived teardown"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn live_process(pid: u32) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")
                    .map(|(_, state)| !state.starts_with("Z "))
            })
            .unwrap_or(false)
    }
}
