//! On-disk persistent sessions (`~/.cache/flashbrowse/sessions/<id>.json`).
//!
//! `open --session-id <id>` detaches Chromium and writes this file;
//! `act`/`close` re-attach / kill by pid. Files are `0600` on Unix.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flashbrowse_core::tree::ActionSpaceSnapshot;
use flashbrowse_core::{BrowserEngine, EngineDetachedSession, ResourcePolicy};
use serde::{Deserialize, Serialize};

/// JSON serializable session record.
/// Current on-disk record shape.
///
/// Bump this when a change would make an older reader act on a record it does
/// not fully understand. `1` is every record written before 1.7.0 (no `engine`
/// field); `2` adds `engine` and `target_url`.
pub const SESSION_SCHEMA_VERSION: u32 = 3;

/// Schema version assumed for a record that predates the field.
fn legacy_schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedSession {
    /// Record shape version; missing means [`legacy_schema`].
    #[serde(default = "legacy_schema")]
    pub schema: u32,
    #[serde(default)]
    pub engine: BrowserEngine,
    pub browser_ws_url: String,
    pub target_id: String,
    pub pid: u32,
    pub user_data_dir: String,
    #[serde(default)]
    pub owned_profile: bool,
    /// Legacy field; use [`effective_resource_policy`] when reading old files.
    #[serde(default)]
    pub text_only: bool,
    #[serde(default)]
    pub resource_policy: Option<ResourcePolicy>,
    /// Last observed URL used to resolve Firefox context ids after re-attach.
    #[serde(default)]
    pub target_url: Option<String>,
    /// The action ID blocks of the session.
    ///
    /// The IDs `open` printed have to resolve in a later `act`, so the
    /// blocks and the identity of the document have to survive the process
    /// boundary.
    #[serde(default)]
    pub action_space: Option<ActionSpaceSnapshot>,
    pub created_at: u64,
}

/// Policy stored in the session file (supports pre-policy JSON).
pub fn effective_resource_policy(rec: &PersistedSession) -> ResourcePolicy {
    rec.resource_policy
        .unwrap_or_else(|| ResourcePolicy::from_text_only(rec.text_only))
}

/// Root cache dir for flashbrowse state (`~/.cache/flashbrowse`).
pub use flashbrowse_core::paths::cache_dir as flashbrowse_cache_dir;

/// Cache sessions dir (platform-idiomatic).
pub fn sessions_dir() -> PathBuf {
    flashbrowse_core::paths::sessions_dir()
}

fn session_file(id: &str) -> PathBuf {
    sessions_dir().join(format!("{id}.json"))
}

/// Sanitize session id (alnum, dash, underscore only) to prevent traversal.
/// Validate a user-supplied session id (no path traversal).
pub fn validate_session_id(id: &str) -> anyhow::Result<String> {
    sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))
}

fn sanitized(id: &str) -> Option<String> {
    if id.is_empty() || id.len() > 64 {
        return None;
    }
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(id.to_string())
    } else {
        None
    }
}

pub fn write_session(
    id: &str,
    detached: &EngineDetachedSession,
    owned_profile: bool,
    target_url: Option<&str>,
    action_space: Option<ActionSpaceSnapshot>,
) -> anyhow::Result<()> {
    let id = sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))?;
    // A credentialed endpoint must not be written to a plaintext file, so
    // the session file refuses it and the endpoint is passed again instead.
    if flashbrowse_core::has_credentials(&detached.browser_ws_url) {
        anyhow::bail!(
            "a credentialed endpoint cannot be stored in a session file; pass the endpoint again instead of keeping the session"
        );
    }
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let rec = PersistedSession {
        schema: SESSION_SCHEMA_VERSION,
        engine: detached.engine,
        browser_ws_url: detached.browser_ws_url.clone(),
        target_id: detached.target_id.clone(),
        pid: detached.pid,
        user_data_dir: detached.user_data_dir.to_string_lossy().to_string(),
        owned_profile,
        text_only: detached.resource_policy == ResourcePolicy::TextOnly,
        resource_policy: Some(detached.resource_policy),
        target_url: target_url.map(str::to_string),
        action_space,
        created_at,
    };
    write_record(&id, &rec)
}

/// Refresh the stored target identity after a successful Firefox action.
/// Browser process and profile ownership stay as originally recorded.
pub fn update_session_target(id: &str, target_id: &str, target_url: &str) -> anyhow::Result<()> {
    let id = sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))?;
    let mut record = read_session(&id)?.ok_or_else(|| anyhow::anyhow!("no session '{id}'"))?;
    update_target_metadata(&mut record, target_id, target_url);
    write_record(&id, &record)
}

/// Store the action ID blocks the session just handed out.
///
/// The blocks have to survive the process boundary: the IDs `open` printed
/// have to resolve in the next `act`, and every action moves the session
/// forward in the ID space.
pub fn update_session_action_space(
    id: &str,
    action_space: ActionSpaceSnapshot,
) -> anyhow::Result<()> {
    let id = sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))?;
    let mut record = read_session(&id)?.ok_or_else(|| anyhow::anyhow!("no session '{id}'"))?;
    record.action_space = Some(action_space);
    write_record(&id, &record)
}

fn update_target_metadata(record: &mut PersistedSession, target_id: &str, target_url: &str) {
    record.target_id = target_id.to_string();
    if !target_url.is_empty() {
        record.target_url = Some(target_url.to_string());
    }
}

/// Remove only a session file written before a failed detach operation.
pub fn discard_session_record(id: &str) -> anyhow::Result<()> {
    let id = sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))?;
    match fs::remove_file(session_file(&id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_record(id: &str, rec: &PersistedSession) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(rec)?;
    let dir = sessions_dir();
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    // Atomic write: create 0600 from birth (no world-readable window),
    // write temp in the same dir, then rename over the final path (M7).
    // NOTE: the file contains a bearer DevTools URL by design - 0600 is
    // the control; treat the cache dir as trusted (same user only).
    let tmp = dir.join(format!(".{id}.tmp"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        use std::io::Write;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, &json)?;
    }
    fs::rename(&tmp, dir.join(format!("{id}.json")))?;
    Ok(())
}

pub fn read_session(id: &str) -> anyhow::Result<Option<PersistedSession>> {
    let id = match sanitized(id) {
        Some(s) => s,
        None => return Ok(None),
    };
    let path = session_file(&id);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    match serde_json::from_str(&text) {
        Ok(rec) => Ok(Some(rec)),
        Err(error) => Err(anyhow::anyhow!(
            "could not read session file {}: {error}",
            path.display()
        )),
    }
}

pub fn remove_session(id: &str) -> anyhow::Result<()> {
    remove_session_inner(id, false)
}

/// Remove the record but keep its owned profile directory.
///
/// Used when a live process may still be using that profile: deleting a running
/// browser's profile is worse than leaking a temp directory.
pub fn remove_session_keeping_profile(id: &str) -> anyhow::Result<()> {
    remove_session_inner(id, true)
}

fn remove_session_inner(id: &str, keep_profile: bool) -> anyhow::Result<()> {
    if let Some(rec) = read_session(id)? {
        // Best-effort profile cleanup - ONLY under the temp dir to avoid
        // deleting a caller-supplied profile path (H1 defense in depth).
        // Canonicalize first: `starts_with` alone lets `/tmp/../etc` pass.
        if should_remove_owned_profile(&rec, keep_profile) {
            match std::fs::canonicalize(&rec.user_data_dir) {
                Ok(p) => {
                    let tmp = std::fs::canonicalize(std::env::temp_dir())?;
                    if p.starts_with(&tmp) && p.components().count() >= 3 && p != tmp {
                        remove_owned_profile(&p).map_err(|error| {
                            anyhow::anyhow!(
                                "could not remove browser profile {}: {error}",
                                p.display()
                            )
                        })?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        fs::remove_file(session_file(id))?;
    }
    Ok(())
}

/// Whether removing a record should also delete its owned profile directory.
///
/// Three independent reasons to keep it: the caller asked us to (a live process
/// may still be using it), the record does not claim ownership, or the record
/// comes from a newer flashbrowse whose profile layout we may not understand.
fn should_remove_owned_profile(rec: &PersistedSession, keep_profile: bool) -> bool {
    rec.owned_profile && !keep_profile && rec.schema <= SESSION_SCHEMA_VERSION
}

fn remove_owned_profile(path: &Path) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            // Browser children can still be exiting after the shutdown signal.
            // Windows reports ERROR_SHARING_VIOLATION (32) while a child still
            // holds a profile file open, rather than DirectoryNotEmpty.
            Err(error)
                if is_transient_profile_cleanup_error(&error)
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_transient_profile_cleanup_error(error: &std::io::Error) -> bool {
    if error.kind() == ErrorKind::DirectoryNotEmpty {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION: a Chromium child has not released a file.
        error.raw_os_error() == Some(32)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Verify `pid` still belongs to the expected browser process (H2: PID-reuse safety).
/// Unix: checks `/proc/<pid>/cmdline` (or `ps`). Windows: best-effort `true`.
pub fn pid_belongs_to_browser(pid: u32, engine: BrowserEngine) -> bool {
    if pid == 0 {
        return false;
    }
    let matches_engine = |cmd: &str| {
        let lower = cmd.to_ascii_lowercase();
        match engine {
            BrowserEngine::Chrome => lower.contains("chrome") || lower.contains("chromium"),
            BrowserEngine::Firefox => lower.contains("firefox"),
        }
    };
    #[cfg(target_os = "linux")]
    {
        if let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) {
            return matches_engine(&cmdline);
        }
        false
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let comm = String::from_utf8_lossy(&o.stdout);
                matches_engine(&comm)
            }
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = matches_engine;
        true
    }
}

/// Best-effort pid liveness (Unix `/proc`; Windows assumes alive).
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        // Fallback to signal-0 probe on non-Linux Unix (macOS).
        let status = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status();
        status.map(|s| s.success()).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Kill pid (`close`).
pub fn kill_pid(pid: u32) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use rustix::process::{kill_process_group, Pid, Signal};

        // Current launches put Chrome and its children in a dedicated group.
        // Older session records may refer to a browser without its own group.
        let browser_group = i32::try_from(pid).ok().and_then(Pid::from_raw);
        if browser_group.is_some_and(|group| kill_process_group(group, Signal::KILL).is_ok()) {
            return Ok(());
        }
        let graceful = std::process::Command::new("kill")
            .arg(pid.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        // SIGKILL fallback (quiet - process may already be gone).
        let forced = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if !graceful.is_ok_and(|status| status.success())
            && !forced.is_ok_and(|status| status.success())
            && pid_alive(pid)
        {
            anyhow::bail!("could not stop browser pid {pid}");
        }
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !status.success() {
            anyhow::bail!("could not stop browser pid {pid}: {status}");
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        anyhow::bail!("stopping browser pid {pid} is unsupported on this platform");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{update_target_metadata, PersistedSession};

    #[test]
    fn older_records_without_a_target_url_remain_readable() {
        let record: PersistedSession = serde_json::from_str(
            r#"{"engine":"firefox","browser_ws_url":"ws://127.0.0.1:1/session","target_id":"ctx-old","pid":42,"user_data_dir":"/tmp/profile","created_at":7}"#,
        )
        .expect("deserialize legacy session");
        assert_eq!(record.target_url, None);
    }

    #[test]
    fn target_refresh_preserves_process_and_profile_metadata() {
        let mut record: PersistedSession = serde_json::from_str(
            r#"{"engine":"firefox","browser_ws_url":"ws://127.0.0.1:1/session","target_id":"ctx-old","pid":42,"user_data_dir":"/tmp/profile","owned_profile":true,"resource_policy":"text-only","target_url":"https://old.example/","created_at":7}"#,
        )
        .expect("deserialize session");
        update_target_metadata(&mut record, "ctx-new", "https://new.example/");
        assert_eq!(record.target_id, "ctx-new");
        assert_eq!(record.target_url.as_deref(), Some("https://new.example/"));
        assert_eq!(record.pid, 42);
        assert_eq!(record.user_data_dir, "/tmp/profile");
        assert!(record.owned_profile);
        assert_eq!(record.created_at, 7);
    }

    #[test]
    fn profile_cleanup_retries_transient_directory_changes() {
        assert!(super::is_transient_profile_cleanup_error(
            &std::io::Error::from(std::io::ErrorKind::DirectoryNotEmpty)
        ));
        assert!(!super::is_transient_profile_cleanup_error(
            &std::io::Error::from(std::io::ErrorKind::PermissionDenied)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn profile_cleanup_retries_windows_sharing_violations() {
        assert!(super::is_transient_profile_cleanup_error(
            &std::io::Error::from_raw_os_error(32)
        ));
    }

    #[test]
    fn old_session_record_does_not_claim_profile_ownership() {
        let record: super::PersistedSession = serde_json::from_str(
            r#"{"browser_ws_url":"ws://127.0.0.1:1", "target_id":"target", "pid":1, "user_data_dir":"/tmp/user-profile", "created_at":0}"#,
        ).unwrap();
        assert!(!record.owned_profile);
    }

    fn owned_record(schema: Option<u32>) -> PersistedSession {
        let schema = schema
            .map(|v| format!(r#""schema":{v},"#))
            .unwrap_or_default();
        serde_json::from_str(&format!(
            r#"{{{schema}"browser_ws_url":"ws://127.0.0.1:1","target_id":"t","pid":1,"user_data_dir":"/tmp/p","owned_profile":true,"created_at":0}}"#
        ))
        .expect("deserialize session")
    }

    #[test]
    fn a_credentialed_endpoint_is_refused_in_a_session_file() {
        let detached = flashbrowse_core::EngineDetachedSession {
            engine: flashbrowse_core::BrowserEngine::Chrome,
            browser_ws_url: "wss://user:secret@example.com/devtools/browser/abc".to_string(),
            target_id: "target".to_string(),
            pid: 1,
            user_data_dir: std::path::PathBuf::from("/tmp/flashbrowse-profile"),
            resource_policy: flashbrowse_core::ResourcePolicy::AgentDefault,
        };
        // The identifier is unique per process, so a regression that wrote
        // the file first would not touch another session.
        let id = format!("flashbrowse-credtest-{}", std::process::id());
        // The refusal happens before anything is written, so the check itself
        // is what this test asserts, not the file.
        let error = super::write_session(&id, &detached, true, None, None)
            .expect_err("a credentialed endpoint must not be stored");
        assert!(
            error.to_string().contains("credentialed endpoint"),
            "{error}"
        );
        let path = super::session_file(&id);
        assert!(!path.exists(), "no session file must be written");
        // The refusal must happen before the write, so the file is removed
        // here in case a future change writes it first.
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_record_without_a_schema_field_reads_as_legacy() {
        assert_eq!(owned_record(None).schema, 1);
        assert_eq!(
            owned_record(Some(super::SESSION_SCHEMA_VERSION)).schema,
            super::SESSION_SCHEMA_VERSION
        );
    }

    #[test]
    fn owned_profile_removal_respects_ownership_schema_and_the_keep_flag() {
        let current = owned_record(Some(super::SESSION_SCHEMA_VERSION));
        assert!(super::should_remove_owned_profile(&current, false));
        // A live process may still be using it.
        assert!(!super::should_remove_owned_profile(&current, true));

        // Legacy records still get their owned profile cleaned up.
        assert!(super::should_remove_owned_profile(
            &owned_record(None),
            false
        ));

        // A record from a newer flashbrowse is not ours to interpret.
        let newer = owned_record(Some(super::SESSION_SCHEMA_VERSION + 1));
        assert!(!super::should_remove_owned_profile(&newer, false));

        let mut unowned = current.clone();
        unowned.owned_profile = false;
        assert!(!super::should_remove_owned_profile(&unowned, false));
    }
}
