#[cfg(unix)]
use signal_hook::{
    SigId,
    consts::{SIGINT, SIGTERM},
    flag, low_level,
};
use std::io::{self, Read};
use std::panic::{self, AssertUnwindSafe};
use std::process::{Child, Command, Output, Stdio};
#[cfg(unix)]
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Interrupt {
    #[cfg(unix)]
    signal: Arc<AtomicUsize>,
    #[cfg(unix)]
    handlers: Vec<SigId>,
    #[cfg(windows)]
    registered: bool,
}

struct Cancelled;

#[cfg(windows)]
static CONTROL_EVENT: AtomicUsize = AtomicUsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn on_control(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        CONTROL_EVENT.store(2, Ordering::Relaxed);
        return 1;
    }
    0
}

impl Interrupt {
    pub(super) fn run(work: impl FnOnce(&Self) -> i32) -> i32 {
        let mut interrupt = Self::default();
        #[cfg(unix)]
        for signal in [SIGINT, SIGTERM] {
            match flag::register_usize(signal, Arc::clone(&interrupt.signal), signal as usize) {
                Ok(handler) => interrupt.handlers.push(handler),
                Err(error) => {
                    eprintln!("could not handle browser test interruptions: {error}");
                    return 2;
                }
            }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
            CONTROL_EVENT.store(0, Ordering::Relaxed);
            if unsafe { SetConsoleCtrlHandler(Some(on_control), 1) } == 0 {
                eprintln!("could not handle browser test interruptions: {}", io::Error::last_os_error());
                return 2;
            }
            interrupt.registered = true;
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            interrupt.checkpoint();
            work(&interrupt)
        }));
        let code = match result {
            Ok(code) => code,
            Err(error) if error.is::<Cancelled>() => 1,
            Err(error) => panic::resume_unwind(error),
        };
        let signal = interrupt.signal();
        if signal != 0 {
            eprintln!("browser run interrupted by signal {signal}");
            128 + signal as i32
        } else {
            code
        }
    }

    pub(super) fn checkpoint(&self) {
        if self.signal() != 0 {
            panic::resume_unwind(Box::new(Cancelled));
        }
    }

    fn signal(&self) -> usize {
        #[cfg(unix)]
        return self.signal.load(Ordering::Relaxed);
        #[cfg(windows)]
        return CONTROL_EVENT.load(Ordering::Relaxed);
    }

    pub(super) fn output(&self, command: &mut Command) -> io::Result<Output> {
        self.output_with_first_byte(command)
            .map(|(output, _)| output)
    }

    pub(super) fn output_with_first_byte(
        &self,
        command: &mut Command,
    ) -> io::Result<(Output, Option<Duration>)> {
        self.checkpoint();
        let started = Instant::now();
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let result = std::thread::scope(|scope| {
            let stdout = scope.spawn(move || {
                let mut first_byte = None;
                let output = read_stdout(stdout, || first_byte = Some(started.elapsed()))?;
                Ok::<_, io::Error>((output, first_byte))
            });
            let stderr = scope.spawn(move || read_output(stderr));
            let status = loop {
                if self.signal() != 0 {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                match wait_for_child(&mut child) {
                    Ok(Some(status)) => break status,
                    Ok(None) => {}
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                }
            };
            let (stdout, first_byte) = stdout.join().expect("read subprocess stdout")?;
            Ok((
                Output {
                    status,
                    stdout,
                    stderr: stderr.join().expect("read subprocess stderr")?,
                },
                first_byte,
            ))
        });
        // Unwind after the output readers have finished and the child is reaped.
        self.checkpoint();
        result
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        #[cfg(unix)]
        for handler in self.handlers.drain(..) {
            low_level::unregister(handler);
        }
        #[cfg(windows)]
        if self.registered {
            unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_control), 0) };
        }
    }
}

fn read_stdout(mut pipe: impl Read, on_first_byte: impl FnOnce()) -> io::Result<Vec<u8>> {
    let mut first = [0];
    match pipe.read_exact(&mut first) {
        Ok(()) => on_first_byte(),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut output = first.to_vec();
    pipe.read_to_end(&mut output)?;
    Ok(output)
}

fn read_output(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(unix)]
fn wait_for_child(child: &mut Child) -> io::Result<Option<std::process::ExitStatus>> {
    let status = child.try_wait()?;
    if status.is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(status)
}

#[cfg(windows)]
fn wait_for_child(child: &mut Child) -> io::Result<Option<std::process::ExitStatus>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    match unsafe { WaitForSingleObject(child.as_raw_handle(), 50) } {
        WAIT_OBJECT_0 => child.wait().map(Some),
        WAIT_TIMEOUT => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}
