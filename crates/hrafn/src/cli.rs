//! The `hrafn` command line client.

use crate::command::{self, BrowserCommand, Command, Context, Output, flag, opt};
use base64::Engine;
use hrafn::{paths, transport};
use hrafn_proto::browsers::{BROWSERS, Browser};
use hrafn_proto::command::Click;
use hrafn_proto::{HOST_NAME, Request, Response};
use serde::de::DeserializeOwned;
use serde_json::{Value, json, value::RawValue};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

const HELP: &str = "\
hrafn: drive your real browser (Brave, Chrome, Chromium, Edge, Vivaldi, Opera,
Firefox or LibreWolf) from the terminal

USAGE: hrafn [--tab ID] [--json] <command> [args]

Tabs and pages
  status                       Is the browser connected? (extension + browser version)
  tabs                         List open tabs (* = current target)
  open <url> [--background]    Open a new tab, wait for it to load, make it current
                               (--background: leave the visible tab and focus alone)
  navigate <url>               Load a URL in the current tab
  back | forward | reload
  tab new [url] [--background] | tab switch <id> | tab close [id]

Reading
  read [ref] [--tree-only|--text-only] [--max-chars N]
                               Accessibility tree with refs (e1, e2...) plus page text
  tree | text                  Just the tree / just the visible text
  find <words> [--role ROLE]   Elements whose name contains the words
  html <target>                Outer HTML of an element

Acting (target = a ref like e12, or a CSS selector)
  click <target> [--double|--triple|--right] | click --at X,Y
  dblclick <target> | rightclick <target> | hover <target> | focus <target>
  drag <from> <to> [--steps N]   (or --from-at X,Y / --to-at X,Y)
  type <target> <text> [--append]
  select <target> <value>
  upload <file-input> <file>... Attach files to an <input type=file> (files must
                               be in a folder the browser can see, e.g. ~/Downloads)
  keys <combo>                 e.g. Enter, Tab, Escape, Control+A, Shift+ArrowDown
  scroll <up|down|top|bottom>

Waiting and capture
  wait <ms>                    Pause
  wait-stable [--ms N] [--timeout N]
                               Wait until the page is loaded and the network is quiet
  wait-for <selector> | wait-for --text TEXT   [--gone] [--timeout MS]
  diff                         What changed on the page since the last diff
  screenshot [file.png] [--full]
  eval <javascript>            Run JS in the page and print the result

Recording and replay
  record start                 Record your clicks, typing, choices and Enter presses
  record stop [plan-file]      Stop and save (or print) the steps as a plan
  record status
  run <plan-file | -> [--keep-going] [--quiet]
                               Replay a plan: one command per line, # comments
                               --quiet prints only line numbers and the summary

Logs, network and cookies
  console [--limit N] [--clear]
  net log [--filter TEXT] [--limit N] | net body <id> [--out FILE] | net clear
  sse [--filter TEXT] [--limit N] | sse clear        Server-sent event messages
  headers [list] | headers add <name> <value> | headers remove <name> | headers clear
  override [list] | override add <url-pattern> [--status N] [--type MIME]
                                 [--body TEXT | --file PATH] | override clear
                               Answer matching requests with a fake response
                               (pattern: * = anything, e.g. '*/api/items*')
  cookies <domain> | cookies set '<json>' | cookies delete <url> <name>

Reading text from pixels (OCR, offline; models download once, ~12 MB)
  ocr [--target T] [--full]    Text visible on the page (or one element)
  ocr <image-file>             Text in an image file (no browser needed)
  ocr --boxes                  Each line with its centre as X,Y (for click --at)
  ocr --find TEXT              Where TEXT is on screen (X,Y)
  ocr --click TEXT             Click the visible TEXT (canvas, images, anything)

Sites (use your own signed-in session in the browser)
  chatgpt status | send <prompt> [--stream] [--timeout S] | read [--all]
  chatgpt conversations | switch <id> | new | stop | model [name]
                               Prompt `-` reads it from stdin
  linkedin job|event|post|profile [url]   Read the LinkedIn page you have open
  linkedin attendees [url] [--max N]      People listed for an event (default 100)
  gdocs info | text | export <format> <file>
                               Doc/Sheet/Slides text or a download (txt, md, pdf,
                               docx, csv, xlsx, pptx, ...) via Google's own export
  gdocs insert <text> [--end]  Type at the cursor (--end: at the end of the doc)
  gdocs slides | slide <n> | notes        Slides: list, go to, speaker notes

Page styling
  style add '<css>' | style remove <id> | style clear

Other
  detach                       Stop debugging the current tab (removes the debugging banner)
  doctor                       Check the install and the browser connection
  setup [BROWSER]              Install (Windows) and walk through loading the extension
  update [status|enable|disable|check|now]
                               Manage automatic updates from main (Linux and Windows)
  help
";

fn fail(msg: impl AsRef<str>) -> i32 {
    eprintln!("hrafn: {}", msg.as_ref());
    1
}

pub fn run(args: Vec<String>) -> i32 {
    let mut tab = None;
    let mut raw_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                raw_json = true;
                i += 1;
            }
            "--tab" => match args.get(i + 1).and_then(|id| id.parse::<i64>().ok()) {
                Some(t) => {
                    tab = Some(t);
                    i += 2;
                }
                None => return fail("--tab needs a number (see `hrafn tabs`)"),
            },
            _ => break,
        }
    }
    let Some((cmd, rest)) = args[i..].split_first() else {
        print!("{HELP}");
        return 0;
    };
    match cmd.as_str() {
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            0
        }
        "--version" | "version" => {
            println!("hrafn {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "doctor" => doctor(),
        "setup" => crate::setup::run(&rest),
        #[cfg(any(target_os = "linux", windows))]
        "update" => hrafn::update::run(rest),
        "run" | "replay" => run_plan(rest, tab),
        "ocr" => ocr_cmd(rest.to_vec(), tab, raw_json),
        "chatgpt" | "linkedin" | "gdocs" => {
            let session = RefCell::new(Session::default());
            let rpc = |c: &str, a: Value, t: Option<i64>| -> Result<Value, String> {
                let r = session.borrow_mut().call(c, a, t)?;
                if r.ok { Ok(r.result) } else { Err(r.error.unwrap_or_else(|| "failed".into())) }
            };
            let res = match cmd.as_str() {
                "chatgpt" => crate::sites::chatgpt(&rpc, tab, rest, raw_json),
                "linkedin" => crate::sites::linkedin(&rpc, tab, rest, raw_json),
                _ => crate::sites::gdocs(&rpc, tab, rest, raw_json),
            };
            match res {
                Ok(()) => 0,
                Err(e) => fail(e),
            }
        }
        _ => match command::interpret(cmd, rest, Context::Interactive) {
            Ok(Command::Wait(ms)) => {
                std::thread::sleep(Duration::from_millis(ms));
                0
            }
            Ok(Command::Browser(request)) => send_and_print(request, tab, raw_json),
            Err(e) => fail(e),
        },
    }
}

const NOT_CONNECTED: &str = "No browser is connected to Hrafn.\n\
  Check that the Hrafn extension is loaded and enabled in your browser's extensions page\n\
  (click its reload arrow), then try again. `hrafn doctor` shows details.";

/// A lazy local connection for one CLI invocation, with one outstanding request at a time.
#[derive(Default)]
pub(crate) struct Session {
    client: Option<BufReader<transport::Client>>,
}

impl Session {
    pub(crate) fn call(
        &mut self,
        cmd: &str,
        args: Value,
        tab: Option<i64>,
    ) -> Result<Response, String> {
        self.call_as(cmd, args, tab)
    }

    fn call_as<T: DeserializeOwned + Default>(
        &mut self,
        cmd: &str,
        args: Value,
        tab: Option<i64>,
    ) -> Result<Response<T>, String> {
        let client = match &mut self.client {
            Some(client) => client,
            None => {
                let client = transport::connect_first(&paths::client_sockets(), Duration::from_secs(2))
                    .map_err(|_| NOT_CONNECTED.to_string())?;
                self.client.insert(BufReader::new(client))
            }
        };
        let response = exchange(client, cmd, args, tab, Duration::from_secs(160));
        // A transport failure can leave an unread reply or an action that already ran.
        // Drop the stream so a later command can reconnect without replaying this one.
        if response.is_err() {
            self.client = None;
        }
        response
    }
}

pub(crate) fn call(cmd: &str, args: Value, tab: Option<i64>) -> Result<Response, String> {
    Session::default().call(cmd, args, tab)
}

/// Setup probes briefly and skips any busy pipe until its next poll.
pub(crate) fn probe_status(endpoints: &[std::path::PathBuf], timeout: Duration) -> Result<Response, String> {
    let client = transport::connect_first(endpoints, Duration::ZERO)
        .map_err(|_| NOT_CONNECTED.to_string())?;
    exchange(&mut BufReader::new(client), "status", json!({}), None, timeout)
}

fn exchange<T: DeserializeOwned + Default>(
    client: &mut BufReader<transport::Client>,
    cmd: &str,
    args: Value,
    tab: Option<i64>,
    timeout: Duration,
) -> Result<Response<T>, String> {
    transport::set_timeout(client.get_mut(), timeout)
        .map_err(|e| format!("could not set command timeout: {e}"))?;
    let req = Request { id: 1, cmd: cmd.into(), args, tab };
    let mut line = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    client.get_mut().write_all(&line).map_err(|e| format!("could not send: {e}"))?;
    let mut reply = String::new();
    client.read_line(&mut reply).map_err(|e| format!("no reply: {e}"))?;
    if reply.is_empty() {
        return Err(NOT_CONNECTED.into());
    }
    serde_json::from_str(&reply).map_err(|e| format!("unreadable reply: {e}"))
}

fn send_and_print(command: BrowserCommand<'_>, tab: Option<i64>, raw_json: bool) -> i32 {
    if raw_json && !matches!(command.output, Output::Screenshot(_) | Output::Record(_) | Output::Net(_)) {
        // The host already supplies compact JSON. Keep the envelope checks and
        // write the result without building a second copy of its value tree.
        return match Session::default().call_as::<Box<RawValue>>(command.name, command.args, tab) {
            Ok(reply) if reply.ok => {
                println!("{}", reply.result.get());
                0
            }
            Ok(reply) => fail(reply.error.unwrap_or_else(|| "failed".into())),
            Err(error) => fail(error),
        };
    }
    let resp = match call(command.name, command.args, tab) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    if !resp.ok {
        return fail(resp.error.unwrap_or_else(|| "failed".into()));
    }
    let res = resp.result;
    match command.output {
        Output::Screenshot(file) => return save_screenshot(&res, file),
        Output::Record(file) if res.get("steps").is_some() => {
            let plan = crate::plan::from_steps(res["start_url"].as_str().unwrap_or(""), res["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]));
            return match file {
                Some(file) => match std::fs::write(file, &plan) {
                    Ok(()) => {
                        println!("saved {} step(s) to {file}; replay with: hrafn run {file}", plan.lines().filter(|l| !l.starts_with('#')).count());
                        0
                    }
                    Err(e) => fail(format!("could not write {file}: {e}")),
                },
                None => {
                    print!("{plan}");
                    0
                }
            };
        }
        Output::Net(file) if res.get("body").is_some() => return net_body(&res, file),
        _ => {}
    }
    if raw_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        return 0;
    }
    match command.output {
        Output::Tabs => {
            for t in res.as_array().into_iter().flatten() {
                println!(
                    "{} {:>10}  {}  {}",
                    if t["current"].as_bool() == Some(true) { "*" } else { " " },
                    t["id"],
                    t["title"].as_str().unwrap_or(""),
                    t["url"].as_str().unwrap_or("")
                );
            }
        }
        Output::Read => {
            if let Some(notice) = res["notice"].as_str() {
                eprintln!("hrafn: {notice}");
            }
            for key in ["tree", "text"] {
                if let Some(s) = res[key].as_str() {
                    if key == "text" && res["tree"].is_string() {
                        println!("\n--- text ---");
                    }
                    println!("{s}");
                }
            }
        }
        Output::Find => {
            for m in res.as_array().into_iter().flatten() {
                println!("{}  {} \"{}\"", m["ref"].as_str().unwrap_or(""), m["role"].as_str().unwrap_or(""), m["name"].as_str().unwrap_or(""));
            }
        }
        Output::Html => println!("{}", res.as_str().unwrap_or_default()),
        Output::Console => {
            for e in res.as_array().into_iter().flatten() {
                println!("[{}] {}", e["level"].as_str().unwrap_or("log"), e["text"].as_str().unwrap_or(""));
            }
        }
        Output::Sse => {
            for e in res.as_array().into_iter().flatten() {
                let ev = e["event"].as_str().filter(|s| !s.is_empty()).unwrap_or("message");
                println!("[{ev}] {}", e["data"].as_str().unwrap_or(""));
            }
        }
        Output::Net(_) => {
            for e in res.as_array().into_iter().flatten() {
                println!(
                    "{:<14} {:>4} {:6} {:10} {}",
                    e["id"].as_str().unwrap_or(""),
                    e["status"].as_i64().map(|s| s.to_string()).unwrap_or_else(|| if e["failed"].is_string() { "ERR".into() } else { "…".into() }),
                    e["method"].as_str().unwrap_or(""),
                    e["type"].as_str().unwrap_or(""),
                    e["url"].as_str().unwrap_or("")
                );
            }
        }
        _ => match &res {
            Value::String(s) => println!("{s}"),
            Value::Null => println!("ok"),
            other => println!("{}", serde_json::to_string_pretty(other).unwrap_or_default()),
        },
    }
    0
}

fn net_body(res: &Value, out: Option<&str>) -> i32 {
    let body = res["body"].as_str().unwrap_or("");
    let bytes = if res["base64"].as_bool() == Some(true) {
        match base64::engine::general_purpose::STANDARD.decode(body) {
            Ok(b) => b,
            Err(e) => return fail(format!("bad body data: {e}")),
        }
    } else {
        body.as_bytes().to_vec()
    };
    match out {
        Some(path) => match std::fs::write(path, &bytes) {
            Ok(()) => {
                println!("{path} ({} bytes)", bytes.len());
                0
            }
            Err(e) => fail(format!("could not write {path}: {e}")),
        },
        None => match String::from_utf8(bytes) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(e) => fail(format!("binary body ({} bytes); save it with --out FILE", e.as_bytes().len())),
        },
    }
}

/// Run a plan file (or `-` for stdin): one command per line.
fn run_plan(rest: &[String], tab: Option<i64>) -> i32 {
    let keep_going = rest.iter().any(|a| a == "--keep-going");
    let quiet = rest.iter().any(|a| a == "--quiet");
    let Some(src) = rest.iter().find(|a| !a.starts_with("--")) else {
        return fail("usage: hrafn run <plan-file | -> [--keep-going] [--quiet]");
    };
    let text = if src == "-" {
        let mut s = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
            return fail(format!("could not read stdin: {e}"));
        }
        s
    } else {
        match std::fs::read_to_string(src) {
            Ok(s) => s,
            Err(e) => return fail(format!("could not read {src}: {e}")),
        }
    };
    use crate::plan::StepOutcome;
    let summary = crate::plan::replay(&text, tab, keep_going, quiet, |n, line, outcome| match outcome {
        StepOutcome::Applied(_) if quiet => {}
        StepOutcome::Applied(msg) => {
            println!("ok   line {n}: {}  ({})", line.trim(), msg.lines().next().unwrap_or(""));
        }
        StepOutcome::InvalidSyntax(_) | StepOutcome::Failed(_) if quiet => println!("FAIL line {n}"),
        StepOutcome::InvalidSyntax(error) => println!("FAIL line {n}: {error}"),
        StepOutcome::Failed(error) => println!("FAIL line {n}: {}  ({error})", line.trim()),
    });
    println!("{} passed, {} failed", summary.passed, summary.failed);
    i32::from(summary.failed != 0)
}

/// `hrafn ocr`: read text from the page (or an image file) with the pure-Rust OCR engine.
fn ocr_cmd(mut r: Vec<String>, tab: Option<i64>, raw_json: bool) -> i32 {
    use crate::ocr;
    let target = opt(&mut r, "--target");
    let find_text = opt(&mut r, "--find");
    let click_text = opt(&mut r, "--click");
    let boxes = flag(&mut r, "--boxes");
    let full = flag(&mut r, "--full");
    if let Some(bad) = r.iter().find(|a| a.starts_with("--")) {
        return fail(format!("unknown option {bad} (see `hrafn help`)"));
    }
    let mut session = Session::default();
    // An image file: no browser needed, positions are image pixels.
    let (bytes, dpr, origin, from_file) = if let Some(file) = r.first() {
        match std::fs::read(file) {
            Ok(b) => (b, 1.0, (0.0, 0.0), true),
            Err(e) => return fail(format!("could not read {file}: {e}")),
        }
    } else {
        let resp = match session.call("screenshot", json!({ "target": target, "full": full }), tab) {
            Ok(r) if r.ok => r.result,
            Ok(r) => return fail(r.error.unwrap_or_default()),
            Err(e) => return fail(e),
        };
        let data = resp["data"].as_str().unwrap_or("");
        match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(b) => (
                b,
                resp["dpr"].as_f64().unwrap_or(1.0),
                (resp["origin"][0].as_f64().unwrap_or(0.0), resp["origin"][1].as_f64().unwrap_or(0.0)),
                false,
            ),
            Err(e) => return fail(format!("bad image data: {e}")),
        }
    };
    if click_text.is_some() && (from_file || full) {
        return fail("--click works on the visible page only (not with an image file or --full)");
    }
    let lines = match ocr::recognize(&bytes) {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let place = |b: [i32; 4]| {
        let (cx, cy) = ocr::center(b);
        let (x, y) = ocr::to_viewport(cx, cy, dpr, origin);
        (x.round(), y.round())
    };
    if let Some(q) = find_text.as_ref().or(click_text.as_ref()) {
        let Some((i, b)) = ocr::find(&lines, q) else {
            let near = ocr::closest(&lines, q).map(|t| format!("; closest line read: \"{t}\"")).unwrap_or_default();
            return fail(format!("\"{q}\" is not visible (OCR read {} line(s){near})", lines.len()));
        };
        let (x, y) = place(b);
        if click_text.is_some() {
            return match session.call(Click::NAME, Click::at([x, y]), tab) {
                Ok(r) if r.ok => {
                    println!("clicked \"{q}\" at {x},{y} (line: {})", lines[i].text);
                    0
                }
                Ok(r) => fail(r.error.unwrap_or_default()),
                Err(e) => fail(e),
            };
        }
        if raw_json {
            println!("{}", json!({ "x": x, "y": y, "line": lines[i].text }));
        } else {
            println!("{x},{y}  {}", lines[i].text);
        }
        return 0;
    }
    if raw_json {
        let out: Vec<Value> = lines
            .iter()
            .map(|l| {
                let b = l.bounds();
                let (x, y) = place(b);
                json!({ "text": l.text, "x": x, "y": y, "box": b })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    } else if boxes {
        for l in &lines {
            let (x, y) = place(l.bounds());
            println!("{x},{y}  {}", l.text);
        }
    } else {
        for l in &lines {
            println!("{}", l.text);
        }
    }
    0
}

fn save_screenshot(res: &Value, file: Option<&str>) -> i32 {
    let Some(data) = res["data"].as_str() else { return fail("the browser sent no image") };
    let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
        Ok(b) => b,
        Err(e) => return fail(format!("bad image data: {e}")),
    };
    let path = file.map(str::to_owned).unwrap_or_else(|| {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("hrafn-{s}.png")
    });
    match std::fs::write(&path, bytes) {
        Ok(()) => {
            println!("{path}");
            0
        }
        Err(e) => fail(format!("could not write {path}: {e}")),
    }
}

/// The host manifest a browser reads, for browsers that look installed.
#[cfg(not(windows))]
fn host_manifest_path(browser: &Browser) -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let path = home.join(browser.linux_hosts).join(format!("{HOST_NAME}.json"));
    (home.join(browser.linux_config).is_dir() || path.is_file()).then_some(path)
}

/// The host manifest a browser reads: the file its registry key names.
#[cfg(windows)]
fn host_manifest_path(browser: &Browser) -> Option<std::path::PathBuf> {
    browser.windows_keys.iter().find_map(|key| {
        let out = std::process::Command::new("reg")
            .args(["query", &format!(r"HKCU\{key}\NativeMessagingHosts\{HOST_NAME}"), "/ve"])
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        // "    (Default)    REG_SZ    C:\...\com.hrafn.host.json"
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines().find_map(|l| l.split_once("REG_SZ").map(|(_, v)| std::path::PathBuf::from(v.trim())))
    })
}

/// Report what is installed and whether the browser is connected.
fn doctor() -> i32 {
    let mut problems = 0;
    println!("hrafn {}", env!("CARGO_PKG_VERSION"));
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    println!("program:  {exe}");
    for browser in BROWSERS {
        let Some(path) = host_manifest_path(browser) else { continue };
        let name = browser.name;
        match std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            Some(m) => {
                let target = m["path"].as_str().unwrap_or("");
                let ok = std::path::Path::new(target).is_file();
                let allows = if m["allowed_origins"].is_null() { &m["allowed_extensions"] } else { &m["allowed_origins"] };
                println!(
                    "{name:9} host file ok, runs {target}{}, allows {allows}",
                    if ok { "" } else { "  (MISSING PROGRAM)" },
                );
                if !ok {
                    problems += 1;
                }
            }
            None => println!("{name:9} host file not installed ({})", path.display()),
        }
    }
    let host = paths::system_host();
    if host.is_file() {
        println!("host:     {} present", host.display());
    } else {
        problems += 1;
        println!("host:     {} NOT installed (run `cargo xtask install` in the source folder for the command)", host.display());
    }
    match call("status", json!({}), None) {
        Ok(r) if r.ok => println!("browser:  connected ({})", r.result),
        Ok(r) => {
            problems += 1;
            println!("browser:  answered with an error: {}", r.error.unwrap_or_default())
        }
        Err(_) => {
            problems += 1;
            println!("browser:  NOT connected. Load/enable the Hrafn extension and click its reload arrow.");
        }
    }
    for sock in paths::client_sockets() {
        let log = paths::log_for(&sock);
        if let Ok(text) = std::fs::read_to_string(&log) {
            println!("host log (last lines, {}):", log.display());
            for l in text.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev() {
                println!("  {l}");
            }
        }
    }
    if problems == 0 { 0 } else { 1 }
}
