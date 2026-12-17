//! Variable isolation for the cross-site iframe stall: one env-gated
//! diagnostic, no production behaviour.
//!
//! Nothing here runs unless `FLASHBROWSE_DIAG_MATRIX=1`, so the normal suites
//! are untouched. The same navigation is repeated against different targets
//! and, for each, the row records what the browser actually did:
//!
//! - `loader`: did `Page.navigate` return a loader id?
//! - `lifecycle`: did a `Page.lifecycleEvent` arrive for that loader?
//! - `request`: did the fixture server receive the request (CDP
//!   `Network.requestWillBeSent` and the server's own count are both kept)?
//! - `committed`: did `Page.frameNavigated` announce the main frame?
//! - `error`: the navigate error text or the loading failure reason.
//!
//! It also prints the proxy configuration that can influence the result:
//! which proxy environment variables exist (names only, never values), which
//! proxy flags the launcher source contains today, and on Windows the
//! registry proxy settings.
//!
//! Run it with `-- --nocapture` to see the table.

use std::net::ToSocketAddrs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flashbrowse_cdp::launcher::{self, LaunchOptions};
use flashbrowse_cdp::protocol::{network, page, target};
use flashbrowse_cdp::CdpClient;

/// The launcher source, read at compile time so the printed proxy facts are
/// what the code says today, not a stale copy in a comment.
const LAUNCHER_SOURCE: &str = include_str!("../../flashbrowse-cdp/src/launcher.rs");
const LAUNCHER_PROFILE_SOURCE: &str = include_str!("../../flashbrowse-cdp/src/launcher/profile.rs");

fn enabled() -> bool {
    std::env::var("FLASHBROWSE_DIAG_MATRIX").as_deref() == Ok("1")
}

fn firefox_path() -> Option<std::path::PathBuf> {
    std::env::var_os("FIREFOX_PATH").map(std::path::PathBuf::from)
}

/// A two-listener fixture: the parent page on 127.0.0.1 and its cross-site
/// iframe on localhost, so the iframe is both cross-origin and cross-site.
struct Fixture {
    parent: String,
    child: String,
    parent_hits: Arc<AtomicU64>,
    child_hits: Arc<AtomicU64>,
}

impl Fixture {
    async fn start() -> Self {
        let parent_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the parent fixture");
        let child_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the child fixture");
        let parent_port = parent_listener.local_addr().expect("parent addr").port();
        let child_port = child_listener.local_addr().expect("child addr").port();
        let child_body = "<html><body><button id=\"frame-only\">Child duplicate button</button><p class=\"dup\">child</p></body></html>";
        let parent_body = format!(
            "<html><body><h1>parent</h1><p class=\"dup\">parent</p><iframe src=\"http://localhost:{child_port}/child\"></iframe></body></html>"
        );
        let parent_hits = Arc::new(AtomicU64::new(0));
        let child_hits = Arc::new(AtomicU64::new(0));
        // `localhost` is in the parent page's iframe URL, and it resolves to
        // `::1` first here and on Windows, so serve both families on each port.
        {
            let listener = parent_listener;
            let port = listener.local_addr().expect("parent addr").port();
            if let Ok(v6) = std::net::TcpListener::bind(std::net::SocketAddrV6::new(
                std::net::Ipv6Addr::LOCALHOST,
                port,
                0,
                0,
            )) {
                v6.set_nonblocking(true).expect("nonblocking v6");
                if let Ok(v6) = tokio::net::TcpListener::from_std(v6) {
                    tokio::spawn(serve(v6, parent_body.clone(), Arc::clone(&parent_hits)));
                }
            }
            tokio::spawn(serve(
                listener,
                parent_body.clone(),
                Arc::clone(&parent_hits),
            ));
        }
        {
            let listener = child_listener;
            let port = listener.local_addr().expect("child addr").port();
            if let Ok(v6) = std::net::TcpListener::bind(std::net::SocketAddrV6::new(
                std::net::Ipv6Addr::LOCALHOST,
                port,
                0,
                0,
            )) {
                v6.set_nonblocking(true).expect("nonblocking v6");
                if let Ok(v6) = tokio::net::TcpListener::from_std(v6) {
                    tokio::spawn(serve(v6, child_body.to_string(), Arc::clone(&child_hits)));
                }
            }
            tokio::spawn(serve(
                listener,
                child_body.to_string(),
                Arc::clone(&child_hits),
            ));
        }
        Self {
            parent: format!("http://127.0.0.1:{parent_port}/"),
            child: format!("http://localhost:{child_port}/child"),
            parent_hits,
            child_hits,
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, body: String, hits: Arc<AtomicU64>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let body = body.clone();
        let hits = Arc::clone(&hits);
        tokio::spawn(async move {
            let mut buffer = [0u8; 2048];
            if stream.read(&mut buffer).await.unwrap_or(0) == 0 {
                return;
            }
            hits.fetch_add(1, Ordering::Relaxed);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
    }
}

/// One measured navigation.
#[derive(Default)]
struct Row {
    target: String,
    loader: String,
    lifecycle: String,
    request: String,
    committed: String,
    error: String,
}

impl Row {
    fn line(&self) -> String {
        format!(
            "{:<22} loader={:<5} lifecycle={:<5} request={:<5} committed={:<5} error={}",
            self.target, self.loader, self.lifecycle, self.request, self.committed, self.error
        )
    }
}

/// A live Chrome tab this process owns.
struct ChromeTab {
    _process: launcher::ChromeProcess,
    client: Arc<CdpClient>,
    session_id: String,
}

impl ChromeTab {
    async fn launch(extra_args: Vec<String>) -> Result<Self, String> {
        // The build the step asks for, not the launcher's default order. With
        // `chrome_variant: None` this measured the managed headless shell on
        // the Windows leg while the failing step ran the full Chrome, so the
        // matrix's verdict was about a different browser.
        let (process, client) = launcher::launch_connected_chrome(LaunchOptions {
            extra_args,
            chrome_variant: launcher::ChromeVariant::from_env(),
            ..LaunchOptions::default()
        })
        .await
        .map_err(|error| format!("launch: {error}"))?;
        println!("[diag] browser binary: {}", process.chrome_path().display());
        let client = Arc::new(client);
        target::set_discover_targets(&client, true)
            .await
            .map_err(|error| format!("discover targets: {error}"))?;
        let created = target::create_target(&client, "about:blank")
            .await
            .map_err(|error| format!("create target: {error}"))?;
        let attached = target::attach_to_target(&client, &created.target_id)
            .await
            .map_err(|error| format!("attach: {error}"))?;
        page::enable(&client, &attached.session_id)
            .await
            .map_err(|error| format!("page enable: {error}"))?;
        network::enable(&client, &attached.session_id)
            .await
            .map_err(|error| format!("network enable: {error}"))?;
        Ok(Self {
            _process: process,
            client,
            session_id: attached.session_id,
        })
    }

    /// Navigate once and record what the browser did, bounded by `window`.
    async fn measure(
        &self,
        target_name: &str,
        url: &str,
        window: Duration,
        server_hits: Option<&Arc<AtomicU64>>,
    ) -> Row {
        let mut lifecycle_rx = self
            .client
            .events()
            .subscribe_envelopes("Page.lifecycleEvent");
        let mut request_rx = self
            .client
            .events()
            .subscribe_envelopes("Network.requestWillBeSent");
        let mut failed_rx = self
            .client
            .events()
            .subscribe_envelopes("Network.loadingFailed");
        let mut frame_rx = self
            .client
            .events()
            .subscribe_envelopes("Page.frameNavigated");
        let hits_before = server_hits.map(|hits| hits.load(Ordering::Relaxed));

        let mut row = Row {
            target: target_name.to_string(),
            ..Row::default()
        };
        let nav = match page::navigate(&self.client, &self.session_id, url).await {
            Ok(nav) => nav,
            Err(error) => {
                row.error = format!("navigate call: {error}");
                return row;
            }
        };
        let loader = nav.loader_id.clone();
        row.loader = if loader.is_some() { "yes" } else { "no" }.to_string();
        row.error = nav.error_text.clone().unwrap_or_else(|| "-".to_string());

        let mut lifecycle_names: Vec<String> = Vec::new();
        let mut request_urls: Vec<String> = Vec::new();
        let mut failure = String::new();
        let mut frame_url = String::new();
        let deadline = Instant::now() + window;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(remaining, async {
                tokio::select! {
                    Ok(envelope) = lifecycle_rx.recv() => {
                        let own = envelope.session_id.as_deref() == Some(self.session_id.as_str());
                        let name = envelope.params.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                        let event_loader = envelope.params.get("loaderId").and_then(|v| v.as_str());
                        if own && event_loader == loader.as_deref() {
                            lifecycle_names.push(name.to_string());
                        }
                    }
                    Ok(envelope) = request_rx.recv() => {
                        let url = envelope.params.get("request").and_then(|r| r.get("url")).and_then(|v| v.as_str()).unwrap_or("?");
                        request_urls.push(url.to_string());
                    }
                    Ok(envelope) = failed_rx.recv() => {
                        let error = envelope.params.get("errorText").and_then(|v| v.as_str()).unwrap_or("?");
                        let blocked = envelope.params.get("blockedReason").and_then(|v| v.as_str());
                        failure = match blocked {
                            Some(reason) => format!("{error} (blocked: {reason})"),
                            None => error.to_string(),
                        };
                    }
                    Ok(envelope) = frame_rx.recv() => {
                        let params = &envelope.params;
                        let frame = params.get("frame");
                        let parent = frame.and_then(|f| f.get("parentId")).and_then(|v| v.as_str());
                        if parent.is_none() {
                            frame_url = frame.and_then(|f| f.get("url")).and_then(|v| v.as_str()).unwrap_or("?").to_string();
                        }
                    }
                }
            })
            .await;
            if lifecycle_names.iter().any(|name| name == "load") {
                break;
            }
        }

        row.lifecycle = if lifecycle_names.is_empty() {
            "no".to_string()
        } else {
            format!("yes({})", lifecycle_names.join(","))
        };
        let cdp_request = request_urls
            .iter()
            .any(|request| url.starts_with(request.as_str()) || request.contains(&origin_of(url)));
        let server_request = match (server_hits, hits_before) {
            (Some(hits), Some(before)) => hits.load(Ordering::Relaxed) > before,
            _ => false,
        };
        row.request = if server_hits.is_some() {
            if server_request {
                "yes".to_string()
            } else {
                // The distinction that matters: did Chrome issue the request
                // at all, and where did it say it was going? A CDP request
                // that never reaches the fixture means it was routed away or
                // stuck in connection setup, not dropped before the network.
                format!(
                    "no(cdp={}, urls={})",
                    if cdp_request { "yes" } else { "no" },
                    request_urls
                        .iter()
                        .take(2)
                        .map(|url| short(url))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            }
        } else if cdp_request {
            "cdp-yes".to_string()
        } else {
            "-".to_string()
        };
        row.committed = if frame_url.is_empty() {
            "no".to_string()
        } else {
            format!("yes({})", short(&frame_url))
        };
        if row.error == "-" && !failure.is_empty() {
            row.error = failure;
        }
        if !request_urls.is_empty() && row.request.starts_with("no") {
            row.error = format!("{} requests: {}", row.error, request_urls.len());
        }
        row
    }
}

fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split('/').next().unwrap_or(rest);
            format!("{scheme}://{authority}")
        }
        None => url.to_string(),
    }
}

fn short(url: &str) -> String {
    if url.chars().count() > 48 {
        url.chars().take(48).collect::<String>() + "..."
    } else {
        url.to_string()
    }
}

fn print_environment() {
    // The family order decides which listener a `localhost` URL reaches: on
    // Windows and on this host `::1` is tried first.
    let mut order: Vec<String> = Vec::new();
    if let Ok(addresses) = ("localhost", 80u16).to_socket_addrs() {
        for address in addresses {
            order.push(address.to_string());
        }
    }
    println!(
        "[diag] localhost resolution order: {}",
        if order.is_empty() {
            "none".to_string()
        } else {
            order.join(", ")
        }
    );
    let mut proxy_keys: Vec<String> = std::env::vars()
        .map(|(key, _)| key)
        .filter(|key| key.to_ascii_uppercase().contains("PROXY"))
        .collect();
    proxy_keys.sort();
    println!(
        "[diag] proxy env keys: {}",
        if proxy_keys.is_empty() {
            "none".to_string()
        } else {
            proxy_keys.join(", ")
        }
    );
    let mut proxy_flags: Vec<&str> = LAUNCHER_SOURCE
        .lines()
        .chain(LAUNCHER_PROFILE_SOURCE.lines())
        .filter(|line| line.to_ascii_lowercase().contains("proxy"))
        .collect();
    proxy_flags.sort_unstable();
    proxy_flags.dedup();
    println!(
        "[diag] launcher source lines mentioning proxy: {}",
        if proxy_flags.is_empty() {
            "none".to_string()
        } else {
            proxy_flags.join(" | ")
        }
    );
    println!(
        "[diag] chrome variant env: {:?}",
        std::env::var("FLASHBROWSE_CHROME_VARIANT").unwrap_or_else(|_| "unset".to_string())
    );
    #[cfg(windows)]
    {
        let output = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            ])
            .output();
        match output {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    let trimmed = line.trim();
                    if trimmed.contains("ProxyEnable")
                        || trimmed.contains("ProxyServer")
                        || trimmed.contains("AutoConfigURL")
                        || trimmed.contains("ProxyOverride")
                    {
                        println!("[diag] registry: {trimmed}");
                    }
                }
            }
            Err(error) => println!("[diag] registry: unreadable ({error})"),
        }
    }
}

#[tokio::test]
async fn chrome_matrix() {
    if !enabled() || flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    print_environment();
    let fixture = Fixture::start().await;
    let window = Duration::from_secs(20);
    let mut rows: Vec<Row> = Vec::new();

    // A: the local fixture over 127.0.0.1.
    match ChromeTab::launch(Vec::new()).await {
        Ok(tab) => {
            rows.push(
                tab.measure(
                    "A fixture 127.0.0.1",
                    &fixture.parent,
                    window,
                    Some(&fixture.parent_hits),
                )
                .await,
            );
            // E: the same tab reused for a second navigation.
            rows.push(
                tab.measure(
                    "E reused tab",
                    &fixture.parent,
                    window,
                    Some(&fixture.parent_hits),
                )
                .await,
            );
        }
        Err(error) => println!("[diag] A launch failed: {error}"),
    }

    // B: the same fixture over localhost instead of 127.0.0.1.
    let localhost_parent = fixture.parent.replace("127.0.0.1", "localhost");
    match ChromeTab::launch(Vec::new()).await {
        Ok(tab) => rows.push(
            tab.measure(
                "B fixture localhost",
                &localhost_parent,
                window,
                Some(&fixture.parent_hits),
            )
            .await,
        ),
        Err(error) => println!("[diag] B launch failed: {error}"),
    }

    // D: the fixture with every proxy bypassed explicitly.
    match ChromeTab::launch(vec![
        "--no-proxy-server".to_string(),
        "--proxy-bypass-list=*".to_string(),
    ])
    .await
    {
        Ok(tab) => rows.push(
            tab.measure(
                "D no proxy",
                &fixture.parent,
                window,
                Some(&fixture.parent_hits),
            )
            .await,
        ),
        Err(error) => println!("[diag] D launch failed: {error}"),
    }

    // F: a dead proxy plus a PAC URL nothing serves, the shape a runner
    // with a stale system proxy would produce.
    match ChromeTab::launch(vec![
        "--proxy-server=http://127.0.0.1:1".to_string(),
        "--proxy-pac-url=http://127.0.0.1:1/nonexistent.pac".to_string(),
        "--proxy-bypass-list=<-loopback>".to_string(),
    ])
    .await
    {
        Ok(tab) => rows.push(
            tab.measure(
                "F dead proxy + PAC",
                &fixture.parent,
                window,
                Some(&fixture.parent_hits),
            )
            .await,
        ),
        Err(error) => println!("[diag] F launch failed: {error}"),
    }

    // C: pages that are not ours. The data: parent embeds a cross-origin
    // iframe, and two public pages are measured as they are.
    let data_parent = format!(
        "data:text/html,<h1>parent</h1><iframe src=\"{}\"></iframe>",
        fixture.child
    );
    match ChromeTab::launch(Vec::new()).await {
        Ok(tab) => {
            rows.push(
                tab.measure("C data parent + iframe", &data_parent, window, None)
                    .await,
            );
            rows.push(
                tab.measure("C nhrdev.com", "https://nhrdev.com/", window, None)
                    .await,
            );
            rows.push(
                tab.measure("C example.com", "https://example.com/", window, None)
                    .await,
            );
        }
        Err(error) => println!("[diag] C launch failed: {error}"),
    }

    println!("[diag] chrome matrix");
    for row in &rows {
        println!("[diag] {}", row.line());
    }
    println!(
        "[diag] fixture hits: parent={} child={}",
        fixture.parent_hits.load(Ordering::Relaxed),
        fixture.child_hits.load(Ordering::Relaxed)
    );
}

#[tokio::test]
async fn firefox_matrix() {
    if !enabled() || firefox_path().is_none() {
        return;
    }
    use flashbrowse_core::session::SessionConfig;
    use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig};
    let fixture = Fixture::start().await;
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = match EngineSession::launch(config).await {
        Ok(session) => session,
        Err(error) => {
            println!("[diag] firefox launch failed: {error}");
            return;
        }
    };
    let before = fixture.parent_hits.load(Ordering::Relaxed);
    let started = Instant::now();
    let result = session.open(&fixture.parent).await;
    let elapsed = started.elapsed();
    let reached = fixture.parent_hits.load(Ordering::Relaxed) > before;
    match result {
        Ok(tree) => println!(
            "[diag] firefox fixture localhost-n/a: open=ok request={reached} elapsed={elapsed:?} tree_len={}",
            tree.len()
        ),
        Err(error) => println!(
            "[diag] firefox fixture: open=err request={reached} elapsed={elapsed:?} error={error}"
        ),
    }
    session.shutdown().await;
}

/// The OOPIF shape exactly, ten times with a fresh browser each time.
///
/// The single-target matrix passes on Windows, so the question this answers is
/// whether the shape itself (two servers, a cross-site iframe, a fresh full
/// Chrome per iteration, back to back) reproduces the stall. If it fails here
/// the case is reproducible off CI; if it passes ten times, the difference is
/// the surrounding test process and the next thing to measure is launch churn.
#[tokio::test]
async fn oopif_shape_ten_times() {
    if !enabled() || flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let fixture = Fixture::start().await;
    let window = Duration::from_secs(20);
    let mut complete = 0usize;
    for iteration in 1..=10 {
        let tab = match ChromeTab::launch(Vec::new()).await {
            Ok(tab) => tab,
            Err(error) => {
                println!("[diag] oopif shape {iteration}: launch failed: {error}");
                continue;
            }
        };
        let row = tab
            .measure(
                &format!("oopif #{iteration}"),
                &fixture.parent,
                window,
                Some(&fixture.parent_hits),
            )
            .await;
        let ok = row.loader == "yes"
            && row.lifecycle.starts_with("yes")
            && row.request == "yes"
            && row.committed.starts_with("yes");
        if ok {
            complete += 1;
        }
        println!(
            "[diag] {} {}",
            row.line(),
            if ok { "" } else { "(INCOMPLETE)" }
        );
    }
    println!("[diag] oopif shape complete: {complete}/10");
}
