//! Exercise replay through the CLI and its normal socket (a named pipe on Windows).

use hrafn_proto::{Request, Response};
use serde_json::{Value, json};
use std::collections::VecDeque;
use hrafn::transport::Listener;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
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
    let mut args = vec!["--tab", "5", "run", "-"];
    args.extend_from_slice(flags);
    run_cli(&args, plan, replies)
}

enum ScriptedReply {
    Send(Result<Value, &'static str>),
    Disconnect,
}

fn run_cli(
    args: &[&str],
    input: &str,
    replies: impl IntoIterator<Item = Result<Value, &'static str>>,
) -> (Output, Vec<Request>) {
    let (output, requests, _) =
        run_cli_counted(args, input, replies.into_iter().map(ScriptedReply::Send));
    (output, requests)
}

fn run_cli_counted(
    args: &[&str],
    input: &str,
    replies: impl IntoIterator<Item = ScriptedReply>,
) -> (Output, Vec<Request>, usize) {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "hrafn-replay-{}-{}",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    );
    let scratch = std::env::temp_dir().join(&name);
    std::fs::create_dir(&scratch).unwrap();
    let scratch = Scratch(scratch);
    let socket = if cfg!(windows) {
        PathBuf::from(format!(r"\\.\pipe\{name}"))
    } else {
        scratch.0.join("test.sock")
    };
    let mut listener = Listener::bind(&socket).unwrap();
    let pending: VecDeque<_> = replies.into_iter().collect();
    let state = Arc::new(Mutex::new((pending, Vec::<Request>::new(), 0)));

    // Like the real host, the peer serves successive requests on each connection.
    let host = state.clone();
    std::thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            host.lock().unwrap().2 += 1;
            #[cfg(unix)]
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|bytes| bytes > 0) {
                let request: Request = serde_json::from_str(&line).unwrap();
                let id = request.id;
                let mut state = host.lock().unwrap();
                state.1.push(request);
                let next = state.0.pop_front();
                drop(state);
                let reply = match next {
                    Some(ScriptedReply::Send(Ok(result))) => Response::ok(id, result),
                    Some(ScriptedReply::Send(Err(error))) => Response::err(id, error),
                    Some(ScriptedReply::Disconnect) => break,
                    None => Response::err(id, "unexpected command"),
                };
                let mut bytes = serde_json::to_vec(&reply).unwrap();
                bytes.push(b'\n');
                if reader.get_mut().write_all(&bytes).is_err() {
                    break;
                }
                line.clear();
            }
        }
    });

    let mut cli = Command::new(env!("CARGO_BIN_EXE_hrafn"))
        .args(args)
        .current_dir(&scratch.0)
        .env("HRAFN_SOCKET", &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    cli.stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let started = Instant::now();
    while cli.try_wait().unwrap().is_none() {
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = cli.kill();
            let _ = cli.wait();
            panic!("CLI did not exit");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = cli.wait_with_output().unwrap();
    let (pending, requests, connections) = std::mem::take(&mut *state.lock().unwrap());
    assert!(
        pending.is_empty(),
        "CLI ended before all scripted replies were used"
    );
    (output, requests, connections)
}

#[test]
fn replay_reuses_one_connection() {
    let (output, requests, connections) = run_cli_counted(
        &["run", "-", "--quiet"],
        "eval 1\neval 2\n",
        [ScriptedReply::Send(Ok(json!(1))), ScriptedReply::Send(Ok(json!(2)))],
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"2 passed, 0 failed\n");
    assert_eq!(requests.len(), 2);
    assert_eq!(connections, 1);
}

#[test]
fn replay_reconnects_for_the_next_step_without_repeating_the_lost_request() {
    let (output, requests, connections) = run_cli_counted(
        &["run", "-", "--quiet", "--keep-going"],
        "eval 1\neval 2\neval 3\n",
        [
            ScriptedReply::Send(Ok(json!(1))),
            ScriptedReply::Disconnect,
            ScriptedReply::Send(Ok(json!(3))),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"FAIL line 2\n2 passed, 1 failed\n");
    assert_eq!(
        requests.iter().map(|request| request.args["code"].as_str().unwrap()).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );
    assert_eq!(connections, 2);
}

#[test]
fn site_command_reuses_the_connection_that_resolved_the_tab() {
    let (output, requests, connections) = run_cli_counted(
        &["chatgpt", "read"],
        "",
        [
            ScriptedReply::Send(Ok(json!({"id": 9, "url": "https://chatgpt.com/"}))),
            ScriptedReply::Send(Ok(json!({"last": "Fixture answer"}))),
        ],
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"Fixture answer\n");
    assert_eq!(requests[0].cmd, "current_tab");
    assert_eq!(requests[1].tab, Some(9));
    assert_eq!(connections, 1);
}

#[test]
fn cli_and_replay_share_aliases() {
    let opened = json!({"id": 9, "title": "Opened"});
    let (interactive, direct_requests) = run_cli(
        &["--tab", "5", "tab", "new", "--background"],
        "",
        [Ok(opened.clone())],
    );
    assert!(interactive.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&interactive.stdout).unwrap(), opened);
    assert_eq!(direct_requests.len(), 1);
    assert_eq!(direct_requests[0].cmd, "open");
    assert_eq!(
        direct_requests[0].args,
        json!({"url": "about:blank", "background": true})
    );

    let (replayed, replay_requests) = run_plan(
        "tab new --background\ndblclick '#go'\n",
        &["--keep-going"],
        [
            Ok(opened),
            Err("still loading"),
            Ok(json!("clicked")),
            Ok(json!("stable")),
        ],
    );
    assert_eq!(replayed.status.code(), Some(1));
    assert_eq!(replay_requests[0], direct_requests[0]);
    assert_eq!(
        replay_requests[1..]
            .iter()
            .map(|r| (r.cmd.as_str(), r.tab))
            .collect::<Vec<_>>(),
        [("wait_stable", Some(9)), ("click", Some(9)), ("wait_stable", Some(9))],
    );
    assert_eq!(
        replay_requests[2].args,
        json!({"target": "#go", "at": null, "count": 2, "button": "left"})
    );
    let stdout = String::from_utf8(replayed.stdout).unwrap();
    assert!(stdout.contains("action completed, but the page did not settle: still loading"));
    assert!(stdout.ends_with("1 passed, 1 failed\n"));
}

#[test]
fn preserves_plan_command_rules() {
    let (output, requests) = run_plan(
        "screenshot image.png\nreplay nested.plan\nwait invalid\nwait 0\nrecord stop missing/flow.plan\nnet body 20 --out missing/body.txt\n",
        &["--keep-going"],
        [
            Ok(json!({"steps": [{"type": "keys", "combo": "Enter"}]})),
            Ok(json!({"body": "test"})),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        requests.iter().map(|r| r.cmd.as_str()).collect::<Vec<_>>(),
        ["record", "net"]
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "FAIL line 1: screenshot image.png  (`screenshot` can't be used inside a plan)",
            "FAIL line 2: replay nested.plan  (unknown command `replay` (see `hrafn help`))",
            "FAIL line 3: wait invalid  (usage: wait <ms>)",
            "ok   line 4: wait 0  (waited 0 ms)",
            "ok   line 5: record stop missing/flow.plan  (ok)",
            "ok   line 6: net body 20 --out missing/body.txt  (ok)",
            "3 passed, 3 failed",
        ]
    );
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
