//! Exercise replay through the CLI and its normal Unix socket.

use hrafn_proto::{Request, Response};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixListener;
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
    let socket = scratch.0.join("test.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_hrafn"))
        .args(["--tab", "5", "run", "-"])
        .args(flags)
        .env("HRAFN_SOCKET", socket)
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
    let mut pending: VecDeque<_> = replies.into_iter().collect();
    let mut requests = Vec::new();
    let started = Instant::now();
    while cli.try_wait().unwrap().is_none() {
        if started.elapsed() >= Duration::from_secs(5) {
            let _ = cli.kill();
            let _ = cli.wait();
            panic!("replay did not exit");
        }
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("accept test CLI request: {e}"),
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        let reply = match pending.pop_front().unwrap_or(Err("unexpected command")) {
            Ok(result) => Response::ok(request.id, result),
            Err(error) => Response::err(request.id, error),
        };
        serde_json::to_writer(&mut stream, &reply).unwrap();
        stream.write_all(b"\n").unwrap();
        requests.push(request);
    }
    assert!(
        pending.is_empty(),
        "replay ended before all scripted replies were used"
    );
    (cli.wait_with_output().unwrap(), requests)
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
