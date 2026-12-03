use super::{BrowserSession, Interrupt, Kind, site};
use std::fs::{self, File};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Command, Stdio};

impl<'a> BrowserSession<'a> {
    pub(in crate::e2e) fn start_chromium(
        base: &Path,
        brave: &str,
        host: Option<&Path>,
        interrupt: &'a Interrupt,
    ) -> Result<Self, String> {
        Self::start(
            base,
            Kind::Chromium,
            interrupt,
            site::serve_chromium,
            |session| session.launch_chromium(brave, host),
        )
    }

    fn launch_chromium(&mut self, brave: &str, host: Option<&Path>) -> Result<(), String> {
        let profile = self.path().join("profile");
        fs::create_dir(&profile).map_err(|e| format!("create test profile: {e}"))?;

        let ext = self.path().join("ext");
        #[cfg(unix)]
        self.install_fixture(host, &profile, &ext)?;
        #[cfg(windows)]
        self.install_fixture(host, &ext)?;
        let fixture = self.path().join("extension-frame-fixture");
        super::super::extension_frame_fixture(&fixture);
        let extensions = format!("{},{}", ext.display(), fixture.display());
        let log = File::create(self.log_path()).map_err(|e| format!("create browser log: {e}"))?;

        let mut command = Command::new(brave);
        command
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
            .stdout(Stdio::null())
            .stderr(log);
        #[cfg(unix)]
        command
            .env("CHROME_CONFIG_HOME", self.path().join("config"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        self.spawn(&mut command)
            .map_err(|e| format!("start Brave at {brave} (set BRAVE_BIN if needed): {e}"))
    }

    #[cfg(unix)]
    fn install_fixture(
        &self,
        host: Option<&Path>,
        profile: &Path,
        ext: &Path,
    ) -> Result<(), String> {
        let package = host.filter(|path| path.is_dir());
        let cli = package.map(|dir| dir.join("hrafn")).unwrap_or_else(crate::cli_binary);
        crate::install_program(&cli, &self.cli);
        let local_host = self.path().join("hrafn-host");
        let host = match host {
            Some(path) if package.is_none() => path,
            _ => {
                let built_host = package.map(|dir| dir.join("hrafn-host")).unwrap_or_else(crate::host_binary);
                crate::install_program(&built_host, &local_host);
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

        if let Some(package) = package {
            crate::copy_extension(&package.join("extension"), ext)
                .map_err(|error| error.to_string())?;
        } else {
            crate::package_extension(ext);
        }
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
            let expected = fs::read(package.join(name))
                .map_err(|error| format!("read {name} from test package: {error}"))?;
            if !fs::read(installed.join(name)).is_ok_and(|contents| contents == expected) {
                return Err(format!(
                    "Install this build in the Windows test account with {} setup --install-only",
                    package.join("hrafn.exe").display()
                ));
            }
        }
        fs::copy(package.join("hrafn.exe"), &self.cli).map_err(|error| error.to_string())?;
        crate::copy_extension(&package.join("extension"), ext)
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}
