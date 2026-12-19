use super::SessionManager;
use flashbrowse_core::EngineSession;

use crate::protocol::McpError;
use std::collections::HashMap;

impl SessionManager {
    pub fn new() -> Self {
        Self {
            active: "default".to_string(),
            sessions: HashMap::new(),
        }
    }

    pub(crate) fn active_name(&self) -> &str {
        &self.active
    }

    pub fn as_ref(&self) -> Option<&EngineSession> {
        self.sessions.get(&self.active)
    }

    pub fn as_mut(&mut self) -> Option<&mut EngineSession> {
        self.sessions.get_mut(&self.active)
    }

    pub fn is_none(&self) -> bool {
        self.as_ref().is_none()
    }

    pub(crate) fn session_mut_for(
        &mut self,
        context: Option<&str>,
    ) -> Result<&mut EngineSession, McpError> {
        let name = context.unwrap_or(&self.active).to_string();
        self.sessions.get_mut(&name).ok_or_else(|| {
            if name == "default" {
                McpError::Internal("no browser session: call browser_open first".to_string())
            } else {
                McpError::InvalidParams(format!("unknown browser context '{name}'"))
            }
        })
    }

    pub(crate) async fn shutdown_all(&mut self) {
        if let Err(error) = flashbrowse_core::async_runtime::run(self.shutdown_all_inner()).await {
            tracing::warn!(target: "flashbrowse_mcp::tools", %error, "browser session cleanup could not start");
        }
    }

    async fn shutdown_all_inner(&mut self) {
        // Remove every session from shared state before awaiting teardown. If
        // this future is cancelled or a session teardown fails, the manager is
        // already clean and dropping remaining sessions still triggers their
        // browser process guards.
        let mut sessions = std::mem::take(&mut self.sessions);
        self.active = "default".to_string();
        let default_session = sessions.remove("default");
        for (name, session) in sessions {
            shutdown_session(name, session).await;
        }
        if let Some(session) = default_session {
            shutdown_session("default".to_string(), session).await;
        }
    }

    /// Wait for a cancelled capture's deferred resource-policy restore before
    /// another MCP tool can use the active session. If restoration still fails,
    /// retire only an isolated context; a default session owns the shared
    /// browser connection, so all contexts must be reset with it.
    pub async fn wait_for_capture_restoration(&mut self) -> Result<(), String> {
        let active = self.active.clone();
        let result = match self.sessions.get(&active) {
            Some(session) => match tokio::time::timeout(
                capture_restore_timeout(),
                session.wait_for_capture_restoration(),
            )
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("waiting for capture policy restoration timed out".to_string()),
            },
            None => return Ok(()),
        };
        if let Err(error) = result {
            let can_preserve_siblings = self
                .sessions
                .get(&active)
                .is_some_and(|session| session.browser_context_id().is_some());
            if can_preserve_siblings {
                if let Some(session) = self.sessions.remove(&active) {
                    if self.active == active {
                        self.active = "default".to_string();
                    }
                    shutdown_session(active.clone(), session).await;
                }
                return Err(capture_restore_failure_message(&active, true, &error));
            }
            self.shutdown_all().await;
            return Err(capture_restore_failure_message(&active, false, &error));
        }
        Ok(())
    }
}

async fn shutdown_session(name: String, session: EngineSession) {
    match flashbrowse_core::async_runtime::run(tokio::time::timeout(
        std::time::Duration::from_secs(5),
        session.shutdown(),
    ))
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            tracing::warn!(target: "flashbrowse_mcp::tools", context = %name, "browser session cleanup timed out; session dropped")
        }
        Err(error) => {
            tracing::error!(target: "flashbrowse_mcp::tools", context = %name, %error, "browser session cleanup panicked and was contained");
        }
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

/// How long a tool call waits for a cancelled capture to restore the policy:
/// the documented 16 s unless a test overrides it.
static CAPTURE_RESTORE_TIMEOUT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn capture_restore_timeout() -> std::time::Duration {
    let millis = CAPTURE_RESTORE_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed);
    if millis == 0 {
        std::time::Duration::from_secs(16)
    } else {
        std::time::Duration::from_millis(millis)
    }
}

/// Test-only override for [`capture_restore_timeout`]. `0` restores the default.
#[cfg(test)]
pub(crate) fn set_capture_restore_timeout_ms_for_tests(millis: u64) {
    CAPTURE_RESTORE_TIMEOUT_MS.store(millis, std::sync::atomic::Ordering::Relaxed);
}

/// What the caller is told when a capture restoration cannot be completed.
///
/// An isolated context can be retired on its own; the default session owns the
/// shared browser connection, so every context has to be reset with it.
pub(crate) fn capture_restore_failure_message(
    active: &str,
    can_preserve_siblings: bool,
    error: &str,
) -> String {
    if can_preserve_siblings {
        format!(
            "capture policy restoration failed in context '{active}'; that context was closed and sibling contexts were preserved: {error}"
        )
    } else {
        format!(
            "capture policy restoration failed in the shared browser; all contexts were reset: {error}"
        )
    }
}
