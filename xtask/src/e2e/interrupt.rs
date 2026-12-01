use signal_hook::{
    SigId,
    consts::{SIGINT, SIGTERM},
    flag, low_level,
};
use std::io::{self, Read};
use std::panic::{self, AssertUnwindSafe};
use std::process::{Command, Output, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Interrupt {
    signal: Arc<AtomicUsize>,
    handlers: Vec<SigId>,
}

struct Cancelled;

impl Interrupt {
    pub(super) fn run(work: impl FnOnce(&Self) -> i32) -> i32 {
        let mut interrupt = Self::default();
        for signal in [SIGINT, SIGTERM] {
            match flag::register_usize(signal, Arc::clone(&interrupt.signal), signal as usize) {
                Ok(handler) => interrupt.handlers.push(handler),
                Err(error) => {
                    eprintln!("could not handle browser test interruptions: {error}");
                    return 2;
                }
            }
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
        let signal = interrupt.signal.load(Ordering::Relaxed);
        if signal != 0 {
            eprintln!("browser run interrupted by signal {signal}");
            128 + signal as i32
        } else {
            code
        }
    }

    pub(super) fn checkpoint(&self) {
        if self.signal.load(Ordering::Relaxed) != 0 {
            panic::resume_unwind(Box::new(Cancelled));
        }
    }

    pub(super) fn output(&self, command: &mut Command) -> io::Result<Output> {
        self.checkpoint();
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let result = std::thread::scope(|scope| {
            let stdout = scope.spawn(move || read_output(stdout));
            let stderr = scope.spawn(move || read_output(stderr));
            let status = loop {
                if self.signal.load(Ordering::Relaxed) != 0 {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => std::thread::sleep(Duration::from_millis(1)),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                }
            };
            Ok(Output {
                status,
                stdout: stdout.join().expect("read subprocess stdout")?,
                stderr: stderr.join().expect("read subprocess stderr")?,
            })
        });
        // Unwind after the output readers have finished and the child is reaped.
        self.checkpoint();
        result
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            low_level::unregister(handler);
        }
    }
}

fn read_output(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}
