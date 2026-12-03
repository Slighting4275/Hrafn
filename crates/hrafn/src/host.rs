//! Native messaging host. The browser starts this when the extension calls
//! `runtime.connectNative("com.hrafn.host")` and keeps it alive while the
//! extension holds the port open.

use crate::paths;
use crate::transport::{Listener, Stream};
use hrafn_proto::{Request, Response, frame};
use serde_json::{Value, value::{RawValue, to_raw_value}};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long one command may take inside the browser (page loads, waits).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);

type BrowserReply = Response<Box<RawValue>>;

fn decode_reply(bytes: &[u8]) -> serde_json::Result<BrowserReply> {
    let mut reply: BrowserReply = serde_json::from_slice(bytes)?;
    let result = reply.result.get();
    // The local stream is newline-delimited. Compact browser payloads can be
    // relayed directly; pretty-printed results still need to fit on one line.
    if result.as_bytes().contains(&b'\n') || result.as_bytes().contains(&b'\r') {
        reply.result = to_raw_value(&serde_json::from_str::<Value>(result)?)?;
    }
    Ok(reply)
}

fn relay_error(id: u64, message: impl Into<String>) -> BrowserReply {
    Response { id, ok: false, result: Box::default(), error: Some(message.into()) }
}


#[derive(Default)]
struct Pending {
    clients: Mutex<Clients>,
    drained: Condvar,
}

#[derive(Default)]
struct Clients {
    closed: bool,
    active: usize,
    replies: HashMap<u64, Sender<BrowserReply>>,
}

impl Pending {
    fn register(&self, id: u64, sender: Sender<BrowserReply>) -> bool {
        let mut clients = self.clients.lock().unwrap();
        if clients.closed {
            return false;
        }
        clients.replies.insert(id, sender);
        clients.active += 1;
        true
    }

    fn deliver(&self, response: BrowserReply) {
        if let Some(sender) = self.clients.lock().unwrap().replies.remove(&response.id) {
            let _ = sender.send(response);
        }
    }

    fn finish(&self, id: u64) {
        let mut clients = self.clients.lock().unwrap();
        clients.replies.remove(&id);
        clients.active -= 1;
        if clients.closed && clients.active == 0 {
            self.drained.notify_one();
        }
    }

    fn close(&self) {
        let mut clients = self.clients.lock().unwrap();
        clients.closed = true;
        clients.replies.clear();
        // Let active clients write their replies. Bound the wait in case a
        // client has stopped reading its socket.
        drop(self.drained.wait_timeout_while(clients, Duration::from_secs(2), |c| c.active > 0).unwrap());
    }
}

fn log(msg: &str) {
    let line = format!("{} pid {} {msg}\n", now(), std::process::id());
    let path = paths::log_for(&paths::host_socket());
    // Keep the log small: start over once it passes 256 KiB.
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn now() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("t={s}")
}

pub fn run(origin: &str) -> i32 {
    let sock = paths::host_socket();
    if let Some(dir) = paths::log_for(&sock).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut listener = match Listener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            log(&format!("cannot listen on {}: {e}", sock.display()));
            return 1;
        }
    };
    let cleanup = listener.cleanup(&sock);
    log(&format!("started for {origin}, listening on {}", sock.display()));

    let pending: Arc<Pending> = Arc::default();
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let next_id = Arc::new(AtomicU64::new(1));

    // Browser -> host: route each reply to the client waiting for it.
    {
        let pending = pending.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                match frame::read(&mut stdin) {
                    Ok(Some(bytes)) => match decode_reply(&bytes) {
                        Ok(resp) => pending.deliver(resp),
                        Err(e) => log(&format!("unreadable message from browser: {e}")),
                    },
                    Ok(None) => {
                        log("browser closed the connection");
                        break;
                    }
                    Err(e) => {
                        log(&format!("read error: {e}"));
                        break;
                    }
                }
            }
            cleanup.remove();
            pending.close();
            std::process::exit(0);
        });
    }

    loop {
        let stream = match listener.accept() {
            Ok(s) => s,
            Err(e) => {
                log(&format!("accept failed: {e}"));
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let (pending, out, next_id) = (pending.clone(), out.clone(), next_id.clone());
        std::thread::spawn(move || serve_client(stream, pending, out, next_id));
    }
}

fn serve_client(stream: Stream, pending: Arc<Pending>, out: Arc<Mutex<std::io::Stdout>>, next_id: Arc<AtomicU64>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut writer = stream;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let mut active = None;
        let resp = match serde_json::from_str::<Request>(line.trim()) {
            Ok(mut req) => {
                let client_id = req.id;
                // Ids are unique per host, not per client, so replies can't cross.
                req.id = next_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = mpsc::channel();
                if !pending.register(req.id, tx) {
                    break;
                }
                active = Some(req.id);
                let sent = serde_json::to_vec(&req)
                    .map_err(|e| e.to_string())
                    .and_then(|b| frame::write(&mut *out.lock().unwrap(), &b).map_err(|e| e.to_string()));
                let mut resp = match sent {
                    Err(e) => relay_error(req.id, format!("could not reach the browser: {e}")),
                    Ok(()) => match rx.recv_timeout(COMMAND_TIMEOUT) {
                        Ok(response) => response,
                        Err(mpsc::RecvTimeoutError::Timeout) => relay_error(req.id, "the browser did not answer in time"),
                        Err(mpsc::RecvTimeoutError::Disconnected) => relay_error(req.id, "the browser closed the connection"),
                    },
                };
                resp.id = client_id;
                resp
            }
            Err(e) => relay_error(0, format!("bad request: {e}")),
        };
        let mut bytes = serde_json::to_vec(&resp).unwrap_or_default();
        bytes.push(b'\n');
        let written = writer.write_all(&bytes);
        if let Some(id) = active {
            pending.finish(id);
        }
        if written.is_err() {
            break;
        }
        line.clear();
    }
}
