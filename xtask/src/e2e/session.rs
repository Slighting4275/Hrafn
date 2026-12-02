//! Owns the browser, its profile, and the native-host registration of one E2E run.

use super::interrupt::Interrupt;
use super::process::BrowserProcess;
use std::fs::{self, DirBuilder, File};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) struct BrowserSession {
    browser: Option<BrowserProcess>,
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
        launch: impl FnOnce(&Self) -> Result<BrowserProcess, String>,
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

    #[cfg(unix)]
    pub(super) fn spawn_in(work: WorkDir, command: &mut Command) -> io::Result<Self> {
        let browser = BrowserProcess::spawn(command)?;
        Ok(Self { browser: Some(browser), work })
    }

    pub(super) fn keep_profile(&mut self) {
        self.work.keep = true;
    }

    pub(super) fn path(&self) -> &Path {
        &self.work.path
    }

    pub(super) fn socket(&self) -> PathBuf {
        #[cfg(unix)]
        return self.path().join("hrafn.sock");
        #[cfg(windows)]
        return PathBuf::from(format!(r"\\.\pipe\{}", self.path().file_name().unwrap().to_string_lossy()));
    }

    pub(super) fn cli(&self) -> PathBuf {
        self.path().join(format!("hrafn{}", std::env::consts::EXE_SUFFIX))
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        if let Some(browser) = self.browser.take() {
            let pid = browser.id();
            if let Err(error) = browser.stop() {
                self.keep_profile();
                return Err(io::Error::new(error.kind(), format!(
                    "could not stop the test browser (pid {pid}): {error}. Profile kept at {}",
                    self.path().display(),
                )));
            }
        }
        Ok(())
    }

    fn launch(&self, brave: &str, host: Option<&Path>) -> Result<BrowserProcess, String> {
        let profile = self.path().join("profile");
        fs::create_dir(&profile).map_err(|e| format!("create test profile: {e}"))?;

        let ext = self.path().join("ext");
        #[cfg(unix)]
        self.install_fixture(host, &profile, &ext)?;
        #[cfg(windows)]
        self.install_fixture(host, &ext)?;
        let fixture = self.path().join("extension-frame-fixture");
        super::extension_frame_fixture(&fixture);
        let extensions = format!("{},{}", ext.display(), fixture.display());
        let log = File::create(self.path().join("brave.log"))
            .map_err(|e| format!("create browser log: {e}"))?;

        let mut command = Command::new(brave);
        command.arg(format!("--user-data-dir={}", profile.display()))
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
            .env("HRAFN_SOCKET", self.socket())
            .stdout(Stdio::null())
            .stderr(log);
        #[cfg(unix)]
        command.env("CHROME_CONFIG_HOME", self.path().join("config"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        BrowserProcess::spawn(&mut command)
            .map_err(|e| format!("start Brave at {brave} (set BRAVE_BIN if needed): {e}"))
    }

    #[cfg(unix)]
    fn install_fixture(&self, host: Option<&Path>, profile: &Path, ext: &Path) -> Result<(), String> {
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
            .chain([profile.to_path_buf()]);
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

        crate::package_extension(ext);
        Ok(())
    }

    #[cfg(windows)]
    fn install_fixture(&self, package: Option<&Path>, ext: &Path) -> Result<(), String> {
        let package = package.expect("Windows test takes a Windows release package");
        let installed = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or("LOCALAPPDATA is not set")?
            .join("Programs/hrafn");
        for name in ["hrafn.exe", "hrafn-host.exe"] {
            let expected = fs::read(package.join(name)).map_err(|error| format!("read {name} from test package: {error}"))?;
            if !fs::read(installed.join(name)).is_ok_and(|contents| contents == expected) {
                return Err(format!("Install this build in the Windows test account with {} setup --install-only",
                    package.join("hrafn.exe").display()));
            }
        }
        fs::copy(package.join("hrafn.exe"), self.cli()).map_err(|error| error.to_string())?;
        crate::copy_extension(&package.join("extension"), ext).map_err(|error| error.to_string())?;
        Ok(())
    }

    fn wait_for_host(&mut self, timeout: Duration, interrupt: &Interrupt) -> Result<(), String> {
        let started = Instant::now();
        let socket = self.socket();
        let browser = self.browser.as_mut().expect("browser launched");
        while !endpoint_ready(&socket) {
            interrupt.checkpoint();
            let exited =
                browser.exited().map_err(|e| format!("check test browser: {e}"))?;
            if exited || started.elapsed() >= timeout {
                #[cfg(unix)]
                let host_log = fs::read_to_string(socket.with_extension("log")).unwrap_or_default();
                #[cfg(windows)]
                let host_log = std::env::var_os("LOCALAPPDATA").and_then(|app_data| {
                    let log = format!("{}.log", socket.file_name()?.to_string_lossy());
                    fs::read_to_string(PathBuf::from(app_data).join("Programs/hrafn/logs").join(log)).ok()
                }).unwrap_or_default();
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

impl Drop for BrowserSession {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("{error}");
        }
    }
}

pub(super) struct WorkDir {
    path: PathBuf,
    keep: bool,
}

impl WorkDir {
    #[cfg(unix)]
    pub(super) fn path(&self) -> &Path { &self.path }

    pub(super) fn create(base: &Path) -> io::Result<Self> {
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

    #[test]
    fn timeout_cleans_up_the_browser_and_its_private_registration() {
        let outer = WorkDir::create(&std::env::temp_dir()).unwrap();
        let preserved = outer.path.join("other-registration.json");
        fs::write(&preserved, b"keep this registration").unwrap();
        let mut work = PathBuf::new();
        let mut pid = 0;

        let result = BrowserSession::start_with(
            &outer.path,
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
                let child = BrowserProcess::spawn(Command::new("sleep").arg("60")).unwrap();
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
                    let browser = BrowserProcess::spawn(Command::new("sh")
                        .args([
                            "-c",
                            "sleep 60 & printf '%s' \"$!\" > \"$1\"; : > \"$2\"; wait",
                            "fixture-browser",
                        ])
                        .arg(base.join("browser-descendant"))
                        .arg(session.socket())).unwrap();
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
