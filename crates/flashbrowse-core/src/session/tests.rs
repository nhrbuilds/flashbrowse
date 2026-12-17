use super::*;

#[cfg(test)]
mod settle_shadow_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::{
        schedule_faithful_render_restore, target, BrowserContextCleanup, BrowserSession, CoreError,
        SessionConfig,
    };

    /// The injected fault modes are process-wide, so every test that sets one
    /// takes this lock. Two tests that each set and clear the same global race
    /// each other when they run in parallel, and one of them then reads the
    /// other's mode.
    static FAULT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn deferred_capture_restore_holds_the_gate_until_complete() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let owned_gate = Arc::clone(&gate).lock_owned().await;
        let restore_needed = Arc::new(AtomicBool::new(true));
        let task_state = Arc::clone(&restore_needed);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();

        schedule_faithful_render_restore(owned_gate, task_state, async move {
            let _ = started_tx.send(());
            finish_rx
                .await
                .map_err(|_| "test restore was cancelled".to_string())
        })
        .expect("schedule deferred restore");
        started_rx.await.expect("restore task started");

        assert!(
            tokio::time::timeout(Duration::from_millis(25), Arc::clone(&gate).lock_owned())
                .await
                .is_err(),
            "a later capture must wait for the deferred restore"
        );
        finish_tx.send(()).expect("release deferred restore");
        let _next_capture = tokio::time::timeout(Duration::from_secs(1), gate.lock_owned())
            .await
            .expect("deferred restore should release the gate");
        assert!(!restore_needed.load(Ordering::Acquire));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn faithful_render_guard_keeps_the_client_connected_during_unwind() {
        use super::FaithfulRenderGuard;
        use tokio::io::duplex;

        let (client_rx, _peer_tx) = duplex(16);
        let (_peer_rx, client_tx) = duplex(16);
        let client = Arc::new(
            flashbrowse_cdp::CdpClient::connect_pipe(client_rx, client_tx)
                .await
                .expect("create an in-memory CDP client"),
        );
        let capture_lock = Arc::new(tokio::sync::Mutex::new(())).lock_owned().await;
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = FaithfulRenderGuard {
                client: Arc::clone(&client),
                session_id: "test-session".to_string(),
                resource_policy: super::ResourcePolicy::AgentDefault,
                restore_needed: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                capture_lock: Some(capture_lock),
                armed: true,
            };
            panic!("simulate a faithful-render preparation panic");
        }));

        assert!(panic.is_err());
        assert!(
            client.is_connected(),
            "capture unwinding must not disconnect the CDP client"
        );
    }

    #[test]
    fn malformed_history_index_cannot_overflow() {
        let history = super::page::GetNavigationHistoryResponse {
            current_index: usize::MAX,
            entries: Vec::new(),
        };
        assert!(super::adjacent_history_entry(&history, 1).is_none());
        assert!(super::adjacent_history_entry(&history, -1).is_none());
    }

    #[test]
    fn sha256_matches_standard_vector() {
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn dropped_browser_context_guard_schedules_context_disposal() {
        if flashbrowse_cdp::test_support::skip_no_chrome() {
            return;
        }
        let session = match BrowserSession::launch(SessionConfig {
            no_sandbox: Some(true),
            ..SessionConfig::default()
        })
        .await
        {
            Ok(session) => session,
            Err(error) => {
                flashbrowse_cdp::test_support::skip(&format!(
                    "Chrome could not launch for the context cleanup test: {error}"
                ));
                return;
            }
        };
        let client = session.client();
        let browser_context_id = super::target::create_browser_context(&client)
            .await
            .expect("create isolated browser context");
        let target_id = super::target::create_target_in_context(
            &client,
            "about:blank",
            Some(&browser_context_id),
        )
        .await
        .expect("create page in isolated context")
        .target_id;

        drop(BrowserContextCleanup::new(
            client.clone(),
            browser_context_id,
        ));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut disposed = false;
        while Instant::now() < deadline {
            let targets = super::target::get_targets(&client)
                .await
                .expect("list Chrome targets");
            if !targets
                .target_infos
                .iter()
                .any(|target| target.target_id == target_id)
            {
                disposed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        session.shutdown().await;
        assert!(disposed, "dropping the guard should dispose its context");
    }

    #[tokio::test]
    async fn externally_closed_active_page_recovers_inside_its_browser_context() {
        if flashbrowse_cdp::test_support::skip_no_chrome() {
            return;
        }
        let config = SessionConfig {
            no_sandbox: Some(true),
            ..SessionConfig::default()
        };
        let default_session = match BrowserSession::launch(config.clone()).await {
            Ok(session) => session,
            Err(error) => {
                flashbrowse_cdp::test_support::skip(&format!(
                    "Chrome could not launch for the tab recovery test: {error}"
                ));
                return;
            }
        };
        let mut isolated = default_session
            .create_isolated_context(&config)
            .await
            .expect("create isolated context");
        let isolated_context = isolated
            .browser_context_id()
            .expect("isolated context id")
            .to_string();
        let closed_target = isolated.target_id().to_string();
        let isolated_client = isolated.client();

        assert!(target::close_target(&isolated_client, &closed_target)
            .await
            .expect("close active target externally"));
        let close_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < close_deadline {
            let tabs = isolated.list_tabs().await.expect("list isolated tabs");
            if !tabs.iter().any(|tab| tab.target_id == closed_target) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let tabs = isolated
            .recover_closed_active_tab(&config)
            .await
            .expect("recover active tab");
        assert_ne!(isolated.target_id(), closed_target);
        assert!(tabs.iter().any(|tab| tab.target_id == isolated.target_id()));
        assert!(tabs
            .iter()
            .all(|tab| tab.browser_context_id.as_deref() == Some(&isolated_context)));
        assert_eq!(
            isolated.browser_context_id(),
            Some(isolated_context.as_str())
        );

        let tree = isolated
            .open("data:text/html,%3Ctitle%3ERecovered%3C/title%3E%3Ch1%3EIsolated%20Recovery%3C/h1%3E")
            .await
            .expect("open after external tab closure");
        assert!(tree.contains("Isolated Recovery"));
        let default_tabs = default_session
            .list_tabs()
            .await
            .expect("list default context tabs");
        let all_targets = target::get_targets(&default_session.client())
            .await
            .expect("list all browser targets");
        assert!(
            !default_tabs.is_empty(),
            "default context tabs: {default_tabs:?}; all targets: {:?}",
            all_targets.target_infos
        );
        assert!(default_tabs.iter().all(|tab| {
            tab.browser_context_id.as_deref() == default_session.target_context_id()
        }));

        isolated
            .close_isolated_context()
            .await
            .expect("close context");
        default_session.shutdown().await;
    }

    /// A verification failure must not turn a successful close into an error.
    ///
    /// `Target.getBrowserContexts` cannot be made to fail while the dispose
    /// succeeds, so the failure is injected. The close already did its job, and
    /// reporting it as failed would be a regression on a path that worked.
    #[tokio::test]
    async fn an_unreadable_verification_does_not_fail_a_successful_close() {
        if flashbrowse_cdp::test_support::skip_no_chrome() {
            return;
        }
        let _fault = FAULT_LOCK.lock().await;
        let config = SessionConfig {
            no_sandbox: Some(true),
            ..SessionConfig::default()
        };
        let default_session = match BrowserSession::launch(config.clone()).await {
            Ok(session) => session,
            Err(error) => {
                flashbrowse_cdp::test_support::skip(&format!(
                    "Chrome could not launch for the verification test: {error}"
                ));
                return;
            }
        };
        let isolated = default_session
            .create_isolated_context(&config)
            .await
            .expect("create isolated context");
        let context_id = isolated
            .browser_context_id()
            .expect("isolated context id")
            .to_string();

        super::lifecycle::set_context_verify_mode_for_tests(super::lifecycle::VERIFY_ERRORS);
        let outcome = isolated.close_isolated_context().await;
        super::lifecycle::set_context_verify_mode_for_tests(super::lifecycle::VERIFY_REAL);

        assert!(
            outcome.is_ok(),
            "an unreadable verification must not fail a close that succeeded: {outcome:?}"
        );
        let listed = target::get_browser_contexts(&default_session.client())
            .await
            .expect("Target.getBrowserContexts")
            .browser_context_ids;
        assert!(
            !listed.contains(&context_id),
            "the context must really be gone: {listed:?}"
        );
        default_session.shutdown().await;
    }

    /// A context Chrome keeps listing is reported, and the guard still retries.
    ///
    /// The retry is what keeps this from being a leak: the error tells the
    /// caller the close did not take, and the armed guard schedules one more
    /// attempt rather than walking away from the context.
    #[tokio::test]
    async fn a_context_that_stays_listed_reports_and_retries() {
        if flashbrowse_cdp::test_support::skip_no_chrome() {
            return;
        }
        let _fault = FAULT_LOCK.lock().await;
        let config = SessionConfig {
            no_sandbox: Some(true),
            ..SessionConfig::default()
        };
        let default_session = match BrowserSession::launch(config.clone()).await {
            Ok(session) => session,
            Err(error) => {
                flashbrowse_cdp::test_support::skip(&format!(
                    "Chrome could not launch for the ContextNotDisposed test: {error}"
                ));
                return;
            }
        };
        let isolated = default_session
            .create_isolated_context(&config)
            .await
            .expect("create isolated context");
        let context_id = isolated
            .browser_context_id()
            .expect("isolated context id")
            .to_string();

        super::lifecycle::set_context_verify_mode_for_tests(super::lifecycle::VERIFY_ALWAYS_LISTED);
        let outcome = isolated.close_isolated_context().await;
        super::lifecycle::set_context_verify_mode_for_tests(super::lifecycle::VERIFY_REAL);

        match outcome {
            Err(CoreError::ContextNotDisposed(id)) => {
                assert_eq!(id, context_id, "the error must name the context");
            }
            other => panic!("expected ContextNotDisposed, got {other:?}"),
        }

        // The armed guard schedules one more attempt on drop, so the context
        // must still end up gone rather than leaking.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let listed = target::get_browser_contexts(&default_session.client())
                .await
                .expect("Target.getBrowserContexts")
                .browser_context_ids;
            if !listed.contains(&context_id) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the armed guard must still dispose the context: {listed:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        default_session.shutdown().await;
    }

    /// A tab switch whose per-session state restore fails must leave the
    /// isolated context alive.
    ///
    /// This is the regression test for the ownership bug: the replacement used
    /// to be handed the context id before the restore ran, so a failed restore
    /// dropped the replacement with the id still set and disposed the context
    /// the caller was still attached to. On the success path the old code was
    /// already correct, so only the error path can tell the two apart.
    #[tokio::test]
    async fn a_failed_tab_switch_keeps_the_isolated_context_alive() {
        if flashbrowse_cdp::test_support::skip_no_chrome() {
            return;
        }
        let _fault = FAULT_LOCK.lock().await;
        let config = SessionConfig {
            no_sandbox: Some(true),
            ..SessionConfig::default()
        };
        let default_session = match BrowserSession::launch(config.clone()).await {
            Ok(session) => session,
            Err(error) => {
                flashbrowse_cdp::test_support::skip(&format!(
                    "Chrome could not launch for the failed tab switch test: {error}"
                ));
                return;
            }
        };
        let mut isolated = default_session
            .create_isolated_context(&config)
            .await
            .expect("create isolated context");
        let context_id = isolated
            .browser_context_id()
            .expect("isolated context id")
            .to_string();
        let second = target::create_target_in_context(
            &isolated.client(),
            "data:text/html,<p>second tab</p>",
            Some(&context_id),
        )
        .await
        .expect("create a second tab in the isolated context")
        .target_id;

        // The injected failure is scoped to this session, so a test running in
        // parallel cannot see it.
        isolated.set_restore_fails_for_tests(true);
        let outcome = isolated.select_tab(&second, &config).await;
        isolated.set_restore_fails_for_tests(false);
        assert!(
            outcome.is_err(),
            "the injected restore failure must surface: {outcome:?}"
        );

        let listed = target::get_browser_contexts(&default_session.client())
            .await
            .expect("Target.getBrowserContexts")
            .browser_context_ids;
        assert!(
            listed.contains(&context_id),
            "a failed tab switch must not dispose the context the caller still owns: {listed:?}"
        );
        assert_eq!(
            isolated.browser_context_id(),
            Some(context_id.as_str()),
            "the session must still own its context"
        );

        let tree = isolated
            .open("data:text/html,<p>still usable</p>")
            .await
            .expect("the session must still open a page after a failed tab switch");
        assert!(
            tree.contains("still usable"),
            "the recovered tree must show the new page: {tree}"
        );

        isolated
            .close_isolated_context()
            .await
            .expect("close context");
        default_session.shutdown().await;
    }
}

#[cfg(test)]
mod popup_tracker_tests {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    use flashbrowse_cdp::protocol::target::TargetInfo;

    use super::{record_popup_target, take_popup_from_tracker, PopupTracker};

    fn target(id: &str, kind: &str, opener: Option<&str>) -> TargetInfo {
        TargetInfo {
            target_id: id.to_string(),
            kind: kind.to_string(),
            url: format!("https://example.com/{id}"),
            title: id.to_string(),
            opener_id: opener.map(str::to_string),
            browser_context_id: None,
        }
    }

    #[test]
    fn records_newest_page_for_opener_and_ignores_non_page_and_existing() {
        let tracker: PopupTracker = Arc::new(Mutex::new(Vec::new()));
        record_popup_target(&tracker, target("sw1", "service_worker", Some("opener1")));
        record_popup_target(&tracker, target("old_tab", "page", Some("opener1")));
        record_popup_target(&tracker, target("other", "page", Some("opener2")));
        record_popup_target(&tracker, target("popup1", "page", Some("opener1")));

        let mut existing = HashSet::new();
        existing.insert("old_tab".to_string());

        let picked = take_popup_from_tracker(&tracker, "opener1", &existing).expect("popup1");
        assert_eq!(picked.target_id, "popup1");
        assert!(take_popup_from_tracker(&tracker, "opener1", &existing).is_none());
        assert!(take_popup_from_tracker(&tracker, "opener2", &existing).is_some());
    }
}

/// A scale lengthens every deadline and nothing else, so the only thing a
/// slow host changes is how long the same evidence is waited for.
#[test]
fn timeout_scale_only_ever_lengthens_a_deadline() {
    use super::Timeouts;
    let production = Timeouts::PRODUCTION;
    assert_eq!(production.open, std::time::Duration::from_secs(15));
    assert_eq!(Timeouts::scaled(1), production);
    assert_eq!(Timeouts::scaled(0), production);
    let scaled = Timeouts::scaled(4);
    assert_eq!(scaled.open, production.open.saturating_mul(4));
    assert_eq!(scaled.call, production.call.saturating_mul(4));
    assert_eq!(scaled.connect, production.connect.saturating_mul(4));
    assert!(scaled.open > production.open);
    assert!(scaled.call > production.call);
    assert!(scaled.connect > production.connect);
    assert_eq!(scaled.transport().call, scaled.call);
    assert_eq!(scaled.transport().connect, scaled.connect);
}

/// The settle error names the deadline that expired, so a scaled run never
/// reports the production wait it did not perform.
#[test]
fn settle_timeout_message_reports_the_deadline_that_expired() {
    use super::{settle_timeout_message, Timeouts};
    assert_eq!(
        settle_timeout_message(Timeouts::PRODUCTION, "https://example.com"),
        "page did not reach a stable accessibility tree within 15 seconds: https://example.com"
    );
    assert_eq!(
        settle_timeout_message(Timeouts::scaled(4), "https://example.com"),
        "page did not reach a stable accessibility tree within 60 seconds: https://example.com"
    );
}

/// A lifecycle event from another session or another loader is not this
/// navigation's, and the settle must ignore it.
#[test]
fn a_foreign_lifecycle_event_is_not_accepted() {
    use super::lifecycle_belongs;
    let ours = Some("LOADER-A");
    // The navigation's own event.
    assert!(lifecycle_belongs(true, ours, ours));
    // A cross-site frame's session shares the stream, with its own loader.
    assert!(!lifecycle_belongs(false, Some("LOADER-B"), ours));
    // Same session, another loader: a different navigation.
    assert!(!lifecycle_belongs(true, Some("LOADER-B"), ours));
    // A same-document navigation has no loader, so the session decides.
    assert!(lifecycle_belongs(true, Some("ANY"), None));
    assert!(!lifecycle_belongs(false, Some("ANY"), None));
}
