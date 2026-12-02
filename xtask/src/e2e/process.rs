use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;

pub(super) struct BrowserProcess {
    child: Child,
    #[cfg(windows)]
    job: windows::Job,
}

impl BrowserProcess {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Ok(Self { child: command.process_group(0).spawn()? })
        }
        #[cfg(windows)]
        {
            let (child, job) = windows::Job::spawn(command)?;
            Ok(Self { child, job })
        }
    }

    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn exited(&mut self) -> io::Result<bool> {
        #[cfg(windows)]
        return self.child.try_wait().map(|status| status.is_some());
        #[cfg(unix)]
        {
            // Keep the leader unreaped until the group has been signalled.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let status = unsafe {
                libc::waitid(libc::P_PID, self.id(), &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
            };
            if status == -1 {
                let error = io::Error::last_os_error();
                return if error.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(error) };
            }
            Ok(unsafe { info.si_pid() } != 0)
        }
    }

    pub(super) fn stop(mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            let pid = self.id() as libc::pid_t;
            if unsafe { libc::killpg(pid, libc::SIGKILL) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
        }
        #[cfg(windows)]
        self.job.stop()?;

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let leader_exited = self.child.try_wait()?.is_some();
            #[cfg(windows)]
            let stopped = leader_exited && self.job.is_empty()?;
            #[cfg(unix)]
            let stopped = leader_exited;
            if stopped {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "browser did not exit"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn stopped_browser_job_has_no_active_processes() {
        let mut command = Command::new("cmd.exe");
        command.args(["/D", "/C", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null());
        let mut browser = BrowserProcess::spawn(&mut command).unwrap();
        assert!(!browser.exited().unwrap());
        browser.stop().unwrap();
    }
}
