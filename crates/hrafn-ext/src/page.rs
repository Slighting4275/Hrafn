//! Page command policy shared by the debugger and the isolated main page.

use hrafn_proto::Request;
use hrafn_proto::command::{Click, Condition, TargetPoint, WaitFor, WaitStable};
use serde_json::{Value, json};

pub(crate) const DEFAULT_MAX_CHARS: usize = 30_000;
pub(crate) const EXTENSION_FRAME_DENIED: &str =
    "Cannot access a chrome-extension:// URL of different extension";
pub(crate) const PAGE_FALLBACK_NOTICE: &str = "The debugger is not available on this page (Firefox gives extensions none; in Chromium another extension's frame can block it). Use page text and CSS selectors for main-page controls.";
/// Firefox and its relatives give extensions no debugger API, so Hrafn works
/// through page scripts there. Commands that need the debugger say so.
pub(crate) const NO_DEBUGGER: &str = "this browser gives extensions no debugger";

const DOCUMENT_CHANGED: &str = "the web page changed before Hrafn could act";

pub(crate) trait PageAdapter {
    async fn check_debugger(&self) -> Result<(), String>;
    async fn debugger_command(&self, request: &Request) -> Result<Value, String>;
    async fn evaluate(&self, expression: &str) -> Result<Value, String>;
    async fn tab_info(&self) -> Result<Value, String>;
    async fn main_page_action(
        &self,
        url: &str,
        command: &str,
        args: &Value,
    ) -> Result<Value, String>;
    async fn move_pointer_to(&self, target: &TargetPoint<'_>) -> Result<(f64, f64, String), String>;
    async fn send_click(&self, x: f64, y: f64, button: &str, count: u32) -> Result<(), String>;
    fn next_click_id(&self) -> String;
    fn network_activity(&self) -> (usize, f64);
    fn now(&self) -> f64;
    async fn pause(&self, ms: i32);
}

pub(crate) async fn execute(
    browser: &impl PageAdapter,
    request: &Request,
) -> Result<Value, String> {
    match request.cmd.as_str() {
        WaitFor::NAME => return wait_for(browser, WaitFor::decode(&request.args)?).await,
        WaitStable::NAME => return wait_stable(browser, WaitStable::decode(&request.args)).await,
        _ => {}
    }
    let Some(command) = FallbackCommand::from_name(&request.cmd) else {
        return browser.debugger_command(request).await;
    };
    // The debugger can stay attached when an extension frame is inserted.
    // Check access before a command that might change the page.
    if debugger_result(browser.check_debugger().await)?.is_none() {
        return page_fallback(browser, request, command).await;
    }
    match command {
        FallbackCommand::Click => click(browser, request).await,
        _ => browser.debugger_command(request).await,
    }
}

/// A missing value means the browser permits only the main-page adapter.
fn debugger_result<T>(result: Result<T, String>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if extension_frame_denied(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Errors that mean "use the main-page adapter": the browser has no debugger API
/// (Firefox), or another extension's frame blocks it (Chromium).
fn extension_frame_denied(error: &str) -> bool {
    error.contains(NO_DEBUGGER)
        || error.starts_with(EXTENSION_FRAME_DENIED)
        || error
            .split_once(": ")
            .is_some_and(|(_, reason)| reason == EXTENSION_FRAME_DENIED)
}

async fn click(browser: &impl PageAdapter, request: &Request) -> Result<Value, String> {
    let click = Click::decode(&request.args);
    let Some((x, y, target)) = debugger_result(browser.move_pointer_to(&click.point).await)? else {
        return page_fallback(browser, request, FallbackCommand::Click).await;
    };
    let button = click.button;
    let count = click.count();
    let mut receipt = None;
    if click.is_single_left() {
        let info = browser.tab_info().await?;
        if let Some(url) = info["url"]
            .as_str()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        {
            let args = json!({"id": browser.next_click_id(), "x": x, "y": y});
            if browser.main_page_action(url, "watchClick", &args).await == Ok(json!(true)) {
                receipt = Some((url.to_owned(), args));
            }
        }
    }

    // Once dispatch begins, a lost debugger reply gives no guarantee that the
    // input was delivered. Observe the receipt and never retry or fall back here.
    let dispatched = browser.send_click(x, y, button, count).await;
    let confirmed = match receipt {
        Some((url, args)) => {
            browser.main_page_action(&url, "clickReceipt", &args).await == Ok(json!(true))
        }
        None => false,
    };
    if let Err(error) = dispatched
        && !confirmed
    {
        return Err(format!(
            "click outcome could not be confirmed ({error}). Check the page before retrying."
        ));
    }

    let verb = match (button, count) {
        ("right", _) => "right-clicked",
        (_, 2) => "double-clicked",
        (_, 3) => "triple-clicked",
        _ => "clicked",
    };
    click_result(browser, verb, &target).await
}

async fn click_result(
    browser: &impl PageAdapter,
    verb: &str,
    target: &str,
) -> Result<Value, String> {
    // Report the URL observed after dispatch. Navigation that starts later can
    // be awaited with wait-for.
    let info = browser.tab_info().await?;
    Ok(json!(format!(
        "{verb} {target} — now at {}",
        info["url"].as_str().unwrap_or("")
    )))
}

#[derive(Clone, Copy)]
enum FallbackCommand {
    Read,
    Html,
    Click,
    Type,
    Focus,
    Select,
}

impl FallbackCommand {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "read" => Self::Read,
            "html" => Self::Html,
            Click::NAME => Self::Click,
            "type" => Self::Type,
            "focus" => Self::Focus,
            "select" => Self::Select,
            _ => return None,
        })
    }
}

async fn page_fallback(
    browser: &impl PageAdapter,
    r: &Request,
    command: FallbackCommand,
) -> Result<Value, String> {
    let info = browser.tab_info().await?;
    let url = info["url"].as_str().ok_or("the tab has no page URL")?;
    let run = || browser.main_page_action(url, &r.cmd, &r.args);
    match command {
        FallbackCommand::Read => {
            let mode = arg(r, "mode").as_str().unwrap_or("both");
            if mode == "tree" {
                return Err(PAGE_FALLBACK_NOTICE.into());
            }
            let max = arg(r, "max_chars")
                .as_u64()
                .map(|m| m as usize)
                .unwrap_or(DEFAULT_MAX_CHARS);
            let text = run().await?;
            let mut out = json!({"text": bounded_text(&text, max)});
            if mode != "text" {
                out["notice"] = json!(PAGE_FALLBACK_NOTICE);
            }
            Ok(out)
        }
        FallbackCommand::Html => run().await,
        FallbackCommand::Click => {
            let click = Click::decode(&r.args);
            if !click.allows_css_fallback() {
                return Err(format!(
                    "{PAGE_FALLBACK_NOTICE} Only a single click by CSS selector is available."
                ));
            }
            let target = click.point.target()?;
            run().await?;
            click_result(browser, "clicked", target).await
        }
        FallbackCommand::Type => {
            let target = arg_str(r, "target")?;
            let text = arg_str(r, "text")?;
            run().await?;
            Ok(json!(format!(
                "typed {} characters into {target}",
                text.chars().count()
            )))
        }
        FallbackCommand::Focus => {
            run().await?;
            Ok(json!("focused"))
        }
        FallbackCommand::Select => {
            let value = run().await?;
            Ok(json!(format!("selected {}", value.as_str().unwrap_or(""))))
        }
    }
}

async fn wait_for(browser: &impl PageAdapter, wait: WaitFor<'_>) -> Result<Value, String> {
    let (expr, what) = match wait.condition {
        Condition::Selector(sel) => (
            format!("!!document.querySelector({})", js_str(sel)),
            format!("`{sel}`"),
        ),
        Condition::Text(text) => (
            format!(
                "!!(document.body && document.body.innerText.includes({}))",
                js_str(text)
            ),
            format!("\"{text}\""),
        ),
    };
    let gone = wait.gone;
    let end = browser.now() + wait.timeout_ms;
    let probe_args = wait.probe_args();
    loop {
        let result = match debugger_result(browser.evaluate(&expr).await) {
            Ok(None) => {
                let info = browser.tab_info().await?;
                let url = info["url"].as_str().ok_or("the tab has no page URL")?;
                browser
                    .main_page_action(url, "probe", &probe_args)
                    .await
                    .ok()
            }
            other => other.ok().flatten(),
        };
        // Navigation can temporarily destroy the context. An error never
        // counts as a confirmation that the element is gone.
        if result.as_ref().and_then(Value::as_bool) == Some(!gone) {
            return Ok(json!(format!(
                "{what} {}",
                if gone { "is gone" } else { "is there" }
            )));
        }
        if browser.now() > end {
            return Err(format!(
                "timed out waiting for {what}{}",
                if gone { " to go away" } else { "" }
            ));
        }
        browser.pause(150).await;
    }
}

async fn wait_stable(browser: &impl PageAdapter, wait: WaitStable) -> Result<Value, String> {
    let quiet = wait.quiet_ms;
    let end = browser.now() + wait.timeout_ms;
    loop {
        match debugger_result(browser.evaluate("document.readyState").await) {
            Ok(Some(ready)) => {
                let (pending, last) = browser.network_activity();
                let idle = browser.now() - last;
                if ready == "complete" && pending == 0 && idle >= quiet {
                    return Ok(json!("page is stable"));
                }
                if browser.now() >= end {
                    let state = ready.as_str().unwrap_or("unknown");
                    return Err(format!(
                        "page did not settle before the timeout (document: {state}, pending page requests: {pending}, required quiet: {quiet:.0} ms)"
                    ));
                }
            }
            Ok(None) => {
                let info = browser.tab_info().await?;
                let url = info["url"].as_str().ok_or("the tab has no page URL")?;
                let budget = json!({"quietMs": quiet, "timeoutMs": (end - browser.now()).max(0.0)});
                match browser.main_page_action(url, "settle", &budget).await {
                    Ok(_) => return Ok(json!("main page DOM is stable")),
                    Err(e) => {
                        let current = browser.tab_info().await?;
                        if current["url"] == url
                            && current["status"] != "loading"
                            && e != DOCUMENT_CHANGED
                        {
                            return Err(e);
                        }
                    }
                }
            }
            Err(e)
                if e.contains("Execution context was destroyed")
                    || e.contains("Cannot find context") => {}
            Err(e) => return Err(e),
        }
        if browser.now() >= end {
            return Err("page did not settle before the timeout".into());
        }
        browser.pause(100).await;
    }
}

pub(crate) fn arg<'a>(r: &'a Request, k: &str) -> &'a Value {
    &r.args[k]
}

pub(crate) fn arg_str(r: &Request, k: &str) -> Result<String, String> {
    arg(r, k)
        .as_str()
        .map(String::from)
        .ok_or_else(|| format!("missing `{k}`"))
}

/// JSON string literal, for putting a value into a small JS expression safely.
pub(crate) fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

pub(crate) fn bounded_text(value: &Value, max: usize) -> String {
    let text = value.as_str().unwrap_or("");
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n… (truncated)", &text[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    type Reply = (&'static str, Result<Value, &'static str>);

    struct ScriptedPage {
        replies: RefCell<VecDeque<Reply>>,
        time: Cell<f64>,
    }

    impl ScriptedPage {
        fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
            Self {
                replies: RefCell::new(replies.into_iter().collect()),
                time: Cell::new(1000.0),
            }
        }

        fn reply(&self, operation: &str) -> Result<Value, String> {
            let (expected, response) = self
                .replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected browser operation");
            assert_eq!(operation, expected);
            response.map_err(str::to_owned)
        }

        fn run(&self, cmd: &str, args: Value) -> Result<Value, String> {
            let request = Request {
                id: 1,
                tab: Some(7),
                cmd: cmd.into(),
                args,
            };
            let response = execute(self, &request).now_or_never().unwrap();
            assert!(self.replies.borrow().is_empty());
            response
        }
    }

    impl PageAdapter for ScriptedPage {
        async fn check_debugger(&self) -> Result<(), String> {
            self.reply("check").map(|_| ())
        }

        async fn debugger_command(&self, request: &Request) -> Result<Value, String> {
            self.reply(&format!("debugger:{}", request.cmd))
        }

        async fn evaluate(&self, _: &str) -> Result<Value, String> {
            self.reply("evaluate")
        }

        async fn tab_info(&self) -> Result<Value, String> {
            self.reply("tab")
        }

        async fn main_page_action(
            &self,
            url: &str,
            command: &str,
            args: &Value,
        ) -> Result<Value, String> {
            assert!(url.starts_with("http://127.0.0.1/"));
            if matches!(command, "watchClick" | "clickReceipt") {
                assert_eq!(args, &json!({"id": "1", "x": 5.0, "y": 10.0}));
            }
            if command == "settle" {
                assert_eq!(args, &json!({"quietMs": 25.0, "timeoutMs": 200.0}));
            }
            self.reply(command)
        }

        async fn move_pointer_to(&self, _: &TargetPoint<'_>) -> Result<(f64, f64, String), String> {
            self.reply("prepare").map(|_| (5.0, 10.0, "#go".into()))
        }

        async fn send_click(&self, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
            assert_eq!((x, y, button, count), (5.0, 10.0, "left", 1));
            self.reply("send click").map(|_| ())
        }

        fn next_click_id(&self) -> String {
            "1".into()
        }

        fn network_activity(&self) -> (usize, f64) {
            (0, 0.0)
        }

        fn now(&self) -> f64 {
            self.time.get()
        }

        async fn pause(&self, ms: i32) {
            self.time.set(self.time.get() + f64::from(ms));
        }
    }

    fn tab() -> Reply {
        (
            "tab",
            Ok(json!({"url": "http://127.0.0.1/fixture", "status": "complete"})),
        )
    }

    #[test]
    fn commands_use_main_page_only_for_extension_frame_denials_and_supported_actions() {
        let page = ScriptedPage::new([
            ("check", Err(EXTENSION_FRAME_DENIED)),
            tab(),
            ("type", Ok(Value::Null)),
        ]);
        assert_eq!(
            page.run("type", json!({"target": "#q", "text": "raven"})),
            Ok(json!("typed 5 characters into #q"))
        );

        let page = ScriptedPage::new([("check", Err("tab closed"))]);
        assert_eq!(
            page.run("type", json!({"target": "#q", "text": "raven"})),
            Err("tab closed".into())
        );

        let page = ScriptedPage::new([("debugger:eval", Err(EXTENSION_FRAME_DENIED))]);
        assert_eq!(
            page.run("eval", json!({})),
            Err(EXTENSION_FRAME_DENIED.into())
        );

        let page = ScriptedPage::new([("check", Err(EXTENSION_FRAME_DENIED)), tab()]);
        assert!(
            page.run("click", json!({"at": [5, 10]}))
                .unwrap_err()
                .contains("Only a single click by CSS selector")
        );
    }

    #[test]
    fn browsers_without_a_debugger_use_the_main_page() {
        let page = ScriptedPage::new([
            ("check", Err(NO_DEBUGGER)),
            tab(),
            ("click", Ok(Value::Null)),
            tab(),
        ]);
        assert!(
            page.run("click", json!({"target": "#go", "at": null, "count": 1, "button": "left"}))
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("clicked #go")
        );

        let page = ScriptedPage::new([
            ("check", Err(NO_DEBUGGER)),
            tab(),
            ("read", Ok(json!("Page text"))),
        ]);
        let read = page.run("read", json!({"mode": "both"})).unwrap();
        assert_eq!(read["text"], "Page text");
        assert_eq!(read["notice"], PAGE_FALLBACK_NOTICE);

        // A wrapped error (the attach path prefixes context) still counts.
        let page = ScriptedPage::new([
            ("check", Err("could not attach: this browser gives extensions no debugger")),
            tab(),
            ("html", Ok(json!("<p>hi</p>"))),
        ]);
        assert_eq!(page.run("html", json!({"target": "p"})), Ok(json!("<p>hi</p>")));
    }

    #[test]
    fn click_can_switch_to_main_page_before_input_dispatch() {
        let page = ScriptedPage::new([
            ("check", Ok(Value::Null)),
            (
                "prepare",
                Err(
                    "DOM.getDocument: Cannot access a chrome-extension:// URL of different extension",
                ),
            ),
            tab(),
            ("click", Ok(Value::Null)),
            tab(),
        ]);
        assert_eq!(
            page.run("click", json!({"target": "#go"})),
            Ok(json!("clicked #go — now at http://127.0.0.1/fixture"))
        );
    }

    #[test]
    fn completed_clicks_report_the_observed_url_without_waiting() {
        let debugger = vec![
            ("check", Ok(Value::Null)),
            ("prepare", Ok(Value::Null)),
            tab(),
            ("watchClick", Ok(json!(true))),
            ("send click", Ok(Value::Null)),
            ("clickReceipt", Ok(json!(true))),
            tab(),
        ];
        let fallback = vec![
            ("check", Err(EXTENSION_FRAME_DENIED)),
            tab(),
            ("click", Ok(Value::Null)),
            tab(),
        ];

        for replies in [debugger, fallback] {
            let page = ScriptedPage::new(replies);
            let before = page.now();
            assert_eq!(
                page.run("click", json!({"target": "#go"})),
                Ok(json!("clicked #go — now at http://127.0.0.1/fixture"))
            );
            assert_eq!(
                page.now(),
                before,
                "a completed click should not pause before replying"
            );
        }
    }

    #[test]
    fn interrupted_click_is_sent_once_with_or_without_confirmation() {
        for confirmed in [true, false] {
            let mut script = vec![
                ("check", Ok(Value::Null)),
                ("prepare", Ok(Value::Null)),
                tab(),
                ("watchClick", Ok(json!(true))),
                ("send click", Err(EXTENSION_FRAME_DENIED)),
                ("clickReceipt", Ok(json!(confirmed))),
            ];
            if confirmed {
                script.push(tab());
            }
            let outcome = ScriptedPage::new(script).run("click", json!({"target": "#go"}));
            if confirmed {
                assert_eq!(
                    outcome,
                    Ok(json!("clicked #go — now at http://127.0.0.1/fixture"))
                );
            } else {
                assert!(
                    outcome
                        .unwrap_err()
                        .contains("click outcome could not be confirmed")
                );
            }
        }
    }

    #[test]
    fn waits_use_the_main_page_and_ignore_missing_observations() {
        let page = ScriptedPage::new([
            ("evaluate", Err("Execution context was destroyed")),
            ("evaluate", Err(EXTENSION_FRAME_DENIED)),
            tab(),
            ("probe", Ok(json!(false))),
        ]);
        assert_eq!(
            page.run("wait_for", json!({"selector": "#q", "gone": true})),
            Ok(json!("`#q` is gone"))
        );

        let page = ScriptedPage::new([
            ("evaluate", Err(EXTENSION_FRAME_DENIED)),
            tab(),
            ("settle", Ok(json!(true))),
        ]);
        assert_eq!(
            page.run("wait_stable", json!({"quiet_ms": 25, "timeout_ms": 200})),
            Ok(json!("main page DOM is stable"))
        );
    }
}
