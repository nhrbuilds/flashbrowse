//! Viewport emulation is validated, and a capture has one pixel limit.
//!
//! A viewport that is too large, empty or absurdly scaled is refused with
//! the offending value, never clamped silently: a silently clamped viewport
//! captures something else than what the caller asked for.
//!
//! The pixel limit is the same one the compositor uses
//! (`flashbrowse_core::marks::MAX_CAPTURE_PIXELS`), so a capture that would
//! need more pixels than the compositor can handle is refused before the
//! browser is asked for it.

use std::io::{Read, Write};
use std::net::TcpListener;

use flashbrowse_core::{
    BrowserSession, EmulationOptions, ScreenshotOptions, SessionConfig, ViewportOptions,
};

/// A page with one heading, so the session has something to show.
const PAGE: &str = "<html><body><h1>Viewport</h1><p>Body text.</p></body></html>";

fn chrome_available() -> bool {
    !flashbrowse_cdp::test_support::skip_no_chrome()
}

/// Serve one page on a throwaway port.
fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            // Drain the request head before responding: without it, Chrome
            // can see the response before it has finished writing the
            // request and the connection stalls on some platforms.
            let mut buf = [0u8; 4096];
            let mut request = String::new();
            loop {
                let n = match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
                if request.contains("\r\n\r\n") || request.contains("\n\n") {
                    break;
                }
            }
            if request.is_empty() {
                continue;
            }
            let body = PAGE.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    port
}

fn viewport(width: i32, height: i32, device_scale_factor: f64) -> ViewportOptions {
    ViewportOptions {
        width,
        height,
        device_scale_factor,
        mobile: false,
    }
}

/// Read a number the page computed.
async fn page_number(session: &BrowserSession, expression: &str) -> f64 {
    session
        .evaluate(expression)
        .await
        .expect("evaluate")
        .as_f64()
        .expect("a number")
}

/// The pixel dimensions of a base64 PNG.
fn png_size(png_base64: &str) -> (u32, u32) {
    let bytes = flashbrowse_cdp::protocol::fetch::decode_base64(png_base64).expect("a PNG");
    assert!(
        bytes.len() > 24,
        "the PNG must carry a header, got {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[12..16], b"IHDR", "the first chunk must be IHDR");
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width, height)
}

/// An invalid viewport is refused with the offending value named.
#[tokio::test]
async fn an_invalid_viewport_is_refused_with_the_offending_value() {
    if !chrome_available() {
        return;
    }
    let port = spawn_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open");

    let cases: [(ViewportOptions, &str); 7] = [
        (viewport(0, 600, 1.0), "width 0"),
        (viewport(-5, 600, 1.0), "width -5"),
        (viewport(20_000, 600, 1.0), "width 20000"),
        (viewport(800, 0, 1.0), "height 0"),
        (viewport(800, 20_000, 1.0), "height 20000"),
        (viewport(800, 600, 0.0), "device scale factor 0"),
        (viewport(800, 600, 11.0), "device scale factor 11"),
    ];

    for (vp, needle) in cases {
        let error = session
            .emulate(EmulationOptions {
                viewport: Some(vp.clone()),
                ..EmulationOptions::default()
            })
            .await
            .expect_err("an invalid viewport must be refused");
        let message = error.to_string();
        assert!(
            message.contains(needle),
            "the error must name {needle:?}, got {message:?}"
        );
    }

    session.shutdown().await;
}

/// A viewport that needs more pixels than the limit allows is refused, and
/// the message says how many pixels it would have taken.
#[tokio::test]
async fn an_oversized_viewport_is_refused_with_the_pixel_count() {
    if !chrome_available() {
        return;
    }
    let port = spawn_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open");

    // 16000 x 16000 is 256000000 pixels, above the 64000000 pixel limit.
    let error = session
        .emulate(EmulationOptions {
            viewport: Some(viewport(16_000, 16_000, 1.0)),
            ..EmulationOptions::default()
        })
        .await
        .expect_err("an oversized viewport must be refused");
    let message = error.to_string();
    assert!(
        message.contains("256000000 pixels"),
        "the error must state the pixel count, got {message:?}"
    );
    assert!(
        message.contains("64000000"),
        "the error must state the limit, got {message:?}"
    );

    session.shutdown().await;
}

/// The viewport the page really got is read back after the override, and the
/// capture follows it.
#[tokio::test]
async fn the_effective_viewport_is_read_back_after_the_override() {
    if !chrome_available() {
        return;
    }
    let port = spawn_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open");

    session
        .emulate(EmulationOptions {
            viewport: Some(viewport(900, 700, 2.0)),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate");

    // The page is the authority on what it got.
    let width = page_number(&session, "window.innerWidth").await;
    let height = page_number(&session, "window.innerHeight").await;
    let ratio = page_number(&session, "window.devicePixelRatio").await;
    assert_eq!(width, 900.0, "the page must see the emulated width");
    assert_eq!(height, 700.0, "the page must see the emulated height");
    assert_eq!(ratio, 2.0, "the page must see the emulated scale factor");

    // The capture follows the effective viewport.
    let png = session
        .screenshot(ScreenshotOptions::default())
        .await
        .expect("screenshot");
    let (pixel_width, pixel_height) = png_size(&png);
    assert_eq!(
        pixel_width,
        (width * ratio) as u32,
        "the capture must use the effective viewport width"
    );
    assert_eq!(
        pixel_height,
        (height * ratio) as u32,
        "the capture must use the effective viewport height"
    );

    session.shutdown().await;
}
