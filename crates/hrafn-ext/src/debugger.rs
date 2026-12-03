//! Owns each tab's debugger, document, and tab lifetimes.

use crate::http::{Command, HttpSettings};
use crate::network::NetworkLog;
use crate::page;
use futures_channel::oneshot;
use futures_util::lock::Mutex;
use hrafn_proto::Request;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct Tabs {
    pub(crate) current: Option<i64>,
    tabs: HashMap<i64, Rc<Tab>>,
}

impl Tabs {
    pub(crate) fn track(&mut self, id: i64) {
        self.tabs.entry(id).or_default();
    }

    pub(crate) fn get(&self, id: i64) -> Option<Rc<Tab>> {
        self.tabs.get(&id).cloned()
    }

    pub(crate) fn ready_target(&self, explicit: Option<i64>) -> Option<i64> {
        let id = explicit.or(self.current)?;
        self.tabs.get(&id).filter(|tab| tab.phase.get() == Phase::Ready).map(|_| id)
    }

    pub(crate) fn close(&mut self, id: i64) {
        if let Some(tab) = self.tabs.remove(&id) {
            tab.closed.set(true);
            tab.detached();
        }
        if self.current == Some(id) {
            self.current = None;
        }
    }
}

#[derive(Default)]
pub(crate) struct Tab {
    pub(crate) page: page::Commands,
    data: RefCell<TabData>,
    http: HttpSettings,
    transition: Mutex<()>,
    pointer_input: Mutex<()>,
    load_revision: Cell<u64>,
    readiness_waiters: RefCell<Vec<oneshot::Sender<()>>>,
    phase: Cell<Phase>,
    session: Cell<u64>,
    closed: Cell<bool>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Detached,
    Attached,
    Ready,
}

#[derive(Default)]
pub(crate) struct TabData {
    document: u64,
    refs: HashMap<String, i64>,
    pub(crate) ax_preview_full_from: Option<usize>,
    pub(crate) log: TabLog,
    pub(crate) recording: Option<Recording>,
    pub(crate) last_tree: Option<String>,
}

impl TabData {
    fn invalidate_refs(&mut self) {
        self.document = self.document.wrapping_add(1);
        self.refs.clear();
        self.ax_preview_full_from = None;
    }
}

#[derive(Default)]
pub(crate) struct TabLog {
    pub(crate) console: VecDeque<Value>,
    pub(crate) net: NetworkLog,
    pub(crate) sse: VecDeque<Value>,
}

#[derive(Default)]
pub(crate) struct Recording {
    pub(crate) start_url: String,
    pub(crate) steps: Vec<Value>,
    pub(crate) script_id: Option<String>,
}

pub(crate) trait BrowserDebugger {
    async fn connect(&self) -> Result<(), String>;
    async fn initialize(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;
    async fn send(&self, method: &str, params: Value) -> Result<Value, String>;
    async fn wait_to_reattach(&self);
}

impl Tab {
    pub(crate) fn data<R>(&self, f: impl FnOnce(&mut TabData) -> R) -> R {
        f(&mut self.data.borrow_mut())
    }

    pub(crate) fn note_load(&self, loading: bool) {
        self.load_revision
            .set(self.load_revision.get().wrapping_add(1));
        if loading {
            self.data(TabData::invalidate_refs);
        }
    }

    pub(crate) fn load_revision(&self) -> u64 {
        self.load_revision.get()
    }

    pub(crate) fn readiness_notification(&self) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        let mut waiters = self.readiness_waiters.borrow_mut();
        waiters.retain(|waiter| !waiter.is_canceled());
        waiters.push(sender);
        receiver
    }

    pub(crate) fn signal_readiness(&self) {
        for waiter in self.readiness_waiters.take() {
            let _ = waiter.send(());
        }
    }

    pub(crate) fn update_network(&self, update: impl FnOnce(&mut NetworkLog)) {
        let became_idle = self.data(|data| {
            let net = &mut data.log.net;
            let was_busy = net.activity().0 > 0;
            update(net);
            was_busy && net.activity().0 == 0
        });
        if became_idle {
            self.signal_readiness();
        }
    }

    pub(crate) fn navigated(&self, url: &Value, loader: Option<&str>, time: f64) {
        if let Some(loader) = loader {
            self.update_network(|net| net.navigated(loader, time));
        }
        self.data(|data| {
            data.invalidate_refs();
            if let Some(recording) = &mut data.recording {
                recording
                    .steps
                    .push(json!({"type": "navigate", "url": url}));
            }
        });
    }

    pub(crate) fn document(&self) -> u64 {
        self.data(|data| data.document)
    }

    pub(crate) fn set_refs(&self, document: u64, refs: HashMap<String, i64>) -> Result<(), String> {
        if self.closed.get() {
            return Err("the tab closed while Hrafn read it".into());
        }
        self.data(|data| {
            if data.document != document {
                return Err("the page changed while Hrafn read it; run `hrafn read` again".into());
            }
            data.refs = refs;
            Ok(())
        })
    }

    pub(crate) fn resolve_ref(&self, name: &str) -> Option<i64> {
        self.data(|data| data.refs.get(name).copied())
    }

    pub(crate) fn detached(&self) {
        self.session.set(self.session.get().wrapping_add(1));
        self.phase.set(Phase::Detached);
        self.data(|data| {
            data.log.net.reset_session();
            if let Some(recording) = &mut data.recording {
                recording.script_id = None;
            }
        });
        self.signal_readiness();
    }

    pub(crate) async fn attach(&self, browser: &impl BrowserDebugger) -> Result<(), String> {
        self.ensure_ready(browser).await.map(|_| ())
    }

    pub(crate) async fn with_unbuffered_input<T>(
        &self,
        browser: &impl BrowserDebugger,
        input: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let _input = self.pointer_input.lock().await;
        let session = self.ensure_ready(browser).await?;
        // Chromium's Overlay domain requests unbuffered debugger input even
        // when no overlay is drawn. Scope the setting to this pointer input.
        let unbuffered = browser.send("Overlay.enable", json!({})).await.is_ok();
        let result = input.await;
        if unbuffered && self.session.get() == session {
            let restore = browser.send("Overlay.disable", json!({})).await;
            if result.is_ok()
                && let Err(error) = restore
                && !debugger_detached(&error)
            {
                return Err(format!("pointer input completed, but could not restore browser input buffering: {error}"));
            }
        }
        result
    }

    pub(crate) async fn http_command(
        &self,
        browser: &impl BrowserDebugger,
        request: &Request,
    ) -> Result<String, String> {
        let command = Command::decode(request)?;
        if let Some(description) = self.http.describe(&command) {
            return Ok(description);
        }
        let _transition = self.transition.lock().await;
        let session = self.ensure_ready_locked(browser).await?;
        let result = self
            .http
            .update(browser, command, || self.check_session(session))
            .await;
        if self.session.get() == session
            && result.as_ref().is_err_and(|error| debugger_detached(error))
        {
            self.detached();
        }
        result
    }

    pub(crate) async fn restore_http(&self, browser: &impl BrowserDebugger) -> Result<(), String> {
        self.http.restore(browser).await
    }

    pub(crate) fn paused_http_request(
        self: Rc<Self>,
        browser: impl BrowserDebugger,
        event: Value,
    ) -> impl Future<Output = Result<(), String>> {
        // Capture the connection that emitted the event before the native
        // task gets scheduled or starts waiting for a pending rule update.
        let session = self.session.get();
        async move {
            self.http
                .respond(&browser, &event, || self.check_session(session))
                .await
        }
    }

    async fn ensure_ready(&self, browser: &impl BrowserDebugger) -> Result<u64, String> {
        let _transition = self.transition.lock().await;
        self.ensure_ready_locked(browser).await
    }

    async fn ensure_ready_locked(&self, browser: &impl BrowserDebugger) -> Result<u64, String> {
        let session = self.session.get();
        self.check_session(session)?;
        if self.phase.get() == Phase::Detached {
            browser.connect().await?;
            self.check_session(session)?;
            self.phase.set(Phase::Attached);
        }
        if self.phase.get() == Phase::Attached {
            if let Err(error) = browser.initialize().await {
                if self.session.get() == session && debugger_detached(&error) {
                    self.detached();
                }
                return Err(error);
            }
            self.check_session(session)?;
            self.phase.set(Phase::Ready);
        }
        Ok(session)
    }

    fn check_session(&self, session: u64) -> Result<(), String> {
        if self.closed.get() {
            Err("the tab closed during debugger setup".into())
        } else if self.session.get() != session {
            Err("the debugger detached during setup".into())
        } else {
            Ok(())
        }
    }

    pub(crate) async fn detach(&self, browser: &impl BrowserDebugger) -> Result<(), String> {
        let _transition = self.transition.lock().await;
        let session = self.session.get();
        if self.phase.get() != Phase::Detached {
            browser.disconnect().await?;
            if self.session.get() == session {
                self.detached();
            }
        }
        Ok(())
    }

    pub(crate) async fn send(
        &self,
        browser: &impl BrowserDebugger,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.send_with(browser, params, async |params| browser.send(method, params).await)
            .await
    }

    pub(crate) async fn send_with<T>(
        &self,
        browser: &impl BrowserDebugger,
        params: Value,
        send: impl AsyncFn(Value) -> Result<T, String>,
    ) -> Result<T, String> {
        let session = self.ensure_ready(browser).await?;
        match send(params.clone()).await {
            Err(error) if debugger_detached(&error) => {
                if self.session.get() == session {
                    self.detached();
                }
                browser.wait_to_reattach().await;
                self.ensure_ready(browser).await?;
                send(params).await
            }
            result => result,
        }
    }
}

fn debugger_detached(error: &str) -> bool {
    error.contains("Detached") || error.contains("not attached")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::future::{Future, poll_fn};
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn network_idle_notifies_all_readiness_waiters() {
        let tab = Tab::default();
        for id in ["first", "last"] {
            tab.update_network(|net| {
                net.request(&json!({"requestId": id, "request": {"url": "http://127.0.0.1/"}}), 1.0, 10);
            });
        }
        let mut one = tab.readiness_notification();
        let mut two = tab.readiness_notification();
        tab.update_network(|net| net.finished(&json!({"requestId": "first"}), 2.0));
        assert_eq!(one.try_recv(), Ok(None));
        assert_eq!(two.try_recv(), Ok(None));

        tab.update_network(|net| net.finished(&json!({"requestId": "last"}), 3.0));
        assert_eq!(one.try_recv(), Ok(Some(())));
        assert_eq!(two.try_recv(), Ok(Some(())));
    }

    #[derive(Default)]
    struct ScriptedDebugger {
        calls: RefCell<Vec<&'static str>>,
        methods: RefCell<Vec<String>>,
        initializing: Cell<bool>,
        initialization_error: Cell<Option<&'static str>>,
        command_error: Cell<Option<&'static str>>,
    }

    impl BrowserDebugger for ScriptedDebugger {
        async fn connect(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("attach");
            Ok(())
        }

        async fn initialize(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("initialize");
            poll_fn(|_| {
                if self.initializing.get() {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
            match self.initialization_error.take() {
                Some(error) => Err(error.into()),
                None => Ok(()),
            }
        }

        async fn disconnect(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("detach");
            Ok(())
        }

        async fn send(&self, method: &str, _: Value) -> Result<Value, String> {
            self.calls.borrow_mut().push("send");
            self.methods.borrow_mut().push(method.into());
            match self.command_error.take() {
                Some(error) => Err(error.into()),
                None => Ok(json!(method)),
            }
        }

        async fn wait_to_reattach(&self) {
            self.calls.borrow_mut().push("wait");
        }
    }

    #[test]
    fn pointer_input_restores_buffering_after_failure() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        let result = tab.with_unbuffered_input(&debugger, async { Err::<(), _>("input failed".into()) });
        assert_eq!(result.now_or_never(), Some(Err("input failed".into())));
        assert_eq!(*debugger.methods.borrow(), ["Overlay.enable", "Overlay.disable"]);
    }

    #[test]
    fn pointer_input_falls_back_when_overlay_is_unavailable() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        debugger.command_error.set(Some("method unavailable"));
        assert_eq!(tab.with_unbuffered_input(&debugger, async { Ok(42) }).now_or_never(), Some(Ok(42)));
        assert_eq!(*debugger.methods.borrow(), ["Overlay.enable"]);
    }

    #[test]
    fn pointer_input_does_not_change_buffering_after_its_session_ends() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        let result = tab.with_unbuffered_input(&debugger, async {
            tab.detached();
            Ok(())
        });
        assert_eq!(result.now_or_never(), Some(Ok(())));
        assert_eq!(*debugger.methods.borrow(), ["Overlay.enable"]);
    }

    #[test]
    fn command_waits_for_initialization_and_failed_setup_can_retry() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        debugger.initializing.set(true);
        debugger.initialization_error.set(Some("enable failed"));
        let mut attach = pin!(tab.attach(&debugger));
        let mut send = pin!(tab.send(&debugger, "DOM.getDocument", json!({})));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(attach.as_mut().poll(&mut cx).is_pending());
        assert!(send.as_mut().poll(&mut cx).is_pending());
        assert_eq!(*debugger.calls.borrow(), ["attach", "initialize"]);

        debugger.initializing.set(false);
        assert_eq!(
            attach.as_mut().poll(&mut cx),
            Poll::Ready(Err("enable failed".into()))
        );
        assert_eq!(
            send.as_mut().poll(&mut cx),
            Poll::Ready(Ok(json!("DOM.getDocument")))
        );
        assert_eq!(
            *debugger.calls.borrow(),
            ["attach", "initialize", "initialize", "send"]
        );
    }

    #[test]
    fn a_detach_during_initialization_cannot_mark_the_old_session_ready() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        debugger.initializing.set(true);
        let mut attach = pin!(tab.attach(&debugger));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(attach.as_mut().poll(&mut cx).is_pending());
        tab.detached();

        debugger.initializing.set(false);
        assert_eq!(
            attach.as_mut().poll(&mut cx),
            Poll::Ready(Err("the debugger detached during setup".into()))
        );
        assert_eq!(tab.attach(&debugger).now_or_never(), Some(Ok(())));
        assert_eq!(
            *debugger.calls.borrow(),
            ["attach", "initialize", "attach", "initialize"]
        );
    }

    #[test]
    fn lost_session_reattaches_once_and_keeps_tab_history() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        let request = json!({"requestId": "1", "request": {"url": "http://127.0.0.1/held"}});
        tab.data(|data| {
            data.log.net.request(&request, 10.0, 20);
            data.log.console.push_back(json!("console message"));
            data.log.sse.push_back(json!("event stream message"));
            data.recording = Some(Recording {
                start_url: "http://127.0.0.1/start".into(),
                script_id: Some("old-session-script".into()),
                ..Default::default()
            });
        });
        debugger
            .command_error
            .set(Some("Runtime.evaluate: Debugger is not attached"));
        assert_eq!(
            tab.send(&debugger, "Runtime.evaluate", json!({}))
                .now_or_never(),
            Some(Ok(json!("Runtime.evaluate")))
        );
        assert_eq!(
            *debugger.calls.borrow(),
            [
                "attach",
                "initialize",
                "send",
                "wait",
                "attach",
                "initialize",
                "send"
            ]
        );
        tab.data(|data| {
            assert_eq!(data.log.net.activity(), (0, 0.0));
            assert_eq!(data.log.net.entries.len(), 1);
            assert_eq!(data.log.console[0], "console message");
            assert_eq!(data.log.sse[0], "event stream message");
            let recording = data.recording.as_ref().unwrap();
            assert_eq!(recording.start_url, "http://127.0.0.1/start");
            assert!(recording.script_id.is_none());
        });

        assert_eq!(tab.detach(&debugger).now_or_never(), Some(Ok(())));
        assert_eq!(tab.detach(&debugger).now_or_never(), Some(Ok(())));
        assert_eq!(
            debugger
                .calls
                .borrow()
                .iter()
                .filter(|&&call| call == "detach")
                .count(),
            1
        );
    }

    #[test]
    fn ready_target_respects_explicit_selection_and_debugger_lifetime() {
        let mut tabs = Tabs::default();
        let debugger = ScriptedDebugger::default();
        tabs.track(1);
        tabs.track(2);
        tabs.current = Some(1);
        assert_eq!(tabs.ready_target(None), None);
        assert_eq!(tabs.get(1).unwrap().attach(&debugger).now_or_never(), Some(Ok(())));
        assert_eq!(tabs.ready_target(None), Some(1));
        assert_eq!(tabs.ready_target(Some(2)), None);
        let explicit = tabs.get(2).unwrap();
        assert_eq!(explicit.attach(&debugger).now_or_never(), Some(Ok(())));
        assert_eq!(tabs.ready_target(Some(2)), Some(2));
        explicit.detached();
        assert_eq!(tabs.ready_target(Some(2)), None);
        tabs.close(1);
        assert_eq!(tabs.ready_target(None), None);
        assert_eq!(tabs.ready_target(Some(1)), None);
    }

    #[test]
    fn navigation_expires_refs_but_keeps_tab_history_until_close() {
        let mut tabs = Tabs::default();
        tabs.track(42);
        tabs.current = Some(42);
        let tab = tabs.get(42).unwrap();
        let document = tab.document();
        tab.set_refs(document, HashMap::from([("e1".into(), 7)]))
            .unwrap();
        tab.data(|data| {
            data.ax_preview_full_from = Some(160);
            data.last_tree = Some("old tree".into());
            data.recording = Some(Recording::default());
        });
        assert_eq!(tab.resolve_ref("e1"), Some(7));

        tab.navigated(&json!("http://127.0.0.1/next"), Some("next"), 0.0);
        assert_eq!(tab.resolve_ref("e1"), None);
        assert!(
            tab.set_refs(document, HashMap::from([("e1".into(), 7)]))
                .is_err()
        );
        tab.data(|data| {
            assert_eq!(data.ax_preview_full_from, None);
            assert_eq!(data.last_tree.as_deref(), Some("old tree"));
            assert_eq!(
                data.recording.as_ref().unwrap().steps,
                [json!({"type": "navigate", "url": "http://127.0.0.1/next"})]
            );
        });

        tabs.close(42);
        assert_eq!(tabs.current, None);
        assert!(tabs.get(42).is_none());
        assert!(
            tab.attach(&ScriptedDebugger::default())
                .now_or_never()
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn tab_load_expires_refs_without_a_debugger_event() {
        let tab = Tab::default();
        let debugger = ScriptedDebugger::default();
        assert_eq!(tab.attach(&debugger).now_or_never(), Some(Ok(())));
        let document = tab.document();
        tab.set_refs(document, HashMap::from([("e1".into(), 7)]))
            .unwrap();
        assert_eq!(tab.detach(&debugger).now_or_never(), Some(Ok(())));
        let revision = tab.load_revision();
        assert_eq!(tab.resolve_ref("e1"), Some(7));
        tab.note_load(true);

        assert_ne!(tab.load_revision(), revision);
        assert_eq!(tab.resolve_ref("e1"), None);
        assert!(tab.set_refs(document, HashMap::new()).is_err());
    }
}
