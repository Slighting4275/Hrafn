//! Page command policy shared by the debugger and the isolated main page.

use hrafn_proto::Request;
use hrafn_proto::command::{Click, Condition, TargetPoint, WaitFor, WaitStable};
use serde_json::{Value, json};
use std::cell::Cell;
use std::future::Future;

pub(crate) const DEFAULT_MAX_CHARS: usize = 30_000;
pub(crate) const EXTENSION_FRAME_DENIED: &str =
    "Cannot access a chrome-extension:// URL of different extension";
pub(crate) const PAGE_FALLBACK_NOTICE: &str = "The debugger is not available on this page (Firefox gives extensions none; in Chromium another extension's frame can block it). Use page text and CSS selectors for main-page controls.";
/// Firefox and its relatives give extensions no debugger API, so Hrafn works
/// through page scripts there. Commands that need the debugger say so.
pub(crate) const NO_DEBUGGER: &str = "this browser gives extensions no debugger";

const DOCUMENT_CHANGED: &str = "the web page changed before Hrafn could act";
const NO_DEBUGGER_HELP: &str = "Available here: status, tabs, open, navigate, back, forward, reload, tab, \
read (page text), html, click/type/focus/select by CSS selector, wait-for, eval, screenshot (visible area), cookies.";

pub(crate) trait PageAdapter {
    fn has_debugger(&self) -> bool;
    async fn check_debugger(&self) -> Result<(), String>;
    async fn debugger_command(&self, request: &Request) -> Result<Value, String>;
    async fn evaluate(&self, expression: &str) -> Result<Value, String>;
    async fn main_world_eval(&self, code: &str) -> Result<Value, String>;
    async fn capture_visible_tab(&self) -> Result<String, String>;
    async fn tab_info(&self) -> Result<Value, String>;
    async fn main_page_action(
        &self,
        url: &str,
        command: &str,
        args: &Value,
    ) -> Result<Value, String>;
    async fn move_pointer_to(&self, target: &TargetPoint<'_>)
    -> Result<(f64, f64, String), String>;
    /// Dispatch the click without reattaching or retrying any input event.
    async fn send_click_once(&self, x: f64, y: f64, button: &str, count: u32)
    -> Result<(), String>;
    fn network_activity(&self) -> (usize, f64);
    async fn wait_for_stability_change(&self, ms: i32);
    fn now(&self) -> f64;
    async fn pause(&self, ms: i32);
}

/// Per-tab command state. A pending click holds the guard through either dispatch
/// path and any confirmation.
#[derive(Default)]
pub(crate) struct Commands {
    clicking: Cell<bool>,
    click_seq: Cell<u64>,
}

impl Commands {
    pub(crate) async fn execute(
        &self,
        browser: &impl PageAdapter,
        request: &Request,
    ) -> Result<Value, String> {
        let cmd = request.cmd.as_str();
        let has_debugger = browser.has_debugger();
        let result = match cmd {
            "eval" if !has_debugger => {
                return browser.main_world_eval(&arg_str(request, "code")?).await;
            }
            "screenshot" if !has_debugger => return visible_screenshot(browser, request).await,
            WaitFor::NAME => wait_for(browser, has_debugger, WaitFor::decode(&request.args)?).await,
            WaitStable::NAME => {
                wait_stable(browser, has_debugger, WaitStable::decode(&request.args)).await
            }
            _ => match FallbackCommand::from_name(cmd) {
                Some(command) => {
                    self.with_fallback(browser, request, command, has_debugger)
                        .await
                }
                None => browser.debugger_command(request).await,
            },
        };
        result.map_err(|error| {
            if !has_debugger && error.contains(NO_DEBUGGER) {
                format!("`{cmd}` needs the debugger, and {NO_DEBUGGER}. {NO_DEBUGGER_HELP}")
            } else {
                error
            }
        })
    }

    async fn with_fallback(
        &self,
        browser: &impl PageAdapter,
        request: &Request,
        command: FallbackCommand,
        has_debugger: bool,
    ) -> Result<Value, String> {
        let _guard = matches!(command, FallbackCommand::Click)
            .then(|| ClickGuard::acquire(&self.clicking))
            .transpose()?;
        // The debugger can stay attached when an extension frame is inserted.
        // Check access before a command that might change the page.
        if debugger_value(has_debugger, browser.check_debugger())
            .await?
            .is_none()
        {
            return page_fallback(browser, request, command).await;
        }
        match command {
            FallbackCommand::Click => click_with_debugger(browser, request, &self.click_seq).await,
            _ => browser.debugger_command(request).await,
        }
    }
}

struct ClickGuard<'a>(&'a Cell<bool>);

impl<'a> ClickGuard<'a> {
    fn acquire(clicking: &'a Cell<bool>) -> Result<Self, String> {
        if clicking.replace(true) {
            Err("a click is already in progress on this tab".into())
        } else {
            Ok(Self(clicking))
        }
    }
}

impl Drop for ClickGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

async fn debugger_value<T>(
    has_debugger: bool,
    action: impl Future<Output = Result<T, String>>,
) -> Result<Option<T>, String> {
    if has_debugger {
        debugger_result(action.await)
    } else {
        Ok(None)
    }
}

/// A missing value means the browser permits only the main-page adapter.
fn debugger_result<T>(result: Result<T, String>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if debugger_unavailable(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Errors that mean "use the main-page adapter": the browser has no debugger API
/// (Firefox), or another extension's frame blocks it (Chromium).
fn debugger_unavailable(error: &str) -> bool {
    error.contains(NO_DEBUGGER)
        || error.starts_with(EXTENSION_FRAME_DENIED)
        || error
            .split_once(": ")
            .is_some_and(|(_, reason)| reason == EXTENSION_FRAME_DENIED)
}

async fn click_with_debugger(
    browser: &impl PageAdapter,
    request: &Request,
    click_seq: &Cell<u64>,
) -> Result<Value, String> {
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
            let id = click_seq.get().wrapping_add(1);
            click_seq.set(id);
            let args = json!({"id": id.to_string(), "x": x, "y": y});
            if browser.main_page_action(url, "watchClick", &args).await == Ok(json!(true)) {
                receipt = Some((url.to_owned(), args));
            }
        }
    }

    // Once dispatch begins, a lost debugger reply gives no guarantee that the
    // input was delivered. Observe the receipt and never retry or fall back here.
    let dispatched = browser.send_click_once(x, y, button, count).await;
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

async fn visible_screenshot(
    browser: &impl PageAdapter,
    request: &Request,
) -> Result<Value, String> {
    if arg(request, "target").is_string() || arg(request, "full").as_bool().unwrap_or(false) {
        return Err(format!(
            "element and full-page screenshots need the debugger, and {NO_DEBUGGER}. A plain `hrafn screenshot` captures the visible area."
        ));
    }
    let data = browser.capture_visible_tab().await?;
    let dpr = browser
        .main_world_eval("window.devicePixelRatio")
        .await
        .ok()
        .and_then(|value| value.as_f64())
        .unwrap_or(1.0);
    Ok(json!({"data": data, "dpr": dpr, "origin": [0.0, 0.0]}))
}

async fn wait_for(
    browser: &impl PageAdapter,
    has_debugger: bool,
    wait: WaitFor<'_>,
) -> Result<Value, String> {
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
    let start = browser.now();
    let end = start + wait.timeout_ms;
    let probe_args = wait.probe_args();
    loop {
        let result = match debugger_value(has_debugger, browser.evaluate(&expr)).await {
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
        let now = browser.now();
        let remaining = end - now;
        if remaining <= 0.0 {
            return Err(format!(
                "timed out waiting for {what}{}",
                if gone { " to go away" } else { "" }
            ));
        }
        // Poll quickly for common immediate DOM changes, then back off on long waits.
        let interval = if now - start < 1000.0 { 25.0 } else { 150.0 };
        browser.pause(remaining.min(interval).ceil() as i32).await;
    }
}

async fn wait_stable(
    browser: &impl PageAdapter,
    has_debugger: bool,
    wait: WaitStable,
) -> Result<Value, String> {
    let quiet = wait.quiet_ms;
    let end = browser.now() + wait.timeout_ms;
    loop {
        let mut interval: f64 = 100.0;
        match debugger_value(has_debugger, browser.evaluate("document.readyState")).await {
            Ok(Some(ready)) => {
                let (pending, last) = browser.network_activity();
                let idle = browser.now() - last;
                if ready == "complete" && pending == 0 {
                    if idle >= quiet {
                        return Ok(json!("page is stable"));
                    }
                    // There is no benefit in waiting a full poll after the quiet period ends.
                    interval = interval.min(quiet - idle);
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
        let remaining = end - browser.now();
        if remaining <= 0.0 {
            return Err("page did not settle before the timeout".into());
        }
        browser.wait_for_stability_change(remaining.min(interval).ceil() as i32).await;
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
    use crate::debugger::Tab;
    use futures_util::FutureExt;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::future::pending;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    type Reply = (&'static str, Result<Value, &'static str>);

    struct ScriptedPage {
        has_debugger: bool,
        hold_click_reply: Cell<bool>,
        replies: RefCell<VecDeque<Reply>>,
        time: Cell<f64>,
        last_network_activity: Cell<f64>,
        network_finishes_at: Option<f64>,
    }

    impl ScriptedPage {
        fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
            Self {
                has_debugger: true,
                hold_click_reply: Cell::new(false),
                replies: RefCell::new(replies.into_iter().collect()),
                time: Cell::new(1000.0),
                last_network_activity: Cell::new(0.0),
                network_finishes_at: None,
            }
        }

        fn without_debugger(replies: impl IntoIterator<Item = Reply>) -> Self {
            Self {
                has_debugger: false,
                ..Self::new(replies)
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
            let tab = Tab::default();
            let request = request(cmd, args);
            let response = tab.page.execute(self, &request).now_or_never().unwrap();
            assert!(self.replies.borrow().is_empty());
            response
        }
    }

    fn request(cmd: &str, args: Value) -> Request {
        Request {
            id: 1,
            tab: Some(7),
            cmd: cmd.into(),
            args,
        }
    }

    impl PageAdapter for ScriptedPage {
        fn has_debugger(&self) -> bool {
            self.has_debugger
        }

        async fn check_debugger(&self) -> Result<(), String> {
            self.reply("check").map(|_| ())
        }

        async fn debugger_command(&self, request: &Request) -> Result<Value, String> {
            self.reply(&format!("debugger:{}", request.cmd))
        }

        async fn evaluate(&self, _: &str) -> Result<Value, String> {
            self.reply("evaluate")
        }

        async fn main_world_eval(&self, code: &str) -> Result<Value, String> {
            self.reply(&format!("main eval:{code}"))
        }

        async fn capture_visible_tab(&self) -> Result<String, String> {
            self.reply("capture")
                .map(|value| value.as_str().unwrap().to_owned())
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
            let reply = self.reply(command);
            if command == "click" && self.hold_click_reply.get() {
                pending::<()>().await;
            }
            reply
        }

        async fn move_pointer_to(&self, _: &TargetPoint<'_>) -> Result<(f64, f64, String), String> {
            self.reply("prepare").map(|_| (5.0, 10.0, "#go".into()))
        }

        async fn send_click_once(
            &self,
            x: f64,
            y: f64,
            button: &str,
            count: u32,
        ) -> Result<(), String> {
            assert_eq!((x, y, button, count), (5.0, 10.0, "left", 1));
            self.reply("send click").map(|_| ())
        }

        fn network_activity(&self) -> (usize, f64) {
            if let Some(finish) = self.network_finishes_at {
                return if self.now() < finish { (1, 1000.0) } else { (0, finish) };
            }
            (0, self.last_network_activity.get())
        }

        async fn wait_for_stability_change(&self, ms: i32) {
            let now = self.now();
            let deadline = now + f64::from(ms);
            let wake = self.network_finishes_at.filter(|finish| *finish > now);
            self.time.set(wake.map_or(deadline, |finish| finish.min(deadline)));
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
        let page = ScriptedPage::without_debugger([tab(), ("click", Ok(Value::Null)), tab()]);
        assert!(
            page.run(
                "click",
                json!({"target": "#go", "at": null, "count": 1, "button": "left"})
            )
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("clicked #go")
        );

        let page = ScriptedPage::without_debugger([tab(), ("read", Ok(json!("Page text")))]);
        let read = page.run("read", json!({"mode": "both"})).unwrap();
        assert_eq!(read["text"], "Page text");
        assert_eq!(read["notice"], PAGE_FALLBACK_NOTICE);

        // A wrapped error (the attach path prefixes context) still counts.
        let page = ScriptedPage::new([
            (
                "check",
                Err("could not attach: this browser gives extensions no debugger"),
            ),
            tab(),
            ("html", Ok(json!("<p>hi</p>"))),
        ]);
        assert_eq!(
            page.run("html", json!({"target": "p"})),
            Ok(json!("<p>hi</p>"))
        );
    }

    #[test]
    fn commands_select_firefox_specific_paths_and_keep_debugger_guidance() {
        let page = ScriptedPage::without_debugger([("main eval:2 + 2", Ok(json!(4)))]);
        assert_eq!(page.run("eval", json!({"code": "2 + 2"})), Ok(json!(4)));

        let page = ScriptedPage::without_debugger([
            ("capture", Ok(json!("aW1hZ2U="))),
            ("main eval:window.devicePixelRatio", Ok(json!(2.0))),
        ]);
        assert_eq!(
            page.run("screenshot", json!({})),
            Ok(json!({"data": "aW1hZ2U=", "dpr": 2.0, "origin": [0.0, 0.0]}))
        );

        let page = ScriptedPage::without_debugger([]);
        assert_eq!(
            page.run("screenshot", json!({"full": true})),
            Err(format!(
                "element and full-page screenshots need the debugger, and {NO_DEBUGGER}. A plain `hrafn screenshot` captures the visible area."
            ))
        );

        let page = ScriptedPage::without_debugger([("debugger:find", Err(NO_DEBUGGER))]);
        assert_eq!(
            page.run("find", json!({"query": "button"})),
            Err(format!(
                "`find` needs the debugger, and {NO_DEBUGGER}. {NO_DEBUGGER_HELP}"
            ))
        );
    }

    #[test]
    fn a_pending_fallback_click_blocks_another_click_on_the_same_tab() {
        let page = ScriptedPage::without_debugger([
            tab(),
            ("click", Ok(Value::Null)),
            tab(),
            ("click", Ok(Value::Null)),
            tab(),
        ]);
        let tab = Tab::default();
        let commands = &tab.page;
        let request = request("click", json!({"target": "#go"}));
        page.hold_click_reply.set(true);
        {
            let mut click = pin!(commands.execute(&page, &request));
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(click.as_mut().poll(&mut cx), Poll::Pending);
            assert_eq!(
                commands.execute(&page, &request).now_or_never(),
                Some(Err("a click is already in progress on this tab".into()))
            );
        }

        page.hold_click_reply.set(false);
        assert_eq!(
            commands.execute(&page, &request).now_or_never(),
            Some(Ok(json!("clicked #go — now at http://127.0.0.1/fixture")))
        );
        assert!(page.replies.borrow().is_empty());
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

    #[test]
    fn wait_for_detects_a_quick_change_on_the_next_probe() {
        let page = ScriptedPage::new([
            ("evaluate", Ok(json!(false))),
            ("evaluate", Ok(json!(true))),
        ]);
        assert_eq!(
            page.run("wait_for", json!({"selector": "#soon"})),
            Ok(json!("`#soon` is there"))
        );
        assert!(
            page.now() <= 1025.0,
            "quick match took {} ms",
            page.now() - 1000.0
        );
    }

    #[test]
    fn wait_for_does_not_sleep_past_a_short_deadline() {
        let page = ScriptedPage::new((0..4).map(|_| ("evaluate", Ok(json!(false)))));
        let tab = Tab::default();
        let request = request("wait_for", json!({"selector": "#absent", "timeout_ms": 35}));
        let result = tab.page.execute(&page, &request).now_or_never().unwrap();
        assert_eq!(result, Err("timed out waiting for `#absent`".into()));
        assert_eq!(page.now(), 1035.0);
    }

    #[test]
    fn wait_stable_respects_the_remaining_quiet_period() {
        let page = ScriptedPage::new([
            ("evaluate", Ok(json!("complete"))),
            ("evaluate", Ok(json!("complete"))),
        ]);
        page.last_network_activity.set(page.now());
        assert_eq!(
            page.run("wait_stable", json!({"quiet_ms": 65, "timeout_ms": 500})),
            Ok(json!("page is stable"))
        );
        assert_eq!(page.now(), 1065.0);
    }

    #[test]
    fn wait_stable_wakes_when_the_last_request_finishes() {
        let page = ScriptedPage {
            network_finishes_at: Some(1030.0),
            ..ScriptedPage::new([
                ("evaluate", Ok(json!("complete"))),
                ("evaluate", Ok(json!("complete"))),
            ])
        };
        assert_eq!(
            page.run("wait_stable", json!({"quiet_ms": 0, "timeout_ms": 500})),
            Ok(json!("page is stable"))
        );
        assert_eq!(page.now(), 1030.0);
    }

    #[test]
    fn wait_stable_returns_at_the_deadline_when_quiet_is_still_required() {
        let page = ScriptedPage::new([
            ("evaluate", Ok(json!("complete"))),
            ("evaluate", Ok(json!("complete"))),
        ]);
        page.last_network_activity.set(page.now());
        let error = page
            .run("wait_stable", json!({"quiet_ms": 250, "timeout_ms": 35}))
            .unwrap_err();
        assert!(error.contains("page did not settle before the timeout"));
        assert_eq!(page.now(), 1035.0);
    }
}
