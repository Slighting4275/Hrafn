//! Exercise replay through the CLI and its normal socket (a named pipe on Windows).

use hrafn_proto::{Request, Response};
use serde_json::{Value, json};
use std::collections::VecDeque;
use hrafn::transport::Listener;
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_plan(
    plan: &str,
    flags: &[&str],
    replies: impl IntoIterator<Item = Result<Value, &'static str>>,
) -> (Output, Vec<Request>) {
    let scratch = std::env::temp_dir().join(format!(
        "hrafn-replay-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap()
    ));
    std::fs::create_dir(&scratch).unwrap();
    let scratch = Scratch(scratch);
    let socket = if cfg!(windows) {
        PathBuf::from(format!(
            r"\\.\pipe\hrafn-replay-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap()
        ))
    } else {
        scratch.0.join("test.sock")
    };
    let mut listener = Listener::bind(&socket).unwrap();
    let pending: VecDeque<_> = replies.into_iter().collect();
    let state = Arc::new(Mutex::new((pending, Vec::<Request>::new())));

    // The fake host answers each CLI connection with the next scripted reply. It
    // blocks in accept once the CLI is done; the thread ends with the test process.
    let host = state.clone();
    std::thread::spawn(move || {
        while let Ok(mut stream) = listener.accept() {
            #[cfg(unix)]
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let request: Request = serde_json::from_str(&line).unwrap();
            let mut state = host.lock().unwrap();
            let reply = match state.0.pop_front().unwrap_or(Err("unexpected command")) {
                Ok(result) => Response::ok(request.id, result),
                Err(error) => Response::err(request.id, error),
            };
            state.1.push(request);
            drop(state);
            let mut bytes = serde_json::to_vec(&reply).unwrap();
            bytes.push(b'\n');
            let _ = stream.write_all(&bytes);
        }
    });

    let mut cli = Command::new(env!("CARGO_BIN_EXE_hrafn"))
        .args(["--tab", "5", "run", "-"])
        .args(flags)
        .env("HRAFN_SOCKET", &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    cli.stdin
        .take()
        .unwrap()
        .write_all(plan.as_bytes())
        .unwrap();
    let started = Instant::now();
    while cli.try_wait().unwrap().is_none() {
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = cli.kill();
            let _ = cli.wait();
            panic!("replay did not exit");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = cli.wait_with_output().unwrap();
    let (pending, requests) = std::mem::take(&mut *state.lock().unwrap());
    assert!(
        pending.is_empty(),
        "replay ended before all scripted replies were used"
    );
    (output, requests)
}

#[test]
fn follows_tabs() {
    let plan = "open about:blank\nclick #go\ntab close 7\ntab close\neval 'document.title'\n";
    let (output, requests) = run_plan(
        plan,
        &[],
        [
            Ok(json!({"id": 9, "title": "Opened"})),
            Ok(json!("stable")),
            Ok(json!("clicked")),
            Ok(json!("stable")),
            Ok(json!("closed other tab")),
            Ok(json!("closed active tab")),
            Ok(json!("title")),
        ],
    );
    assert!(output.status.success());
    assert_eq!(
        requests
            .iter()
            .map(|r| (r.cmd.as_str(), r.tab))
            .collect::<Vec<_>>(),
        [
            ("open", Some(5)),
            ("wait_stable", Some(9)),
            ("click", Some(9)),
            ("wait_stable", Some(9)),
            ("close", Some(9)),
            ("close", Some(9)),
            ("eval", None),
        ],
    );
    assert_eq!(
        requests[1].args,
        json!({"quiet_ms": 300, "timeout_ms": 8000})
    );
    assert_eq!(requests[4].args["id"], 7);
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .ends_with("5 passed, 0 failed\n")
    );
}

#[test]
fn failed_settle() {
    let plan = "click #go\neval 'document.title'\n";
    let (output, requests) = run_plan(plan, &[], [Ok(json!("clicked")), Err("still loading")]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        requests.iter().map(|r| r.cmd.as_str()).collect::<Vec<_>>(),
        ["click", "wait_stable"]
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("action completed, but the page did not settle: still loading"));
    assert!(stdout.ends_with("0 passed, 1 failed\n"));
}

#[test]
fn quiet_keep_going() {
    let plan = "# comment\nclick .secret-target\neval \"secret unmatched\neval 'document.title'\n";
    let (output, requests) = run_plan(
        plan,
        &["--quiet", "--keep-going"],
        [
            Ok(json!("sensitive action output")),
            Err("sensitive wait output"),
            Ok(json!("sensitive title")),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        requests.iter().map(|r| r.cmd.as_str()).collect::<Vec<_>>(),
        ["click", "wait_stable", "eval"]
    );
    assert_eq!(
        output.stdout,
        b"FAIL line 2\nFAIL line 3\n1 passed, 2 failed\n"
    );
    assert!(output.stderr.is_empty());
}
