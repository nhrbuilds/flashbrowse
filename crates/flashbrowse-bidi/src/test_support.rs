//! Test-only helpers shared across the workspace.
//!
//! The integration tests in `flashbrowse-core` and `flashbrowse-mcp` serve
//! fixture pages over loopback to a real browser. This module holds the one
//! accept policy every test server uses, so a copy cannot drift from it.

// The crate denies `print_stderr` outside `cfg(test)`, and a dependent's test
// build compiles this crate as an ordinary dependency. The accept loop reports
// the first error it survives so it reaches a CI log with `--nocapture`.
#![allow(clippy::print_stderr)]

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How often an idle non-blocking listener polls for a connection.
pub const ACCEPT_POLL: Duration = Duration::from_millis(10);

/// What an accept loop should do with one `accept` result.
#[derive(Debug)]
pub enum AcceptOutcome {
    /// Hand the connection to a worker.
    Serve(TcpStream),
    /// The non-blocking listener has nothing pending: poll again shortly.
    Wait,
    /// The listener refused this one connection: keep accepting.
    Retry(io::Error),
}

/// Classify one `accept` result.
///
/// Only `WouldBlock` means the listener has nothing pending. Every other error
/// belongs to the connection being accepted: Windows answers a connection the
/// client terminated before the accept with `WSAECONNRESET`, and Firefox opens
/// and abandons spare connections around a navigation (Mozilla Bug 2060544).
/// Ending the loop on such an error leaves the fixture answering nothing: the
/// navigation connects, is never answered, and its document stays
/// `about:blank` with no load event (Windows run 50212986873, where the same
/// policy was first applied to the `firefox_bidi` server).
pub fn accept_outcome(result: io::Result<(TcpStream, SocketAddr)>) -> AcceptOutcome {
    match result {
        Ok((stream, _)) => AcceptOutcome::Serve(stream),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => AcceptOutcome::Wait,
        Err(error) => AcceptOutcome::Retry(error),
    }
}

/// Run a fixture accept loop until `stop` is set or `accept` returns `None`.
///
/// `accept` is a parameter so the policy can be driven with an injected error;
/// real callers pass `|| Some(listener.accept())`. Each accepted connection is
/// handed to `serve` on its own thread, so a connection that sends nothing
/// (a browser preconnect) cannot hold up the requests behind it.
pub fn accept_loop<A, F>(mut accept: A, stop: &AtomicBool, label: &str, serve: F)
where
    A: FnMut() -> Option<io::Result<(TcpStream, SocketAddr)>>,
    F: Fn(TcpStream) + Send + Sync + 'static,
{
    let serve = Arc::new(serve);
    let mut reported = false;
    while !stop.load(Ordering::Relaxed) {
        let Some(result) = accept() else {
            break;
        };
        match accept_outcome(result) {
            AcceptOutcome::Serve(stream) => {
                let serve = Arc::clone(&serve);
                let _ = std::thread::Builder::new().spawn(move || serve(stream));
            }
            AcceptOutcome::Wait => std::thread::sleep(ACCEPT_POLL),
            AcceptOutcome::Retry(error) => {
                if !reported {
                    reported = true;
                    eprintln!(
                        "[fixture {label}] accept failed: {error}; the server keeps accepting"
                    );
                }
                std::thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

/// Start a background accept loop for a non-blocking fixture `listener`.
///
/// The loop runs until `stop` is set or the test process exits. `label` names
/// the fixture in the one log line an accept error produces.
pub fn spawn_fixture_server<F>(listener: TcpListener, stop: Arc<AtomicBool>, label: &str, serve: F)
where
    F: Fn(TcpStream) + Send + Sync + 'static,
{
    let local = listener
        .local_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| "a loopback address".to_string());
    let label = format!("{label} on {local}");
    let _ = std::thread::Builder::new()
        .name("fixture-server".to_string())
        .spawn(move || {
            let mut accept = || Some(listener.accept());
            accept_loop(&mut accept, stop.as_ref(), &label, serve);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::mpsc;

    fn aborted() -> io::Result<(TcpStream, SocketAddr)> {
        Err(io::Error::from(io::ErrorKind::ConnectionAborted))
    }

    #[test]
    fn an_accept_error_is_retried_and_an_idle_listener_waits() {
        assert!(matches!(accept_outcome(aborted()), AcceptOutcome::Retry(_)));
        assert!(matches!(
            accept_outcome(Err(io::Error::from(io::ErrorKind::ConnectionReset))),
            AcceptOutcome::Retry(_)
        ));
        assert!(matches!(
            accept_outcome(Err(io::Error::from(io::ErrorKind::Interrupted))),
            AcceptOutcome::Retry(_)
        ));
        assert!(matches!(
            accept_outcome(Err(io::Error::from(io::ErrorKind::WouldBlock))),
            AcceptOutcome::Wait
        ));
    }

    /// The loop must keep accepting after an accept error and answer the next
    /// connection. On the old loop, which ended on the first non-`WouldBlock`
    /// error, the second connection was never served.
    #[test]
    fn a_server_survives_an_accept_error_and_answers_the_next_connection() {
        let real = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = real.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).expect("connect");
        let (server_stream, peer) = real.accept().expect("accept the scripted connection");

        let mut script = std::collections::VecDeque::from([aborted(), Ok((server_stream, peer))]);
        let (served_tx, served_rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        accept_loop(
            || script.pop_front(),
            &stop,
            "test fixture",
            move |mut stream| {
                let _ = stream.write_all(b"OK");
                let _ = served_tx.send(());
            },
        );

        served_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("an accept error must not end the server");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let mut answer = [0u8; 2];
        client
            .read_exact(&mut answer)
            .expect("the server answers the next connection");
        assert_eq!(&answer, b"OK");
    }
}
