use std::io::Write;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tiny_http::Server;

use crate::e2e::{
    FAKE_CHATGPT, FAKE_GOOGLE_DOC, FAKE_GOOGLE_SHEET, FAKE_GOOGLE_SLIDES, FAKE_LINKEDIN_EVENT,
    FAKE_LINKEDIN_JOB, FAKE_LINKEDIN_JOB_2026, FAKE_LINKEDIN_POST, PAGE_ONE, PAGE_TWO,
};

pub(super) struct TestSite {
    url: String,
    server: Arc<Server>,
    thread: Option<JoinHandle<()>>,
}

impl TestSite {
    pub(super) fn start(serve: impl FnOnce(&Server) + Send + 'static) -> Result<Self, String> {
        let server =
            Arc::new(Server::http("127.0.0.1:0").map_err(|e| format!("test server: {e}"))?);
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let listener = server.clone();
        let thread = thread::spawn(move || serve(&listener));
        Ok(Self {
            url,
            server,
            thread: Some(thread),
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for TestSite {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn serve_chromium(server: &Server) {
    thread::scope(|scope| {
        let mut reload_count = 0;
        let mut held_responses: Vec<(mpsc::Sender<()>, thread::ScopedJoinHandle<'_, ()>)> =
            Vec::new();
        for req in server.incoming_requests() {
            let html = |b: &str| {
                tiny_http::Response::from_string(b).with_header(
                    "Content-Type: text/html; charset=utf-8"
                        .parse::<tiny_http::Header>()
                        .unwrap(),
                )
            };
            let echo = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-Hrafn-Test"))
                .map(|h| h.value.as_str().to_string())
                .unwrap_or_default();
            let full = req.url().to_string();
            let (path, query) = full.split_once('?').unwrap_or((full.as_str(), ""));
            let text = |b: &str, t: &str| {
                tiny_http::Response::from_string(b).with_header(
                    format!("Content-Type: {t}")
                        .parse::<tiny_http::Header>()
                        .unwrap(),
                )
            };
            let held = match path {
                "/held-events" => Some(("text/event-stream", "data: ready\n\n", "data: done\n\n", Duration::from_secs(5))),
                "/held-response" => Some(("text/plain", "ready", "done", Duration::from_secs(5))),
                "/bench/settle" => Some(("text/plain", "r", "eady", Duration::from_millis(45))),
                _ => None,
            };
            if let Some((mime, first, last, delay)) = held {
                let (stop, stopped) = mpsc::channel::<()>();
                let reply = scope.spawn(move || {
                    let mut writer = req.into_writer();
                    let length = first.len() + last.len();
                    if write!(writer, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {length}\r\n\r\n{first}")
                        .and_then(|_| writer.flush()).is_ok()
                        && stopped.recv_timeout(delay) == Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        let _ = writer.write_all(last.as_bytes()).and_then(|_| writer.flush());
                    }
                });
                held_responses.retain(|(_, worker)| !worker.is_finished());
                held_responses.push((stop, reply));
                continue;
            }
            let resp = match path {
                "/" => html(PAGE_ONE),
                "/extension-frame" => html(PAGE_ONE),
                "/two" => html(PAGE_TWO),
                "/reload-fixture" => {
                    reload_count += 1;
                    let content = PAGE_TWO.replace(
                        "<title>Page two</title>",
                        &format!("<title>Load {reload_count}</title>"),
                    );
                    html(&content).with_header(
                        "Cache-Control: no-store"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    )
                }
                "/redirect-start" => {
                    html(r#"<!doctype html><a id="redirect" href="/redirect">Go to page two</a>"#)
                }
                "/redirect" => html("").with_status_code(302).with_header(
                    "Location: /redirect-last"
                        .parse::<tiny_http::Header>()
                        .unwrap(),
                ),
                "/redirect-last" => html("")
                    .with_status_code(307)
                    .with_header("Location: /two".parse::<tiny_http::Header>().unwrap()),
                p if p == "/chatgpt" || p.starts_with("/c/") => html(FAKE_CHATGPT),
                "/li/job" => html(FAKE_LINKEDIN_JOB),
                "/li/job2026" => html(FAKE_LINKEDIN_JOB_2026),
                "/li/event" => html(FAKE_LINKEDIN_EVENT),
                "/li/post" => html(FAKE_LINKEDIN_POST),
                "/document/d/TESTDOC/edit" => html(FAKE_GOOGLE_DOC),
                "/spreadsheets/d/TESTSHEET/edit" => html(FAKE_GOOGLE_SHEET),
                "/presentation/d/TESTDECK/edit" => html(FAKE_GOOGLE_SLIDES),
                "/document/d/TESTDOC/export" if query == "format=txt" => text(
                    "\u{feff}Hello from the test doc\nSecond line\n",
                    "text/plain",
                ),
                "/document/d/TESTDOC/export" if query == "format=pdf" => {
                    text("%PDF-1.4 test file", "application/pdf")
                }
                "/spreadsheets/d/TESTSHEET/export" if query == "format=csv&gid=5" => {
                    text("a,b\n1,2\n", "text/csv")
                }
                "/presentation/d/TESTDECK/export/txt" => {
                    text("Opening slide\nSecond slide\n", "text/plain")
                }
                "/api/echo" => {
                    tiny_http::Response::from_string(format!(r#"{{"header":"{echo}"}}"#))
                        .with_header(
                            "Content-Type: application/json"
                                .parse::<tiny_http::Header>()
                                .unwrap(),
                        )
                }
                "/events" => {
                    tiny_http::Response::from_string("event: tick\ndata: one\n\ndata: two\n\n")
                        .with_header(
                            "Content-Type: text/event-stream"
                                .parse::<tiny_http::Header>()
                                .unwrap(),
                        )
                        .with_header(
                            "Cache-Control: no-cache"
                                .parse::<tiny_http::Header>()
                                .unwrap(),
                        )
                }
                "/api/data" => tiny_http::Response::from_string(r#"{"n":42}"#)
                    .with_header(
                        "Content-Type: application/json"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    )
                    .with_header(
                        "Set-Cookie: hrafn_test=yes; Path=/"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    ),
                _ => html("not found").with_status_code(404),
            };
            let _ = req.respond(resp);
        }
    });
}
