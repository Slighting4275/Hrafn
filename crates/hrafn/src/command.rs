//! Interpret commands shared by the interactive CLI and replay plans.

use hrafn_proto::command::{Click, Condition, WaitFor, WaitStable};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Context {
    Interactive,
    Plan,
}

pub(crate) enum Command<'a> {
    Wait(u64),
    Browser(BrowserCommand<'a>),
}

pub(crate) struct BrowserCommand<'a> {
    pub(crate) name: &'a str,
    pub(crate) args: Value,
    pub(crate) output: Output<'a>,
    pub(crate) replay: ReplayEffect,
}

/// How the interactive CLI presents a successful browser response.
pub(crate) enum Output<'a> {
    Default,
    Tabs,
    Read,
    Find,
    Html,
    Console,
    Sse,
    Net(Option<&'a str>),
    Record(Option<&'a str>),
    Screenshot(Option<&'a str>),
}

/// What replay does after the browser successfully applies the command.
pub(crate) enum ReplayEffect {
    None,
    Settle,
    SelectTabAndSettle,
    ClearTabIfClosed(Option<i64>),
}

impl<'a> BrowserCommand<'a> {
    fn new(name: &'a str, args: Value) -> Self {
        Self { name, args, output: Output::Default, replay: ReplayEffect::None }
    }

    fn with_output(mut self, output: Output<'a>) -> Self {
        self.output = output;
        self
    }

    fn with_replay(mut self, replay: ReplayEffect) -> Self {
        self.replay = replay;
        self
    }
}

pub(crate) fn interpret<'a>(cmd: &'a str, args: &'a [String], context: Context) -> Result<Command<'a>, String> {
    match cmd {
        "wait" => {
            let usage = match context {
                Context::Interactive => "usage: hrafn wait <milliseconds>",
                Context::Plan => "usage: wait <ms>",
            };
            let ms = args.first().and_then(|value| value.parse().ok()).ok_or(usage)?;
            Ok(Command::Wait(ms))
        }
        // These spellings have a distinct diagnostic in existing plans.
        "run" | "doctor" | "help" | "screenshot" if context == Context::Plan => {
            Err(format!("`{cmd}` can't be used inside a plan"))
        }
        _ => browser_command(cmd, args).map(Command::Browser),
    }
}

/// Take `--flag VALUE` out of `rest`.
pub(crate) fn opt(rest: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = rest.iter().position(|a| a == flag)?;
    if i + 1 < rest.len() {
        let v = rest.remove(i + 1);
        rest.remove(i);
        Some(v)
    } else {
        rest.remove(i);
        None
    }
}

/// Take a bare `--flag` out of `rest`.
pub(crate) fn flag(rest: &mut Vec<String>, f: &str) -> bool {
    match rest.iter().position(|a| a == f) {
        Some(i) => {
            rest.remove(i);
            true
        }
        None => false,
    }
}

fn num(v: Option<String>, name: &str) -> Result<Option<u64>, String> {
    v.map(|s| s.parse::<u64>().map_err(|_| format!("{name} needs a number"))).transpose()
}

/// "X,Y" -> [x, y]
fn coords(s: &str) -> Result<[f64; 2], String> {
    let (x, y) = s.split_once(',').ok_or_else(|| format!("expected X,Y but got `{s}`"))?;
    let p = |v: &str| v.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("expected finite X,Y coordinates but got `{s}`"));
    Ok([p(x)?, p(y)?])
}

/// A background open leaves the visible tab alone. Replay still follows the
/// returned tab ID. Omit the background flag for ordinary opens.
fn open_tab(url: &str, background: bool) -> BrowserCommand<'static> {
    let args = if background {
        json!({ "url": url, "background": true })
    } else {
        json!({ "url": url })
    };
    BrowserCommand::new("open", args).with_replay(ReplayEffect::SelectTabAndSettle)
}

fn need(rest: &[String], n: usize, usage: &str) -> Result<(), String> {
    if rest.len() < n { Err(format!("usage: hrafn {usage}")) } else { Ok(()) }
}

fn browser_command<'a>(cmd: &'a str, rest: &'a [String]) -> Result<BrowserCommand<'a>, String> {
    let mut r: Vec<String> = rest.to_vec();
    let request = |name, args| Ok(BrowserCommand::new(name, args));
    let with_output = |name, args, output| Ok(BrowserCommand::new(name, args).with_output(output));
    let settle_after = |name, args| Ok(BrowserCommand::new(name, args).with_replay(ReplayEffect::Settle));
    match cmd {
        "status" | "detach" => request(cmd, json!({})),
        "tabs" => with_output("tabs", json!({}), Output::Tabs),
        "back" | "forward" | "reload" => settle_after(cmd, json!({})),
        "open" => {
            let background = flag(&mut r, "--background");
            need(&r, 1, "open <url> [--background]")?;
            Ok(open_tab(&r[0], background))
        }
        "navigate" => {
            need(&r, 1, "navigate <url>")?;
            settle_after(cmd, json!({ "url": r[0] }))
        }
        "tab" => match r.first().map(String::as_str) {
            Some("new") => {
                let background = flag(&mut r, "--background");
                Ok(open_tab(r.get(1).map(String::as_str).unwrap_or("about:blank"), background))
            }
            Some("switch") => {
                let id: i64 = r.get(1).and_then(|s| s.parse().ok()).ok_or("usage: hrafn tab switch <id>")?;
                Ok(BrowserCommand::new("switch", json!({ "id": id })).with_replay(ReplayEffect::SelectTabAndSettle))
            }
            Some("close") => {
                let id = r.get(1).map(|s| s.parse::<i64>().map_err(|_| "usage: hrafn tab close [id] (id must be a number)")).transpose()?;
                Ok(BrowserCommand::new("close", json!({ "id": id })).with_replay(ReplayEffect::ClearTabIfClosed(id)))
            }
            _ => Err("usage: hrafn tab new [url] | tab switch <id> | tab close [id]".into()),
        },
        "read" | "tree" | "text" => {
            let max = num(opt(&mut r, "--max-chars"), "--max-chars")?;
            let mode = if cmd != "read" {
                cmd
            } else if flag(&mut r, "--tree-only") {
                "tree"
            } else if flag(&mut r, "--text-only") {
                "text"
            } else {
                "both"
            };
            with_output("read", json!({ "mode": mode, "ref": r.first(), "max_chars": max }), Output::Read)
        }
        "find" => {
            let role = opt(&mut r, "--role");
            need(&r, 1, "find <words> [--role ROLE]")?;
            with_output("find", json!({ "query": r.join(" "), "role": role }), Output::Find)
        }
        "click" | "dblclick" | "rightclick" | "hover" => {
            let at = opt(&mut r, "--at").map(|s| coords(&s)).transpose()?;
            let count = if cmd == "dblclick" || flag(&mut r, "--double") {
                2
            } else if flag(&mut r, "--triple") {
                3
            } else {
                1
            };
            let button = if cmd == "rightclick" || flag(&mut r, "--right") { "right" } else { Click::LEFT };
            if at.is_none() {
                need(&r, 1, &format!("{cmd} <target> | {cmd} --at X,Y"))?;
            }
            let args = Click::args(r.first().map(String::as_str), at, count, button);
            if cmd == "hover" {
                request("hover", args)
            } else {
                settle_after(Click::NAME, args)
            }
        }
        "drag" => {
            let from_at = opt(&mut r, "--from-at").map(|s| coords(&s)).transpose()?;
            let to_at = opt(&mut r, "--to-at").map(|s| coords(&s)).transpose()?;
            let steps = num(opt(&mut r, "--steps"), "--steps")?;
            let mut words = r.iter();
            let from = if from_at.is_none() { words.next().cloned() } else { None };
            let to = if to_at.is_none() { words.next().cloned() } else { None };
            if (from.is_none() && from_at.is_none()) || (to.is_none() && to_at.is_none()) {
                return Err("usage: hrafn drag <from> <to> (or --from-at X,Y / --to-at X,Y) [--steps N]".into());
            }
            settle_after("drag", json!({ "from": from, "to": to, "from_at": from_at, "to_at": to_at, "steps": steps }))
        }
        "upload" => {
            need(&r, 2, "upload <file-input target> <file>...")?;
            let mut files = Vec::new();
            for f in &r[1..] {
                let p = std::fs::canonicalize(f).map_err(|e| format!("{f}: {e}"))?;
                files.push(p.display().to_string());
            }
            request("upload", json!({ "target": r[0], "files": files }))
        }
        "focus" | "html" => {
            need(&r, 1, &format!("{cmd} <target>"))?;
            let args = json!({ "target": r[0] });
            if cmd == "html" {
                with_output("html", args, Output::Html)
            } else {
                request("focus", args)
            }
        }
        "wait-for" => {
            let text = opt(&mut r, "--text");
            let timeout = num(opt(&mut r, "--timeout"), "--timeout")?;
            let gone = flag(&mut r, "--gone");
            let condition = if let Some(text) = &text {
                Condition::Text(text)
            } else {
                need(&r, 1, "wait-for <selector> | wait-for --text TEXT [--gone] [--timeout MS]")?;
                Condition::Selector(&r[0])
            };
            request(WaitFor::NAME, WaitFor::args(condition, gone, timeout))
        }
        "diff" => request("diff", json!({})),
        "style" => match r.first().map(String::as_str) {
            Some("add") => {
                need(&r, 2, "style add '<css>'")?;
                request("style", json!({ "action": "add", "css": r[1..].join(" ") }))
            }
            Some("remove") => {
                need(&r, 2, "style remove <id>")?;
                request("style", json!({ "action": "remove", "id": r[1] }))
            }
            Some("clear") => request("style", json!({ "action": "clear" })),
            _ => Err("usage: hrafn style add '<css>' | style remove <id> | style clear".into()),
        },
        "headers" => match r.first().map(String::as_str) {
            None | Some("list") => request("headers", json!({ "action": "list" })),
            Some("add") => {
                need(&r, 3, "headers add <name> <value>")?;
                request("headers", json!({ "action": "add", "name": r[1], "value": r[2..].join(" ") }))
            }
            Some("remove") => {
                need(&r, 2, "headers remove <name>")?;
                request("headers", json!({ "action": "remove", "name": r[1] }))
            }
            Some("clear") => request("headers", json!({ "action": "clear" })),
            _ => Err("usage: hrafn headers [list] | headers add <name> <value> | headers remove <name> | headers clear".into()),
        },
        "override" => match r.first().map(String::as_str) {
            None | Some("list") => request("override", json!({ "action": "list" })),
            Some("clear") => request("override", json!({ "action": "clear" })),
            Some("add") => {
                let status = num(opt(&mut r, "--status"), "--status")?;
                if status.is_some_and(|status| !(100..=599).contains(&status)) {
                    return Err("--status must be an HTTP status code from 100 to 599".into());
                }
                let ctype = opt(&mut r, "--type");
                let body = match (opt(&mut r, "--body"), opt(&mut r, "--file")) {
                    (Some(b), _) => b,
                    (None, Some(f)) => std::fs::read_to_string(&f).map_err(|e| format!("could not read {f}: {e}"))?,
                    (None, None) => String::new(),
                };
                if body.len() > 900_000 {
                    return Err("override bodies are limited to about 900 KB".into());
                }
                need(&r, 2, "override add <url-pattern> [--status N] [--type MIME] [--body TEXT | --file PATH]")?;
                request("override", json!({ "action": "add", "pattern": r[1], "status": status, "content_type": ctype, "body": body }))
            }
            _ => Err("usage: hrafn override [list] | override add <url-pattern> ... | override clear".into()),
        },
        "sse" => {
            let action = r.first().filter(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "log".into());
            let filter = opt(&mut r, "--filter");
            let limit = num(opt(&mut r, "--limit"), "--limit")?;
            with_output("sse", json!({ "action": action, "filter": filter, "limit": limit, "clear": action == "clear" }), Output::Sse)
        }
        "record" => match r.first().map(String::as_str) {
            Some(a @ ("start" | "stop" | "status")) => with_output("record", json!({ "action": a }), Output::Record(rest.get(1).map(String::as_str))),
            _ => Err("usage: hrafn record start | record stop [plan-file] | record status".into()),
        },
        "type" => {
            need(&r, 2, "type <target> <text> [--append]")?;
            let append = r.len() > 2 && r.last().is_some_and(|a| a == "--append");
            if append {
                r.pop();
            }
            settle_after("type", json!({ "target": r[0], "text": r[1..].join(" "), "append": append }))
        }
        "select" => {
            need(&r, 2, "select <target> <value>")?;
            settle_after("select", json!({ "target": r[0], "value": r[1] }))
        }
        "keys" => {
            need(&r, 1, "keys <combo>")?;
            settle_after("keys", json!({ "combo": r[0] }))
        }
        "scroll" => {
            let dir = r.first().map(String::as_str).unwrap_or("down");
            if !["up", "down", "top", "bottom"].contains(&dir) {
                return Err("usage: hrafn scroll <up|down|top|bottom>".into());
            }
            request("scroll", json!({ "dir": dir }))
        }
        "wait-stable" => {
            let quiet = num(opt(&mut r, "--ms"), "--ms")?;
            let timeout = num(opt(&mut r, "--timeout"), "--timeout")?;
            request(WaitStable::NAME, WaitStable::args(quiet, timeout))
        }
        "screenshot" => {
            let full = flag(&mut r, "--full");
            let file = rest.iter().find(|a| !a.starts_with("--")).map(String::as_str);
            with_output("screenshot", json!({ "full": full }), Output::Screenshot(file))
        }
        "eval" => {
            need(&r, 1, "eval <javascript>")?;
            request("eval", json!({ "code": r.join(" ") }))
        }
        "console" => {
            let limit = num(opt(&mut r, "--limit"), "--limit")?;
            with_output("console", json!({ "limit": limit, "clear": flag(&mut r, "--clear") }), Output::Console)
        }
        "net" => {
            let file = rest.iter().position(|a| a == "--out").and_then(|i| rest.get(i + 1)).map(String::as_str);
            let net = Output::Net(file);
            let action = r.first().cloned().unwrap_or_else(|| "log".into());
            if action == "body" {
                need(&r, 2, "net body <request-id> [--out FILE]")?;
                return with_output("net", json!({ "action": "body", "id": r[1] }), net);
            }
            if action != "log" && action != "clear" {
                return Err("usage: hrafn net log [--filter TEXT] [--limit N] | net body <id> [--out FILE] | net clear".into());
            }
            let filter = opt(&mut r, "--filter");
            let limit = num(opt(&mut r, "--limit"), "--limit")?;
            with_output("net", json!({ "action": action, "filter": filter, "limit": limit }), net)
        }
        "cookies" => match r.first().map(String::as_str) {
            Some("set") => {
                need(&r, 2, "cookies set '<json>'")?;
                let details: Value = serde_json::from_str(&r[1]).map_err(|e| format!("cookie JSON: {e}"))?;
                request("cookies", json!({ "action": "set", "details": details }))
            }
            Some("delete") => {
                need(&r, 3, "cookies delete <url> <name>")?;
                request("cookies", json!({ "action": "delete", "url": r[1], "name": r[2] }))
            }
            Some(domain) => request("cookies", json!({ "action": "get", "domain": domain })),
            None => Err("usage: hrafn cookies <domain> | cookies set '<json>' | cookies delete <url> <name>".into()),
        },
        other => Err(format!("unknown command `{other}` (see `hrafn help`)")),
    }
}

#[cfg(test)]
pub(crate) fn build_for_tests(cmd: &str, args: &[String]) -> Result<(String, Value), String> {
    browser_command(cmd, args).map(|request| (request.name.into(), request.args))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(cmd: &str, rest: &[&str]) -> Result<(String, Value), String> {
        build_for_tests(cmd, &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn builds_commands() {
        assert_eq!(b("open", &["https://example.com"]).unwrap(), ("open".into(), json!({"url": "https://example.com"})));
        assert_eq!(b("tab", &["new"]).unwrap().1["url"], "about:blank");
        assert_eq!(b("open", &["--background", "https://example.com"]).unwrap().1, json!({"url": "https://example.com", "background": true}));
        assert_eq!(b("open", &["https://example.com", "--background"]).unwrap().1, json!({"url": "https://example.com", "background": true}));
        assert_eq!(b("tab", &["new", "--background"]).unwrap().1, json!({"url": "about:blank", "background": true}));
        assert_eq!(b("tab", &["new", "https://example.com", "--background"]).unwrap().1, json!({"url": "https://example.com", "background": true}));
        assert!(b("open", &["--background"]).is_err());
        assert_eq!(b("tab", &["switch", "42"]).unwrap(), ("switch".into(), json!({"id": 42})));
        assert_eq!(b("type", &["e3", "hello", "world", "--append"]).unwrap().1, json!({"target":"e3","text":"hello world","append":true}));
        assert_eq!(b("read", &["--text-only"]).unwrap().1["mode"], "text");
        assert_eq!(b("read", &["--max-chars", "500"]).unwrap().1["max_chars"], 500);
        assert_eq!(b("net", &["log", "--filter", "api", "--limit", "5"]).unwrap().1, json!({"action":"log","filter":"api","limit":5}));
        assert_eq!(b("cookies", &["example.com"]).unwrap().1, json!({"action":"get","domain":"example.com"}));
    }

    #[test]
    fn builds_extra_commands() {
        assert_eq!(b("dblclick", &["#a"]).unwrap().1, json!({"target":"#a","at":null,"count":2,"button":"left"}));
        assert_eq!(b("click", &["--at", "10,20.5", "--right"]).unwrap().1, json!({"target":null,"at":[10.0,20.5],"count":1,"button":"right"}));
        assert_eq!(b("drag", &["#a", "#b", "--steps", "5"]).unwrap().1, json!({"from":"#a","to":"#b","from_at":null,"to_at":null,"steps":5}));
        assert_eq!(b("drag", &["--from-at", "1,2", "#b"]).unwrap().1["to"], "#b");
        assert_eq!(b("wait-for", &["--text", "Done", "--gone"]).unwrap().1, json!({"selector":null,"text":"Done","gone":true,"timeout_ms":null}));
        assert_eq!(b("style", &["add", "body", "{color:red}"]).unwrap().1["css"], "body {color:red}");
        assert_eq!(b("headers", &["add", "X-Test", "yes"]).unwrap().1, json!({"action":"add","name":"X-Test","value":"yes"}));
        assert_eq!(
            b("override", &["add", "*/api/*", "--status", "503", "--body", "{}"]).unwrap().1,
            json!({"action":"add","pattern":"*/api/*","status":503,"content_type":null,"body":"{}"})
        );
        assert_eq!(b("net", &["body", "123.4"]).unwrap().1, json!({"action":"body","id":"123.4"}));
        assert_eq!(b("sse", &["--limit", "3"]).unwrap().1["action"], "log");
        assert_eq!(b("record", &["start"]).unwrap().1, json!({"action":"start"}));
    }

    #[test]
    fn rejects_bad_extra_input() {
        assert!(b("click", &["--at", "10"]).is_err());
        assert!(b("drag", &["#a"]).is_err());
        assert!(b("wait-for", &[]).is_err());
        assert!(b("record", &["pause"]).is_err());
        assert!(b("override", &["add"]).is_err());
        assert!(b("override", &["add", "*", "--file", "/no/such/file"]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(b("open", &[]).is_err());
        assert!(b("scroll", &["sideways"]).is_err());
        assert!(b("read", &["--max-chars", "lots"]).is_err());
        assert!(b("cookies", &["set", "{not json"]).is_err());
        assert!(b("frobnicate", &[]).is_err());
    }
}
