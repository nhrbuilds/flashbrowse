use super::*;

#[derive(Clone, Copy)]
pub(super) enum RecoveryScope {
    ReadOnly,
    RefreshActiveTree,
    Capture,
    ResetSessions,
}

impl RecoveryScope {
    pub(super) fn for_tool(name: &str, arguments: &Value) -> Self {
        let action = arguments.get("action").and_then(Value::as_str);
        match (name, action) {
            ("browser_screenshot" | "browser_pdf", _) => Self::Capture,
            ("browser_contexts", Some("create" | "close")) => Self::RefreshActiveTree,
            ("browser_extract_markdown" | "browser_downloads", _)
            | ("browser_contexts" | "browser_console" | "browser_route", None | Some("list"))
            | ("browser_network", None | Some("list" | "body"))
            | ("browser_tabs", Some("list")) => Self::ReadOnly,
            _ => Self::RefreshActiveTree,
        }
    }

    pub(super) async fn recover_async(
        self,
        handle: &mut tools::SessionHandle,
        reason: &'static str,
    ) -> &'static str {
        if !matches!(self, Self::ResetSessions) {
            if let Ok(mut sessions) = handle.try_lock() {
                if sessions.as_ref().is_none_or(|s| s.is_connected()) {
                    if matches!(self, Self::RefreshActiveTree | Self::Capture) {
                        if let Some(session) = sessions.as_mut() {
                            session.invalidate_tree();
                        }
                        return "browser contexts preserved; refresh the active tree before using action IDs";
                    }
                    return "browser contexts preserved";
                }
            }
        }
        retire_sessions(handle, reason).await;
        "browser session reset"
    }
}

/// Wait for capture restoration while the session manager remains unavailable
/// to the next MCP request. The wait is bounded by SessionManager; a failed
/// retry retires the affected context (or shared browser) before returning.
async fn recover_interrupted_call(
    scope: RecoveryScope,
    handle: &mut tools::SessionHandle,
    reason: &'static str,
) -> String {
    if matches!(scope, RecoveryScope::Capture) {
        let mut sessions = handle.lock().await;
        return match sessions.wait_for_capture_restoration().await {
            Ok(()) => {
                if let Some(session) = sessions.as_mut() {
                    session.invalidate_tree();
                }
                "browser contexts preserved; capture policy restored, refresh the active tree before using action IDs".to_string()
            }
            Err(error) => format!("capture recovery retired affected browser state: {error}"),
        };
    }
    scope.recover_async(handle, reason).await.to_string()
}

/// Outer `tools/call` budget: the documented 120 s unless a test overrides it.
///
/// The override is a plain atomic rather than an environment variable because
/// an env var would be just as process-wide, would need a read path on every
/// call anyway, and could not be cleared by a `Drop` guard. A `#[cfg(test)]`
/// setter keeps the shipped value a compile-time constant. Production builds
/// never set it, so the default is what ships.
static TOOL_CALL_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn tool_call_timeout() -> Duration {
    let millis = TOOL_CALL_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed);
    if millis == 0 {
        Duration::from_secs(120)
    } else {
        Duration::from_millis(millis)
    }
}

/// Test-only override for [`tool_call_timeout`]. `0` restores the default.
#[cfg(test)]
pub(super) fn set_tool_call_timeout_ms_for_tests(millis: u64) {
    TOOL_CALL_TIMEOUT_MS.store(millis, std::sync::atomic::Ordering::Relaxed);
}

/// Recover only after the failed task has stopped accessing the manager.
pub(super) async fn run_isolated_tool_call<F>(
    timeout_dur: Duration,
    tool_name: &str,
    scope: RecoveryScope,
    handle: &mut tools::SessionHandle,
    fut: F,
) -> Result<ToolResult, McpError>
where
    F: Future<Output = Result<ToolResult, McpError>> + Send + 'static,
{
    let mut task = tokio::spawn(flashbrowse_core::async_runtime::track_contained_panics(fut));
    let _abort_on_drop = AbortOnDrop(task.abort_handle());
    match tokio::time::timeout(timeout_dur, &mut task).await {
        Err(_) => {
            task.abort();
            tracing::warn!(target: "flashbrowse_mcp::server", tool = tool_name,
                "tools/call timed out; cancellation requested"
            );
            let stopped = match tokio::time::timeout(Duration::from_millis(250), task).await {
                Ok(Err(error)) if error.is_panic() => {
                    flashbrowse_core::async_runtime::discard_panic_payload(error.into_panic());
                    true
                }
                Ok(_) => true,
                Err(_) => false,
            };
            let scope = if stopped {
                scope
            } else {
                RecoveryScope::ResetSessions
            };
            let recovery = recover_interrupted_call(scope, handle, "tool timeout").await;
            Err(McpError::Tool {
                kind: "timeout",
                message: format!("tools/call timed out ({recovery})"),
            })
        }
        Ok(Err(join_err)) if join_err.is_panic() => {
            tracing::error!(target: "flashbrowse_mcp::server", tool = tool_name, "tools/call panicked");
            flashbrowse_core::async_runtime::discard_panic_payload(join_err.into_panic());
            let recovery = recover_interrupted_call(scope, handle, "tool panic").await;
            Err(McpError::Tool {
                kind: "panic",
                message: format!("tool panicked ({recovery})"),
            })
        }
        Ok(Err(_)) => {
            let recovery = recover_interrupted_call(scope, handle, "tool cancellation").await;
            Err(McpError::Tool {
                kind: "cancelled",
                message: format!("tools/call cancelled ({recovery})"),
            })
        }
        Ok(Ok((_, true))) => {
            tracing::error!(target: "flashbrowse_mcp::server", tool = tool_name, "tools/call contained an internal panic");
            let recovery = recover_interrupted_call(scope, handle, "tool panic").await;
            Err(McpError::Tool {
                kind: "panic",
                message: format!("tool panicked ({recovery})"),
            })
        }
        Ok(Ok((res, false))) => res,
    }
}

pub(super) struct AbortOnDrop(pub(super) tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
thread_local! {
    static RETIRE_SESSION_EVENTS: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

async fn retire_sessions(handle: &mut tools::SessionHandle, reason: &'static str) {
    // Detach first without blocking on a mutex the caller may already hold (see
    // `isolated_tool_call_aborts_task_on_timeout`). Every recover path awaits
    // this function before returning, so no later tools/call on the live handle
    // completes until `cleanup_sessions` on the retired Arc has finished.
    let retired = std::mem::replace(handle, Arc::new(Mutex::new(tools::SessionManager::new())));
    #[cfg(test)]
    RETIRE_SESSION_EVENTS.with(|events| events.borrow_mut().push("replaced"));
    cleanup_sessions(&retired, reason).await;
    #[cfg(test)]
    RETIRE_SESSION_EVENTS.with(|events| events.borrow_mut().push("shutdown_done"));
    tracing::info!(target: "flashbrowse_mcp::server", reason, "detached browser clients before replacing the session manager");
}

/// Run browser cleanup in a supervised task. A stuck CDP peer or panic during
/// teardown must not prevent the MCP server from returning its error response.
pub(super) async fn cleanup_sessions(handle: &tools::SessionHandle, reason: &'static str) {
    let cleanup_handle = Arc::clone(handle);
    let mut cleanup = tokio::spawn(async move {
        cleanup_handle.lock().await.shutdown_all().await;
    });
    match tokio::time::timeout(Duration::from_secs(10), &mut cleanup).await {
        Ok(Ok(())) => {}
        Ok(Err(join_error)) => {
            tracing::error!(target: "flashbrowse_mcp::server", %join_error, reason, "browser session cleanup task failed");
            if join_error.is_panic() {
                flashbrowse_core::async_runtime::discard_panic_payload(join_error.into_panic());
            }
        }
        Err(_) => {
            cleanup.abort();
            tracing::warn!(target: "flashbrowse_mcp::server", reason,
                "browser session cleanup exceeded 10 seconds and was aborted"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RecoveryScope;
    use serde_json::json;

    #[test]
    fn capture_tools_use_the_cleanup_barrier_recovery_scope() {
        assert!(matches!(
            RecoveryScope::for_tool("browser_screenshot", &json!({})),
            RecoveryScope::Capture
        ));
        assert!(matches!(
            RecoveryScope::for_tool("browser_pdf", &json!({})),
            RecoveryScope::Capture
        ));
        assert!(matches!(
            RecoveryScope::for_tool("browser_act", &json!({})),
            RecoveryScope::RefreshActiveTree
        ));
    }

    /// Fails when `retire_sessions` returns before `cleanup_sessions` finishes
    /// (drop the `.await` on cleanup and this assert flips).
    #[tokio::test]
    async fn retire_sessions_shuts_down_before_replacing_manager() {
        use std::sync::Arc;
        use tokio::sync::Mutex;

        use crate::tools::{self, SessionManager};

        super::RETIRE_SESSION_EVENTS.with(|events| events.borrow_mut().clear());
        let mut handle: tools::SessionHandle = Arc::new(Mutex::new(SessionManager::new()));
        super::retire_sessions(&mut handle, "test").await;
        super::RETIRE_SESSION_EVENTS.with(|events| {
            assert_eq!(
                *events.borrow(),
                vec!["replaced", "shutdown_done"],
                "the live handle must swap before teardown on the retired Arc finishes"
            );
        });
    }
}
