//! Per-tab HTTP settings and the debugger commands that apply them.

use crate::debugger::BrowserDebugger;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::lock::Mutex;
use hrafn_proto::Request;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct HttpSettings {
    headers: RefCell<Option<Map<String, Value>>>,
    overrides: RefCell<Vec<Rc<Override>>>,
    applying: Mutex<()>,
}

pub(crate) enum Command<'a> {
    ListHeaders,
    SetHeader(&'a str, &'a str),
    RemoveHeader(&'a str),
    ClearHeaders,
    ListOverrides,
    AddOverride(Override),
    ClearOverrides,
}

pub(crate) struct Override {
    pattern: String,
    status: u16,
    content_type: String,
    body: String,
}

impl<'a> Command<'a> {
    pub(crate) fn decode(request: &'a Request) -> Result<Self, String> {
        let args = &request.args;
        let action = args["action"].as_str().unwrap_or("list");
        if request.cmd == "headers" {
            return Ok(match action {
                "add" => {
                    let (Some(name), Some(value)) = (args["name"].as_str(), args["value"].as_str())
                    else {
                        return Err("usage: headers add <name> <value>".into());
                    };
                    Self::SetHeader(name, value)
                }
                "remove" => Self::RemoveHeader(args["name"].as_str().unwrap_or("")),
                "clear" => Self::ClearHeaders,
                _ => Self::ListHeaders,
            });
        }
        Ok(match action {
            "add" => {
                let pattern = args["pattern"]
                    .as_str()
                    .filter(|pattern| !pattern.is_empty())
                    .ok_or("give a URL pattern, e.g. '*/api/items*'")?;
                let status = args["status"].as_u64().unwrap_or(200);
                if !(100..=599).contains(&status) {
                    return Err("status must be an HTTP status code from 100 to 599".into());
                }
                Self::AddOverride(Override {
                    pattern: pattern.into(),
                    status: status as u16,
                    content_type: args["content_type"]
                        .as_str()
                        .unwrap_or("application/json")
                        .into(),
                    body: args["body"].as_str().unwrap_or("").into(),
                })
            }
            "clear" => Self::ClearOverrides,
            _ => Self::ListOverrides,
        })
    }
}

impl HttpSettings {
    pub(crate) fn describe(&self, command: &Command<'_>) -> Option<String> {
        match command {
            Command::ListHeaders => {
                let headers = self.headers.borrow();
                Some(
                    match headers.as_ref().filter(|headers| !headers.is_empty()) {
                        Some(headers) => headers
                            .iter()
                            .map(|(name, value)| {
                                format!("{name}: {}", value.as_str().unwrap_or(""))
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                        None => "no extra headers".into(),
                    },
                )
            }
            Command::ListOverrides => {
                let rules = self.overrides.borrow();
                Some(if rules.is_empty() {
                    "no overrides".into()
                } else {
                    rules
                        .iter()
                        .map(|rule| {
                            format!(
                                "{}  -> {} {} ({} bytes)",
                                rule.pattern,
                                rule.status,
                                rule.content_type,
                                rule.body.len()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            _ => None,
        }
    }

    pub(crate) async fn update(
        &self,
        browser: &impl BrowserDebugger,
        command: Command<'_>,
        check_session: impl Fn() -> Result<(), String>,
    ) -> Result<String, String> {
        // Fetch events can arrive while the browser is acknowledging a rule
        // change. Matching waits for the change to commit or fail.
        let _applying = self.applying.lock().await;
        check_session()?;
        match command {
            Command::AddOverride(rule) => {
                let message = format!(
                    "requests matching {} now get the fake response",
                    rule.pattern
                );
                let mut next = self.overrides.borrow().clone();
                next.retain(|saved| saved.pattern != rule.pattern);
                next.push(Rc::new(rule));
                apply_overrides(browser, &next).await?;
                check_session()?;
                self.overrides.replace(next);
                Ok(message)
            }
            Command::ClearOverrides => {
                if !self.overrides.borrow().is_empty() {
                    apply_overrides(browser, &[]).await?;
                    check_session()?;
                    self.overrides.borrow_mut().clear();
                }
                Ok("removed all overrides".into())
            }
            command => {
                let mut next = self.headers.borrow().clone().unwrap_or_default();
                let message = match command {
                    Command::SetHeader(name, value) => {
                        next.insert(name.into(), json!(value));
                        format!("every request from this tab now sends {name}")
                    }
                    Command::RemoveHeader(name) => {
                        if next.remove(name).is_some() {
                            format!("removed {name}")
                        } else {
                            return Ok(format!("{name} was not set"));
                        }
                    }
                    Command::ClearHeaders => {
                        next.clear();
                        "cleared extra headers".into()
                    }
                    _ => unreachable!("listing is handled before updating settings"),
                };
                apply_headers(browser, &next).await?;
                check_session()?;
                self.headers.replace(Some(next));
                Ok(message)
            }
        }
    }

    pub(crate) async fn restore(&self, browser: &impl BrowserDebugger) -> Result<(), String> {
        let _applying = self.applying.lock().await;
        let headers = self.headers.borrow().clone();
        if let Some(headers) = headers {
            apply_headers(browser, &headers).await?;
        }
        let overrides = self.overrides.borrow().clone();
        if !overrides.is_empty() {
            apply_overrides(browser, &overrides).await?;
        }
        Ok(())
    }

    pub(crate) async fn respond(
        &self,
        browser: &impl BrowserDebugger,
        event: &Value,
        check_session: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let url = event["request"]["url"].as_str().unwrap_or("");
        let id = &event["requestId"];
        let hit = {
            let _applying = self.applying.lock().await;
            check_session()?;
            self.overrides
                .borrow()
                .iter()
                .find(|rule| crate::glob::matches(&rule.pattern, url))
                .cloned()
        };
        if let Some(rule) = hit {
            browser
                .send(
                    "Fetch.fulfillRequest",
                    json!({
                        "requestId": id,
                        "responseCode": rule.status,
                        "responseHeaders": [
                            {"name": "Content-Type", "value": rule.content_type},
                            {"name": "Access-Control-Allow-Origin", "value": "*"}
                        ],
                        "body": STANDARD.encode(rule.body.as_bytes())
                    }),
                )
                .await?;
        } else {
            browser
                .send("Fetch.continueRequest", json!({"requestId": id}))
                .await?;
        }
        Ok(())
    }
}

async fn apply_headers(
    browser: &impl BrowserDebugger,
    headers: &Map<String, Value>,
) -> Result<(), String> {
    browser
        .send("Network.setExtraHTTPHeaders", json!({"headers": headers}))
        .await?;
    Ok(())
}

async fn apply_overrides(
    browser: &impl BrowserDebugger,
    rules: &[Rc<Override>],
) -> Result<(), String> {
    if rules.is_empty() {
        browser.send("Fetch.disable", json!({})).await?;
    } else {
        let patterns: Vec<_> = rules
            .iter()
            .map(|rule| json!({"urlPattern": rule.pattern, "requestStage": "Request"}))
            .collect();
        browser
            .send("Fetch.enable", json!({"patterns": patterns}))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::debugger::Tab;
    use futures_util::FutureExt;
    use std::cell::Cell;
    use std::future::{Future, poll_fn};
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    #[derive(Clone, Default)]
    struct Debugger {
        calls: Rc<RefCell<Vec<(String, Value)>>>,
        rejects: Rc<Cell<Option<&'static str>>>,
        waiting: Rc<Cell<bool>>,
    }

    impl BrowserDebugger for Debugger {
        async fn connect(&self) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push(("connect".into(), Value::Null));
            Ok(())
        }

        async fn initialize(&self) -> Result<(), String> {
            Ok(())
        }

        async fn disconnect(&self) -> Result<(), String> {
            Ok(())
        }

        async fn send(&self, method: &str, args: Value) -> Result<Value, String> {
            self.calls.borrow_mut().push((method.into(), args));
            if method == "Fetch.enable" {
                poll_fn(|_| {
                    if self.waiting.get() {
                        Poll::Pending
                    } else {
                        Poll::Ready(())
                    }
                })
                .await;
            }
            if self.rejects.get() == Some(method) {
                return Err(format!("{method} rejected"));
            }
            Ok(Value::Null)
        }

        async fn wait_to_reattach(&self) {}
    }

    fn request(cmd: &str, args: Value) -> Request {
        Request {
            id: 1,
            cmd: cmd.into(),
            args,
            tab: None,
        }
    }

    fn run(tab: &Tab, browser: &Debugger, cmd: &str, args: Value) -> Result<String, String> {
        tab.http_command(browser, &request(cmd, args))
            .now_or_never()
            .unwrap()
    }

    #[test]
    fn listing_is_read_only_and_a_rejected_edit_keeps_applied_headers() {
        let tab = Rc::new(Tab::default());
        let browser = Debugger::default();
        let edit = |value| json!({"action": "add", "name": "X-Fixture", "value": value});

        assert_eq!(
            run(&tab, &browser, "headers", json!({})).unwrap(),
            "no extra headers"
        );
        assert!(browser.calls.borrow().is_empty());
        run(&tab, &browser, "headers", edit("existing")).unwrap();

        browser.rejects.set(Some("Network.setExtraHTTPHeaders"));
        assert!(run(&tab, &browser, "headers", edit("rejected")).is_err());
        assert_eq!(
            run(&tab, &browser, "headers", json!({})).unwrap(),
            "X-Fixture: existing"
        );
        assert_eq!(browser.calls.borrow().len(), 3);

        browser.rejects.set(None);
        tab.restore_http(&browser).now_or_never().unwrap().unwrap();
        let calls = browser.calls.borrow();
        assert_eq!(
            calls.last().unwrap().1,
            json!({"headers": {"X-Fixture": "existing"}})
        );
    }

    #[test]
    fn override_precedence_is_tab_local_and_restored_after_attach() {
        let tab = Rc::new(Tab::default());
        let other_tab = Rc::new(Tab::default());
        let browser = Debugger::default();
        let event = json!({"requestId": "1", "request": {"url": "http://127.0.0.1/api/test"}});
        let rule = |pattern, status| json!({"action": "add", "pattern": pattern, "status": status, "body": "fixture"});

        run(&tab, &browser, "override", rule("*/api/test", 201)).unwrap();
        run(&tab, &browser, "override", rule("*/api/*", 202)).unwrap();
        tab.clone()
            .paused_http_request(browser.clone(), event.clone())
            .now_or_never()
            .unwrap()
            .unwrap();
        assert_eq!(
            browser.calls.borrow().last().unwrap().1["responseCode"],
            201
        );
        run(&tab, &browser, "override", rule("*/api/test", 203)).unwrap();
        tab.clone()
            .paused_http_request(browser.clone(), event.clone())
            .now_or_never()
            .unwrap()
            .unwrap();
        assert_eq!(
            browser.calls.borrow().last().unwrap().1["responseCode"],
            202
        );

        other_tab
            .paused_http_request(browser.clone(), event.clone())
            .now_or_never()
            .unwrap()
            .unwrap();
        assert_eq!(
            browser.calls.borrow().last().unwrap().0,
            "Fetch.continueRequest"
        );
        tab.restore_http(&browser).now_or_never().unwrap().unwrap();
        let calls = browser.calls.borrow();
        let (method, args) = calls.last().unwrap();
        assert_eq!(method, "Fetch.enable");
        assert_eq!(args["patterns"][0]["urlPattern"], "*/api/*");
        assert_eq!(args["patterns"][1]["urlPattern"], "*/api/test");
    }

    #[test]
    fn a_paused_request_waits_until_a_rule_change_finishes() {
        let tab = Rc::new(Tab::default());
        let browser = Debugger::default();
        let request = request(
            "override",
            json!({"action": "add", "pattern": "*/api/test", "status": 201}),
        );
        let event = json!({"requestId": "1", "request": {"url": "http://127.0.0.1/api/test"}});
        browser.waiting.set(true);
        let mut update = pin!(tab.http_command(&browser, &request));
        let mut response = pin!(tab.clone().paused_http_request(browser.clone(), event));
        let cx = &mut Context::from_waker(Waker::noop());

        assert!(update.as_mut().poll(cx).is_pending());
        assert!(response.as_mut().poll(cx).is_pending());
        assert_eq!(browser.calls.borrow().len(), 2);

        browser.waiting.set(false);
        assert!(matches!(update.as_mut().poll(cx), Poll::Ready(Ok(_))));
        assert_eq!(response.as_mut().poll(cx), Poll::Ready(Ok(())));
        assert_eq!(
            browser.calls.borrow().last().unwrap().1["responseCode"],
            201
        );
    }

    #[test]
    fn a_detached_session_cannot_commit_rules_or_answer_its_paused_request() {
        let tab = Rc::new(Tab::default());
        let browser = Debugger::default();
        let request = request(
            "override",
            json!({"action": "add", "pattern": "*/api/test", "status": 201}),
        );
        let event = json!({"requestId": "1", "request": {"url": "http://127.0.0.1/api/test"}});
        browser.waiting.set(true);
        let mut update = pin!(tab.http_command(&browser, &request));
        let mut response = pin!(tab.clone().paused_http_request(browser.clone(), event));
        let cx = &mut Context::from_waker(Waker::noop());
        assert!(update.as_mut().poll(cx).is_pending());
        assert!(response.as_mut().poll(cx).is_pending());

        tab.detached();
        browser.waiting.set(false);
        assert!(matches!(update.as_mut().poll(cx), Poll::Ready(Err(_))));
        assert!(matches!(response.as_mut().poll(cx), Poll::Ready(Err(_))));
        assert_eq!(browser.calls.borrow().len(), 2);
        assert_eq!(
            run(&tab, &browser, "override", json!({})).unwrap(),
            "no overrides"
        );
    }
}
