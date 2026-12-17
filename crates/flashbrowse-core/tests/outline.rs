use flashbrowse_core::{EngineSession, EngineSessionConfig, SnapshotOptions};

#[tokio::test]
async fn outline_preserves_actions_and_section_handles_drill_into_the_same_tree() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = EngineSession::launch(EngineSessionConfig::default())
        .await
        .expect("launch Chrome");
    session
        .open(
            "data:text/html,<html><body><nav aria-label='Primary'><a href='https://example.com'>Docs</a></nav><main><h1>Content</h1><table aria-label='Modules'><tr><td><button>Open</button></td></tr></table></main></body></html>",
        )
        .await
        .expect("open outline fixture");
    let full_map = session.action_map().clone();
    assert!(full_map.len() >= 2);

    session.set_snapshot_options(SnapshotOptions {
        outline: true,
        ..SnapshotOptions::default()
    });
    let outline = session.rebuild_tree().await.expect("render outline");
    assert!(outline.contains("[s1]"), "{outline}");
    assert!(outline.contains("outline mode:"), "{outline}");
    assert_eq!(session.action_map(), &full_map);
    assert!(session.snapshot_meta().outline);
    assert!(session.snapshot_meta().omitted_actionable_nodes >= 2);
    assert!(session.section_exists(1));

    session.set_snapshot_options(SnapshotOptions {
        section: Some(1),
        ..SnapshotOptions::default()
    });
    let section = session.rebuild_tree().await.expect("render first section");
    assert!(section.contains("Docs"), "{section}");
    assert!(!section.contains("outline mode:"), "{section}");
    assert_eq!(session.action_map(), &full_map);
    session.shutdown().await;
}
