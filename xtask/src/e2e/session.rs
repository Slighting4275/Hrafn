//! Owns the browser, its profile, and the native-host registration of one E2E run.

use super::interrupt::Interrupt;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) struct BrowserSession {
    browser: Option<Child>,
    work: WorkDir,
}

impl BrowserSession {
    pub(super) fn start(
        base: &Path,
        brave: &str,
        host: Option<&Path>,
        timeout: Duration,
        interrupt: &Interrupt,
    ) -> Result<Self, String> {
        Self::start_with(base, timeout, interrupt, |session| {
            session.launch(brave, host)
        })
    }

    fn start_with(
        base: &Path,
        timeout: Duration,
        interrupt: &Interrupt,
        launch: impl FnOnce(&Self) -> Result<Child, String>,
    ) -> Result<Self, String> {
        interrupt.checkpoint();
        let mut session = Self {
            browser: None,
            work: WorkDir::create(base)
                .map_err(|e| format!("create browser test directory: {e}"))?,
        };
        session.browser = Some(launch(&session)?);
        session.wait_for_host(timeout, interrupt)?;
        Ok(session)
    }

    pub(super) fn path(&self) -> &Path {
        &self.work.0
    }

    pub(super) fn socket(&self) -> PathBuf {
        self.path().join("hrafn.sock")
    }

    pub(super) fn cli(&self) -> PathBuf {
        self.path().join("hrafn")
    }

    pub(super) fn stop(&mut self) {
        if let Some(mut browser) = self.browser.take() {
            // The leader stays unreaped while its process group is ours.
            // Chromium's subprocesses and the native host share this group.
            let killed = unsafe { libc::killpg(browser.id() as libc::pid_t, libc::SIGKILL) };
            if killed != 0 {
                // A security profile (AppArmor signal rules) can refuse the kill.
                // Waiting would then block forever, so leave the browser running.
                eprintln!(
                    "could not stop the test browser (pid {}): {}",
                    browser.id(),
                    std::io::Error::last_os_error()
                );
                return;
            }
            let _ = browser.wait();
        }
    }

    fn launch(&self, brave: &str, host: Option<&Path>) -> Result<Child, String> {
        let profile = self.path().join("profile");
        fs::create_dir(&profile).map_err(|e| format!("create test profile: {e}"))?;

        crate::install_program(&crate::cli_binary(), &self.cli());
        let local_host = self.path().join("hrafn-host");
        let host = match host {
            Some(host) => host,
            None => {
                crate::install_program(&crate::host_binary(), &local_host);
                &local_host
            }
        };

        // Brave looks up native hosts in its standard config directory
        // independently of --user-data-dir; Chromium 158 looks in the
        // --user-data-dir instead. Give the test its own config and register
        // the host in both, for Brave, Chromium and Chrome, so BRAVE_BIN can
        // name any of them.
        let config = self.path().join("config");
        let registrations = ["BraveSoftware/Brave-Browser", "chromium", "google-chrome"]
            .map(|dir| config.join(dir))
            .into_iter()
            .chain([profile.clone()]);
        for dir in registrations {
            let registration = dir.join("NativeMessagingHosts");
            fs::create_dir_all(&registration)
                .map_err(|e| format!("create test host directory: {e}"))?;
            fs::write(
                registration.join("com.hrafn.host.json"),
                crate::host_manifest(host),
            )
            .map_err(|e| format!("register test host: {e}"))?;
        }

        let ext = self.path().join("ext");
        crate::package_extension(&ext);
        let fixture = self.path().join("extension-frame-fixture");
        super::extension_frame_fixture(&fixture);
        let extensions = format!("{},{}", ext.display(), fixture.display());
        let log = File::create(self.path().join("brave.log"))
            .map_err(|e| format!("create browser log: {e}"))?;

        Command::new(brave)
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--load-extension={extensions}"))
            .arg(format!("--disable-extensions-except={extensions}"))
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-features=DisableLoadExtensionCommandLineSwitch",
                "--window-size=1280,900",
                "about:blank",
            ])
            .env("CHROME_CONFIG_HOME", &config)
            .env("HRAFN_SOCKET", self.socket())
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .map_err(|e| format!("start Brave at {brave} (set BRAVE_BIN if needed): {e}"))
    }

    fn wait_for_host(&self, timeout: Duration, interrupt: &Interrupt) -> Result<(), String> {
        let started = Instant::now();
        let socket = self.socket();
        let browser = self.browser.as_ref().expect("browser launched");
        while !socket.exists() {
            interrupt.checkpoint();
            let exited =
                exited_without_reaping(browser).map_err(|e| format!("check test browser: {e}"))?;
            if exited || started.elapsed() >= timeout {
                let host_log = fs::read_to_string(socket.with_extension("log")).unwrap_or_default();
                let browser_log =
                    fs::read_to_string(self.path().join("brave.log")).unwrap_or_default();
                let mut tail: Vec<_> = browser_log.lines().rev().take(30).collect();
                tail.reverse();
                return Err(format!(
                    "the browser never started the host ({})\nhost log:\n{host_log}\nbrowser stderr (tail):\n{}",
                    if exited {
                        "browser exited"
                    } else {
                        "timed out"
                    },
                    tail.join("\n")
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        interrupt.checkpoint();
        eprintln!("host connected after {:?}", started.elapsed());
        Ok(())
    }
}

fn exited_without_reaping(browser: &Child) -> io::Result<bool> {
    // waitid writes the status to this buffer. WNOWAIT reserves the group ID
    // until BrowserSession stops the group and reaps its leader.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            browser.id(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if status == -1 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(unsafe { info.si_pid() } != 0)
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        self.stop();
    }
}

struct WorkDir(PathBuf);

impl WorkDir {
    fn create(base: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        fs::create_dir_all(base)?;
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("hrafn-e2e-{}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_cleans_up_the_browser_and_its_private_registration() {
        let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
        let preserved = outer.0.join("other-registration.json");
        fs::write(&preserved, b"keep this registration").unwrap();
        let mut work = PathBuf::new();
        let mut pid = 0;

        let result = BrowserSession::start_with(
            &outer.0,
            Duration::ZERO,
            &Interrupt::default(),
            |session| {
                work = session.path().into();
                let registration =
                    work.join("config/BraveSoftware/Brave-Browser/NativeMessagingHosts");
                fs::create_dir_all(&registration).unwrap();
                fs::write(
                    registration.join("com.hrafn.host.json"),
                    b"test registration",
                )
                .unwrap();
                let child = Command::new("sleep")
                    .arg("60")
                    .process_group(0)
                    .spawn()
                    .unwrap();
                pid = child.id();
                Ok(child)
            },
        );
        assert!(result.err().unwrap().contains("timed out"));
        assert!(!work.exists());
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
        assert_eq!(fs::read(&preserved).unwrap(), b"keep this registration");
    }

    #[test]
    fn cancellation_fixture() {
        let Some(base) = std::env::var_os("HRAFN_CANCEL_TEST_DIR").map(PathBuf::from) else {
            return;
        };
        let code = Interrupt::run(|interrupt| {
            let session =
                BrowserSession::start_with(&base, Duration::from_secs(5), interrupt, |session| {
                    fs::write(
                        base.join("work-path"),
                        session.path().as_os_str().as_encoded_bytes(),
                    )
                    .unwrap();
                    let browser = Command::new("sh")
                        .args([
                            "-c",
                            "sleep 60 & printf '%s' \"$!\" > \"$1\"; : > \"$2\"; wait",
                            "fixture-browser",
                        ])
                        .arg(base.join("browser-descendant"))
                        .arg(session.socket())
                        .process_group(0)
                        .spawn()
                        .unwrap();
                    fs::write(base.join("browser-pid"), browser.id().to_string()).unwrap();
                    Ok(browser)
                })
                .unwrap();

            let _ = interrupt.output(
                Command::new("sh")
                    .args([
                        "-c",
                        "printf '%s' \"$$\" > \"$1\"; exec sleep 60",
                        "fixture-cli",
                    ])
                    .arg(base.join("cli-pid")),
            );
            drop(session);
            0
        });
        std::process::exit(code);
    }

    #[test]
    fn sigint_and_sigterm_stop_the_owned_browser_and_remove_its_profile() {
        for signal in [libc::SIGINT, libc::SIGTERM] {
            let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
            let outside = outer.0.join("unrelated-file");
            fs::write(&outside, b"keep this").unwrap();

            let mut runner = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "e2e::session::tests::cancellation_fixture"])
                .env("HRAFN_CANCEL_TEST_DIR", &outer.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();

            let start = Instant::now();
            let cli = loop {
                if let Some(pid) = fs::read_to_string(outer.0.join("cli-pid"))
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
            let work = fs::read_to_string(outer.0.join("work-path")).unwrap();
            let browser: u32 = fs::read_to_string(outer.0.join("browser-pid"))
                .unwrap()
                .parse()
                .unwrap();
            let descendant: u32 = fs::read_to_string(outer.0.join("browser-descendant"))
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
