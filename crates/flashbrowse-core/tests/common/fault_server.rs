//! A stoppable local HTTP server that can misbehave on purpose.
//!
//! Every other fixture server in this workspace answers and never stops, so a
//! test cannot inject a network fault with them. This one can hang, truncate a
//! response, or shut down, which is what the fault-injection tests need.
//!
//! Each test binary compiles this module separately and only some of them use
//! it, so unused items are allowed here.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// How the server answers a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A normal `200 OK` with the whole body.
    Serve,
    /// Accept the request and never answer.
    Hang,
    /// Answer normally, but only after this many milliseconds.
    Delay(u64),
    /// Send headers that promise more body than is delivered, then close.
    Truncated,
}

/// A local HTTP server that can be stopped.
///
/// `stop` is deterministic: it joins the accept thread, which drops the
/// listener and releases the port, and then joins every connection worker. A
/// test that stops the server and navigates again therefore really does hit a
/// dead port instead of racing a socket that is still open.
pub struct FaultServer {
    port: u16,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl FaultServer {
    /// Start the server in a background thread.
    pub fn start(mode: Mode, html: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fault server");
        listener
            .set_nonblocking(true)
            .expect("make the listener nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let workers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
        let accept_thread = {
            let stop_flag = Arc::clone(&stop);
            let hits = Arc::clone(&hits);
            let workers = Arc::clone(&workers);
            let html = html.to_string();
            std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let html = html.clone();
                            let stop_flag = Arc::clone(&stop_flag);
                            let hits = Arc::clone(&hits);
                            let handle = std::thread::spawn(move || {
                                handle(stream, mode, &html, &stop_flag, &hits)
                            });
                            if let Ok(mut guard) = workers.lock() {
                                guard.push(handle);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => {
                            // An unexpected accept error (EMFILE under load, for
                            // instance) must not silently end the fault
                            // injection, or the test would pass for the wrong
                            // reason.
                            eprintln!("fault server accept failed: {error}");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
            })
        };
        Self {
            port,
            stop,
            hits,
            accept_thread: Mutex::new(Some(accept_thread)),
            workers,
        }
    }

    /// Base URL of the server.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// How many requests the server received.
    ///
    /// A fault test that never reached the server proves nothing, so the tests
    /// assert on this. Connections that carry no request are not counted:
    /// Chrome preconnects, and such a socket can later serve a navigation from
    /// the pool, so counting accepts makes "did this open reach the server?"
    /// depend on socket reuse timing (it failed 8 of 10 pinned runs of
    /// `the_same_url_twice_is_not_stale` before this).
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }

    /// Stop accepting, release every hanging connection, and release the port.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.accept_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        if let Ok(mut guard) = self.workers.lock() {
            for handle in guard.drain(..) {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for FaultServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Every normal response carries `Cache-Control: no-store`.
///
/// A cacheable fixture lets a test pass for a reason unrelated to the code:
/// the same URL opened twice may never reach the server, so a hit count
/// cannot tell a real second navigation from a replayed cache entry.
///
/// Print one line of the fixture trace when `FLASHBROWSE_FIXTURE_TRACE=1`.
///
/// The trace answers what happened at the fixture: whether the socket was
/// accepted, which request line and headers arrived, and whether the write
/// succeeded. A settle failure that is really a fixture problem is otherwise
/// indistinguishable from a browser one. It is off by default and carries no
/// sensitive data (method, path, header count, byte count).
fn trace(message: std::fmt::Arguments<'_>) {
    if std::env::var("FLASHBROWSE_FIXTURE_TRACE").as_deref() == Ok("1") {
        eprintln!("[fixture] {message}");
    }
}

fn handle(
    mut stream: std::net::TcpStream,
    mode: Mode,
    html: &str,
    stop: &AtomicBool,
    hits: &AtomicUsize,
) {
    // The accepted socket has to be put back into blocking mode. On macOS
    // and the other BSD systems accept() inherits O_NONBLOCK from the
    // listening socket, while Linux hands back a blocking one (Rust issue
    // #67027). A non-blocking read returns WouldBlock before the browser
    // sent its request, and the request would be read as an empty one, so
    // the server would never answer it.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut saw_request = false;
    if let Ok(cloned) = stream.try_clone() {
        let mut reader = BufReader::new(cloned);
        let mut line = String::new();
        // Drain the request head; a client that sends nothing is not our fault.
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            saw_request = true;
            if line == "\r\n" || line == "\n" {
                break;
            }
            line.clear();
        }
    }
    trace(format_args!(
        "connection accepted, request seen: {saw_request}"
    ));
    if saw_request {
        hits.fetch_add(1, Ordering::Relaxed);
    }
    if !saw_request {
        // A socket that never sent a request must not be answered. Chrome
        // preconnects, so this happens on every run, and a response written
        // into a preconnected socket can sit in the browser's buffer and later
        // be matched to an unrelated navigation. That made a stopped server
        // appear to serve a URL it never received, which is exactly what this
        // fixture exists to rule out.
        return;
    }
    match mode {
        Mode::Delay(millis) => {
            trace(format_args!("delaying the response by {millis}ms"));
            std::thread::sleep(Duration::from_millis(millis));
            let body = html.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let write = stream
                .write_all(head.as_bytes())
                .and_then(|()| stream.write_all(body))
                .and_then(|()| stream.flush());
            trace(format_args!(
                "delayed response written ({} header bytes + {} body bytes), result ok: {}",
                head.len(),
                body.len(),
                write.is_ok()
            ));
        }
        Mode::Serve => {
            let body = html.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let write = stream
                .write_all(head.as_bytes())
                .and_then(|()| stream.write_all(body))
                .and_then(|()| stream.flush());
            trace(format_args!(
                "response written ({} header bytes + {} body bytes), result ok: {}",
                head.len(),
                body.len(),
                write.is_ok()
            ));
            let _ = stream.shutdown(Shutdown::Write);
        }
        Mode::Truncated => {
            // Promise far more body than is delivered, then close: the browser
            // sees a response that ends early.
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(html.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Write);
        }
        Mode::Hang => {
            trace(format_args!(
                "holding the connection open without answering"
            ));
            // Hold the connection open without answering until the test stops
            // the server, so the browser keeps waiting.
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}
