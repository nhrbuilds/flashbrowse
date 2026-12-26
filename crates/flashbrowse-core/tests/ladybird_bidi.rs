//! Ladybird engine coverage over WebDriver BiDi.
//!
//! Every test here drives a real Ladybird browser through `EngineSession`, so
//! it is skipped unless a driver is present. Set `LADYBIRD_PATH` to select a
//! driver binary and `FLASHBROWSE_REQUIRE_LADYBIRD=1` to turn a skip into a
//! failure.
//!
//! These tests are not part of CI: Ladybird builds are large and the suite
//! starts one browser service per test.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::session::{
    CookieSpec, CoreError, EmulationOptions, EngineSession, EngineSessionConfig,
    GeolocationOptions, PdfOptions, SessionConfig, ViewportOptions,
};
use flashbrowse_core::BrowserEngine;
use tokio::sync::Mutex;

/// One Ladybird service at a time: the tests share the driver port pool and
/// each browser takes a noticeable amount of memory.
static LADYBIRD_SERVICE_LOCK: Mutex<()> = Mutex::const_new(());

fn ladybird_available() -> bool {
    let required = std::env::var("FLASHBROWSE_REQUIRE_LADYBIRD").as_deref() == Ok("1");
    match flashbrowse_bidi::find_ladybird_driver(None) {
        Ok(path) => {
            eprintln!("ladybird driver: {}", path.display());
            true
        }
        Err(error) if required => panic!("FLASHBROWSE_REQUIRE_LADYBIRD=1 but no driver: {error}"),
        Err(error) => {
            eprintln!("skipping ladybird test: {error}");
            false
        }
    }
}

fn ladybird_no_sandbox() -> bool {
    std::env::var("FLASHBROWSE_LADYBIRD_NO_SANDBOX").as_deref() == Ok("1")
}

fn ladybird_config(root: &std::path::Path) -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Ladybird,
            mcp_file_root: Some(root.to_path_buf()),
            ..SessionConfig::default()
        },
        ladybird_no_sandbox: ladybird_no_sandbox(),
        ..EngineSessionConfig::default()
    }
}

/// Pull the first `[N]` action id out of the line that mentions `needle`.
fn find_action_id(tree: &str, needle: &str) -> u32 {
    for line in tree.lines() {
        if !line.contains(needle) {
            continue;
        }
        let Some(open) = line.find('[') else { continue };
        let Some(close) = line.get(open..).and_then(|rest| rest.find(']')) else {
            continue;
        };
        let digits = line.get(open.saturating_add(1)..open.saturating_add(close));
        if let Some(id) = digits.and_then(|value| value.parse::<u32>().ok()) {
            return id;
        }
    }
    panic!("no action id for {needle:?} in tree:\n{tree}");
}

fn assert_unsupported<T>(result: Result<T, CoreError>, what: &str) {
    match result {
        Ok(_) => panic!("{what} must be refused on the ladybird engine"),
        Err(error) => {
            assert_eq!(error.kind(), "unsupported_by_engine", "{what}: {error}");
            let message = error.to_string();
            assert!(message.contains("ladybird"), "{what}: {message}");
        }
    }
}

fn start_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fixture server");
    let port = listener.local_addr().expect("fixture port").port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if flag.load(Ordering::Relaxed) {
                break;
            }
            std::thread::spawn(move || serve(stream));
        }
    });
    (format!("http://127.0.0.1:{port}"), stop)
}

fn serve(mut stream: TcpStream) {
    let mut head = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !String::from_utf8_lossy(&head).contains("\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(chunk.get(..read).unwrap_or_default()),
        }
    }
    let request = String::from_utf8_lossy(&head).to_string();
    let path = request
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let (status, content_type, body) = fixture(&path);
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn fixture(path: &str) -> (&'static str, &'static str, String) {
    let html = "text/html; charset=utf-8";
    match path {
        "/index.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture index</h1>\
             <button id=\"go\" onclick=\"document.getElementById('out').textContent='clicked'\">Go</button>\
             <p id=\"out\">idle</p></body></html>"
                .to_string(),
        ),
        "/form.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture form</h1>\
             <label for=\"name\">Name</label><input id=\"name\" type=\"text\" value=\"\">\
             <select id=\"color\"><option value=\"Red\">Red</option><option value=\"Blue\">Blue</option></select>\
             <button id=\"submit\" onclick=\"document.getElementById('out').textContent='submitted '+document.getElementById('name').value+' '+document.getElementById('color').value\">Submit</button>\
             <p id=\"out\">idle</p></body></html>"
                .to_string(),
        ),
        "/iframe.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture frames</h1>\
             <iframe id=\"inner\" src=\"/inner.html\" width=\"320\" height=\"200\"></iframe></body></html>"
                .to_string(),
        ),
        "/inner.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h2 id=\"inner-h\">Inner idle</h2>\
             <button id=\"inner-b\" onclick=\"document.getElementById('inner-h').textContent='Inner clicked'\">Inner button</button>\
             </body></html>"
                .to_string(),
        ),
        "/dialog.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture dialogs</h1>\
             <button id=\"alert-b\" onclick=\"window.alert('Alert fired')\">Alert</button>\
             <button id=\"confirm-b\" onclick=\"document.getElementById('d-out').textContent='confirm '+window.confirm('Confirm?')\">Confirm</button>\
             <button id=\"prompt-b\" onclick=\"document.getElementById('d-out').textContent='prompt '+window.prompt('Your name?','none')\">Prompt</button>\
             <p id=\"d-out\">idle</p></body></html>"
                .to_string(),
        ),
        "/console.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture console</h1>\
             <button id=\"log-b\" onclick=\"console.log('ping 1');console.warn('ping 2');console.error('ping 3')\">Log</button>\
             <p id=\"c-out\">idle</p></body></html>"
                .to_string(),
        ),
        "/net.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture network</h1>\
             <p id=\"n-out\">idle</p>\
             <script>fetch('/data.json').then(r=>r.text()).then(t=>document.getElementById('n-out').textContent=t);\
             fetch('/missing.json').catch(()=>{});</script></body></html>"
                .to_string(),
        ),
        "/data.json" => ("200 OK", "application/json", "{\"ok\":true}".to_string()),
        "/download.html" => (
            "200 OK",
            html,
            "<!doctype html><html><body><h1>Fixture download</h1>\
             <a id=\"dl\" href=\"/file.txt\" download=\"file.txt\">Download</a></body></html>"
                .to_string(),
        ),
        "/file.txt" => ("200 OK", "text/plain; charset=utf-8", "fixture\n".to_string()),
        _ => ("404 Not Found", html, "<!doctype html><html><body>not found</body></html>".to_string()),
    }
}

#[tokio::test]
async fn ladybird_reads_and_acts_on_a_local_page() {
    if !ladybird_available() {
        return;
    }
    let _service = LADYBIRD_SERVICE_LOCK.lock().await;
    let (base, _stop) = start_server();
    let root = tempfile::Builder::new()
        .prefix("flashbrowse-ladybird-loop-")
        .tempdir()
        .expect("file root");
    let mut session = EngineSession::launch(ladybird_config(root.path()))
        .await
        .expect("launch ladybird");
    assert_eq!(session.engine(), BrowserEngine::Ladybird);

    let tree = session
        .open(&format!("{base}/form.html"))
        .await
        .expect("open the form fixture");
    assert!(tree.contains("Fixture form"), "{tree}");
    assert!(tree.contains("Textbox: \"Name\""), "{tree}");

    let name_id = find_action_id(&tree, "Textbox: \"Name\"");
    let tree = session.fill(name_id, "Zed").await.expect("fill the name");
    assert!(tree.contains("value=\"Zed\""), "{tree}");

    let color_id = find_action_id(&tree, "Combobox");
    let tree = session
        .select(color_id, "Blue")
        .await
        .expect("select a value");
    assert!(tree.contains("value=\"Blue\""), "{tree}");

    let submit_id = find_action_id(&tree, "Button: \"Submit\"");
    session.click(submit_id).await.expect("submit the form");
    let out = session
        .evaluate("document.getElementById('out').textContent")
        .await
        .expect("read the form result");
    assert_eq!(out.as_str(), Some("submitted Zed Blue"));

    let png = session
        .screenshot_viewport()
        .await
        .expect("take a viewport screenshot");
    assert!(png.starts_with("iVBOR"), "not a PNG payload: {png:.32}");

    session
        .open(&format!("{base}/console.html"))
        .await
        .expect("open the console fixture");
    let tree = session
        .rebuild_tree()
        .await
        .expect("read the console fixture");
    let log_id = find_action_id(&tree, "Button: \"Log\"");
    session.click(log_id).await.expect("emit console entries");
    let entries = session.console_entries(None);
    assert!(
        entries.iter().any(|entry| entry.text == "ping 1"),
        "missing console entries: {entries:?}"
    );

    let tree = session
        .open(&format!("{base}/iframe.html"))
        .await
        .expect("open the frame fixture");
    assert!(tree.contains("Inner button"), "{tree}");
    let inner_id = find_action_id(&tree, "Button: \"Inner button\"");
    session
        .click(inner_id)
        .await
        .expect("click inside the frame");
    let heading = session
        .evaluate(
            "document.getElementById('inner').contentDocument.getElementById('inner-h').textContent",
        )
        .await
        .expect("read the frame heading");
    assert_eq!(heading.as_str(), Some("Inner clicked"));

    session.shutdown().await;
}

#[tokio::test]
async fn ladybird_gated_features_answer_with_a_typed_error() {
    if !ladybird_available() {
        return;
    }
    let _service = LADYBIRD_SERVICE_LOCK.lock().await;
    let (base, _stop) = start_server();
    let root = tempfile::Builder::new()
        .prefix("flashbrowse-ladybird-gates-")
        .tempdir()
        .expect("file root");
    let config = ladybird_config(root.path());
    let context_config = config.clone();
    let mut session = EngineSession::launch(config)
        .await
        .expect("launch ladybird");
    session
        .open(&format!("{base}/net.html"))
        .await
        .expect("open the network fixture");

    assert_unsupported(session.cookies().await, "cookies");
    assert_unsupported(
        session
            .set_cookie(&CookieSpec {
                name: "probe".to_string(),
                value: "1".to_string(),
                ..CookieSpec::default()
            })
            .await,
        "set_cookie",
    );
    assert_unsupported(session.delete_cookie("probe").await, "delete_cookie");
    assert_unsupported(session.clear_cookies().await, "clear_cookies");
    assert_unsupported(session.export_storage_state().await, "export_storage_state");
    assert_unsupported(
        session
            .import_storage_state(&serde_json::json!({"cookies": [], "origins": []}))
            .await,
        "import_storage_state",
    );
    assert_unsupported(
        session.create_isolated_context(&context_config).await,
        "isolated context",
    );
    assert_unsupported(
        session
            .emulate(EmulationOptions {
                timezone: Some("Asia/Tokyo".to_string()),
                ..EmulationOptions::default()
            })
            .await,
        "timezone emulation",
    );
    assert_unsupported(
        session
            .emulate(EmulationOptions {
                locale: Some("ja-JP".to_string()),
                ..EmulationOptions::default()
            })
            .await,
        "locale emulation",
    );
    assert_unsupported(
        session
            .emulate(EmulationOptions {
                geolocation: Some(GeolocationOptions {
                    latitude: 35.68,
                    longitude: 139.69,
                    accuracy: 10.0,
                }),
                ..EmulationOptions::default()
            })
            .await,
        "geolocation emulation",
    );
    assert_unsupported(
        session
            .grant_permissions(None, &["geolocation".to_string()])
            .await,
        "permissions",
    );
    assert_unsupported(
        session.print_to_pdf(PdfOptions::default()).await,
        "print to pdf",
    );
    assert_unsupported(
        session
            .upload_files(1, &[root.path().join("fixture.txt")])
            .await,
        "file upload",
    );
    assert_unsupported(
        session.network_response_body("no-such-request").await,
        "network bodies",
    );

    let error = session
        .require_download_tracking()
        .expect_err("download tracking is gated");
    assert_eq!(error.kind(), "unsupported_by_engine");
    let message = error.to_string();
    assert!(message.contains("download"), "{message}");

    // Viewport emulation is supported and must keep working next to the gates.
    session
        .emulate(EmulationOptions {
            viewport: Some(ViewportOptions {
                width: 800,
                height: 600,
                device_scale_factor: 1.0,
                mobile: false,
            }),
            ..EmulationOptions::default()
        })
        .await
        .expect("viewport emulation");
    session.reset_emulation().await.expect("reset emulation");

    // The session survives every refusal and still navigates.
    session
        .open(&format!("{base}/index.html"))
        .await
        .expect("navigate after the gates");
    session.shutdown().await;
}

#[tokio::test]
async fn ladybird_dialogs_are_answered_by_the_shim_and_recorded() {
    if !ladybird_available() {
        return;
    }
    let _service = LADYBIRD_SERVICE_LOCK.lock().await;
    let (base, _stop) = start_server();
    let root = tempfile::Builder::new()
        .prefix("flashbrowse-ladybird-dialog-")
        .tempdir()
        .expect("file root");
    let mut session = EngineSession::launch(ladybird_config(root.path()))
        .await
        .expect("launch ladybird");
    let tree = session
        .open(&format!("{base}/dialog.html"))
        .await
        .expect("open the dialog fixture");

    // A prompt that nobody answers wedges a session, so the click is bounded.
    session.set_dialog_override(true, None);
    let alert_id = find_action_id(&tree, "Button: \"Alert\"");
    tokio::time::timeout(Duration::from_secs(30), session.click(alert_id))
        .await
        .expect("the click must not block on the alert")
        .expect("click the alert button");
    session.clear_dialog_override();
    let dialog = session
        .take_dialog_info()
        .expect("the alert is recorded for the agent");
    assert_eq!(dialog.dialog_type, "alert");
    assert_eq!(dialog.message, "Alert fired");
    assert!(dialog.accepted);

    let tree = session.rebuild_tree().await.expect("tree after the alert");
    let confirm_id = find_action_id(&tree, "Button: \"Confirm\"");
    session
        .click(confirm_id)
        .await
        .expect("click the confirm button");
    let out = session
        .evaluate("document.getElementById('d-out').textContent")
        .await
        .expect("read the confirm result");
    assert_eq!(out.as_str(), Some("confirm false"));
    let dialog = session
        .take_dialog_info()
        .expect("the confirm is recorded for the agent");
    assert_eq!(dialog.dialog_type, "confirm");
    assert!(!dialog.accepted);

    let tree = session
        .rebuild_tree()
        .await
        .expect("tree after the confirm");
    let prompt_id = find_action_id(&tree, "Button: \"Prompt\"");
    session.set_dialog_override(true, Some("Zed".to_string()));
    session
        .click(prompt_id)
        .await
        .expect("click the prompt button");
    session.clear_dialog_override();
    let out = session
        .evaluate("document.getElementById('d-out').textContent")
        .await
        .expect("read the prompt result");
    assert_eq!(out.as_str(), Some("prompt Zed"));
    let dialog = session
        .take_dialog_info()
        .expect("the prompt is recorded for the agent");
    assert_eq!(dialog.dialog_type, "prompt");

    // Nothing wedged the session: navigation still works.
    session
        .open(&format!("{base}/index.html"))
        .await
        .expect("navigate after the dialogs");
    session.shutdown().await;
}

#[tokio::test]
async fn ladybird_attach_adopts_the_session_and_never_ends_it() {
    if !ladybird_available() {
        return;
    }
    let _service = LADYBIRD_SERVICE_LOCK.lock().await;
    let (base, _stop) = start_server();
    let root = tempfile::Builder::new()
        .prefix("flashbrowse-ladybird-attach-")
        .tempdir()
        .expect("file root");

    // Start the service outside flashbrowse, exactly like an endpoint that
    // somebody else launched.
    let (mut service, client) =
        flashbrowse_bidi::launch_connected_ladybird(flashbrowse_bidi::LadybirdLaunchOptions {
            driver_path: None,
            no_sandbox: ladybird_no_sandbox(),
            download_dir: root.path().join("downloads"),
        })
        .await
        .expect("start the ladybird service");
    let ws_url = service.ws_url().to_string();
    client.close().await;

    let config = EngineSessionConfig {
        bidi_url: Some(ws_url.clone()),
        ..ladybird_config(root.path())
    };

    let mut session = EngineSession::attach(ws_url.clone(), None, &config)
        .await
        .expect("attach adopts the existing session");
    let tree = session
        .open(&format!("{base}/index.html"))
        .await
        .expect("open through the adopted session");
    assert!(tree.contains("Fixture index"), "{tree}");
    let target_id = session.target_id().to_string();
    let target_url = session.current_url().to_string();

    // The adopted session was not created here, so shutdown must leave it.
    session.shutdown().await;

    let mut session = EngineSession::attach_with_target_url(
        ws_url.clone(),
        Some(target_id),
        Some(target_url),
        &config,
    )
    .await
    .expect("re-attach to the session that shutdown must not end");
    let tree = session.rebuild_tree().await.expect("read the adopted page");
    assert!(tree.contains("Fixture index"), "{tree}");
    session.shutdown().await;

    service.shutdown().await;
}
