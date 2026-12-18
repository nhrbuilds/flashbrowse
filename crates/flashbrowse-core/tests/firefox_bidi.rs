//! End-to-end integration tests for Firefox WebDriver BiDi in `flashbrowse-core`.
//!
//! Skips gracefully if no Firefox binary is installed on the host.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

mod common;

use flashbrowse_core::actions::ScrollDirection;
use flashbrowse_core::{
    BrowserEngine, CoreError, DialogPolicy, EmulationOptions, EngineSession, EngineSessionConfig,
    GeolocationOptions, PdfExportOptions, ResourcePolicy, RouteRule, ScreenshotOptions,
    SessionConfig, SnapshotOptions, Target, ViewportOptions, WaitCondition,
};

fn firefox_available() -> bool {
    let available = flashbrowse_bidi::find_firefox(None).is_ok();
    if !available
        && matches!(
            std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref(),
            Ok("1")
        )
    {
        panic!("FLASHBROWSE_REQUIRE_FIREFOX=1 but Firefox could not be discovered");
    }
    available
}

/// Firefox session config plus the temp file root that owns its downloads.
///
/// The root must stay alive for the whole test: dropping it deletes the
/// directory, so bind it before the session and let it drop last.
fn ff_config(policy: ResourcePolicy) -> (EngineSessionConfig, tempfile::TempDir) {
    let root = tempfile::Builder::new()
        .prefix("flashbrowse-ff-test-")
        .tempdir()
        .expect("create test file root");
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            resource_policy: policy,
            mcp_file_root: Some(root.path().to_path_buf()),
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    (config, root)
}

/// Firefox launches spawn a full browser process plus the WebDriver BiDi
/// handshake (`session.new` / `session.subscribe` inside the transport
/// `CALL_TIMEOUT` budget). The suite runs one launch per test, so launches must
/// not race each other on a loaded CI runner.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

async fn lock_firefox_session() -> tokio::sync::MutexGuard<'static, ()> {
    FIREFOX_SESSION_LOCK.lock().await
}

fn start_test_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    listener.set_nonblocking(true).expect("set nonblocking");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    // `localhost` resolves to `::1` first on Windows and on this host, and a
    // test navigates a frame to `localhost` for a second origin. A v4-only
    // listener is then reachable only by the browser's fallback, so serve
    // both families on the same port.
    if let Ok(v6) = TcpListener::bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)) {
        v6.set_nonblocking(true).expect("set nonblocking");
        let stop_flag = stop.clone();
        std::thread::spawn(move || accept_loop(v6, port, stop_flag));
    }
    let stop_flag = stop.clone();
    std::thread::spawn(move || accept_loop(listener, port, stop_flag));

    (format!("http://127.0.0.1:{port}"), stop)
}

/// Accept until asked to stop, one worker per connection.
///
/// A browser preconnects and sends nothing on some of those sockets, so the
/// read must not sit on the accept loop: it would hold up every request that
/// follows it.
fn accept_loop(listener: TcpListener, port: u16, stop_flag: Arc<AtomicBool>) {
    let mut reported = false;
    while !stop_flag.load(Ordering::Relaxed) {
        match accept_outcome(listener.accept()) {
            AcceptOutcome::Serve(stream) => {
                std::thread::spawn(move || serve_request(stream, port));
            }
            AcceptOutcome::Wait => std::thread::sleep(Duration::from_millis(10)),
            AcceptOutcome::Retry => {
                // The first one is printed, the rest would only repeat it.
                if !reported {
                    reported = true;
                    eprintln!(
                        "[firefox_bidi server] accept failed on port {port}; the server keeps accepting"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// What the accept loop does with one `accept` result.
///
/// An error is not the end of the server. Windows answers a connection the
/// client aborted before the accept with an error (`WSAECONNABORTED`), and
/// Firefox aborts the speculative connections it opens, so ending the loop on
/// the first error left the port accepting nothing at all: the navigation
/// that followed connected, was never answered, and its document stayed
/// `about:blank` with no load event, which is what
/// `firefox_selector_targeting_reaches_child_frames` reported in Windows run
/// 50212986873. Only the stop flag ends the loop.
enum AcceptOutcome {
    /// Hand the connection to a worker.
    Serve(TcpStream),
    /// The non-blocking listener has nothing: poll again shortly.
    Wait,
    /// The listener refused this connection: keep accepting.
    Retry,
}

fn accept_outcome(accepted: std::io::Result<(TcpStream, SocketAddr)>) -> AcceptOutcome {
    match accepted {
        Ok((stream, _)) => AcceptOutcome::Serve(stream),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => AcceptOutcome::Wait,
        Err(_) => AcceptOutcome::Retry,
    }
}

/// An accept error never ends the server, and an idle listener only polls.
///
/// The policy is pinned here because the error Windows returns for an aborted
/// connection cannot be produced on demand on every host, and a server that
/// stops accepting is invisible until a navigation times out.
#[test]
fn an_accept_error_does_not_end_the_server() {
    let aborted: std::io::Result<(TcpStream, SocketAddr)> =
        Err(std::io::Error::from(std::io::ErrorKind::ConnectionAborted));
    assert!(
        matches!(accept_outcome(aborted), AcceptOutcome::Retry),
        "an aborted connection must not end the accept loop"
    );
    let interrupted: std::io::Result<(TcpStream, SocketAddr)> =
        Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
    assert!(
        matches!(accept_outcome(interrupted), AcceptOutcome::Retry),
        "an interrupted accept must not end the accept loop"
    );
    let idle: std::io::Result<(TcpStream, SocketAddr)> =
        Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    assert!(
        matches!(accept_outcome(idle), AcceptOutcome::Wait),
        "an idle listener polls"
    );
}

/// The server answers a request while another connection sits open and a
/// third was closed before it sent anything.
///
/// One idle socket must not hold up the requests behind it, and a connection
/// that goes away must not leave the port accepting nothing. The error
/// Windows returns for a connection aborted before the accept cannot be
/// produced on demand here; `an_accept_error_does_not_end_the_server` pins
/// what the loop does with it.
#[test]
fn an_idle_and_an_abandoned_connection_do_not_stop_the_server() {
    let (base, stop) = start_test_server();
    let port = server_port(&base);
    let idle = TcpStream::connect(("127.0.0.1", port)).expect("idle connection");
    let abandoned = TcpStream::connect(("127.0.0.1", port)).expect("abandoned connection");
    drop(abandoned);

    let mut client = TcpStream::connect(("127.0.0.1", port)).expect("request connection");
    client
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("read timeout");
    client
        .write_all(b"GET /pixel.png HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .expect("write request");
    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    assert!(
        response.starts_with(b"HTTP/1.1 200 OK"),
        "the server did not answer a request made behind an idle and an abandoned connection: {:?}",
        String::from_utf8_lossy(&response[..response.len().min(120)])
    );
    assert!(
        served_paths(port).iter().any(|path| path == "/pixel.png"),
        "the served paths do not carry the request: {:?}",
        served_paths(port)
    );

    drop(idle);
    stop.store(true, Ordering::Relaxed);
}

/// Answer one request and record the path it served.
///
/// The accepted socket has to be put back into blocking mode. On macOS and
/// the other BSD systems accept() inherits O_NONBLOCK from the listening
/// socket, while Linux hands back a blocking one (Rust issue #67027). A
/// non-blocking read returns WouldBlock before the browser has sent its
/// request, and the request is then parsed as an empty one and answered
/// with the fallback route. For a download URL that fallback is a 404, so
/// Firefox never starts the download and no download event is emitted.
fn serve_request(mut stream: std::net::TcpStream, port: u16) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut req = String::new();
    let mut buf = [0u8; 4096];
    // Read until the header terminator: a request can arrive in more than
    // one segment.
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                req.push_str(&String::from_utf8_lossy(&buf[..n]));
                if req.contains("\r\n\r\n") || req.contains("\n\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if req.is_empty() {
        // A preconnected socket that never sent a request must not be
        // answered: a response written into it can sit in the browser
        // buffer and later be matched to an unrelated navigation.
        return;
    }
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let lower_req = req.to_ascii_lowercase();
    let (status, content_type, body, extra_headers) = route_response(&path, &lower_req);
    record_served(port, &path);
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(&body);
}

/// Every path the test servers answered, per port.
///
/// A test that fails because a request never arrived can print this and see
/// whether the server was asked for the right URL at all.
static SERVED_PATHS: std::sync::Mutex<Vec<(u16, String)>> = std::sync::Mutex::new(Vec::new());

fn record_served(port: u16, path: &str) {
    if let Ok(mut served) = SERVED_PATHS.lock() {
        served.push((port, path.to_string()));
    }
}

/// Paths the server on this port answered, in order.
fn served_paths(port: u16) -> Vec<String> {
    SERVED_PATHS
        .lock()
        .map(|served| {
            served
                .iter()
                .filter(|(served_port, _)| *served_port == port)
                .map(|(_, path)| path.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The port of a test server base URL.
fn server_port(base: &str) -> u16 {
    base.rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .unwrap_or(0)
}

/// Open a page, and when that fails say what the test server answered.
///
/// A navigation that never produced a load event is either a browser that
/// dropped it or a server that never answered it, and the paths this port
/// served are what tells the two apart. A failure is still a failure.
async fn open_expecting_service(session: &mut EngineSession, base: &str, path: &str) -> String {
    match session.open(&format!("{base}{path}")).await {
        Ok(tree) => tree,
        Err(error) => {
            let port = server_port(base);
            panic!(
                "open {path}: {error:?}; the server on port {port} answered {:?}",
                served_paths(port)
            )
        }
    }
}

fn route_response(
    path: &str,
    req_lower: &str,
) -> (&'static str, &'static str, Vec<u8>, &'static str) {
    // Minimal 1x1 transparent PNG
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    match path {
        "/pixel.png" => ("200 OK", "image/png", PNG_1X1.to_vec(), ""),
        "/api/data.json" => (
            "200 OK",
            "application/json",
            br#"{"server":"live","ok":true}"#.to_vec(),
            "",
        ),
        "/headers-echo" => {
            let has_hdr = req_lower.contains("x-bidi-test: hello-ff");
            let json = format!(r#"{{"hasHeader":{has_hdr}}}"#).into_bytes();
            ("200 OK", "application/json", json, "")
        }
        "/frame.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>Frame Text</p><button onclick="window.__fc=(window.__fc||0)+1; this.textContent='Frame Clicked'">Frame Button</button>"#.to_vec(),
            "",
        ),
        "/cross-frame.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>Cross Frame Text</p><button onclick="this.textContent='Cross Frame Clicked'">Cross Frame Button</button>"#.to_vec(),
            "",
        ),
        "/download-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><title>Download</title><a href="/download.bin">Download isolated file</a>"#.to_vec(),
            "",
        ),
        "/download.bin" => (
            "200 OK",
            "application/octet-stream",
            b"isolated Firefox download".to_vec(),
            "Content-Disposition: attachment; filename=isolated-download.txt\r\n",
        ),
        "/frame-a.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>FRAME_A_TEXT</p>"#.to_vec(),
            "",
        ),
        "/frame-b.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>FRAME_B_TEXT</p>"#.to_vec(),
            "",
        ),
        "/frame-c.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>FRAME_C_TEXT</p>"#.to_vec(),
            "",
        ),
        "/multi-frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html>
<html>
<head><title>Multi Frame</title></head>
<body>
  <h1>Multi Frame</h1>
  <p>BEFORE_FRAMES_TEXT</p>
  <iframe src="/frame-a.html" title="Frame A"></iframe>
  <iframe src="/frame-b.html" title="Frame B"></iframe>
  <iframe src="/frame-c.html" title="Frame C"></iframe>
  <p>AFTER_FRAMES_TEXT</p>
</body>
</html>"#
                .to_vec(),
            "",
        ),
        "/marks-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Marks</title></head>
<body style="margin:0;padding:0;background:#ffffff">
  <a id="top-link" href="#t" style="position:absolute;left:20px;top:20px;width:100px;height:30px;background:#0000ff;color:#ffffff">Top link</a>
  <div style="height:2000px;background:#eeeeee">spacer</div>
  <button id="deep" style="position:absolute;left:100px;top:2000px;width:120px;height:40px;background:#ff0000;color:#ffffff">Deep button</button>
  <div style="height:2000px;background:#dddddd">tail</div>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/combobox-decoy-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Combobox with a decoy</title></head>
<body>
  <nav role="menu">
    <div role="menuitem" data-value="fr" id="decoy">France</div>
  </nav>
  <button id="trigger" role="combobox" aria-haspopup="listbox" aria-expanded="false" aria-controls="listbox">Choose a country</button>
  <div id="listbox" role="listbox" hidden>
    <div role="option" data-value="fr">France</div>
    <div role="option" data-value="jp">Japan</div>
  </div>
  <script>
    const trigger = document.getElementById('trigger');
    const listbox = document.getElementById('listbox');
    document.getElementById('decoy').addEventListener('click', function () { window.__decoy = 'fr'; });
    trigger.addEventListener('click', function () {
      if (listbox.hasAttribute('hidden')) {
        listbox.removeAttribute('hidden');
        trigger.setAttribute('aria-expanded', 'true');
      } else {
        listbox.setAttribute('hidden', '');
        trigger.setAttribute('aria-expanded', 'false');
      }
    });
    for (const option of listbox.querySelectorAll('[role="option"]')) {
      option.addEventListener('click', function () {
        window.__selected = option.getAttribute('data-value');
        trigger.textContent = option.textContent;
        listbox.setAttribute('hidden', '');
        trigger.setAttribute('aria-expanded', 'false');
      });
    }
  </script>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/combobox-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Combobox</title></head>
<body>
  <button id="trigger" role="combobox" aria-haspopup="listbox" aria-expanded="false" aria-controls="listbox">Choose a country</button>
  <div id="listbox" role="listbox" hidden>
    <div role="option" data-value="fr">France</div>
    <div role="option" data-value="jp">Japan</div>
    <div role="option" data-value="de" aria-disabled="true">Germany</div>
  </div>
  <script>
    const trigger = document.getElementById('trigger');
    const listbox = document.getElementById('listbox');
    trigger.addEventListener('click', function () {
      if (listbox.hasAttribute('hidden')) {
        listbox.removeAttribute('hidden');
        trigger.setAttribute('aria-expanded', 'true');
      } else {
        listbox.setAttribute('hidden', '');
        trigger.setAttribute('aria-expanded', 'false');
      }
    });
    for (const option of listbox.querySelectorAll('[role="option"]')) {
      option.addEventListener('click', function () {
        if (option.getAttribute('aria-disabled') === 'true') return;
        window.__selected = option.getAttribute('data-value');
        trigger.textContent = option.textContent;
        listbox.setAttribute('hidden', '');
        trigger.setAttribute('aria-expanded', 'false');
      });
    }
  </script>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/page2" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><title>Page Two</title><h1>Second Page</h1><p>Arrived on page two.</p>"#.to_vec(),
            "",
        ),
        "/ax-fidelity" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html>
<html>
<head>
  <title>AX Fidelity</title>
  <style>
    .badge::before { content: "BEFORE-TEXT "; }
    .badge::after { content: " AFTER-TEXT"; }
    .launch::before { content: "Launch "; }
  </style>
</head>
<body>
  <h1>AX Fidelity</h1>
  <label for="pwInput">Password</label>
  <input id="pwInput" type="password" value="hunter2">
  <label for="altImage">Alt image</label>
  <input id="altImage" type="image" alt="Alt Wins" title="Title Loses" src="/pixel.png">
  <label for="valueImage">Value image</label>
  <input id="valueImage" type="image" value="Value Wins" title="Title Loses" src="/pixel.png">
  <label for="titleImage">Title image</label>
  <input id="titleImage" type="image" title="Title Only" src="/pixel.png">
  <label for="plainImage">Plain image</label>
  <input id="plainImage" type="image" src="/pixel.png">
  <p class="badge">middle</p>
  <button class="launch">Go</button>
</body>
</html>"#
                .to_vec(),
            "",
        ),
        "/popup.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><title>Popup Child</title><h1>Popup Window</h1><button id='pbtn'>Close Or Stay</button>"#.to_vec(),
            "",
        ),
        "/closed-shadow" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html>
<html>
<head><title>Closed Shadow</title></head>
<body>
  <h1>Closed Shadow</h1>
  <div id="openHost"></div>
  <div id="closedHost"></div>
  <iframe src="/closed-shadow-frame" title="Closed Frame"></iframe>
  <script>
    document.getElementById('openHost').attachShadow({ mode: 'open' }).innerHTML =
      '<button>Open Shadow Button</button><p>OPEN_SHADOW_TEXT</p>';
    document.getElementById('closedHost').attachShadow({ mode: 'closed' }).innerHTML =
      '<button>Closed Shadow Button</button><p>CLOSED_SHADOW_TEXT</p>';
  </script>
</body>
</html>"#
                .to_vec(),
            "",
        ),
        "/closed-shadow-frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html>
<html>
<head><title>Closed Shadow Frame</title></head>
<body>
  <div id="frameClosedHost"></div>
  <script>
    document.getElementById('frameClosedHost').attachShadow({ mode: 'closed' }).innerHTML =
      '<button>Frame Closed Button</button><p>FRAME_CLOSED_SHADOW_TEXT</p>';
  </script>
</body>
</html>"#
                .to_vec(),
            "",
        ),
        "/main" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html>
<html>
<head>
  <title>Firefox BiDi Fixture</title>
  <style>.secret { display: none; } .scroll-box { height: 1400px; }</style>
</head>
<body>
  <header><nav><a href="/page2">Go Page 2</a></nav></header>
  <main>
    <h1>BiDi Main Heading</h1>
    <p>Visible paragraph content with inline text.</p>
    <div class="secret">SECRET HIDDEN TEXT</div>
    <table>
      <tr><th>ColA</th><th>ColB</th></tr>
      <tr><td>Alpha</td><td>Beta</td></tr>
    </table>
    <ul><li>Item One</li><li>Item Two</li></ul>
    <img src="/pixel.png" alt="Tiny Pixel" width="10" height="10">

    <label for="nameInput">Full Name</label>
    <input id="nameInput" type="text" placeholder="Enter name">
    <label for="emailInput">Email</label>
    <input id="emailInput" type="email" placeholder="Enter email">
    <label for="countrySelect">Country</label>
    <select id="countrySelect">
      <option value="us">United States</option>
      <option value="jp">Japan</option>
    </select>
    <input id="fileUpload" type="file">

    <button id="clickBtn"
      onclick="window.__clicks = (window.__clicks||0)+1; document.getElementById('status').textContent = 'clicked-' + window.__clicks"
      ondblclick="window.__dbl = (window.__dbl||0)+1; document.getElementById('status').textContent = 'dbl-' + window.__dbl"
      oncontextmenu="event.preventDefault(); window.__rclick = (window.__rclick||0)+1; document.getElementById('status').textContent = 'rclick-' + window.__rclick"
      onmouseenter="window.__hover = true">Action Button</button>
    <div id="status">initial</div>

    <div id="dragSrc" onclick="void 0" style="width:60px;height:30px;background:#ccc">DragMe</div>
    <div id="dragDst" onclick="void 0" style="width:60px;height:30px;background:#eee">DropHere</div>
    <script>
      const src = document.getElementById('dragSrc');
      const dst = document.getElementById('dragDst');
      src.addEventListener('mousedown', () => window.__dragStarted = true);
      dst.addEventListener('mouseup', () => { if (window.__dragStarted) window.__dragDone = true; });
    </script>

    <div id="shadowHost"></div>
    <script>
      const host = document.getElementById('shadowHost');
      const sr = host.attachShadow({ mode: 'open' });
      sr.innerHTML = '<p>Shadow Visible</p><button id="sbtn" onclick="this.textContent=\'ShadowClicked\'">Shadow Button</button>';
    </script>

    <iframe src="/frame.html" width="300" height="80"></iframe>

    <button id="popupBtn" onclick="window.open('/popup.html', '_blank')">Open Popup</button>
    <button id="promptBtn" onclick="window.__promptResult = prompt('Who?')">Ask Prompt</button>
    <button id="delayedBtn" onclick="setTimeout(() => { const d = document.createElement('div'); d.id='delayed'; d.textContent='Hydrated Now'; document.body.appendChild(d); }, 180)">Trigger Delayed</button>
    <div class="scroll-box">Bottom Spacer</div>
    <div style="visibility: hidden">INVISIBLE HIDDEN TEXT</div>
    <div aria-hidden="true">ARIA HIDDEN TEXT</div>
  </main>
</body>
</html>"#.to_vec(),
            "",
        ),
        "/extraction-edges" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head>
  <title>Extraction edges</title>
  <style>
    .hidden-pseudo::before { content: "HIDDEN_PSEUDO_TEXT"; visibility: hidden; }
    .svg_css_leak { fill: red; }
  </style>
</head>
<body>
  <svg width="20" height="20" aria-label="Inline graphic">
    <style>.svg_css_leak { fill: red; }</style>
    <text x="0" y="10">SVG_VISIBLE_TEXT</text>
  </svg>
  <div inert>
    <button>Inert button</button>
    <p>INERT_SECRET_TEXT</p>
  </div>
  <p class="hidden-pseudo">Visible after hidden pseudo</p>
  <label><input type="checkbox" aria-label="Accept terms"><span>Accept</span> <span>extra</span></label>
  <div role="slider" aria-valuenow="42" aria-valuetext="Forty two">Volume</div>
  <table>
    <tr><th scope="row">Row head</th><td>Row value</td></tr>
  </table>
  <table>
    <tr><td><span>Layout cell text</span></td><td>Layout second</td></tr>
  </table>
  <table style="border:1px solid #000">
    <tr><td>Bordered cell one</td><td>Bordered cell two</td></tr>
  </table>
  <table border="1">
    <tr><td>Attribute border one</td><td>Attribute border two</td></tr>
  </table>
  <section aria-label="Billing"><p>Billing body</p></section>
  <header><p>PAGE_HEADER_TEXT</p></header>
  <main><header><p>MAIN_HEADER_TEXT</p></header></main>
  <button role="combobox">Choose a country</button>
  <pre>alpha
beta</pre>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/deep-nest" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Deep nest</title></head>
<body>
  <h1>Deep Nest</h1>
  <div id="root"></div>
  <script>
    // Deeper than the walk reads, so the tree has to say what it left out.
    let node = document.getElementById('root');
    for (let i = 0; i < 130; i += 1) {
      const child = document.createElement('div');
      node.appendChild(child);
      node = child;
    }
    node.textContent = 'DEEPEST_SECRET_TEXT';
  </script>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/deep-shadow" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Deep shadow</title></head>
<body>
  <h1>Deep Shadow</h1>
  <div id="root"></div>
  <script>
    // The depth cut falls here. The only visible text below it sits in two
    // shadow trees: one that renders its own text and takes no light
    // children, and one whose slot renders an assigned node instead of its
    // fallback. Counting the light tree alone sees neither shadow text, and
    // counting the fallback beside the assigned node sees one text too many.
    let node = document.getElementById('root');
    for (let i = 0; i < 130; i += 1) {
      const child = document.createElement('div');
      node.appendChild(child);
      node = child;
    }
    const textHost = document.createElement('div');
    node.appendChild(textHost);
    const textShadow = textHost.attachShadow({ mode: 'open' });
    textShadow.innerHTML = '<p>SHADOW_ONLY_TEXT</p><slot></slot>';

    const slottedHost = document.createElement('div');
    node.appendChild(slottedHost);
    const slottedShadow = slottedHost.attachShadow({ mode: 'open' });
    slottedShadow.innerHTML = '<slot>SHADOW_FALLBACK_TEXT</slot>';
    const assigned = document.createElement('span');
    assigned.textContent = 'SHADOW_ASSIGNED_TEXT';
    slottedHost.appendChild(assigned);
  </script>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/frame-selector" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Frame selector</title></head>
<body>
  <button class="dup">Parent duplicate button</button>
  <button id="in-frame-target">Parent own button</button>
  <iframe src="/frame-selector-child" title="Selector frame"></iframe>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/frame-selector-child" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><p>Child frame text</p><button class="dup" id="frame-only">Child duplicate button</button>"#.to_vec(),
            "",
        ),
        "/geometry-frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            br##"<!doctype html>
<html>
<head><title>Geometry frame</title></head>
<body style="margin:0">
  <iframe src="/geometry-frame-child" title="Geometry frame"
          style="position:absolute;left:120px;top:80px;width:320px;height:220px;border:0"></iframe>
</body>
</html>"##
                .to_vec(),
            "",
        ),
        "/geometry-frame-child" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body style="margin:0"><button id="frame-button" style="position:absolute;left:10px;top:10px;width:100px;height:40px">Frame button</button></body></html>"#.to_vec(),
            "",
        ),
        "/storage" => (            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><title>Storage Page</title><h1>Storage Test</h1><p id="out"></p>"#.to_vec(),
            "Set-Cookie: ff_cookie=cookie_val; Path=/\r\n",
        ),
        "/console-net" => (
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><title>Observability</title><h1>Obs</h1>
            <script>
              console.log('bidi-console-token');
              console.warn('bidi-warn-token');
              fetch('/api/data.json').then(r => r.text()).then(t => window.__fetched = t);
              fetch('/headers-echo').then(r => r.text()).then(t => window.__hdrEcho = t);
            </script>"#.to_vec(),
            "",
        ),
        _ => ("404 Not Found", "text/plain", b"not found".to_vec(), ""),
    }
}

fn find_action_id(tree: &str, needle: &str) -> u32 {
    for line in tree.lines() {
        if line.contains(needle) {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix('[') {
                if let Some((num, _)) = rest.split_once(']') {
                    if let Ok(id) = num.parse::<u32>() {
                        return id;
                    }
                }
            }
        }
    }
    panic!("could not find action id containing '{needle}' in tree:\n{tree}");
}

#[tokio::test]
async fn firefox_tree_fidelity_actions_and_navigation() {
    if !firefox_available() {
        eprintln!("skipping firefox_tree_fidelity_actions_and_navigation: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");

    let tree = session
        .open(&format!("{base}/main"))
        .await
        .expect("open main");
    // Rule 1: visible text preserved across paragraphs, tables, lists, shadow DOM, and iframes.
    for visible in [
        "BiDi Main Heading",
        "Visible paragraph content with inline text.",
        "Alpha | Beta",
        "Item One",
        "Item Two",
        "Tiny Pixel",
        "Shadow Visible",
        "Shadow Button",
        "Frame Text",
        "Frame Button",
    ] {
        assert!(tree.contains(visible), "missing '{visible}' in:\n{tree}");
    }
    assert!(
        !tree.contains("SECRET HIDDEN TEXT"),
        "display:none element leaked into tree:\n{tree}"
    );
    for hidden in ["INVISIBLE HIDDEN TEXT", "ARIA HIDDEN TEXT"] {
        assert!(
            !tree.contains(hidden),
            "hidden element '{hidden}' leaked into tree:\n{tree}"
        );
    }

    // Click, hover, double_click, right_click
    let btn_id = find_action_id(&tree, "Action Button");
    let after_hover = session.hover(btn_id).await.expect("hover");
    assert_eq!(
        session.evaluate("window.__hover").await.unwrap(),
        serde_json::json!(true)
    );
    let btn_id = find_action_id(&after_hover, "Action Button");
    let after_click = session.click(btn_id).await.expect("click");
    assert!(after_click.contains("clicked-1"));

    let btn_id = find_action_id(&after_click, "Action Button");
    let after_dbl = session.double_click(btn_id).await.expect("double_click");
    assert!(after_dbl.contains("dbl-1"));

    let btn_id = find_action_id(&after_dbl, "Action Button");
    let after_rclick = session.right_click(btn_id).await.expect("right_click");
    assert!(after_rclick.contains("rclick-1"));

    // Shadow button & iframe button click
    let shadow_id = find_action_id(&after_rclick, "Shadow Button");
    let after_shadow = session.click(shadow_id).await.expect("click shadow button");
    assert!(after_shadow.contains("ShadowClicked"));

    let frame_id = find_action_id(&after_shadow, "Frame Button");
    let after_frame = session.click(frame_id).await.expect("click iframe button");
    assert!(after_frame.contains("Frame Clicked"));

    // fill_form + select (non-popup) + press_key
    let name_id = find_action_id(&after_frame, "Full Name");
    let email_id = find_action_id(&after_frame, "Email");
    let form_out = session
        .fill_form(&[
            (name_id, "Ada Lovelace".into()),
            (email_id, "ada@example.org".into()),
        ])
        .await
        .expect("fill_form");
    assert_eq!(form_out.completed, vec![name_id, email_id]);
    assert!(form_out.failed.is_none());
    assert!(form_out.tree.contains("Ada Lovelace"));
    assert!(form_out.tree.contains("ada@example.org"));

    let select_id = find_action_id(&form_out.tree, "Country");
    let after_sel = session.select(select_id, "Japan").await.expect("select");
    assert_eq!(
        session
            .evaluate("document.getElementById('countrySelect').value")
            .await
            .unwrap(),
        serde_json::json!("jp")
    );

    // Drag & drop
    let drag_src = find_action_id(&after_sel, "DragMe");
    let drag_dst = find_action_id(&after_sel, "DropHere");
    let _ = session
        .drag_and_drop(drag_src, drag_dst)
        .await
        .expect("drag_and_drop");
    assert_eq!(
        session.evaluate("window.__dragDone").await.unwrap(),
        serde_json::json!(true)
    );

    // Upload file
    let tmp_file = std::env::temp_dir().join("flashbrowse-ff-upload.txt");
    std::fs::write(&tmp_file, "upload payload").expect("write temp upload");
    let file_id = find_action_id(&after_sel, "Choose File");
    let _ = session
        .upload_files(file_id, std::slice::from_ref(&tmp_file))
        .await
        .expect("upload_files");
    assert_eq!(
        session
            .evaluate("document.getElementById('fileUpload').files[0].name")
            .await
            .unwrap(),
        serde_json::json!("flashbrowse-ff-upload.txt")
    );
    let _ = std::fs::remove_file(&tmp_file);

    // Scroll
    let before_y = session.evaluate_scroll_y().await;
    let _ = session
        .scroll_at(None, ScrollDirection::Down, 400.0)
        .await
        .expect("scroll down");
    let after_y = session.evaluate_scroll_y().await;
    assert!(
        after_y > before_y,
        "scrollY did not increase: {before_y} -> {after_y}"
    );

    // WaitCondition::Text & Selector
    let delayed_id = find_action_id(&after_sel, "Trigger Delayed");
    let _ = session.click(delayed_id).await.expect("trigger delayed");
    let waited = session
        .wait_for(WaitCondition::Text("Hydrated Now".into()), 3000)
        .await
        .expect("wait_for text");
    assert!(waited.contains("Hydrated Now"));

    // Navigation: open /page2 -> back -> forward -> reload
    let link_id = find_action_id(&waited, "Go Page 2");
    let page2 = session.click(link_id).await.expect("navigate page2");
    assert!(page2.contains("Second Page"));

    let back_tree = session.back().await.expect("back");
    assert!(back_tree.contains("BiDi Main Heading"));

    let fwd_tree = session.forward().await.expect("forward");
    assert!(fwd_tree.contains("Second Page"));

    let reloaded = session.reload(true).await.expect("reload");
    assert!(reloaded.contains("Second Page"));

    // Extract markdown
    let md = session.extract_markdown().await.expect("extract_markdown");
    assert!(md.contains("Second Page"));

    // Invalid URL -> invalidate_tree -> ActionNotFound
    let err = session.open("http://127.0.0.1:1/").await;
    assert!(err.is_err());
    assert!(session.action_map().is_empty());
    assert!(matches!(
        session.click(1).await,
        Err(CoreError::ActionNotFound(1))
    ));

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_ax_fidelity_masks_password_and_names_image_inputs() {
    if !firefox_available() {
        eprintln!(
            "skipping firefox_ax_fidelity_masks_password_and_names_image_inputs: Firefox not found"
        );
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");

    let tree = session
        .open(&format!("{base}/ax-fidelity"))
        .await
        .expect("open ax-fidelity");

    // Chromium masks password values in the AX tree; the DOM extractor must
    // never expose the secret, and the mask must match UTF-16 units.
    assert!(
        !tree.contains("hunter2"),
        "password value leaked into tree:\n{tree}"
    );
    assert!(
        tree.contains("Textbox: \"Password\" (value=\"•••••••\")"),
        "password value was not masked with one bullet per UTF-16 unit:\n{tree}"
    );

    // Image buttons follow Chromium's name order: alt, value, title, then
    // the implicit "Submit" label.
    assert!(tree.contains("\"Alt Wins\""), "alt name missing:\n{tree}");
    assert!(
        tree.contains("\"Value Wins\""),
        "value fallback name missing:\n{tree}"
    );
    assert!(
        tree.contains("\"Title Only\""),
        "title fallback name missing:\n{tree}"
    );
    assert!(
        tree.contains("\"Submit\""),
        "implicit Submit name missing:\n{tree}"
    );
    assert!(
        !tree.contains("Title Loses"),
        "alt/value should win over title:\n{tree}"
    );

    // CSS generated content is visible text and must survive, and it must
    // participate in accessible names the way Chromium does.
    for visible in ["BEFORE-TEXT", "middle", "AFTER-TEXT"] {
        assert!(
            tree.contains(visible),
            "missing generated or inline text '{visible}' in:\n{tree}"
        );
    }
    assert!(
        tree.contains("Button: \"Launch Go\""),
        "generated content missing from accessible name:\n{tree}"
    );

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_closed_shadow_root_content_survives() {
    if !firefox_available() {
        eprintln!("skipping firefox_closed_shadow_root_content_survives: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");

    let tree = session
        .open(&format!("{base}/closed-shadow"))
        .await
        .expect("open closed-shadow fixture");

    // Chromium builds its accessibility tree from the flattened tree, so closed
    // shadow roots are visible there. The DOM walk has to match: text inside a
    // closed root (top level and inside a frame) must survive, and the buttons
    // must stay actionable.
    for marker in [
        "OPEN_SHADOW_TEXT",
        "CLOSED_SHADOW_TEXT",
        "FRAME_CLOSED_SHADOW_TEXT",
    ] {
        assert!(
            tree.contains(marker),
            "shadow text '{marker}' missing from tree:\n{tree}"
        );
    }
    for button in [
        "Button: \"Open Shadow Button\"",
        "Button: \"Closed Shadow Button\"",
        "Button: \"Frame Closed Button\"",
    ] {
        assert!(
            tree.contains(button),
            "shadow button '{button}' missing from tree:\n{tree}"
        );
    }

    // Actionable, not merely visible: a click has to resolve a real box.
    let closed_id = find_action_id(&tree, "Closed Shadow Button");
    session
        .click(closed_id)
        .await
        .expect("click button inside a closed shadow root");

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_download_events_stay_in_their_user_context() {
    if !firefox_available() {
        eprintln!("skipping firefox_download_events_stay_in_their_user_context: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let default_session = EngineSession::launch(cfg.clone())
        .await
        .expect("launch default Firefox context");
    let mut isolated_session = default_session
        .create_isolated_context(&cfg)
        .await
        .expect("create isolated Firefox context");

    let tree = isolated_session
        .open(&format!("{base}/download-page"))
        .await
        .expect("open download fixture");
    let download_link = find_action_id(&tree, "Download isolated file");
    isolated_session
        .click(download_link)
        .await
        .expect("click download link");

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let isolated_downloads = loop {
        let downloads = isolated_session.downloads();
        if downloads
            .iter()
            .any(|download| download.suggested_filename == "isolated-download.txt")
        {
            break downloads;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "isolated context did not observe its download: {downloads:?}; the server served {served:?}",
            served = served_paths(server_port(&base))
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    tokio::time::sleep(Duration::from_millis(100)).await;
    let default_downloads = default_session.downloads();
    assert!(
        default_downloads.is_empty(),
        "default context observed another user's download: {default_downloads:?}"
    );
    assert!(isolated_downloads.iter().any(|download| {
        download.url.ends_with("/download.bin")
            && download.suggested_filename == "isolated-download.txt"
    }));

    isolated_session
        .close_isolated_context()
        .await
        .expect("close isolated Firefox context");
    default_session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_cross_origin_iframe_tree_order_and_actions() {
    if !firefox_available() {
        eprintln!("skipping firefox_cross_origin_iframe_tree_order_and_actions: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let frame_url = base.replacen("127.0.0.1", "localhost", 1) + "/cross-frame.html";
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");

    let _ = session
        .open(&format!("{base}/main"))
        .await
        .expect("open main page");
    let expression = format!(
        "(() => {{ const frame = document.querySelector('iframe'); frame.insertAdjacentHTML('beforebegin', '<p>Before Cross Frame</p>'); frame.insertAdjacentHTML('afterend', '<p>After Cross Frame</p>'); frame.src = {}; return true; }})()",
        serde_json::to_string(&frame_url).expect("encode frame URL")
    );
    session
        .evaluate(&expression)
        .await
        .expect("navigate iframe to localhost origin");
    let tree = session
        .wait_for(WaitCondition::Text("Cross Frame Text".into()), 5000)
        .await
        .expect("wait for cross-origin frame text");
    let before = tree
        .find("Before Cross Frame")
        .expect("before text in tree");
    let frame = tree
        .find("Cross Frame Text")
        .expect("cross-origin frame text in tree");
    let after = tree.find("After Cross Frame").expect("after text in tree");
    assert!(
        before < frame && frame < after,
        "frame content order was wrong:\n{tree}"
    );

    let button_id = find_action_id(&tree, "Cross Frame Button");
    let clicked = session
        .click(button_id)
        .await
        .expect("click cross-origin frame button");
    assert!(
        clicked.contains("Cross Frame Clicked"),
        "cross-origin frame action did not reach its document:\n{clicked}"
    );

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// Three iframes are fetched concurrently, so the depth-first order has to be
/// restored from the fetch index rather than from completion order. Without that
/// restore the frames are assembled before their parent is reachable and their
/// text disappears from the tree entirely.
#[tokio::test]
async fn firefox_multi_frame_tree_order_survives_concurrent_fetches() {
    if !firefox_available() {
        eprintln!("skipping firefox_multi_frame_tree_order_survives_concurrent_fetches: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::AgentDefault);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");

    let _ = session
        .open(&format!("{base}/multi-frame"))
        .await
        .expect("open the multi-frame page");
    let tree = session
        .wait_for(WaitCondition::Text("FRAME_C_TEXT".into()), 5000)
        .await
        .expect("wait for all three frames to load");

    let before = tree
        .find("BEFORE_FRAMES_TEXT")
        .expect("before text in tree");
    let frame_a = tree.find("FRAME_A_TEXT").expect("frame A text in tree");
    let frame_b = tree.find("FRAME_B_TEXT").expect("frame B text in tree");
    let frame_c = tree.find("FRAME_C_TEXT").expect("frame C text in tree");
    let after = tree.find("AFTER_FRAMES_TEXT").expect("after text in tree");
    assert!(
        before < frame_a && frame_a < frame_b && frame_b < frame_c && frame_c < after,
        "concurrent frame fetches did not preserve document order:\n{tree}"
    );

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_screenshot_pdf_observability_routing_and_dialogs() {
    if !firefox_available() {
        eprintln!(
            "skipping firefox_screenshot_pdf_observability_routing_and_dialogs: Firefox not found"
        );
        return;
    }
    let (base, stop) = start_test_server();
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            resource_policy: ResourcePolicy::AgentDefault,
            dialog_policy: DialogPolicy::SafeDefault,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch Firefox");

    let tree = session
        .open(&format!("{base}/main"))
        .await
        .expect("open main");
    // Dialog override with prompt text
    session.set_dialog_override(true, Some("Alice".into()));
    let prompt_id = find_action_id(&tree, "Ask Prompt");
    let _ = session.click(prompt_id).await.expect("trigger prompt");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        session.evaluate("window.__promptResult").await.unwrap(),
        serde_json::json!("Alice")
    );
    let dlg = session.take_dialog_info().expect("dialog info");
    assert_eq!(dlg.dialog_type, "prompt");
    assert!(dlg.accepted);

    // Screenshot (viewport, full-page, clipped) + scroll preservation
    let _ = session
        .evaluate("window.scrollTo(0, 220)")
        .await
        .expect("scroll");
    let png_b64 = session
        .screenshot(ScreenshotOptions::default())
        .await
        .expect("viewport screenshot");
    assert!(png_b64.starts_with("iVBORw0K"), "expected PNG base64");
    let y_after = session.evaluate_scroll_y().await;
    assert!((y_after - 220.0).abs() < 5.0, "scrollY changed: {y_after}");

    let btn_id = find_action_id(&tree, "Action Button");
    let clip_b64 = session
        .screenshot(ScreenshotOptions {
            action_id: Some(btn_id),
            ..ScreenshotOptions::default()
        })
        .await
        .expect("clipped screenshot");
    assert!(clip_b64.starts_with("iVBORw0K"));

    // PDF export
    let pdf = session
        .print_to_pdf_with_options(PdfExportOptions::default())
        .await
        .expect("print_to_pdf_with_options");
    assert!(pdf.starts_with(b"%PDF-"), "expected PDF header bytes");

    // Observability + extra headers + route mocking
    session
        .set_extra_headers([("X-BiDi-Test".into(), "hello-ff".into())].into())
        .await
        .expect("set_extra_headers");
    session
        .add_route(RouteRule {
            url_pattern: "*/api/data.json*".into(),
            status: 200,
            content_type: "application/json".into(),
            body: r#"{"server":"mocked","ok":true}"#.into(),
            abort: false,
        })
        .await
        .expect("add_route");
    assert_eq!(session.list_routes().len(), 1);

    let _ = session
        .open(&format!("{base}/console-net"))
        .await
        .expect("open console-net");
    session
        .wait_for(WaitCondition::NetworkIdle { quiet_ms: 200 }, 3000)
        .await
        .ok();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let fetched = session.evaluate("window.__fetched").await.unwrap();
    assert_eq!(
        fetched,
        serde_json::json!(r#"{"server":"mocked","ok":true}"#)
    );
    let hdr_echo = session.evaluate("window.__hdrEcho").await.unwrap();
    assert!(
        hdr_echo
            .as_str()
            .unwrap_or("")
            .contains("\"hasHeader\":true"),
        "expected X-BiDi-Test header, got: {hdr_echo}"
    );

    let logs = session.console_entries(None);
    assert!(logs.iter().any(|l| l.text.contains("bidi-console-token")));
    // 1.9 records a Firefox warning as `warning`, the same word Chromium
    // reports, so one filter answers the same call on both engines.
    let warnings = session.console_entries(Some("warning"));
    assert!(!warnings.is_empty());
    assert!(warnings.iter().all(|entry| entry.level == "warning"));
    // Firefox puts `info` in `level` for every console call and the call's
    // name in `method`. A caller filtering `log` must find `console.log`.
    let logged = session.console_entries(Some("log"));
    assert!(
        logged
            .iter()
            .any(|entry| entry.text.contains("bidi-console-token")),
        "console.log must be recorded at level `log`, got: {:?}",
        session.console_entries(None)
    );
    let net = session.network_entries(false);
    assert!(net.iter().any(|n| n.url.contains("/headers-echo")));
    if let Some(hdr_req) = net.iter().find(|n| n.url.contains("/headers-echo")) {
        let body = session
            .network_response_body(&hdr_req.request_id)
            .await
            .expect("network_response_body");
        assert!(body.contains("hasHeader"));
    }

    session.clear_routes().await.expect("clear_routes");
    assert!(session.list_routes().is_empty());

    // Emulation + permissions
    session
        .emulate(EmulationOptions {
            viewport: Some(ViewportOptions {
                width: 800,
                height: 600,
                device_scale_factor: 2.0,
                mobile: false,
            }),
            timezone: Some("Asia/Tokyo".into()),
            locale: Some("ja-JP".into()),
            geolocation: Some(GeolocationOptions {
                latitude: 35.6762,
                longitude: 139.6503,
                accuracy: 10.0,
            }),
        })
        .await
        .expect("emulate");
    assert_eq!(
        session.evaluate("window.innerWidth").await.unwrap(),
        serde_json::json!(800)
    );
    assert_eq!(
        session
            .evaluate("Intl.DateTimeFormat().resolvedOptions().timeZone")
            .await
            .unwrap(),
        serde_json::json!("Asia/Tokyo")
    );
    session
        .grant_permissions(None, &["geolocation".into()])
        .await
        .expect("grant_permissions");
    session.reset_emulation().await.expect("reset_emulation");

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn firefox_tabs_isolated_context_storage_and_detach_reattach() {
    if !firefox_available() {
        eprintln!(
            "skipping firefox_tabs_isolated_context_storage_and_detach_reattach: Firefox not found"
        );
        return;
    }
    let (base, stop) = start_test_server();
    let cfg = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            persistent: true,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg.clone())
        .await
        .expect("launch persistent Firefox");

    let tree = session
        .open(&format!("{base}/main"))
        .await
        .expect("open main");
    let opener_id = session.target_id().to_string();
    let existing: HashSet<String> = session
        .list_tabs()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.target_id)
        .collect();

    let popup_btn = find_action_id(&tree, "Open Popup");
    let _ = session.click(popup_btn).await.expect("open popup");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let tabs = session.list_tabs().await.expect("list_tabs");
    assert!(tabs.len() >= 2, "expected popup tab, got: {tabs:?}");
    let popup = session
        .take_popup_for(&opener_id, &existing)
        .expect("popup captured");
    let popup_tree = session
        .select_tab(&popup.target_id, &cfg)
        .await
        .expect("select popup tab");
    assert!(popup_tree.contains("Popup Window"));

    let closed_tree = session
        .close_tab(&popup.target_id, &cfg)
        .await
        .expect("close popup tab")
        .expect("switched back tree");
    assert!(closed_tree.contains("BiDi Main Heading"));

    // Storage export/import + isolated context
    let _ = session
        .open(&format!("{base}/storage"))
        .await
        .expect("open storage");
    let _ = session
        .evaluate("localStorage.setItem('lsKey', 'lsVal')")
        .await
        .expect("set localStorage");
    let state = session
        .export_storage_state()
        .await
        .expect("export_storage_state");
    assert!(state["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "ff_cookie" && c["value"] == "cookie_val"));

    let mut isolated = session
        .create_isolated_context(&cfg)
        .await
        .expect("create_isolated_context");
    let _ = isolated
        .open(&format!("{base}/page2"))
        .await
        .expect("open in isolated");
    assert_eq!(
        isolated
            .evaluate("localStorage.getItem('lsKey')")
            .await
            .unwrap(),
        serde_json::Value::Null
    );
    let _ = isolated
        .import_storage_state(&state)
        .await
        .expect("import_storage_state");
    assert_eq!(
        isolated
            .evaluate("localStorage.getItem('lsKey')")
            .await
            .unwrap(),
        serde_json::json!("lsVal")
    );
    isolated
        .close_isolated_context()
        .await
        .expect("close_isolated_context");

    // Detach & re-attach preserving live DOM state
    let _ = session
        .evaluate("window.__persistedMarker = 'alive-42'")
        .await
        .unwrap();
    let target_url = session.current_url().to_string();
    let stale_context_id = session.target_id().to_string();
    let detached = session
        .detach_async()
        .await
        .expect("detach Firefox session");
    assert_eq!(detached.engine, BrowserEngine::Firefox);

    struct DetachedCleanup {
        pid: u32,
        dir: std::path::PathBuf,
    }
    impl Drop for DetachedCleanup {
        fn drop(&mut self) {
            if self.pid != 0 {
                #[cfg(unix)]
                if let Some(pid) = i32::try_from(self.pid).ok().and_then(rustix_pid) {
                    signal_kill_group(pid);
                }
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
    }
    let _detached_guard = DetachedCleanup {
        pid: detached.pid,
        dir: detached.user_data_dir.clone(),
    };

    let mut reattached = EngineSession::attach_with_target_url(
        detached.browser_ws_url.clone(),
        Some(detached.target_id.clone()),
        Some(target_url.clone()),
        &cfg,
    )
    .await
    .expect("reattach Firefox session");
    assert_ne!(reattached.target_id(), stale_context_id.as_str());
    assert_eq!(
        reattached
            .evaluate("window.__persistedMarker")
            .await
            .unwrap(),
        serde_json::json!("alive-42")
    );

    assert!(matches!(
        reattached.click(u32::MAX).await,
        Err(CoreError::ActionNotFound(u32::MAX))
    ));
    let next_stale_context_id = reattached.target_id().to_string();
    reattached.shutdown().await;

    let reattached_again = EngineSession::attach_with_target_url(
        detached.browser_ws_url,
        Some(next_stale_context_id.clone()),
        Some(target_url.clone()),
        &cfg,
    )
    .await
    .expect("reattach after invalid action cleanup");
    assert_ne!(reattached_again.target_id(), next_stale_context_id.as_str());
    assert_eq!(reattached_again.current_url(), target_url.as_str());

    reattached_again.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
fn rustix_pid(raw: i32) -> Option<u32> {
    (raw > 0).then_some(raw as u32)
}

#[cfg(unix)]
fn signal_kill_group(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-9", &format!("-{pid}")])
        .status();
}

/// Decode a capture into RGBA8 for the pixel assertions.
fn decode_png(png_base64: &str) -> (u32, u32, Vec<u8>) {
    let bytes = flashbrowse_cdp::protocol::fetch::decode_base64(png_base64).expect("base64");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    let frame = &buffer[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => frame.to_vec(),
        png::ColorType::Rgb => frame
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2], 255])
            .collect(),
        other => panic!("unexpected capture color type {other:?}"),
    };
    (info.width, info.height, rgba)
}

#[tokio::test]
async fn firefox_marked_screenshot_labels_visible_actions() {
    if !firefox_available() {
        eprintln!("skipping firefox_marked_screenshot_labels_visible_actions: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch Firefox");

    let tree = session
        .open(&format!("{base}/marks-page"))
        .await
        .expect("open marks page");
    session
        .evaluate("window.scrollTo(0, 1900)")
        .await
        .expect("scroll");

    let plain = session
        .screenshot(ScreenshotOptions {
            prepare_lazy_content: false,
            ..ScreenshotOptions::default()
        })
        .await
        .expect("unmarked screenshot");
    let marked = session
        .screenshot_marked(ScreenshotOptions {
            marks: true,
            prepare_lazy_content: false,
            ..ScreenshotOptions::default()
        })
        .await
        .expect("marked screenshot");

    assert!(marked.png_base64.starts_with("iVBORw0K"), "expected PNG");
    assert_ne!(
        marked.png_base64, plain,
        "a marked capture must differ from an unmarked one"
    );

    let deep = marked
        .marks
        .iter()
        .find(|m| m.name.contains("Deep button"))
        .expect("the deep button must be marked");
    assert!(
        (deep.x - 100.0).abs() < 1.0 && (deep.y - 2000.0).abs() < 1.0,
        "marks must be reported in document CSS pixels, got ({}, {})",
        deep.x,
        deep.y
    );
    assert!(
        !marked.marks.iter().any(|m| m.name.contains("Top link")),
        "an element above the viewport must not be marked"
    );

    let (_, _, marked_frame) = decode_png(&marked.png_base64);
    assert!(
        marked_frame
            .as_chunks::<4>()
            .0
            .contains(&[255, 0, 255, 255]),
        "the marked capture must contain mark outlines"
    );
    let (_, _, plain_frame) = decode_png(&plain);
    assert!(
        !plain_frame.as_chunks::<4>().0.contains(&[255, 0, 255, 255]),
        "an unmarked capture must not contain mark outlines"
    );

    assert_eq!(
        session.last_tree(),
        tree,
        "a marked capture must not change the action tree"
    );

    stop.store(true, Ordering::Relaxed);
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_select_handles_a_framework_combobox() {
    if !firefox_available() {
        eprintln!("skipping firefox_select_handles_a_framework_combobox: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch Firefox");

    let tree = session
        .open(&format!("{base}/combobox-page"))
        .await
        .expect("open combobox page");
    let id = find_action_id(&tree, "Choose a country");

    session.select(id, "France").await.expect("select France");
    assert_eq!(
        session
            .evaluate("window.__selected")
            .await
            .expect("read selection"),
        serde_json::json!("fr"),
        "the option click must reach the page"
    );
    assert_eq!(
        session
            .evaluate("document.getElementById('trigger').getAttribute('aria-expanded')")
            .await
            .expect("read aria-expanded"),
        serde_json::json!("false"),
        "the popup must close"
    );

    let error = session
        .select(id, "Atlantis")
        .await
        .expect_err("a no-match select must be an error");
    assert!(
        matches!(error, CoreError::SelectNoMatch { .. }),
        "expected SelectNoMatch, got {error:?}"
    );
    assert_eq!(
        session
            .evaluate("window.__selected")
            .await
            .expect("read selection"),
        serde_json::json!("fr"),
        "a failed select must not change the selection"
    );

    stop.store(true, Ordering::Relaxed);
    session.shutdown().await;
}

/// The option scan must stay inside the popup this combobox owns.
///
/// The page puts a `role="menuitem"` decoy earlier in the document than the
/// real listbox, which a whole-document scan would click first.
#[tokio::test]
async fn firefox_select_does_not_click_a_decoy_outside_the_popup() {
    if !firefox_available() {
        eprintln!(
            "skipping firefox_select_does_not_click_a_decoy_outside_the_popup: Firefox not found"
        );
        return;
    }
    let (base, stop) = start_test_server();
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch Firefox");

    let tree = session
        .open(&format!("{base}/combobox-decoy-page"))
        .await
        .expect("open the decoy combobox page");
    let id = find_action_id(&tree, "Choose a country");

    session.select(id, "France").await.expect("select France");

    assert_eq!(
        session
            .evaluate("window.__selected")
            .await
            .expect("read selection"),
        serde_json::json!("fr"),
        "the real option must be the one that was clicked"
    );
    assert_eq!(
        session
            .evaluate("window.__decoy === undefined ? '' : String(window.__decoy)")
            .await
            .expect("read decoy"),
        serde_json::json!(""),
        "the decoy outside the popup must never be clicked"
    );

    stop.store(true, Ordering::Relaxed);
    session.shutdown().await;
}

/// Sustained exercise of the two features the release soak never calls.
///
/// `scripts/soak.mjs` drives the `v15` suite, which never asks for a marked
/// screenshot or a combobox selection, so the 30-minute release soaks prove the
/// engine survives and say nothing about these two paths. The round count comes
/// from `FLASHBROWSE_FEATURE_SOAK_ITERATIONS` so the default keeps the suite
/// quick while a long run is one env var away.
#[tokio::test]
async fn firefox_marked_captures_and_selects_stay_correct_over_many_rounds() {
    if !firefox_available() {
        eprintln!("skipping firefox_marked_captures_and_selects_stay_correct_over_many_rounds: Firefox not found");
        return;
    }
    let rounds: usize = std::env::var("FLASHBROWSE_FEATURE_SOAK_ITERATIONS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(25);
    let (base, stop) = start_test_server();
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch Firefox");

    let mut expected_marks: Option<usize> = None;
    let mut round_times: Vec<std::time::Duration> = Vec::with_capacity(rounds);
    let started = std::time::Instant::now();

    for round in 0..rounds {
        let round_start = std::time::Instant::now();

        session
            .open(&format!("{base}/marks-page"))
            .await
            .unwrap_or_else(|error| panic!("round {round}: open marks page failed: {error}"));
        let marked = session
            .screenshot_marked(ScreenshotOptions::default())
            .await
            .unwrap_or_else(|error| panic!("round {round}: marked capture failed: {error}"));
        assert!(
            !marked.marks.is_empty(),
            "round {round}: the capture must carry marks"
        );
        match expected_marks {
            None => expected_marks = Some(marked.marks.len()),
            Some(expected) => assert_eq!(
                marked.marks.len(),
                expected,
                "round {round}: the mark count drifted"
            ),
        }

        let tree = session
            .open(&format!("{base}/combobox-page"))
            .await
            .unwrap_or_else(|error| panic!("round {round}: open combobox page failed: {error}"));
        let id = find_action_id(&tree, "Choose a country");
        session
            .select(id, "France")
            .await
            .unwrap_or_else(|error| panic!("round {round}: select failed: {error}"));
        assert_eq!(
            session
                .evaluate("window.__selected")
                .await
                .expect("read selection"),
            serde_json::json!("fr"),
            "round {round}: the selection must land"
        );

        round_times.push(round_start.elapsed());
    }

    if round_times.len() >= 20 {
        // One slow round is noise, not a leak: a loaded runner stretches a
        // single round without the browser growing at all. The median of a
        // third of the rounds ignores that one round, and a real leak makes
        // every later round slower, so the median moves with it. The mean of
        // the last two rounds did not: one stretched round was enough to call
        // a healthy browser a leak.
        let third = round_times.len() / 3;
        let median = |slice: &[std::time::Duration]| {
            let mut seconds: Vec<f64> = slice.iter().map(|value| value.as_secs_f64()).collect();
            seconds.sort_by(|left, right| {
                left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
            });
            seconds[seconds.len() / 2]
        };
        let first = median(&round_times[..third]);
        let last = median(&round_times[round_times.len() - third..]);
        assert!(
            last < first * 3.0,
            "firefox: round time grew from {first:.3}s to {last:.3}s, which looks like a leak"
        );
    }
    eprintln!(
        "firefox feature soak: {rounds} rounds in {:?}, marks per capture {:?}",
        started.elapsed(),
        expected_marks
    );

    stop.store(true, Ordering::Relaxed);
    session.shutdown().await;
}

/// The shapes where the Firefox DOM walk used to disagree with Chromium's
/// accessibility tree: an SVG stylesheet, an inert subtree, a hidden
/// pseudo-element, a wrapping label that names its control with `aria-label`,
/// an ARIA slider value, a row header, a layout table, a named section, a
/// page-level and a nested header, a custom combobox and a `<pre>` block.
///
/// Both engines are checked when Chrome is available: the point is that the
/// same page renders the same way, not merely that Firefox emits some text.
#[tokio::test]
async fn firefox_extraction_edges_match_chromium() {
    if !firefox_available() {
        eprintln!("skipping firefox_extraction_edges_match_chromium: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::FullRender);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");
    let url = format!("{base}/extraction-edges");
    let tree = session.open(&url).await.expect("open extraction edges");

    // An SVG `<style>` is a stylesheet, not page text: its `tagName` is
    // lowercase, so a case-sensitive skip set let the rules through.
    assert!(
        !tree.contains("svg_css_leak"),
        "an inline SVG stylesheet leaked into the tree:\n{tree}"
    );
    assert!(
        tree.contains("SVG_VISIBLE_TEXT"),
        "the SVG text itself was lost:\n{tree}"
    );

    // An inert subtree is not rendered, not focusable and not in Chromium's
    // tree.
    assert!(
        !tree.contains("INERT_SECRET_TEXT") && !tree.contains("Inert button"),
        "inert content leaked into the tree:\n{tree}"
    );

    // A pseudo-element with `visibility: hidden` draws nothing.
    assert!(
        !tree.contains("HIDDEN_PSEUDO_TEXT"),
        "a hidden pseudo-element leaked into the tree:\n{tree}"
    );
    assert!(
        tree.contains("Visible after hidden pseudo"),
        "the element after the hidden pseudo was lost:\n{tree}"
    );

    // The control is named by `aria-label`, so the label's visible words are
    // not a repeat of that name and must survive.
    assert!(
        tree.contains("Accept") && tree.contains("extra"),
        "the wrapping label's own text was dropped:\n{tree}"
    );

    // A custom slider states its value in ARIA attributes.
    assert!(
        tree.contains("value=\"42\""),
        "the ARIA value of the slider was lost:\n{tree}"
    );

    // A row header keeps its role. A header cell is printed as part of its
    // row line either way, so the role is read from the raw AX nodes.
    let raw = session
        .raw_ax_nodes()
        .await
        .expect("read the raw accessibility nodes");
    assert!(
        raw.iter().any(|node| node
            .role
            .as_ref()
            .is_some_and(|role| role.as_text() == "rowheader")),
        "a `<th scope=row>` did not become a row header:\n{tree}"
    );
    assert!(
        !tree.contains("Row: Layout cell text | Layout second"),
        "a layout table was rendered as a data table:\n{tree}"
    );
    assert!(
        tree.contains("Layout cell text") && tree.contains("Layout second"),
        "a layout table's text was lost:\n{tree}"
    );
    // A CSS border does not make a table a data table for Chromium; the
    // `border` attribute does.
    assert!(
        !tree.contains("Row: Bordered cell one | Bordered cell two"),
        "a CSS-bordered layout table became a data table:\n{tree}"
    );
    assert!(
        tree.contains("Row: Attribute border one | Attribute border two"),
        "a table with a border attribute lost its rows:\n{tree}"
    );
    assert!(
        tree.contains("Region: Billing"),
        "a named section did not become a region:\n{tree}"
    );

    // A page-level header is a banner; a header inside `<main>` is not, so
    // exactly one banner line exists and both headers keep their text.
    let banners = tree
        .lines()
        .filter(|line| line.trim_start().starts_with("Banner"))
        .count();
    assert_eq!(
        banners, 1,
        "the page should have exactly one banner landmark:\n{tree}"
    );
    assert!(
        tree.contains("PAGE_HEADER_TEXT") && tree.contains("MAIN_HEADER_TEXT"),
        "a header's text was lost:\n{tree}"
    );

    // A custom combobox reports the text the user reads as its value.
    assert!(
        tree.contains("Combobox: \"Choose a country\" (value=\"Choose a country\")"),
        "the custom combobox value was lost:\n{tree}"
    );

    // Newlines inside `<pre>` are content.
    assert!(
        tree.contains("Text: alpha\\nbeta"),
        "the newlines of a `<pre>` block were collapsed:\n{tree}"
    );

    // The same page on Chromium: the trees have to agree once session-scoped
    // action ids are normalized away.
    if !flashbrowse_cdp::test_support::skip_no_chrome() {
        let chrome_config = EngineSessionConfig {
            base: SessionConfig {
                engine: BrowserEngine::Chrome,
                resource_policy: ResourcePolicy::FullRender,
                ..SessionConfig::default()
            },
            ..EngineSessionConfig::default()
        };
        let mut chrome = EngineSession::launch(chrome_config)
            .await
            .expect("launch Chrome session");
        let chrome_tree = chrome
            .open(&url)
            .await
            .expect("open extraction edges on Chrome");
        chrome.shutdown().await;
        let firefox_normalized = common::parity::normalize_action_ids(&tree);
        let chrome_normalized = common::parity::normalize_action_ids(&chrome_tree);
        assert_eq!(
            firefox_normalized,
            chrome_normalized,
            "the engines disagree on the extraction edges:\n{}",
            common::parity::first_difference(
                "chrome",
                &chrome_normalized,
                "firefox",
                &firefox_normalized
            )
        );
    }

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// The depth cut can fall on a shadow tree. Its visible text is the slot's
/// assigned node, counted once, and the unrendered fallback is not counted.
#[tokio::test]
async fn firefox_a_depth_cut_inside_a_shadow_tree_counts_the_rendered_text() {
    if !firefox_available() {
        eprintln!(
            "skipping firefox_a_depth_cut_inside_a_shadow_tree_counts_the_rendered_text: Firefox not found"
        );
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::FullRender);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");
    let tree = session
        .open(&format!("{base}/deep-shadow"))
        .await
        .expect("open deep shadow");

    assert!(
        tree.contains("Deep Shadow"),
        "the page itself was not read:\n{tree}"
    );
    for expected in [
        "SHADOW_ONLY_TEXT",
        "SHADOW_ASSIGNED_TEXT",
        "SHADOW_FALLBACK_TEXT",
    ] {
        assert!(
            !tree.contains(expected),
            "content below the depth limit was presented as read:\n{tree}"
        );
    }
    assert!(
        tree.contains("are not in this tree"),
        "the tree did not state that it left the deep content out:\n{tree}"
    );
    let meta = session.snapshot_meta();
    assert!(
        meta.omitted_nodes >= 30,
        "the cut counted too few nodes: {meta:?}"
    );
    assert_eq!(
        meta.omitted_text_nodes, 2,
        "the cut must count the text its shadow trees render and not the slot fallback: {meta:?}"
    );

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// A page deeper than the walk reads must say how much it left out, in the
/// tree and in the snapshot meta. Chromium reads its whole tree, so this is
/// the Firefox-specific half of the accuracy contract.
#[tokio::test]
async fn firefox_deep_page_reports_what_the_walk_left_out() {
    if !firefox_available() {
        eprintln!("skipping firefox_deep_page_reports_what_the_walk_left_out: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::FullRender);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");
    let tree = session
        .open(&format!("{base}/deep-nest"))
        .await
        .expect("open deep nest");

    assert!(
        tree.contains("Deep Nest"),
        "the page itself was not read:\n{tree}"
    );
    assert!(
        !tree.contains("DEEPEST_SECRET_TEXT"),
        "content below the depth limit was presented as read:\n{tree}"
    );
    assert!(
        tree.contains("are not in this tree"),
        "the tree did not state that it left the deep content out:\n{tree}"
    );
    let default_meta = session.snapshot_meta();
    assert!(default_meta.truncated, "default meta: {default_meta:?}");
    assert!(
        default_meta.omitted_nodes > 0,
        "default meta: {default_meta:?}"
    );
    assert!(
        default_meta.omitted_text_nodes > 0,
        "default meta: {default_meta:?}"
    );

    // A render with options reports the same omission in the meta, so a
    // caller that reads only the counts still learns about it.
    session.set_snapshot_options(SnapshotOptions {
        geometry: true,
        ..SnapshotOptions::default()
    });
    let rendered = session.rebuild_tree().await.expect("rebuild with geometry");
    let meta = session.snapshot_meta();
    assert!(
        meta.truncated,
        "the snapshot meta did not mark the tree as truncated: {meta:?}"
    );
    assert!(
        meta.omitted_nodes > 0,
        "the snapshot meta counted no omitted nodes: {meta:?}"
    );
    assert!(
        meta.omitted_text_nodes > 0,
        "the snapshot meta did not count the omitted text: {meta:?}"
    );
    assert!(
        rendered.contains("are not in this tree"),
        "the re-rendered tree did not carry the omission note:\n{rendered}"
    );

    session.set_snapshot_options(SnapshotOptions::default());
    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// A selector is a query over the page, not over its top document: an element
/// inside an iframe has to resolve, and a selector that matches in two frames
/// has to be reported as ambiguous.
#[tokio::test]
async fn firefox_selector_targeting_reaches_child_frames() {
    if !firefox_available() {
        eprintln!("skipping firefox_selector_targeting_reaches_child_frames: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::FullRender);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");
    open_expecting_service(&mut session, &base, "/frame-selector").await;

    let resolved = session
        .resolve_target(&Target::Selector("#frame-only".to_string()))
        .await
        .expect("an element inside an iframe is a target of the page");
    assert_eq!(resolved.role, "button");
    assert_eq!(resolved.name, "Child duplicate button");

    let ambiguous = session
        .resolve_target(&Target::Selector(".dup".to_string()))
        .await
        .expect_err("a selector that matches in two frames is ambiguous");
    match ambiguous {
        CoreError::AmbiguousTarget { candidates, .. } => {
            assert!(
                candidates.contains("Parent duplicate button")
                    && candidates.contains("Child duplicate button"),
                "both frames' matches must be named: {candidates}"
            );
        }
        other => panic!("expected AmbiguousTarget, got {other:?}"),
    }

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// Geometry of an element inside a frame is expressed in the top-level
/// viewport, and the batched measurement keeps that offset.
#[tokio::test]
async fn firefox_batched_geometry_keeps_the_frame_offset() {
    if !firefox_available() {
        eprintln!("skipping firefox_batched_geometry_keeps_the_frame_offset: Firefox not found");
        return;
    }
    let (base, stop) = start_test_server();
    let (cfg, _root) = ff_config(ResourcePolicy::FullRender);
    let _ff_session_guard = lock_firefox_session().await;
    let mut session = EngineSession::launch(cfg)
        .await
        .expect("launch Firefox session");
    session
        .open(&format!("{base}/geometry-frame"))
        .await
        .expect("open geometry frame");
    session.set_snapshot_options(SnapshotOptions {
        geometry: true,
        ..SnapshotOptions::default()
    });
    let tree = session.rebuild_tree().await.expect("rebuild with geometry");
    let line = tree
        .lines()
        .find(|line| line.contains("Frame button"))
        .unwrap_or_else(|| panic!("the frame button is not in the tree:\n{tree}"));
    let (x, y, width, height) = common::parity::parse_geometry(line)
        .unwrap_or_else(|| panic!("no geometry suffix on {line:?}"));
    // The iframe sits at 120,80 and the button at 10,10 inside it.
    assert!(
        (x - 130.0).abs() <= 1.0,
        "the frame offset was not added to x: {x} in {line}"
    );
    assert!(
        (y - 90.0).abs() <= 1.0,
        "the frame offset was not added to y: {y} in {line}"
    );
    assert!(
        (width - 100.0).abs() <= 1.0 && (height - 40.0).abs() <= 1.0,
        "the button's own box was not measured: {width}x{height} in {line}"
    );
    assert_eq!(
        session.snapshot_meta().geometry_missing,
        0,
        "every actionable node of the page was measurable"
    );

    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}
