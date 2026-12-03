//! Service-worker side: native port, debugger sessions, command handlers.

use crate::js::{self, call, from_js, get, now, sleep, to_js};
use crate::debugger::{BrowserDebugger, Recording, Tab, Tabs};
use crate::native::NativeValue;
use crate::navigation::{self, Load, ObservedTab};
use crate::page::{DEFAULT_MAX_CHARS, EXTENSION_FRAME_DENIED, NO_DEBUGGER, PAGE_FALLBACK_NOTICE, PageAdapter, arg, arg_str, bounded_text, js_str};
use crate::{ax, keys};
use futures_util::future::{Either, select};
use hrafn_proto::Request;
use hrafn_proto::command::TargetPoint;
use js_sys::{Array, Function, Reflect};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::pin::pin;
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;

const LOG_CAP: usize = 2000;

#[derive(Default)]
struct State {
    page_action: Option<Function>,
    main_eval: Option<Function>,
    tabs: Tabs,
    style_seq: u32,
}

/// Page-side recorder. It has to be JavaScript because it runs inside the page; it
/// only reports events to Rust (through the `__hrafnRecord` binding), which decides
/// what becomes a step.
const RECORDER_JS: &str = r#"(() => {
  if (window.__hrafnRecorder) return; window.__hrafnRecorder = true;
  const esc = (s) => (window.CSS && CSS.escape) ? CSS.escape(s) : s.replace(/"/g, '\\"');
  const sel = (e) => {
    if (!(e instanceof Element)) return null;
    if (e.id) return '#' + esc(e.id);
    for (const a of ['data-testid', 'name', 'aria-label']) {
      const v = e.getAttribute(a);
      if (v) return e.tagName.toLowerCase() + '[' + a + '="' + v.replace(/"/g, '\\"') + '"]';
    }
    const path = []; let n = e;
    while (n && n.nodeType === 1 && path.length < 6) {
      if (n.id) { path.unshift('#' + esc(n.id)); break; }
      let s = n.tagName.toLowerCase(); const p = n.parentElement;
      if (p) { const same = [...p.children].filter((c) => c.tagName === n.tagName);
        if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(n) + 1) + ')'; }
      path.unshift(s); n = p;
    }
    return path.join(' > ');
  };
  const send = (o) => { try { __hrafnRecord(JSON.stringify(o)); } catch (_) {} };
  const textLike = (t) => t && (t.tagName === 'TEXTAREA' || t.isContentEditable ||
    (t.tagName === 'INPUT' && !['checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'image'].includes(t.type)));
  addEventListener('click', (e) => { if (e.detail <= 1) send({ type: 'click', target: sel(e.target) }); }, true);
  addEventListener('dblclick', (e) => send({ type: 'dblclick', target: sel(e.target) }), true);
  addEventListener('input', (e) => { const t = e.target;
    if (textLike(t)) send({ type: 'type', target: sel(t), text: t.isContentEditable ? t.textContent : t.value }); }, true);
  addEventListener('change', (e) => { const t = e.target;
    if (t.tagName === 'SELECT') send({ type: 'select', target: sel(t), value: t.value }); }, true);
  addEventListener('keydown', (e) => {
    if (['Enter', 'Escape', 'Tab'].includes(e.key) && !e.ctrlKey && !e.altKey && !e.metaKey) send({ type: 'keys', combo: e.key });
  }, true);
})()"#;

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static AX_REPLY_KEYS: Array = ax::REPLY_KEYS.iter().copied().map(JsValue::from_str).collect();
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn browser_tab(tab: i64) -> Result<Rc<Tab>, String> {
    with(|state| state.tabs.get(tab)).ok_or_else(|| format!("there is no tab {tab} (see `hrafn tabs`)"))
}

fn closure1(f: impl FnMut(JsValue) + 'static) -> JsValue {
    Closure::<dyn FnMut(JsValue)>::new(f).into_js_value()
}

// ------------------------------------------------------------------ startup

#[wasm_bindgen]
pub fn start(page_action: Function, main_eval: Option<Function>) {
    with(|s| {
        s.page_action = Some(page_action);
        s.main_eval = main_eval;
    });
    // Debugger events: console and network logging.
    js::listen(
        &["chrome", "debugger", "onEvent"],
        Closure::<dyn FnMut(JsValue, JsValue, JsValue)>::new(|source: JsValue, method: JsValue, params: JsValue| {
            if let (Some(tab), Some(m)) = (get(&source, "tabId").as_f64(), method.as_string()) {
                on_cdp_event(tab as i64, &m, params);
            }
        })
        .into_js_value(),
    );
    js::listen(
        &["chrome", "debugger", "onDetach"],
        Closure::<dyn FnMut(JsValue, JsValue)>::new(|source: JsValue, _reason: JsValue| {
            if let Some(tab) = get(&source, "tabId").as_f64()
                && let Ok(session) = browser_tab(tab as i64)
            {
                session.detached();
            }
        })
        .into_js_value(),
    );
    js::listen(
        &["chrome", "tabs", "onUpdated"],
        Closure::<dyn FnMut(JsValue, JsValue, JsValue)>::new(|tab: JsValue, change: JsValue, _info: JsValue| {
            let status = get(&change, "status").as_string();
            let loading = status.as_deref() == Some("loading");
            let complete = status.as_deref() == Some("complete");
            let url_changed = get(&change, "url").is_string();
            if (loading || complete || url_changed)
                && let Some(tab) = tab.as_f64()
                && let Ok(session) = browser_tab(tab as i64)
            {
                if loading || url_changed {
                    session.note_load(loading);
                }
                if complete {
                    session.signal_readiness();
                }
            }
        }).into_js_value(),
    );
    js::listen(
        &["chrome", "tabs", "onRemoved"],
        closure1(|tab: JsValue| {
            if let Some(t) = tab.as_f64().map(|t| t as i64) {
                with(|s| s.tabs.close(t));
            }
        }),
    );
    js::listen(
        &["chrome", "tabs", "onReplaced"],
        Closure::<dyn FnMut(JsValue, JsValue)>::new(|_added: JsValue, removed: JsValue| {
            if let Some(id) = removed.as_f64() {
                with(|s| s.tabs.close(id as i64));
            }
        }).into_js_value(),
    );
    crate::native::start(handle);
}

async fn handle(request: Request) -> Result<NativeValue, String> {
    let discard_eval_result =
        request.cmd == "eval" && arg(&request, "discard_result").as_bool() == Some(true);
    if request.cmd == "eval" && has_debugger() {
        // An attached session already has a target. Tab lifetime events clear
        // it, so consecutive evaluations can avoid a redundant tabs.get.
        let tab = match with(|s| s.tabs.ready_target(request.tab)) {
            Some(tab) => tab,
            None => target_tab(&request).await?,
        };
        let reply = evaluate(tab, &arg_str(&request, "code")?).await?;
        // Keep the normal evaluation so rejected promises and results that
        // Chrome cannot return by value still fail. Quiet plans only need
        // the outcome, so skip forwarding a successful value to the host.
        if discard_eval_result && get(&reply, "exceptionDetails").is_undefined() {
            return Ok(NativeValue::Json(Value::Null));
        }
        if let Some(value) = browser_eval_value(&reply) {
            return Ok(NativeValue::Browser(value));
        }
        return decode_eval(reply).map(NativeValue::Json);
    }
    let value = dispatch(&request).await?;
    Ok(NativeValue::Json(if discard_eval_result { Value::Null } else { value }))
}

// ------------------------------------------------------------------ events

fn on_cdp_event(tab: i64, method: &str, params: JsValue) {
    // DOM nodes and network metadata can be large even for events we discard.
    if !matches!(method,
        "Page.frameNavigated" | "Runtime.consoleAPICalled" | "Runtime.exceptionThrown"
        | "Log.entryAdded" | "Network.requestWillBeSent" | "Network.responseReceived"
        | "Network.loadingFinished" | "Network.loadingFailed" | "Network.eventSourceMessageReceived"
        | "Runtime.bindingCalled" | "Fetch.requestPaused"
    ) {
        return;
    }
    let Ok(session) = browser_tab(tab) else {
        return;
    };
    let p = from_js(params);
    let t = now();
    if method == "Page.frameNavigated" && p["frame"].get("parentId").is_none() {
        session.navigated(&p["frame"]["url"], p["frame"]["loaderId"].as_str(), t);
        return;
    }
    match method {
        "Network.requestWillBeSent" => return session.update_network(|net| net.request(&p, t, LOG_CAP)),
        "Network.responseReceived" => return session.update_network(|net| net.response(&p, t)),
        "Network.loadingFinished" | "Network.loadingFailed" => {
            return session.update_network(|net| net.finished(&p, t));
        }
        _ => {}
    }
    session.data(|data| {
        let log = &mut data.log;
        let push = |q: &mut VecDeque<Value>, v: Value| {
            if q.len() >= LOG_CAP {
                q.pop_front();
            }
            q.push_back(v);
        };
        match method {
            "Runtime.consoleAPICalled" => {
                let text = p["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| match &a["value"] {
                        Value::String(s) => s.clone(),
                        Value::Null => a["description"].as_str().unwrap_or(a["type"].as_str().unwrap_or("")).to_string(),
                        v => v.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                push(&mut log.console, json!({"ts": t, "level": p["type"], "text": text}));
            }
            "Runtime.exceptionThrown" => {
                let d = &p["exceptionDetails"];
                let text = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("exception");
                push(&mut log.console, json!({"ts": t, "level": "error", "text": text}));
            }
            "Log.entryAdded" => {
                let e = &p["entry"];
                push(&mut log.console, json!({"ts": t, "level": e["level"], "text": e["text"], "url": e["url"]}));
            }
            "Network.eventSourceMessageReceived" => {
                let url = log.net.entries.iter().rev().find(|e| e["id"] == p["requestId"]).map(|e| e["url"].clone()).unwrap_or(Value::Null);
                push(&mut log.sse, json!({"ts": t, "id": p["requestId"], "url": url, "event": p["eventName"], "data": p["data"]}));
            }
            "Runtime.bindingCalled" if p["name"] == "__hrafnRecord" => {
                if let (Some(rec), Some(step)) = (
                    data.recording.as_mut(),
                    p["payload"].as_str().and_then(|j| serde_json::from_str::<Value>(j).ok()),
                ) {
                    crate::record::record_step(&mut rec.steps, step);
                }
            }
            _ => {}
        }
    });
    if method == "Fetch.requestPaused" {
        let reply = session.paused_http_request(ChromeDebugger(tab), p);
        spawn_local(async move {
            let _ = reply.await;
        });
    }
}

// ------------------------------------------------------------------ helpers

async fn raw_tab_info(tab: i64) -> Result<Value, String> {
    let reply = call(&["chrome", "tabs"], "get", vec![JsValue::from(tab as f64)]).await?;
    Ok(from_js(reply))
}

fn tab_summary(tab: &Value) -> Value {
    json!({"id": tab["id"], "title": tab["title"], "url": tab["url"], "status": tab["status"], "windowId": tab["windowId"]})
}

async fn tab_info(tab: i64) -> Result<Value, String> {
    Ok(tab_summary(&raw_tab_info(tab).await?))
}

/// The tab a command acts on: explicit, else current, else the focused window's active tab.
async fn target_tab(req: &Request) -> Result<i64, String> {
    let tab = if let Some(tab) = req.tab {
        tab_info(tab).await.map_err(|_| format!("there is no tab {tab} (see `hrafn tabs`)"))?;
        tab
    } else {
        let current = with(|s| s.tabs.current);
        if let Some(tab) = current {
            if tab_info(tab).await.is_ok() {
                return Ok(tab);
            }
            with(|s| s.tabs.close(tab));
        }
        let tabs = from_js(call(&["chrome", "tabs"], "query", vec![to_js(&json!({"active": true, "lastFocusedWindow": true}))]).await?);
        tabs[0]["id"].as_i64().ok_or("no tab is open")?
    };
    with(|s| s.tabs.track(tab));
    Ok(tab)
}

struct ChromeDebugger(i64);

impl ChromeDebugger {
    async fn send_js(&self, method: &str, params: Value) -> Result<JsValue, String> {
        if !has_debugger() {
            return Err(NO_DEBUGGER.into());
        }
        call(
            &["chrome", "debugger"],
            "sendCommand",
            vec![to_js(&json!({"tabId": self.0})), method.into(), to_js(&params)],
        ).await.map_err(|error| format!("{method}: {error}"))
    }
}

impl BrowserDebugger for ChromeDebugger {
    async fn connect(&self) -> Result<(), String> {
        let tab = self.0;
        if !has_debugger() {
            return Err(NO_DEBUGGER.into());
        }
        let url = tab_info(tab).await?["url"].as_str().unwrap_or("").to_owned();
        if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") || url == "about:blank" || url.is_empty()) {
            return Err(format!("the browser does not allow extensions to control this page ({url})"));
        }
        // Right after cross-site navigation the browser can refuse to attach for a moment.
        let mut last_error = String::new();
        for attempt in 0..8 {
            if attempt > 0 {
                sleep(300).await;
            }
            match call(&["chrome", "debugger"], "attach", vec![to_js(&json!({"tabId": tab})), "1.3".into()]).await {
                Ok(_) => return Ok(()),
                Err(e) if e.contains("Already attached") || e.contains("already attached") => return Ok(()),
                Err(e) if e == EXTENSION_FRAME_DENIED => return Err(format!("{e}. {PAGE_FALLBACK_NOTICE}")),
                Err(e) => last_error = e,
            }
        }
        Err(format!(
            "could not attach to tab {tab}: {last_error} (close DevTools on that tab if it is open; another extension's frame in the page can also block this)"
        ))
    }

    async fn initialize(&self) -> Result<(), String> {
        for domain in ["Page.enable", "Runtime.enable", "Network.enable", "Log.enable", "DOM.enable"] {
            self.send(domain, json!({})).await?;
        }
        let tab = browser_tab(self.0)?;
        tab.restore_http(self).await?;
        if tab.data(|data| data.recording.is_some()) {
            install_recorder(self.0).await?;
        }
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        call(&["chrome", "debugger"], "detach", vec![to_js(&json!({"tabId": self.0}))]).await?;
        Ok(())
    }

    async fn send(&self, method: &str, params: Value) -> Result<Value, String> {
        Ok(decode_cdp(method, self.send_js(method, params).await?))
    }

    async fn wait_to_reattach(&self) {
        sleep(200).await;
    }
}

fn decode_cdp(method: &str, reply: JsValue) -> Value {
    // A single JSON transfer avoids a Wasm boundary call for each field of
    // a browser tree or a structured evaluation result needed inside Rust.
    let bulk = match method {
        "Accessibility.getFullAXTree" | "Accessibility.queryAXTree" => {
            AX_REPLY_KEYS.with(|keys| js_sys::JSON::stringify_with_replacer(&reply, keys)).ok()
        }
        "Runtime.evaluate" if get(&get(&reply, "result"), "value").is_object() => {
            js_sys::JSON::stringify(&reply).ok()
        }
        _ => None,
    };
    if let Some(encoded) = bulk.and_then(|json| json.as_string())
        && let Ok(tree) = serde_json::from_str(&encoded)
    {
        return tree;
    }
    from_js(reply)
}

async fn attach(tab: i64) -> Result<(), String> {
    browser_tab(tab)?.attach(&ChromeDebugger(tab)).await
}

async fn cdp_raw(tab: i64, method: &str, params: Value) -> Result<Value, String> {
    ChromeDebugger(tab).send(method, params).await
}

async fn cdp(tab: i64, method: &str, params: Value) -> Result<Value, String> {
    browser_tab(tab)?.send(&ChromeDebugger(tab), method, params).await
}

struct ChromeTab {
    id: i64,
    state: Rc<Tab>,
}

impl ObservedTab for ChromeTab {
    async fn snapshot(&self) -> Result<Value, String> {
        raw_tab_info(self.id).await
    }

    fn load_revision(&self) -> u64 {
        self.state.load_revision()
    }

    fn now(&self) -> f64 {
        now()
    }

    async fn pause(&self, ms: i32) {
        sleep(ms).await;
    }
}

async fn wait_for_readiness(state: &Tab, ms: i32) {
    // Keep a timer as a fallback for missed browser events and the quiet deadline.
    let _ = select(state.readiness_notification(), pin!(sleep(ms))).await;
}

async fn wait_load(tab: i64, load: Load) -> Result<Value, String> {
    let browser = ChromeTab { id: tab, state: browser_tab(tab)? };
    let ready = navigation::wait_for_load(&browser, load, 60_000.0).await?;
    Ok(tab_summary(&ready))
}

async fn evaluate(tab: i64, expr: &str) -> Result<JsValue, String> {
    let debugger = ChromeDebugger(tab);
    let params = json!({"expression": expr, "returnByValue": true, "awaitPromise": true, "userGesture": true});
    browser_tab(tab)?.send_with(&debugger, params, async |params| {
        debugger.send_js("Runtime.evaluate", params).await
    }).await
}

fn browser_eval_value(reply: &JsValue) -> Option<JsValue> {
    if !get(reply, "exceptionDetails").is_undefined() {
        return None;
    }
    let value = get(&get(reply, "result"), "value");
    if !value.is_object() {
        return None;
    }
    // Chrome can emit escaped lone surrogates, which the Rust CLI cannot decode.
    // Leave those replies on the existing UTF-8 conversion path.
    let json = js_sys::JSON::stringify(&value).ok()?;
    (!json.includes("\\ud", 0)).then_some(value)
}

async fn eval(tab: i64, expr: &str) -> Result<Value, String> {
    decode_eval(evaluate(tab, expr).await?)
}

fn decode_eval(reply: JsValue) -> Result<Value, String> {
    let mut r = decode_cdp("Runtime.evaluate", reply);
    if let Some(d) = r.get("exceptionDetails") {
        let msg = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("exception").to_string();
        return Err(msg);
    }
    let res = r.as_object_mut().and_then(|fields| fields.remove("result"));
    Ok(match res {
        Some(Value::Object(mut fields)) => fields.remove("value")
            .or_else(|| fields.remove("description").filter(Value::is_string))
            .or_else(|| fields.remove("type"))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    })
}

/// Fresh accessibility tree for a tab; also stores the refs it hands out.
async fn read_tree(tab: i64, root: Option<i64>, max: usize) -> Result<ax::Rendered, String> {
    const PREVIEW_MAX_CHARS: usize = 256;

    let state = browser_tab(tab)?;
    state.attach(&ChromeDebugger(tab)).await?;
    let document = state.document();
    if root.is_none()
        && max <= PREVIEW_MAX_CHARS
        && state.data(|data| data.ax_preview_full_from.is_none_or(|limit| max < limit))
        && let Ok(preview) = cdp(tab, "Accessibility.getFullAXTree", json!({"depth": 2})).await
    {
        let nodes = preview["nodes"].as_array().map(Vec::as_slice).unwrap_or_default();
        let rendered = ax::render(nodes, None, max);
        if !rendered.incomplete {
            state.set_refs(document, rendered.refs.clone())?;
            return Ok(rendered);
        }
        // Larger previews also need the full snapshot on this document.
        if state.document() == document {
            state.data(|data| {
                data.ax_preview_full_from = Some(data.ax_preview_full_from.map_or(max, |limit| max.min(limit)));
            });
        }
    }
    let scoped = match root {
        Some(backend) => cdp(tab, "Accessibility.queryAXTree", json!({
            "backendNodeId": backend,
        })).await.ok(),
        None => None,
    };
    let reply = match scoped {
        Some(reply) if reply["nodes"].as_array().is_some_and(|nodes| {
            nodes.iter().any(|node| node["backendDOMNodeId"].as_i64() == root)
        }) => reply,
        // Older Chromium builds and nodes outside the accessibility tree can reject the query.
        _ => cdp(tab, "Accessibility.getFullAXTree", json!({})).await?,
    };
    let nodes = reply["nodes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let rendered = ax::render(nodes, root, max);
    state.set_refs(document, rendered.refs.clone())?;
    Ok(rendered)
}

/// A ref (`e12`) or CSS selector -> backend DOM node id.
async fn resolve(tab: i64, target: &str) -> Result<i64, String> {
    let is_ref = target.len() > 1 && target.starts_with('e') && target[1..].chars().all(|c| c.is_ascii_digit());
    if is_ref {
        return browser_tab(tab)?.resolve_ref(target)
            .ok_or_else(|| format!("unknown ref {target}: run `hrafn read` first (refs reset when the page changes)"));
    }
    let doc = cdp(tab, "DOM.getDocument", json!({"depth": 0})).await?;
    let root = doc["root"]["nodeId"].as_i64().ok_or("no document")?;
    let q = cdp(tab, "DOM.querySelector", json!({"nodeId": root, "selector": target})).await?;
    let node = q["nodeId"].as_i64().filter(|n| *n != 0).ok_or_else(|| format!("nothing matches `{target}`"))?;
    let d = cdp(tab, "DOM.describeNode", json!({"nodeId": node})).await?;
    d["node"]["backendNodeId"].as_i64().ok_or_else(|| "element has no id".into())
}

const WHEEL_SCROLL_END: &str = r#"((direction, cleanupMs) => {
  if (!('onscrollend' in document)) return null;
  const start = window.scrollY;
  return new Promise(resolve => {
    let sawWheel = false;
    const timer = setTimeout(() => finish(false), cleanupMs);
    function finish(completed) {
      clearTimeout(timer);
      window.removeEventListener('wheel', onWheel, true);
      document.removeEventListener('scrollend', onEnd);
      resolve(completed);
    }
    function onWheel(event) {
      if (event.isTrusted && event.deltaY * direction > 0) sawWheel = true;
    }
    function onEnd(event) {
      if (sawWheel && event.isTrusted && (window.scrollY - start) * direction > 0) finish(true);
    }
    window.addEventListener('wheel', onWheel, {capture: true, passive: true});
    document.addEventListener('scrollend', onEnd);
  });
})"#;

async fn scroll_wheel(tab: i64, direction: &str) -> Result<(), String> {
    const SETTLE_MS: i32 = 250;
    let metrics = cdp(tab, "Page.getLayoutMetrics", json!({})).await?;
    let width = metrics["cssLayoutViewport"]["clientWidth"].as_f64().unwrap_or(800.0);
    let height = metrics["cssLayoutViewport"]["clientHeight"].as_f64().unwrap_or(600.0);
    let sign = if direction == "up" { -1 } else { 1 };

    // Arm the watcher before input so an immediate scrollend cannot be missed.
    let watcher = cdp(tab, "Runtime.evaluate", json!({
        "expression": format!("{WHEEL_SCROLL_END}({sign}, {})", 2 * SETTLE_MS),
    })).await.ok();
    let promise = watcher.as_ref().and_then(|watch| watch["result"]["objectId"].as_str());
    let wheel = cdp(tab, "Input.dispatchMouseEvent", json!({
        "type": "mouseWheel", "x": width / 2.0, "y": height / 2.0,
        "deltaX": 0, "deltaY": f64::from(sign) * 0.8 * height,
    })).await;

    if let Some(id) = promise {
        if wheel.is_ok() {
            let completion = pin!(cdp_raw(tab, "Runtime.awaitPromise", json!({
                "promiseObjectId": id, "returnByValue": true,
            })));
            // Keep the deadline in the extension even if page timers are throttled.
            match select(completion, pin!(sleep(SETTLE_MS))).await {
                Either::Left((result, deadline))
                    if !result.as_ref().is_ok_and(|reply| reply["result"]["value"] == true) =>
                {
                    deadline.await;
                }
                _ => {}
            }
        }
        let _ = cdp_raw(tab, "Runtime.releaseObject", json!({"objectId": id})).await;
    } else if wheel.is_ok() {
        sleep(SETTLE_MS).await;
    }
    wheel.map(|_| ())
}

async fn object_id(tab: i64, backend: i64) -> Result<String, String> {
    let r = cdp(tab, "DOM.resolveNode", json!({"backendNodeId": backend})).await?;
    r["object"]["objectId"].as_str().map(String::from).ok_or_else(|| "element is gone".into())
}

async fn call_on(tab: i64, backend: i64, func: &str, args: Vec<Value>) -> Result<Value, String> {
    let oid = object_id(tab, backend).await?;
    let a: Vec<Value> = args.into_iter().map(|v| json!({"value": v})).collect();
    let r = cdp(tab, "Runtime.callFunctionOn", json!({"objectId": oid, "functionDeclaration": func, "arguments": a, "returnByValue": true})).await?;
    if let Some(d) = r.get("exceptionDetails") {
        return Err(d["exception"]["description"].as_str().unwrap_or("error").to_string());
    }
    Ok(r["result"]["value"].clone())
}

async fn center(tab: i64, backend: i64) -> Result<(f64, f64), String> {
    let _ = cdp(tab, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": backend})).await;
    let q = cdp(tab, "DOM.getContentQuads", json!({"backendNodeId": backend})).await?;
    let quad: Vec<f64> = q["quads"][0].as_array().ok_or("element is not visible")?.iter().filter_map(Value::as_f64).collect();
    if quad.len() != 8 {
        return Err("element is not visible".into());
    }
    let x = (quad[0] + quad[2] + quad[4] + quad[6]) / 4.0;
    let y = (quad[1] + quad[3] + quad[5] + quad[7]) / 4.0;
    Ok((x, y))
}

async fn mouse_btn(tab: i64, kind: &str, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
    cdp(tab, "Input.dispatchMouseEvent", mouse_event(kind, x, y, button, count)).await.map(|_| ())
}

fn mouse_event(kind: &str, x: f64, y: f64, button: &str, count: u32) -> Value {
    json!({"type": kind, "x": x, "y": y, "button": button, "clickCount": count})
}

#[derive(Clone, Copy)]
enum PointerMove {
    Unpressed,
    Dragging,
}

async fn move_pointer(tab: i64, x: f64, y: f64, movement: PointerMove) -> Result<(), String> {
    let mut event = json!({"type": "mouseMoved", "x": x, "y": y});
    if matches!(movement, PointerMove::Dragging) {
        event["buttons"] = json!(1);
        event["button"] = json!("left");
    }
    cdp(tab, "Input.dispatchMouseEvent", event).await.map(|_| ())
}

async fn resolve_point(tab: i64, point: &TargetPoint<'_>) -> Result<(f64, f64, String), String> {
    if let Some([x, y]) = point.coordinates()? {
        return Ok((x, y, format!("{x},{y}")));
    }
    let target = point.target()?;
    let b = resolve(tab, target).await?;
    let (x, y) = center(tab, b).await?;
    Ok((x, y, target.to_owned()))
}

async fn install_recorder(tab: i64) -> Result<(), String> {
    cdp_raw(tab, "Runtime.addBinding", json!({"name": "__hrafnRecord"})).await?;
    let r = cdp_raw(tab, "Page.addScriptToEvaluateOnNewDocument", json!({"source": RECORDER_JS})).await?;
    let id = r["identifier"].as_str().map(String::from);
    browser_tab(tab)?.data(|data| {
        if let Some(rec) = &mut data.recording {
            rec.script_id = id;
        }
    });
    cdp_raw(tab, "Runtime.evaluate", json!({"expression": RECORDER_JS})).await?;
    Ok(())
}

// ------------------------------------------------------------------ commands

async fn dispatch(r: &Request) -> Result<Value, String> {
    match r.cmd.as_str() {
        "status" => {
            let version = from_js(call(&["chrome", "runtime"], "getManifest", vec![]).await?)["version"].clone();
            let ua = get(&js::path(&["navigator"]), "userAgent").as_string().unwrap_or_default();
            Ok(json!({"extension": version, "browser": ua}))
        }
        "tabs" => {
            let cur = with(|s| s.tabs.current);
            let tabs = from_js(call(&["chrome", "tabs"], "query", vec![to_js(&json!({}))]).await?);
            Ok(Value::Array(
                tabs.as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| json!({"id": t["id"], "title": t["title"], "url": t["url"], "active": t["active"], "current": t["id"].as_i64() == cur}))
                    .collect(),
            ))
        }
        "open" => {
            let url = arg_str(r, "url")?;
            // Open blank, attach, then load: console and network logs then cover the
            // page from its very first request.
            // --background creates the tab inactive: the user's visible tab and focus stay put.
            let active = !arg(r, "background").as_bool().unwrap_or(false);
            let t = from_js(call(&["chrome", "tabs"], "create", vec![to_js(&json!({"url": "about:blank", "active": active}))]).await?);
            let id = t["id"].as_i64().ok_or("could not open a tab")?;
            with(|s| {
                s.tabs.track(id);
                s.tabs.current = Some(id);
            });
            if url == "about:blank" {
                return wait_load(id, Load::Current).await;
            }
            let _ = attach(id).await;
            let before = browser_tab(id)?.load_revision();
            call(&["chrome", "tabs"], "update", vec![JsValue::from(id as f64), to_js(&json!({"url": url}))]).await?;
            let is_web_page = url.split_once(':').is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
            });
            let load = if is_web_page { Load::OpenWebPage(before) } else { Load::Navigation(before) };
            wait_load(id, load).await
        }
        "switch" => {
            let id = arg(r, "id").as_i64().ok_or("missing tab id")?;
            let t = from_js(call(&["chrome", "tabs"], "update", vec![JsValue::from(id as f64), to_js(&json!({"active": true}))]).await?);
            let _ = call(&["chrome", "windows"], "update", vec![to_js(&t["windowId"]), to_js(&json!({"focused": true}))]).await;
            with(|s| {
                s.tabs.track(id);
                s.tabs.current = Some(id);
            });
            tab_info(id).await
        }
        "close" => {
            let id = match arg(r, "id").as_i64() {
                Some(i) => i,
                None => target_tab(r).await?,
            };
            call(&["chrome", "tabs"], "remove", vec![JsValue::from(id as f64)]).await?;
            with(|s| s.tabs.close(id));
            Ok(json!(format!("closed tab {id}")))
        }
        "detach" if !has_debugger() => Ok(json!("nothing to detach: this browser gives extensions no debugger")),
        "detach" => {
            let tab = target_tab(r).await?;
            browser_tab(tab)?.detach(&ChromeDebugger(tab)).await?;
            Ok(json!(format!("stopped debugging tab {tab}")))
        }
        "cookies" => cookies(r).await,
        "current_tab" => {
            let tab = target_tab(r).await?;
            tab_info(tab).await
        }
        _ => {
            let tab = target_tab(r).await?;
            browser_tab(tab)?.page.execute(&ChromePage(tab), r).await
        }
    }
}

/// Does this browser give extensions the debugger API? (Firefox does not.)
fn has_debugger() -> bool {
    !js::path(&["chrome", "debugger"]).is_undefined()
}

/// `eval` without the debugger: run the code in the page's own world. The page's
/// content security policy applies, as it does to the page's own scripts.
async fn main_world_eval(tab: i64, code: &str) -> Result<Value, String> {
    let func = with(|s| s.main_eval.clone()).ok_or("eval is unavailable: reload the Hrafn extension")?;
    let options = to_js(&json!({
        "target": {"tabId": tab, "frameIds": [0]},
        "world": "MAIN",
        "args": [code],
    }));
    Reflect::set(&options, &"func".into(), func.as_ref()).map_err(js::err_text)?;
    let result = from_js(call(&["chrome", "scripting"], "executeScript", vec![options]).await?);
    if let Some(error) = result[0]["result"]["error"].as_str() {
        return Err(error.to_string());
    }
    Ok(result[0]["result"]["value"].clone())
}

/// `screenshot` without the debugger: the visible part of the tab.
async fn capture_visible_tab(tab: i64) -> Result<String, String> {
    let t = from_js(call(&["chrome", "tabs"], "update", vec![JsValue::from(tab as f64), to_js(&json!({"active": true}))]).await?);
    // Give the browser a frame to show the tab it just switched to.
    sleep(150).await;
    let shot = call(&["chrome", "tabs"], "captureVisibleTab", vec![to_js(&t["windowId"]), to_js(&json!({"format": "png"}))])
        .await
        .map_err(|e| {
            if e.contains("activeTab") {
                // Firefox lets an extension capture tabs only with access to all
                // websites, which people grant (or not) when they add it.
                "Hrafn needs access to all websites for screenshots: open about:addons, click Hrafn, \
                 then Permissions, and turn on \"Access your data for all websites\"."
                    .to_string()
            } else {
                e
            }
        })?;
    let url = shot.as_string().ok_or("the browser returned no image")?;
    url.split_once("base64,").map(|(_, d)| d.to_owned()).ok_or_else(|| "the browser returned no image".into())
}

async fn main_page_action(tab: i64, url: &str, command: &str, args: &Value) -> Result<Value, String> {
    let action = with(|s| s.page_action.clone()).ok_or("main-page actions are unavailable")?;
    let options = to_js(&json!({
        "target": {"tabId": tab, "frameIds": [0]},
        "world": "ISOLATED",
        "injectImmediately": true,
        "args": [url, command, args],
    }));
    Reflect::set(&options, &"func".into(), action.as_ref()).map_err(js::err_text)?;
    let result = from_js(call(&["chrome", "scripting"], "executeScript", vec![options]).await?);
    if let Some(error) = result[0]["result"]["error"].as_str() {
        return Err(error.to_string());
    }
    result[0]["result"].get("value").cloned().ok_or_else(|| "the main page did not return a result".into())
}

struct ChromePage(i64);

impl PageAdapter for ChromePage {
    fn has_debugger(&self) -> bool {
        has_debugger()
    }

    async fn check_debugger(&self) -> Result<(), String> {
        cdp(self.0, "Runtime.evaluate", json!({"expression": "true", "returnByValue": true})).await?;
        Ok(())
    }

    async fn debugger_command(&self, request: &Request) -> Result<Value, String> {
        debugger_page_command(request, self.0).await
    }

    async fn evaluate(&self, expression: &str) -> Result<Value, String> {
        eval(self.0, expression).await
    }

    async fn main_world_eval(&self, code: &str) -> Result<Value, String> {
        main_world_eval(self.0, code).await
    }

    async fn capture_visible_tab(&self) -> Result<String, String> {
        capture_visible_tab(self.0).await
    }

    async fn tab_info(&self) -> Result<Value, String> {
        tab_info(self.0).await
    }

    async fn main_page_action(&self, url: &str, command: &str, args: &Value) -> Result<Value, String> {
        main_page_action(self.0, url, command, args).await
    }

    async fn move_pointer_to(&self, point: &TargetPoint<'_>) -> Result<(f64, f64, String), String> {
        let (x, y, target) = resolve_point(self.0, point).await?;
        browser_tab(self.0)?
            .with_unbuffered_input(&ChromeDebugger(self.0), move_pointer(self.0, x, y, PointerMove::Unpressed))
            .await?;
        Ok((x, y, target))
    }

    async fn send_click_once(&self, x: f64, y: f64, button: &str, count: u32) -> Result<(), String> {
        for n in 1..=count {
            for event in ["mousePressed", "mouseReleased"] {
                cdp_raw(self.0, "Input.dispatchMouseEvent", mouse_event(event, x, y, button, n)).await?;
            }
        }
        Ok(())
    }

    fn network_activity(&self) -> (usize, f64) {
        browser_tab(self.0).map(|state| state.data(|data| data.log.net.activity())).unwrap_or_default()
    }

    async fn wait_for_stability_change(&self, ms: i32) {
        match browser_tab(self.0) {
            Ok(state) => wait_for_readiness(&state, ms).await,
            Err(_) => sleep(ms).await,
        }
    }

    fn now(&self) -> f64 {
        now()
    }

    async fn pause(&self, ms: i32) {
        sleep(ms).await;
    }
}

async fn debugger_page_command(r: &Request, tab: i64) -> Result<Value, String> {
    match r.cmd.as_str() {
        "navigate" | "back" | "forward" | "reload" => {
            // Attach before loading so the logs cover the whole load. Pages the browser
            // won't let extensions debug (settings, the web store) still navigate.
            let _ = attach(tab).await;
            let mut args = vec![JsValue::from(tab as f64)];
            let method = match r.cmd.as_str() {
                "navigate" => {
                    let url = arg_str(r, "url")?;
                    args.push(to_js(&json!({"url": url})));
                    "update"
                }
                "back" => "goBack",
                "forward" => "goForward",
                _ => "reload",
            };
            let before = browser_tab(tab)?.load_revision();
            call(&["chrome", "tabs"], method, args).await?;
            wait_load(tab, Load::Navigation(before)).await
        }
        "read" => {
            let mode = arg(r, "mode").as_str().unwrap_or("both");
            let max = arg(r, "max_chars").as_u64().map(|m| m as usize).unwrap_or(DEFAULT_MAX_CHARS);
            let root = match arg(r, "ref").as_str() {
                Some(t) => Some(resolve(tab, t).await?),
                None => None,
            };
            let mut out = json!({});
            if mode != "text" {
                out["tree"] = json!(read_tree(tab, root, max).await?.tree);
            }
            if mode != "tree" {
                let text = match root {
                    Some(b) => call_on(tab, b, "function(){return this.innerText||this.textContent||''}", vec![]).await?,
                    None => eval(tab, "document.body ? document.body.innerText : ''").await?,
                };
                out["text"] = json!(bounded_text(&text, max));
            }
            Ok(out)
        }
        "find" => {
            let q = arg_str(r, "query")?.to_lowercase();
            let role = arg(r, "role").as_str().map(str::to_lowercase);
            let tree = read_tree(tab, None, usize::MAX).await?;
            Ok(Value::Array(
                tree.items
                    .into_iter()
                    .filter(|(_, ro, name)| name.to_lowercase().contains(&q) && role.as_ref().is_none_or(|w| &ro.to_lowercase() == w))
                    .map(|(rf, ro, name)| json!({"ref": rf, "role": ro, "name": name}))
                    .collect(),
            ))
        }
        "html" => {
            let b = resolve(tab, &arg_str(r, "target")?).await?;
            Ok(cdp(tab, "DOM.getOuterHTML", json!({"backendNodeId": b})).await?["outerHTML"].clone())
        }
        "hover" => {
            let point = TargetPoint::decode(&r.args, "target", "at");
            let (_, _, target) = ChromePage(tab).move_pointer_to(&point).await?;
            let info = tab_info(tab).await?;
            Ok(json!(format!("hovering over {target} — now at {}", info["url"].as_str().unwrap_or(""))))
        }
        "drag" => {
            let from = TargetPoint::decode(&r.args, "from", "from_at");
            let to = TargetPoint::decode(&r.args, "to", "to_at");
            browser_tab(tab)?.with_unbuffered_input(&ChromeDebugger(tab), async {
                let (x1, y1, from) = resolve_point(tab, &from).await?;
                let (x2, y2, to) = resolve_point(tab, &to).await?;
                let steps = arg(r, "steps").as_u64().unwrap_or(12).clamp(1, 200);
                // Reach the start point before pressing: no button is held yet.
                move_pointer(tab, x1, y1, PointerMove::Unpressed).await?;
                mouse_btn(tab, "mousePressed", x1, y1, "left", 1).await?;
                for i in 1..=steps {
                    let f = i as f64 / steps as f64;
                    move_pointer(tab, x1 + (x2 - x1) * f, y1 + (y2 - y1) * f, PointerMove::Dragging).await?;
                }
                mouse_btn(tab, "mouseReleased", x2, y2, "left", 1).await?;
                Ok(json!(format!("dragged {from} to {to}")))
            }).await
        }
        "diff" => {
            let tree = read_tree(tab, None, usize::MAX).await?.tree;
            let before = browser_tab(tab)?.data(|data| data.last_tree.replace(tree.clone()));
            let Some(before) = before else {
                return Ok(json!("(first read of this tab; run diff again after the page changes)"));
            };
            Ok(json!(ax::diff(&before, &tree)))
        }
        "style" => match arg(r, "action").as_str().unwrap_or("add") {
            "add" => {
                let css = arg_str(r, "css")?;
                let id = with(|s| {
                    s.style_seq += 1;
                    format!("s{}", s.style_seq)
                });
                eval(
                    tab,
                    &format!(
                        "(() => {{ const s = document.createElement('style'); s.dataset.hrafn = {}; s.textContent = {}; document.documentElement.appendChild(s); }})()",
                        js_str(&id),
                        js_str(&css)
                    ),
                )
                .await?;
                Ok(json!(format!("added style {id} (remove with: hrafn style remove {id})")))
            }
            "remove" => {
                let id = arg_str(r, "id")?;
                let n = eval(tab, &format!("(() => {{ const s = document.querySelector('style[data-hrafn=' + JSON.stringify({}) + ']'); if (s) s.remove(); return !!s; }})()", js_str(&id))).await?;
                if n == Value::Bool(true) { Ok(json!(format!("removed style {id}"))) } else { Err(format!("no style {id} on this page")) }
            }
            _ => {
                let n = eval(tab, "(() => { const all = document.querySelectorAll('style[data-hrafn]'); all.forEach((s) => s.remove()); return all.length; })()").await?;
                Ok(json!(format!("removed {n} style(s)")))
            }
        },
        "headers" | "override" => {
            let message = browser_tab(tab)?.http_command(&ChromeDebugger(tab), r).await?;
            Ok(json!(message))
        }
        "record" => match arg(r, "action").as_str().unwrap_or("status") {
            "start" => {
                attach(tab).await?;
                let url = tab_info(tab).await?["url"].as_str().unwrap_or("").to_string();
                browser_tab(tab)?.data(|data| data.recording = Some(Recording { start_url: url.clone(), ..Default::default() }));
                install_recorder(tab).await?;
                Ok(json!(format!("recording tab {tab} from {url}; stop with: hrafn record stop [plan-file]")))
            }
            "stop" => {
                let rec = browser_tab(tab)?.data(|data| data.recording.take()).ok_or("this tab is not being recorded")?;
                if let Some(id) = &rec.script_id {
                    let _ = cdp_raw(tab, "Page.removeScriptToEvaluateOnNewDocument", json!({"identifier": id})).await;
                }
                let _ = cdp_raw(tab, "Runtime.removeBinding", json!({"name": "__hrafnRecord"})).await;
                Ok(json!({"start_url": rec.start_url, "steps": rec.steps}))
            }
            _ => Ok(json!(match browser_tab(tab)?.data(|data| data.recording.as_ref().map(|r| r.steps.len())) {
                Some(n) => format!("recording tab {tab}: {n} step(s) so far"),
                None => "not recording".to_string(),
            })),
        },
        "focus" => {
            let b = resolve(tab, &arg_str(r, "target")?).await?;
            cdp(tab, "DOM.focus", json!({"backendNodeId": b})).await?;
            Ok(json!("focused"))
        }
        "type" => {
            let target = arg_str(r, "target")?;
            let text = arg_str(r, "text")?;
            let b = resolve(tab, &target).await?;
            cdp(tab, "DOM.focus", json!({"backendNodeId": b})).await?;
            if !arg(r, "append").as_bool().unwrap_or(false) {
                call_on(
                    tab,
                    b,
                    "function(){if('value' in this){this.value='';this.dispatchEvent(new Event('input',{bubbles:true}));}else if(this.isContentEditable){this.textContent='';}}",
                    vec![],
                )
                .await?;
            }
            cdp(tab, "Input.insertText", json!({"text": text})).await?;
            Ok(json!(format!("typed {} characters into {target}", text.chars().count())))
        }
        "upload" => {
            // Put files into an <input type=file> (the browser reads them itself, so
            // they must be somewhere the browser, sandboxed or not, can see).
            let target = arg_str(r, "target")?;
            let files: Vec<String> = arg(r, "files").as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect();
            if files.is_empty() {
                return Err("give at least one file".into());
            }
            let b = resolve(tab, &target).await?;
            cdp(tab, "DOM.setFileInputFiles", json!({"files": files, "backendNodeId": b}))
                .await
                .map_err(|e| format!("{e} (is {target} an <input type=file>?)"))?;
            Ok(json!(format!("attached {} file(s) to {target}", files.len())))
        }
        "insert_text" => {
            // Type at the page's current cursor/focus (no target element).
            let text = arg_str(r, "text")?;
            cdp(tab, "Input.insertText", json!({"text": text})).await?;
            Ok(json!(format!("typed {} characters", text.chars().count())))
        }
        "select" => {
            let b = resolve(tab, &arg_str(r, "target")?).await?;
            let v = call_on(
                tab,
                b,
                "function(v){this.value=v;this.dispatchEvent(new Event('input',{bubbles:true}));this.dispatchEvent(new Event('change',{bubbles:true}));return this.value}",
                vec![json!(arg_str(r, "value")?)],
            )
            .await?;
            Ok(json!(format!("selected {}", v.as_str().unwrap_or(""))))
        }
        "keys" => {
            let k = keys::parse(&arg_str(r, "combo")?)?;
            let mut down = json!({"type": if k.text.is_some() { "keyDown" } else { "rawKeyDown" }, "key": k.key, "code": k.code,
                "windowsVirtualKeyCode": k.vk, "nativeVirtualKeyCode": k.vk, "modifiers": k.modifiers});
            if let Some(t) = &k.text {
                down["text"] = json!(t);
                down["unmodifiedText"] = json!(t);
            }
            cdp(tab, "Input.dispatchKeyEvent", down).await?;
            cdp(tab, "Input.dispatchKeyEvent", json!({"type": "keyUp", "key": k.key, "code": k.code,
                "windowsVirtualKeyCode": k.vk, "nativeVirtualKeyCode": k.vk, "modifiers": k.modifiers})).await?;
            Ok(json!(format!("pressed {}", arg_str(r, "combo")?)))
        }
        "scroll" => {
            let dir = arg(r, "dir").as_str().unwrap_or("down");
            match dir {
                "top" => eval(tab, "window.scrollTo(0,0)").await?,
                "bottom" => eval(tab, "window.scrollTo(0,(document.scrollingElement||document.body).scrollHeight)").await?,
                _ => {
                    scroll_wheel(tab, dir).await?;
                    let y = eval(tab, "Math.round(window.scrollY)").await?;
                    return Ok(json!(format!("scrolled {dir} (y={y})")));
                }
            };
            let settle_until = now() + 250.0;
            let goal = match dir {
                "top" => Some(0.0),
                "bottom" => cdp(tab, "Page.getLayoutMetrics", json!({})).await.ok().and_then(|layout| {
                    let height = layout["cssContentSize"]["height"].as_f64()?;
                    let viewport = layout["cssLayoutViewport"]["clientHeight"].as_f64()?;
                    Some((height - viewport).max(0.0).round())
                }),
                _ => None,
            };
            let scroll_y = || eval(tab, "Math.round(window.scrollY)");
            if let Some(goal) = goal {
                let y = scroll_y().await?;
                if y.as_f64() == Some(goal) {
                    return Ok(json!(format!("scrolled {dir} (y={y})")));
                }
            }
            // Give any still-moving scroll the remaining time to settle.
            let remaining = (settle_until - now()).ceil() as i32;
            if remaining > 0 {
                sleep(remaining).await;
            }
            let y = scroll_y().await?;
            Ok(json!(format!("scrolled {dir} (y={y})")))
        }
        "screenshot" => {
            // A hidden tab never paints, so bring it to the front first.
            call(&["chrome", "tabs"], "update", vec![JsValue::from(tab as f64), to_js(&json!({"active": true}))]).await?;
            let mut p = json!({"format": "png"});
            // Where the image's top-left sits in the viewport (CSS px), so callers
            // can turn image positions into click positions.
            let (mut origin_x, mut origin_y) = (0.0, 0.0);
            if let Some(target) = arg(r, "target").as_str() {
                let b = resolve(tab, target).await?;
                let _ = cdp(tab, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": b})).await;
                let q = cdp(tab, "DOM.getContentQuads", json!({"backendNodeId": b})).await?;
                let quad: Vec<f64> = q["quads"][0].as_array().ok_or("element is not visible")?.iter().filter_map(Value::as_f64).collect();
                if quad.len() != 8 {
                    return Err("element is not visible".into());
                }
                let xs = [quad[0], quad[2], quad[4], quad[6]];
                let ys = [quad[1], quad[3], quad[5], quad[7]];
                let (x0, x1) = (xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max));
                let (y0, y1) = (ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max));
                // Clip coordinates are page coordinates: viewport position + scroll.
                let scroll = eval(tab, "[window.scrollX, window.scrollY]").await?;
                let (sx, sy) = (scroll[0].as_f64().unwrap_or(0.0), scroll[1].as_f64().unwrap_or(0.0));
                p["captureBeyondViewport"] = json!(true);
                p["clip"] = json!({"x": x0 + sx, "y": y0 + sy, "width": (x1 - x0).max(1.0), "height": (y1 - y0).max(1.0), "scale": 1});
                (origin_x, origin_y) = (x0, y0);
            } else if arg(r, "full").as_bool().unwrap_or(false) {
                let m = cdp(tab, "Page.getLayoutMetrics", json!({})).await?;
                let size = &m["cssContentSize"];
                p["captureBeyondViewport"] = json!(true);
                p["clip"] = json!({"x": 0, "y": 0, "width": size["width"], "height": size["height"], "scale": 1});
            }
            let shot = cdp(tab, "Page.captureScreenshot", p).await?;
            let dpr = eval(tab, "window.devicePixelRatio").await?.as_f64().unwrap_or(1.0);
            Ok(json!({"data": shot["data"], "dpr": dpr, "origin": [origin_x, origin_y]}))
        }
        "net" if arg(r, "action") == "body" => {
            let id = arg_str(r, "id")?;
            let b = cdp(tab, "Network.getResponseBody", json!({"requestId": id}))
                .await
                .map_err(|e| format!("{e} (bodies are only kept for recent requests on an attached tab)"))?;
            Ok(json!({"body": b["body"], "base64": b["base64Encoded"]}))
        }
        "console" | "net" | "sse" => {
            attach(tab).await?;
            let limit = arg(r, "limit").as_u64().unwrap_or(50) as usize;
            let filter = arg(r, "filter").as_str().map(str::to_lowercase);
            let clear = arg(r, "clear").as_bool().unwrap_or(false) || arg(r, "action") == "clear";
            Ok(browser_tab(tab)?.data(|data| {
                let log = &mut data.log;
                let q = match r.cmd.as_str() {
                    "console" => &mut log.console,
                    "sse" => &mut log.sse,
                    _ => &mut log.net.entries,
                };
                if clear {
                    q.clear();
                    return json!("cleared");
                }
                let hits: Vec<Value> = q
                    .iter()
                    .filter(|e| filter.as_ref().is_none_or(|f| e["url"].as_str().unwrap_or("").to_lowercase().contains(f)))
                    .cloned()
                    .collect();
                Value::Array(hits[hits.len().saturating_sub(limit)..].to_vec())
            }))
        }
        other => Err(format!("unknown command `{other}`")),
    }
}

async fn cookies(r: &Request) -> Result<Value, String> {
    match arg(r, "action").as_str().unwrap_or("get") {
        "set" => Ok(from_js(call(&["chrome", "cookies"], "set", vec![to_js(arg(r, "details"))]).await?)),
        "delete" => {
            let d = json!({"url": arg_str(r, "url")?, "name": arg_str(r, "name")?});
            call(&["chrome", "cookies"], "remove", vec![to_js(&d)]).await?;
            Ok(json!("deleted"))
        }
        _ => Ok(from_js(call(&["chrome", "cookies"], "getAll", vec![to_js(&json!({"domain": arg_str(r, "domain")?}))]).await?)),
    }
}
