//! Binds native messages and reconnect callbacks to the connection that received them.

use hrafn_proto::Response;
use std::rc::{Rc, Weak};

const INITIAL_DELAY: i32 = 1000;
const MAX_DELAY: i32 = 30_000;

struct Port<P>(P);

struct RequestOrigin<P> {
    port: Weak<Port<P>>,
    id: u64,
}

struct Connection<P> {
    current: Option<Rc<Port<P>>>,
    retrying_port: Option<Weak<Port<P>>>,
    reconnect_delay: i32,
}

impl<P> Default for Connection<P> {
    fn default() -> Self {
        Self {
            current: None,
            retrying_port: None,
            reconnect_delay: INITIAL_DELAY,
        }
    }
}

impl<P> Connection<P> {
    fn connect(&mut self, port: P) -> Rc<Port<P>> {
        let port = Rc::new(Port(port));
        self.current = Some(port.clone());
        self.retrying_port = None;
        port
    }

    fn is_current(&self, port: &Rc<Port<P>>) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, port))
    }

    fn disconnect(&mut self, port: &Rc<Port<P>>) -> Option<i32> {
        if !self.is_current(port) {
            return None;
        }
        self.current = None;
        self.retrying_port = Some(Rc::downgrade(port));
        let delay = self.reconnect_delay;
        self.reconnect_delay = (delay * 2).min(MAX_DELAY);
        Some(delay)
    }

    fn stayed_connected(&mut self, port: &Rc<Port<P>>) {
        if self.is_current(port) {
            self.reconnect_delay = INITIAL_DELAY;
        }
    }

    fn may_retry(&self, port: &Weak<Port<P>>) -> bool {
        self.retrying_port.as_ref().is_some_and(|owner| owner.ptr_eq(port))
    }

    fn receive(&self, port: &Rc<Port<P>>, id: u64) -> Option<RequestOrigin<P>> {
        self.is_current(port).then(|| RequestOrigin {
            port: Rc::downgrade(port),
            id,
        })
    }

    fn reply<T: Default>(
        &self,
        origin: RequestOrigin<P>,
        result: Result<T, String>,
    ) -> Option<(Rc<Port<P>>, Response<T>)> {
        let port = origin.port.upgrade()?;
        if !self.is_current(&port) {
            return None;
        }
        let response = match result {
            Ok(result) => Response { id: origin.id, ok: true, result, error: None },
            Err(error) => Response { id: origin.id, ok: false, result: T::default(), error: Some(error) },
        };
        Some((port, response))
    }
}

#[cfg(target_arch = "wasm32")]
mod chrome {
    use super::*;
    use crate::js::{self, call, from_js, get, sleep, to_js};
    use hrafn_proto::{HOST_NAME, Request};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::future::Future;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;

    thread_local! {
        static CONNECTION: RefCell<Connection<JsValue>> = RefCell::default();
    }

    pub(crate) enum NativeValue {
        Json(Value),
        Browser(JsValue),
    }

    impl Default for NativeValue {
        fn default() -> Self {
            Self::Json(Value::Null)
        }
    }

    fn encode_reply(response: Response<NativeValue>) -> Option<JsValue> {
        let Response { id, ok, result, error } = response;
        let (result, browser_value) = match result {
            NativeValue::Json(value) => (value, None),
            NativeValue::Browser(value) => (Value::Null, Some(value)),
        };
        let json = serde_json::to_string(&Response { id, ok, result, error }).ok()?;
        let message = js_sys::JSON::parse(&json).ok()?;
        if let Some(value) = browser_value {
            // Let Chrome serialize its own by-value CDP result in the envelope.
            js_sys::Reflect::set(&message, &JsValue::from_str("result"), &value)
                .ok()
                .filter(|written| *written)?;
        }
        Some(message)
    }

    pub(crate) fn start<F, Work>(dispatch: F)
    where
        F: Fn(Request) -> Work + Copy + 'static,
        Work: Future<Output = Result<NativeValue, String>> + 'static,
    {
        js::listen(
            &["chrome", "alarms", "onAlarm"],
            Closure::<dyn FnMut(JsValue)>::new(move |_| ensure_connected(dispatch)).into_js_value(),
        );
        spawn_local(async {
            let _ = call(
                &["chrome", "alarms"],
                "create",
                vec![
                    "hrafn-keepalive".into(),
                    to_js(&serde_json::json!({"periodInMinutes": 1})),
                ],
            )
            .await;
        });
        ensure_connected(dispatch);
    }

    fn ensure_connected<F, Work>(dispatch: F)
    where
        F: Fn(Request) -> Work + Copy + 'static,
        Work: Future<Output = Result<NativeValue, String>> + 'static,
    {
        if CONNECTION.with_borrow(|connection| connection.current.is_some()) {
            return;
        }
        let Some(raw) = js::call_sync(
            &js::path(&["chrome", "runtime"]),
            "connectNative",
            &HOST_NAME.into(),
        ) else {
            return;
        };
        let port = CONNECTION.with_borrow_mut(|connection| connection.connect(raw));
        let receiving_port = Rc::downgrade(&port);
        js::listen_on(
            &get(&port.0, "onMessage"),
            Closure::<dyn FnMut(JsValue)>::new(move |message| {
                let Some(port) = receiving_port.upgrade() else {
                    return;
                };
                let Ok(request) = serde_json::from_value::<Request>(from_js(message)) else {
                    return;
                };
                let Some(origin) =
                    CONNECTION.with_borrow(|connection| connection.receive(&port, request.id))
                else {
                    return;
                };
                spawn_local(async move {
                    let result = dispatch(request).await;
                    if let Some((port, response)) =
                        CONNECTION.with_borrow(|connection| connection.reply(origin, result))
                        && let Some(message) = encode_reply(response)
                    {
                        let _ = js::call_sync(&port.0, "postMessage", &message);
                    }
                });
            })
            .into_js_value(),
        );
        let closing_port = Rc::downgrade(&port);
        js::listen_on(
            &get(&port.0, "onDisconnect"),
            Closure::<dyn FnMut(JsValue)>::new(move |_| {
                let Some(port) = closing_port.upgrade() else {
                    return;
                };
                if let Some(delay) =
                    CONNECTION.with_borrow_mut(|connection| connection.disconnect(&port))
                {
                    let retrying_port = Rc::downgrade(&port);
                    spawn_local(async move {
                        sleep(delay).await;
                        if CONNECTION.with_borrow(|connection| connection.may_retry(&retrying_port)) {
                            ensure_connected(dispatch);
                        }
                    });
                }
            })
            .into_js_value(),
        );
        let stable_port = Rc::downgrade(&port);
        spawn_local(async move {
            sleep(5000).await;
            if let Some(port) = stable_port.upgrade() {
                CONNECTION.with_borrow_mut(|connection| connection.stayed_connected(&port));
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use chrome::{NativeValue, start};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn completion_can_only_reply_to_the_connection_that_received_it() {
        let mut connection = Connection::default();
        let first = connection.connect("first host");
        let old = connection.receive(&first, 1).unwrap();
        assert_eq!(connection.disconnect(&first), Some(INITIAL_DELAY));

        let second = connection.connect("second host");
        let new = connection.receive(&second, 1).unwrap();
        assert!(connection.receive(&first, 2).is_none());
        assert!(connection.reply(old, Ok(json!("old answer"))).is_none());

        let (port, reply) = connection.reply(new, Ok(json!("new answer"))).unwrap();
        assert_eq!(port.0, "second host");
        assert_eq!(reply, Response::ok(1, json!("new answer")));
    }

    #[test]
    fn stale_disconnect_and_timer_cannot_change_the_replacement_connection() {
        let mut connection = Connection::default();
        let first = connection.connect("first");
        assert_eq!(connection.disconnect(&first), Some(INITIAL_DELAY));
        let second = connection.connect("second");

        connection.stayed_connected(&first);
        assert_eq!(connection.disconnect(&first), None);
        assert_eq!(connection.disconnect(&second), Some(INITIAL_DELAY * 2));
        let third = connection.connect("third");
        connection.stayed_connected(&third);
        assert_eq!(connection.disconnect(&third), Some(INITIAL_DELAY));
    }

    #[test]
    fn a_stale_retry_cannot_bypass_the_replacement_connections_backoff() {
        let mut connection = Connection::default();
        let first = connection.connect("first");
        let first_retry = Rc::downgrade(&first);
        assert_eq!(connection.disconnect(&first), Some(INITIAL_DELAY));
        assert!(connection.may_retry(&first_retry));
        drop(first);

        let second = connection.connect("second, from the keepalive");
        assert!(!connection.may_retry(&first_retry));
        let second_retry = Rc::downgrade(&second);
        assert_eq!(connection.disconnect(&second), Some(INITIAL_DELAY * 2));
        drop(second);

        assert!(!connection.may_retry(&first_retry));
        assert!(connection.may_retry(&second_retry));
    }
}
