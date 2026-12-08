use super::url_matches;

#[cfg(unix)]
#[tokio::test]
async fn fetch_event_lag_disables_interception_for_only_its_target() {
    use super::{RouteInterceptor, RouteRule};
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn read_request(reader: &mut BufReader<tokio::io::DuplexStream>) -> serde_json::Value {
        let mut frame = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            reader.read_until(0, &mut frame),
        )
        .await
        .expect("CDP request did not arrive")
        .expect("CDP pipe read failed");
        assert_eq!(frame.pop(), Some(0));
        serde_json::from_slice(&frame).expect("valid CDP request")
    }

    async fn respond(writer: &mut tokio::io::DuplexStream, request: &serde_json::Value) {
        let response = serde_json::json!({
            "id": request["id"],
            "sessionId": request["sessionId"],
            "result": {}
        });
        writer
            .write_all(response.to_string().as_bytes())
            .await
            .expect("write CDP response");
        writer.write_all(b"\0").await.expect("terminate CDP frame");
    }

    let (client_writer, peer_reader) = tokio::io::duplex(64 * 1024);
    let (mut peer_writer, client_reader) = tokio::io::duplex(64 * 1024);
    let client = Arc::new(
        flashbrowse_cdp::CdpClient::connect_pipe(client_reader, client_writer)
            .await
            .expect("connect test CDP pipe"),
    );
    let mut peer_reader = BufReader::new(peer_reader);
    let (_stop_tx, stop_rx) = tokio::sync::watch::channel(());
    let routes = RouteInterceptor::install(&client, "session-a", stop_rx);

    let routes_for_add = routes.clone();
    let client_for_add = client.clone();
    let add_rule = tokio::spawn(async move {
        routes_for_add
            .add_rule(
                &client_for_add,
                "session-a",
                RouteRule {
                    url_pattern: "never-match".to_string(),
                    status: 200,
                    content_type: "text/plain".to_string(),
                    body: "unused".to_string(),
                    abort: false,
                },
            )
            .await
    });
    let enable = read_request(&mut peer_reader).await;
    assert_eq!(enable["method"], "Fetch.enable");
    assert_eq!(enable["sessionId"], "session-a");
    respond(&mut peer_writer, &enable).await;
    add_rule
        .await
        .expect("add route task")
        .expect("enable route rule");

    let emit_request = |id: usize| {
        client.events().emit_with_session(
            "Fetch.requestPaused",
            Some("session-a".to_string()),
            serde_json::json!({
                "requestId": format!("request-{id}"),
                "request": {"url": "https://example.test/resource"}
            }),
        );
    };

    emit_request(0);
    let first_continue = read_request(&mut peer_reader).await;
    assert_eq!(first_continue["method"], "Fetch.continueRequest");
    assert_eq!(first_continue["sessionId"], "session-a");

    // Keep the worker waiting for its first continuation response while
    // overflowing the bounded broadcast queue.
    for id in 1..=257 {
        emit_request(id);
    }
    respond(&mut peer_writer, &first_continue).await;

    let disable = read_request(&mut peer_reader).await;
    assert_eq!(disable["method"], "Fetch.disable");
    assert_eq!(disable["sessionId"], "session-a");
    respond(&mut peer_writer, &disable).await;

    assert!(routes.list_rules().is_empty());
    assert!(routes.state.lock().expect("route state lock").failed);
    let reenable = routes
        .add_rule(
            &client,
            "session-a",
            RouteRule {
                url_pattern: "never-match".to_string(),
                status: 200,
                content_type: "text/plain".to_string(),
                body: "unused".to_string(),
                abort: false,
            },
        )
        .await;
    assert!(
        matches!(
        &reenable,
            Err(flashbrowse_cdp::CdpError::ProtocolError {
                method,
                code: -1,
                message,
            }) if method == "RouteInterceptor.addRule"
                && message == "request interception was disabled after losing Fetch events; recreate the browser session before adding routes"
        ),
        "interception must stay disabled after event loss, got {reenable:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn event_worker_panic_disconnects_session() {
    use std::sync::Arc;
    let (writer, _peer_reader) = tokio::io::duplex(128);
    let (_peer_writer, reader) = tokio::io::duplex(128);
    let client = Arc::new(
        flashbrowse_cdp::CdpClient::connect_pipe(reader, writer)
            .await
            .unwrap(),
    );
    super::spawn_supervised(&client, async { panic!("test event worker panic") });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while client.is_connected() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn url_wildcard_and_substring_matching() {
    assert!(!url_matches("", "http://127.0.0.1:8080/api/user"));
    assert!(url_matches(
        "/api/user",
        "http://127.0.0.1:8080/api/user?id=1"
    ));
    assert!(url_matches("*/api/*", "http://127.0.0.1:8080/api/user"));
    assert!(!url_matches(
        "*/api/*.json",
        "http://127.0.0.1:8080/api/user.xml"
    ));
    assert!(url_matches(
        "*/api/*.json",
        "http://127.0.0.1:8080/api/user.json"
    ));
    assert!(url_matches("*a*b", "http://127.0.0.1/a_first_b_second_ab"));
}

/// The password must not reach the log, and the URL must still tell the
/// two requests apart.
#[test]
fn a_url_with_credentials_is_stripped() {
    let stripped = super::strip_url_credentials("http://alice:s3cr3t-pw@example.com/path?q=1");
    assert!(
        !stripped.contains("s3cr3t-pw"),
        "the password must not be kept: {stripped}"
    );
    assert!(
        stripped.contains("example.com/path?q=1"),
        "the rest of the URL must survive: {stripped}"
    );
}

/// A URL without credentials is returned unchanged.
#[test]
fn a_url_without_credentials_is_unchanged() {
    for url in [
        "https://example.com/",
        "http://example.com:8080/path",
        "/relative/path",
        "data:text/plain,hello",
        "about:blank",
    ] {
        assert_eq!(super::strip_url_credentials(url), url);
    }
}

/// A URL with a user name but no password keeps the user name.
#[test]
fn a_user_name_without_a_password_is_kept() {
    let stripped = super::strip_url_credentials("http://alice@example.com/");
    assert_eq!(stripped, "http://alice:[redacted]@example.com/");
}

// Adversarial inputs: a URL can be shaped in ways a caller never intends.
#[test]
fn the_credentials_of_a_hostile_url_are_never_kept() {
    use super::strip_url_credentials;
    let cases = [
        // A password that itself contains the separator characters.
        "http://user:pa:ss@host/p",
        "http://user:p@ss:word@host/p",
        // Several at signs: the last one starts the host.
        "http://a@b:c@host/p",
        // No password, only a user name.
        "http://alice@host/p",
        // An empty password.
        "http://alice:@host/p",
        // An empty user name.
        "http://:secret@host/p",
        // An at sign in the path or the query is not a credential.
        "http://host/p@th",
        "http://host/p?mail=a@b.com",
        "http://host/p#frag@ment",
        // A port that looks like a password.
        "http://host:8080/p",
        // Percent-encoded and unicode user info.
        "http://us%40er:sec%40ret@host/p",
        "http://üser:sécret@host/p",
        // An IPv6 literal authority.
        "http://user:secret@[::1]:8080/p",
        // An uppercase scheme.
        "HTTP://user:secret@host/p",
        // No scheme at all: nothing to strip, and nothing to leak.
        "user:secret@host/p",
        // A data URL carries no authority.
        "data:text/html,<p>a@b</p>",
    ];
    for url in cases {
        let stripped = strip_url_credentials(url);
        assert!(
            !stripped.contains("secret") && !stripped.contains("sécret"),
            "a credential survived in {url}: {stripped}"
        );
    }
}

#[test]
fn a_url_without_credentials_is_left_byte_identical() {
    use super::strip_url_credentials;
    let cases = [
        "http://host/p",
        "https://host:8443/p?q=1#f",
        "http://[::1]:8080/p",
        "data:text/html,<p>hi</p>",
        "about:blank",
        "",
        "not a url at all",
        "http://host/p?mail=a@b.com",
    ];
    for url in cases {
        assert_eq!(strip_url_credentials(url), url, "{url} must not change");
    }
}

#[test]
fn the_stripped_url_still_names_the_host_and_the_path() {
    use super::strip_url_credentials;
    let stripped = strip_url_credentials("https://alice:s3cr3t@example.com:8443/a/b?q=1#f");
    assert!(stripped.contains("example.com:8443"), "{stripped}");
    assert!(stripped.contains("/a/b"), "{stripped}");
    assert!(stripped.contains("q=1"), "{stripped}");
    assert!(stripped.contains("#f"), "{stripped}");
}

#[test]
fn a_cleared_console_log_drops_nothing() {
    use super::ConsoleTracker;
    // The count of the dropped entries belongs to the log the caller
    // reads, so clearing the log forgets it too.
    let tracker = ConsoleTracker::for_tests();
    for index in 0..(super::MAX_LOG_ENTRIES + 50) {
        tracker.push_for_tests(super::ConsoleEntry {
            level: "log".to_string(),
            text: format!("entry-{index}"),
            url: None,
            line: None,
        });
    }
    assert_eq!(tracker.dropped(), 50, "the cap must report what it dropped");
    tracker.clear();
    assert_eq!(tracker.list(None).len(), 0, "the log must be empty");
    assert_eq!(
        tracker.dropped(),
        0,
        "a cleared log has dropped nothing of its own"
    );
}

#[test]
fn a_scheme_less_url_reports_its_credentials_the_way_a_url_with_a_scheme_does() {
    use super::strip_url_credentials;
    // The user name with no password is reported the same way in both
    // branches, so the two cannot drift apart.
    assert_eq!(
        strip_url_credentials("user@host/p"),
        strip_url_credentials("http://user@host/p")
            .strip_prefix("http://")
            .unwrap_or_default()
    );
    assert_eq!(
        strip_url_credentials("user:secret@host/p"),
        "user:[redacted]@host/p"
    );
}

#[test]
fn a_path_with_an_at_sign_is_not_a_credential() {
    use super::strip_url_credentials;
    for url in ["docs/a@b.txt", "p?mail=a@b.com", "p#frag@ment"] {
        // A path or a query with an at sign carries no authority, so there
        // is nothing to strip.
        let stripped = strip_url_credentials(url);
        assert!(
            !stripped.contains("[redacted]"),
            "{url} must not be read as a credential: {stripped}"
        );
    }
}

#[test]
fn a_string_that_looks_like_a_scheme_with_a_credential_is_redacted() {
    use super::strip_url_credentials;
    // `user:secret@host/p` and `mailto:someone@example.com` have the same
    // shape, and the first one carries a password. A string that cannot be
    // told apart from a credential is redacted, because redacting a mail
    // address costs nothing and leaking a password costs everything.
    assert_eq!(
        strip_url_credentials("user:secret@host/p"),
        "user:[redacted]@host/p"
    );
    assert!(
        strip_url_credentials("mailto:someone@example.com").contains("[redacted]"),
        "an opaque scheme string is redacted rather than trusted"
    );
}
