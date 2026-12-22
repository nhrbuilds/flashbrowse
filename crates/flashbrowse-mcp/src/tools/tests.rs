use super::*;
use crate::tools::files::write_tree_file;
use std::sync::Arc;
use tokio::sync::Mutex;

#[test]
fn invalid_tool_arguments_are_rejected_before_execution() {
    for (name, value) in [
        (
            "browser_open",
            serde_json::json!({"url":"https://example.com", "text_only":"yes"}),
        ),
        (
            "browser_fill_form",
            serde_json::json!({"fields":[{"action_id":1,"value":7}]}),
        ),
        (
            "browser_emulate",
            serde_json::json!({"reset":true,"viewport":{"width":1}}),
        ),
        (
            "browser_network",
            serde_json::json!({"action":"set_headers","headers":{"X-Test":false}}),
        ),
        (
            "browser_screenshot",
            serde_json::json!({"timeout_ms": "slow"}),
        ),
        ("browser_screenshot", serde_json::json!({"timeout_ms": -1})),
        (
            "browser_act",
            serde_json::json!({"action": "click", "action_id": 4294967296u64}),
        ),
    ] {
        assert!(
            matches!(
                validate_tool_arguments(name, &value),
                Err(McpError::InvalidParams(_))
            ),
            "{name}: {value}"
        );
    }
    assert!(validate_tool_arguments(
        "browser_open",
        &serde_json::json!({"url":"https://example.com"})
    )
    .is_ok());
}

#[test]
fn each_declared_tool_property_rejects_a_wrong_type() {
    for definition in tool_definitions() {
        let name = definition["name"].as_str().unwrap();
        let Some(properties) = definition["inputSchema"]["properties"].as_object() else {
            continue;
        };
        for (key, schema) in properties {
            let kind = schema["type"].as_str().unwrap();
            let bad_value = if kind == "string" {
                serde_json::json!(false)
            } else {
                serde_json::json!("wrong type")
            };
            assert!(
                validate_value(schema, &bad_value, key).is_err(),
                "{name}.{key} accepted {bad_value}"
            );
        }
    }
}

#[tokio::test]
async fn invalid_arguments_do_not_create_browser_session() {
    let handle: SessionHandle = Arc::new(Mutex::new(SessionManager::new()));
    let result = call_tool(
        "browser_open",
        &serde_json::json!({"url": "https://example.com", "text_only": "yes"}),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(matches!(result, Err(McpError::InvalidParams(_))));
    assert!(handle.lock().await.is_none());
}

#[test]
fn bare_host_is_resolved_then_allowed() {
    assert_eq!(
        resolve_mcp_url("example.com", false, false).unwrap(),
        "https://example.com"
    );
    assert_eq!(
        resolve_mcp_url("localhost:8099", false, false).unwrap(),
        "http://localhost:8099"
    );
}

#[test]
fn file_urls_are_still_rejected() {
    // The allowlist runs on the normalized value, so an explicit file
    // scheme survives normalization and is refused here.
    assert!(resolve_mcp_url("file:///etc/passwd", false, false).is_err());
    // The refusal names the opt-in, so the caller knows how to open the file.
    let err = resolve_mcp_url("file:///etc/passwd", false, false).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("--allow-file"), "{message}");
    assert!(message.contains("FLASHBROWSE_ALLOW_FILE"), "{message}");
}

#[test]
fn file_urls_open_only_with_the_explicit_opt_in() {
    // The opt-in is the same switch the CLI uses, so the server has to be
    // started with it: the URL string alone never opens a local file.
    assert_eq!(
        resolve_mcp_url("file:///tmp/flashbrowse-opt-in.html", true, false).unwrap(),
        "file:///tmp/flashbrowse-opt-in.html"
    );
    // The opt-in opens local files only. It does not open any other scheme.
    assert!(resolve_mcp_url("ftp://example.com", true, false).is_err());
    assert!(resolve_mcp_url("javascript:alert(1)", true, false).is_err());
}

#[test]
fn paths_and_schemes_without_a_host_are_rejected() {
    // A bare path never becomes a URL, so it cannot slip through as
    // `https://` + path.
    assert!(resolve_mcp_url("/etc/passwd", false, false).is_err());
    assert!(resolve_mcp_url("../secret", false, false).is_err());
    assert!(resolve_mcp_url("javascript:alert(1)", false, false).is_err());
}

#[test]
fn data_and_about_blank_still_work() {
    assert_eq!(
        resolve_mcp_url("data:text/html,<b>x</b>", false, false).unwrap(),
        "data:text/html,<b>x</b>"
    );
    assert_eq!(
        resolve_mcp_url("about:blank", false, false).unwrap(),
        "about:blank"
    );
}

#[test]
fn allowlist_still_rejects_other_schemes() {
    // A scheme the allowlist does not know, with a host, is refused.
    assert!(resolve_mcp_url("ftp://example.com", false, false).is_err());
}

#[test]
fn storage_state_names_cannot_escape_root() {
    let config = SessionConfig {
        storage_state_root: Some(std::env::temp_dir().join("flashbrowse-storage-test")),
        ..Default::default()
    };
    assert!(storage_state_path(&config, "../outside").is_err());
    assert!(storage_state_path(&config, "nested/name").is_err());
    assert!(storage_state_path(&config, "CON").is_err());
    assert!(storage_state_path(&config, "nul").is_err());
    assert!(storage_state_path(&config, "com1").is_err());
    assert!(storage_state_path(&config, "valid-state").is_ok());
}

#[test]
fn windows_reserved_stems_are_rejected_case_insensitively() {
    for reserved in [
        "CON", "con", "PRN", "aux", "NUL", "com1", "COM9", "LPT1", "lpt9", "CON.pdf",
    ] {
        assert!(
            is_windows_reserved_stem(reserved),
            "{reserved} must be rejected"
        );
    }
    for allowed in ["report", "conifer", "com10", "lpt0", "nul_file"] {
        assert!(
            !is_windows_reserved_stem(allowed),
            "{allowed} must be allowed"
        );
    }
}

#[test]
fn upload_paths_are_confined_to_the_configured_root() {
    let root = std::env::temp_dir().join(format!("flashbrowse-upload-root-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("inside.txt"), "x").unwrap();
    let config = SessionConfig {
        mcp_file_root: Some(root.clone()),
        ..Default::default()
    };
    assert!(resolve_upload_files(&config, &[Value::String("inside.txt".into())]).is_ok());
    assert!(resolve_upload_files(&config, &[Value::String("../outside.txt".into())]).is_err());
    let _ = std::fs::remove_dir_all(root);
}

/// A marked screenshot's text block lists marks as `[12] button: "..."`, which
/// is exactly the shape `count_actions` counts as tree lines. The metrics trail
/// must not record a mark listing as an action tree.
#[test]
fn a_marks_listing_is_not_counted_as_an_action_tree() {
    let listing = "[1] button: \"Alpha\"\n[2] link: \"Beta\"";
    let marked = Ok(ToolResult::image_with_text(
        "cG5n".to_string(),
        listing.to_string(),
    ));
    let (chars, actions) = payload_of("browser_screenshot", &marked);
    assert_eq!(chars, listing.len(), "the text is still measured");
    assert_eq!(
        actions, 0,
        "a mark listing must not be counted as an action tree"
    );

    // The same text coming back from a tool that really does return a tree
    // must still be counted, or the fix would have silenced real data.
    let tree = Ok(ToolResult::text(listing.to_string()));
    let (_, tree_actions) = payload_of("browser_snapshot", &tree);
    assert!(
        tree_actions > 0,
        "a real action tree must still be counted: {tree_actions}"
    );
}

fn snapshot_args(arguments: &Value) -> Args<'_> {
    Args::of("browser_snapshot", arguments)
}

#[test]
fn an_unknown_tree_format_is_refused_not_defaulted() {
    // The renderer only knows two grammars. A spelling it does not know has to
    // be an error: quietly returning the default grammar would answer a caller
    // that asked for the compact tree with the text tree and no way to tell.
    let err = arg_snapshot_options(&snapshot_args(
        &serde_json::json!({"tree_format": "compactt"}),
    ))
    .expect_err("a typo must not be accepted");
    assert!(matches!(err, McpError::InvalidParams(_)), "{err:?}");
    assert!(err.to_string().contains("tree_format"), "{err}");

    // A value of the wrong type is refused the same way.
    assert!(arg_snapshot_options(&snapshot_args(&serde_json::json!({"tree_format": 3}))).is_err());

    // The two known spellings resolve, and an absent one keeps the default.
    assert_eq!(
        arg_snapshot_options(&snapshot_args(
            &serde_json::json!({"tree_format": "compact"})
        ))
        .unwrap()
        .format,
        TreeFormat::Compact
    );
    assert_eq!(
        arg_snapshot_options(&snapshot_args(&serde_json::json!({})))
            .unwrap()
            .format,
        TreeFormat::Text
    );
}

#[test]
fn a_page_cursor_parses_and_a_zero_is_no_cursor() {
    let options = arg_snapshot_options(&snapshot_args(&serde_json::json!({
        "auto_outline_tokens": 1000,
        "page": 42
    })))
    .expect("a cursor parses");
    assert_eq!(options.auto_outline_tokens, Some(1000));
    assert_eq!(options.page, Some(42));
    // The tree is one-based, so a zero names no line. It reads nothing on any
    // surface, which is what omitting the argument means.
    let zero = arg_snapshot_options(&snapshot_args(&serde_json::json!({"page": 0})))
        .expect("zero is not an error");
    assert_eq!(zero.page, None);
    // A crowd of these options in one call must not move a payload's size: the
    // report is where a caller reads them back.
    let mut meta = SnapshotMeta::default();
    meta.truncated_by = Some(flashbrowse_core::BudgetRung::Paged);
    meta.next_page = Some(1234);
    meta.omitted_optional = 7;
    let report = snapshot_report(meta);
    assert!(report.contains("\"truncated_by\":\"paged\""), "{report}");
    assert!(report.contains("\"next_page\":1234"), "{report}");
    assert!(report.contains("\"omitted_optional\":7"), "{report}");
}

#[test]
fn outline_options_parse_strictly_and_scopes_do_not_mix() {
    let options = arg_snapshot_options(&snapshot_args(&serde_json::json!({
        "outline": true,
        "auto_outline_tokens": 4000,
        "section": "s12"
    })))
    .expect("valid outline options");
    assert!(options.outline);
    assert_eq!(options.auto_outline_tokens, Some(4000));
    assert_eq!(options.section, Some(12));
    assert!(arg_snapshot_options(&snapshot_args(&serde_json::json!({"section": "main"}))).is_err());
    assert!(arg_snapshot_options(&snapshot_args(
        &serde_json::json!({"target": 2, "section": "s2"})
    ))
    .is_err());
}

#[test]
fn a_server_default_grammar_is_used_only_when_the_call_omits_one() {
    // The server the CLI starts can carry a grammar of its own
    // (`mcp --tree-format compact`). A call that names one still wins, because
    // the default is what an omitted argument means, not an override.
    assert_eq!(
        resolve_format(None, TreeFormat::Compact),
        TreeFormat::Compact
    );
    assert_eq!(
        resolve_format(Some(TreeFormat::Text), TreeFormat::Compact),
        TreeFormat::Text
    );
    assert_eq!(resolve_format(None, TreeFormat::Text), TreeFormat::Text);
}

#[test]
fn an_out_of_range_target_is_refused_not_silently_ignored() {
    // An action id above u32::MAX cannot name a node. Rendering the whole page
    // in that case would answer a scoped request with an unscoped tree and no
    // way for the caller to tell. It must be an invalid-params error.
    let huge = (u32::MAX as u64) + 1;
    for tool in ["browser_open", "browser_snapshot", "browser_act"] {
        let args = serde_json::json!({"url":"https://example.com","action":"click","target": huge});
        assert!(
            matches!(
                validate_tool_arguments(tool, &args),
                Err(McpError::InvalidParams(_))
            ),
            "{tool}: an out-of-range target must be refused, got {:?}",
            validate_tool_arguments(tool, &args)
        );
    }
    // A sane target still passes validation.
    assert!(validate_tool_arguments("browser_snapshot", &serde_json::json!({"target": 5})).is_ok());
}

#[tokio::test]
async fn tree_filename_cannot_escape_the_root() {
    let root = std::env::temp_dir().join(format!("fb-tree-root-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let config = SessionConfig {
        mcp_file_root: Some(root.clone()),
        ..Default::default()
    };
    // Traversal, separators, absolute paths and injection-looking names are
    // refused before anything is written.
    for bad in [
        "../outside",
        "../../etc/passwd",
        "/etc/passwd",
        "a/b",
        "a\\b",
        "..",
        ".",
        "na me",
        "",
        ".txt",
        "CON",
        "nul.txt",
        "$(rm -rf /)",
        "x;rm",
    ] {
        assert!(
            write_tree_file(&config, bad, "tree").await.is_err(),
            "filename {bad:?} must be refused"
        );
    }
    // A plain name is accepted and lands under the root.
    let ok = write_tree_file(&config, "page.txt", "line one\nline two\n")
        .await
        .expect("a plain filename is accepted");
    assert!(ok.contains("action ids"), "the summary is returned: {ok}");
    assert!(
        root.join("trees").join("page.txt").exists(),
        "the tree is written under the root's trees directory"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_tools_list_payload_is_stable_across_calls() {
    // The payload is a constant of the build, cached so every connection
    // serves the same definitions without rebuilding them per call.
    let first = tool_list_payload();
    let second = tool_list_payload();
    assert_eq!(first, second);
    let tools = first
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .expect("the payload carries the tools array");
    assert!(!tools.is_empty(), "the tools array must not be empty");
    assert!(tools.iter().all(|t| t.get("name").is_some()));
}

#[tokio::test]
async fn a_network_idle_wait_past_the_cap_is_refused_before_any_session() {
    // The schema caps network_idle_ms at 90000; the handler refuses a value
    // past the cap on its own, naming the outer 120 s budget, so a caller
    // that bypasses the schema still cannot burn the whole call budget on a
    // wait that could never be honored.
    let handle: SessionHandle = Arc::new(Mutex::new(SessionManager::default()));
    for ms in [90_001u64, 600_000] {
        let raw = serde_json::json!({"network_idle_ms": ms});
        let arguments = Args::of("browser_wait_for", &raw);
        let error = crate::tools::navigation::call_wait_for(&arguments, &handle)
            .await
            .expect_err("a wait past the cap must be refused");
        let text = error.to_string();
        assert!(text.contains("90000"), "{text}");
        assert!(text.contains("120 s"), "{text}");
    }
    // A wait on the cap passes the argument stage and reaches the session
    // check instead (no session here, which is the expected refusal).
    let raw = serde_json::json!({"network_idle_ms": 90_000});
    let arguments = Args::of("browser_wait_for", &raw);
    let error = crate::tools::navigation::call_wait_for(&arguments, &handle)
        .await
        .expect_err("no session is open");
    assert!(
        error.to_string().contains("no browser session"),
        "{error:?}"
    );
}

#[test]
fn cloud_metadata_addresses_are_refused_over_mcp() {
    // A hostile page can tell the agent to open the instance metadata
    // service, and the tree of that answer is the instance's credentials.
    // The check runs on the normalized URL, so a bare address is judged as
    // the `http://` URL it becomes.
    let host = "169.254.169.254/latest/meta-data/iam/security-credentials/role";
    assert!(resolve_mcp_url(host, false, false).is_err());
    for url in [
        "http://169.254.169.254/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://[fe80::1]/",
        "http://100.100.100.200/latest/meta-data/",
    ] {
        let error = resolve_mcp_url(url, false, false).unwrap_err().to_string();
        assert!(error.contains("--allow-link-local"), "{url}: {error}");
        assert!(
            error.contains("FLASHBROWSE_ALLOW_LINK_LOCAL"),
            "{url}: {error}"
        );
    }
}

#[test]
fn the_local_network_and_the_web_stay_open_over_mcp() {
    // The policy is about the ranges that are never a page, not about every
    // address that is not public: a service on the operator's own network,
    // and `localhost`, are the reason MCP can reach a page at all.
    for url in [
        "http://localhost:8099/",
        "http://127.0.0.1:8099/",
        "http://192.168.1.5:8080/admin",
        "http://10.0.0.5:8080/",
        "https://example.com/",
    ] {
        assert!(
            resolve_mcp_url(url, false, false).is_ok(),
            "{url} must stay reachable"
        );
    }
}

#[test]
fn the_link_local_opt_in_is_explicit() {
    assert_eq!(
        resolve_mcp_url("http://169.254.169.254/", false, true).unwrap(),
        "http://169.254.169.254/"
    );
    // The opt-in opens metadata addresses only: it never opens another
    // scheme, and the file policy keeps its own switch.
    assert!(resolve_mcp_url("ftp://169.254.169.254/", false, true).is_err());
    assert!(resolve_mcp_url("file:///etc/passwd", false, true).is_err());
}

#[tokio::test]
async fn a_metadata_url_is_refused_before_either_engine_launches() {
    // The policy sits above the driver seam, so it has to hold for both
    // engines: the same call is refused for a Chrome session and for a
    // Firefox one, and neither leaves a browser session behind.
    let url = "http://169.254.169.254/latest/meta-data/";
    for engine in [
        flashbrowse_core::BrowserEngine::Chrome,
        flashbrowse_core::BrowserEngine::Firefox,
    ] {
        let handle: SessionHandle = Arc::new(Mutex::new(SessionManager::new()));
        let config = SessionConfig {
            engine,
            ..Default::default()
        };
        let result = call_tool(
            "browser_open",
            &serde_json::json!({ "url": url }),
            &handle,
            &config,
        )
        .await;
        assert!(
            matches!(result, Err(McpError::InvalidParams(_))),
            "{engine:?} accepted a metadata URL"
        );
        assert!(
            handle.lock().await.is_none(),
            "{engine:?} launched a browser"
        );
    }
}
