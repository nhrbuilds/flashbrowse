//! On-disk persistent sessions (`~/.cache/flashbrowse/sessions/<id>.json`).
//!
//! `open --session-id <id>` detaches Chromium and writes this file;
//! `act`/`close` re-attach / kill by pid. Files are `0600` on Unix.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flashbrowse_core::tree::ActionSpaceSnapshot;
use flashbrowse_core::{
    BrowserEngine, DocumentIdentityHint, EngineDetachedSession, ResourcePolicy,
};
use serde::{Deserialize, Serialize};

/// JSON serializable session record.
/// Current on-disk record shape.
///
/// Bump this when a change would make an older reader act on a record it does
/// not fully understand. `1` is every record written before 1.7.0 (no `engine`
/// field); `2` adds `engine` and `target_url`; `3` adds the action space
/// snapshot; `4` adds the connection settings (`wss_ca_file`, `wss_insecure`,
/// `stealth_profile`), the settled document identity, and the full action ID
/// block table. A v4 reader accepts older records: every new field defaults,
/// so a v3 record migrates by reading, and a v3 reader refuses a v4 record's
/// profile cleanup instead of guessing.
pub const SESSION_SCHEMA_VERSION: u32 = 4;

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
    /// Extra certificate authorities the encrypted endpoint was opened with.
    ///
    /// `act` re-attaches with the same trust configuration the session was
    /// opened with, so a `wss://` session keeps working across processes.
    #[serde(default)]
    pub wss_ca_file: Option<String>,
    /// Whether the endpoint is attached without certificate validation.
    #[serde(default)]
    pub wss_insecure: bool,
    /// The stealth profile of the session (`host-native` or `windows`).
    ///
    /// The STEALTH_SCRIPT is re-applied on every attach, so a re-attach has
    /// to use the profile the session was opened with.
    #[serde(default)]
    pub stealth_profile: Option<String>,
    /// The settled document identity at the time the record was written.
    ///
    /// A re-attach that lands on the document this identity describes skips
    /// the popup settle wait; anything else (a popup, a new tab, a reload)
    /// waits in full.
    #[serde(default)]
    pub settled_identity: Option<DocumentIdentityHint>,
    pub created_at: u64,
}

/// The facts a later process needs to re-attach like the session was opened.
///
/// `open` builds it from the configuration it launched with; `act` reads it
/// from the record and lets a flag typed on its own command line win over
/// the record.
#[derive(Debug, Clone)]
pub struct AttachContext {
    /// Extra certificate authorities for an encrypted `wss://` endpoint.
    pub wss_ca_file: Option<PathBuf>,
    /// Whether the endpoint is attached without certificate validation.
    pub wss_insecure: bool,
    /// Stealth User-Agent/platform profile of the session.
    pub stealth_profile: flashbrowse_core::StealthProfile,
    /// The settled document identity, or `None` when it could not be read.
    pub settled_identity: Option<DocumentIdentityHint>,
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
    context: AttachContext,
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
        wss_ca_file: context
            .wss_ca_file
            .map(|path| path.to_string_lossy().to_string()),
        wss_insecure: context.wss_insecure,
        stealth_profile: Some(context.stealth_profile.as_str().to_string()),
        settled_identity: context.settled_identity,
        created_at,
    };
    write_record(&id, &rec)
}

/// One read-modify-write that carries everything a finished `act` persists.
///
/// `act` used to rewrite the record once for the Firefox target identity and
/// once more for the action ID space. One write for both is atomic and
/// halves the window in which a concurrent process could interleave.
///
/// Every part is optional and `None` leaves the stored value untouched, so a
/// failed action persists nothing new.
/// What an `act` learned about the document it left behind.
///
/// The field is tri-state because "leave the record alone" and "the record is
/// now wrong" are different answers: an action that navigated must clear the
/// hint so the next attach waits in full, which `None` (no update) cannot say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettledIdentity {
    /// Nothing to record: the action failed, or it changed no document.
    Leave,
    /// This document already had its settle window in this process.
    Set(DocumentIdentityHint),
    /// The action navigated, so the document a later attach lands on was
    /// never settled here.
    Clear,
}

pub fn update_session_after_action(
    id: &str,
    target: Option<(&str, &str)>,
    settled_identity: SettledIdentity,
    action_space: Option<ActionSpaceSnapshot>,
) -> anyhow::Result<()> {
    let id = sanitized(id).ok_or_else(|| anyhow::anyhow!("invalid session id"))?;
    let mut record = read_session(&id)?.ok_or_else(|| anyhow::anyhow!("no session '{id}'"))?;
    if let Some((target_id, target_url)) = target {
        update_target_metadata(&mut record, target_id, target_url);
    }
    match settled_identity {
        SettledIdentity::Leave => {}
        SettledIdentity::Set(identity) => record.settled_identity = Some(identity),
        SettledIdentity::Clear => record.settled_identity = None,
    }
    if let Some(space) = action_space {
        record.action_space = Some(space);
    }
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
    // write a temp file whose name is unique to this process and this
    // write, then rename over the final path (M7). The unique name is what
    // two concurrent writers of one session id need: a shared temp name
    // let the second writer's truncate land between the first writer's
    // fsync and its rename, and the rename then published a half-written
    // record under the session id.
    // NOTE: the file contains a bearer DevTools URL by design - 0600 is
    // the control; treat the cache dir as trusted (same user only).
    let tmp = dir.join(format!(
        ".{id}.{}.{}.tmp",
        std::process::id(),
        unique_suffix()
    ));
    let result = write_temp_and_rename(&tmp, &dir.join(format!("{id}.json")), json.as_bytes());
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_temp_and_rename(tmp: &Path, destination: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(tmp, bytes)?;
    }
    fs::rename(tmp, destination)?;
    Ok(())
}

/// A suffix unique to this write: nanos since the epoch and a process-local
/// counter, so two writes in the same nanosecond still differ.
///
/// The two parts are placed side by side rather than mixed. `nanos ^ counter`
/// is not injective: with the counter at 0 and then at 1, a write at `t` and
/// the next at `t + 1` both produce `t`, which is the shared temp name the
/// unique suffix exists to remove.
fn unique_suffix() -> u128 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = u128::from(COUNTER.fetch_add(1, Ordering::Relaxed));
    (nanos << 32) | (counter & u128::from(u32::MAX))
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
    // A record written by a newer build carries fields this one does not
    // know. Serde would ignore them and the next write would drop them, so
    // the id would silently lose its connection settings and action-ID
    // blocks. Refusing is the only answer that keeps the record intact, and
    // it is what the schema field is for. The record is not quarantined:
    // it is not corrupt, and the build that wrote it still needs it.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        if let Some(schema) = value.get("schema").and_then(serde_json::Value::as_u64) {
            if schema > u64::from(SESSION_SCHEMA_VERSION) {
                return Err(anyhow::anyhow!(
                    "session file {} was written by a newer flashbrowse (schema {schema}; this                      build reads schema {SESSION_SCHEMA_VERSION}). Upgrade, or close that session                      with the build that owns it; nothing was changed.",
                    path.display()
                ));
            }
        }
    }
    match serde_json::from_str(&text) {
        Ok(rec) => Ok(Some(rec)),
        Err(error) => {
            // An unparsable record used to wedge the id for open, act and
            // close alike: every one refused the record and the browser
            // behind it could not be stopped by the tool that owns it. The
            // record is quarantined as stale instead, so open re-creates
            // the id, act and close report no session, and the wedge
            // self-heals. doctor reports quarantined records.
            let quarantine = sessions_dir().join(format!("{id}.json.corrupt"));
            // On Windows a rename does not replace an existing file, so a
            // second corruption of the same id would stay where it is and
            // keep the id wedged. The previous quarantine is one write older
            // than this one and is kept for the same reason: it is the
            // record that stopped parsing.
            let _ = fs::remove_file(&quarantine);
            match fs::rename(&path, &quarantine) {
                Ok(()) => {}
                Err(quarantine_error) if quarantine_error.kind() == ErrorKind::NotFound => {}
                // A record that cannot be moved stays where it is and keeps
                // the id wedged; reporting the parse error is still better
                // than reporting a session that was not read.
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "could not read session file {}: {error}",
                        path.display()
                    ))
                }
            }
            Ok(None)
        }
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
            BrowserEngine::Ladybird => lower.contains("ladybird"),
            // An engine this build does not know is not assumed to be this
            // process, so a live owner is never killed on a guess.
            _ => false,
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
        let error = super::write_session(
            &id,
            &detached,
            true,
            None,
            None,
            super::AttachContext {
                wss_ca_file: None,
                wss_insecure: false,
                stealth_profile: flashbrowse_core::StealthProfile::HostNative,
                settled_identity: None,
            },
        )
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

    // ---- schema v4: connection settings, identity, temp writes ----

    static SESSION_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Redirect the session directory into a fresh temp directory for the
    /// duration of one test, serialized so parallel tests do not race on
    /// the environment variable.
    pub(super) struct IsolatedSessions {
        // Held for its lock, never read.
        _guard: std::sync::MutexGuard<'static, ()>,
        pub(super) root: std::path::PathBuf,
    }

    impl Drop for IsolatedSessions {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub(super) fn isolated_sessions(name: &str) -> IsolatedSessions {
        let guard = SESSION_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!(
            "flashbrowse-sessions-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("create the cache root");
        std::env::set_var("XDG_CACHE_HOME", &root);
        IsolatedSessions {
            _guard: guard,
            root,
        }
    }

    fn chrome_detached(ws_url: &str) -> flashbrowse_core::EngineDetachedSession {
        flashbrowse_core::EngineDetachedSession {
            engine: flashbrowse_core::BrowserEngine::Chrome,
            browser_ws_url: ws_url.to_string(),
            target_id: "target".to_string(),
            pid: 1,
            user_data_dir: std::path::PathBuf::from("/tmp/flashbrowse-profile"),
            resource_policy: flashbrowse_core::ResourcePolicy::AgentDefault,
        }
    }

    fn attach_context() -> super::AttachContext {
        super::AttachContext {
            wss_ca_file: Some(std::path::PathBuf::from("/etc/flashbrowse-ca.pem")),
            wss_insecure: true,
            stealth_profile: flashbrowse_core::StealthProfile::Windows,
            settled_identity: Some(flashbrowse_core::DocumentIdentityHint {
                time_origin: Some("1700000000123.5".to_string()),
                url: Some("https://example.com/settled".to_string()),
            }),
        }
    }

    #[test]
    fn a_written_record_keeps_the_connection_settings_and_identity() {
        let _scope = isolated_sessions("v4-roundtrip");
        let id = "v4-roundtrip";
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/x"),
            true,
            None,
            None,
            attach_context(),
        )
        .expect("write the record");
        let record = super::read_session(id)
            .expect("read the record")
            .expect("the record exists");
        assert_eq!(record.schema, super::SESSION_SCHEMA_VERSION);
        assert_eq!(
            record.wss_ca_file.as_deref(),
            Some("/etc/flashbrowse-ca.pem")
        );
        assert!(record.wss_insecure);
        assert_eq!(record.stealth_profile.as_deref(), Some("windows"));
        let identity = record.settled_identity.expect("identity stored");
        assert_eq!(identity.time_origin.as_deref(), Some("1700000000123.5"));
        assert_eq!(identity.url.as_deref(), Some("https://example.com/settled"));
    }

    #[test]
    fn two_writes_publish_atomically_and_leave_no_temp_file() {
        let _scope = isolated_sessions("v4-temp");
        let id = "v4-temp";
        let context = attach_context();
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/x"),
            true,
            Some("https://first.example/"),
            None,
            context.clone(),
        )
        .expect("first write");
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/x"),
            true,
            Some("https://second.example/"),
            None,
            context,
        )
        .expect("second write");
        let record = super::read_session(id)
            .expect("read the record")
            .expect("the record exists");
        assert_eq!(
            record.target_url.as_deref(),
            Some("https://second.example/")
        );
        let dir = super::sessions_dir();
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("list the session dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn a_corrupt_record_is_quarantined_and_the_id_self_heals() {
        let _scope = isolated_sessions("v4-quarantine");
        let id = "v4-quarantine";
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/x"),
            true,
            None,
            None,
            attach_context(),
        )
        .expect("write the record");
        let path = super::session_file(id);
        std::fs::write(&path, "{\"writer\":\"B").expect("corrupt the record");
        // The unparsable record reports no session instead of wedging the id.
        assert!(super::read_session(id)
            .expect("quarantine reads as none")
            .is_none());
        // The record moved aside, so a later write re-creates the id.
        assert!(!super::session_file(id).exists(), "the record moved aside");
        assert!(super::session_file(id)
            .with_extension("json.corrupt")
            .exists());
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/y"),
            true,
            None,
            None,
            attach_context(),
        )
        .expect("re-create the record");
        let record = super::read_session(id)
            .expect("read the re-created record")
            .expect("the record exists");
        assert_eq!(record.browser_ws_url, "ws://127.0.0.1:1/devtools/browser/y");
    }

    #[test]
    fn a_v3_record_migrates_with_default_connection_settings() {
        let record: super::PersistedSession = serde_json::from_str(
            r#"{"schema":3,"engine":"chrome","browser_ws_url":"ws://127.0.0.1:1/s","target_id":"t","pid":4,"user_data_dir":"/tmp/p","owned_profile":true,"text_only":false,"resource_policy":"agent-default","target_url":"https://old.example/","created_at":7}"#,
        )
        .expect("deserialize a v3 record");
        assert_eq!(record.wss_ca_file, None);
        assert!(!record.wss_insecure);
        assert_eq!(record.stealth_profile, None);
        assert_eq!(record.settled_identity, None);
    }

    #[test]
    fn update_session_after_action_writes_everything_in_one_pass() {
        let _scope = isolated_sessions("v4-merged");
        let id = "v4-merged";
        super::write_session(
            id,
            &chrome_detached("ws://127.0.0.1:1/devtools/browser/x"),
            true,
            None,
            None,
            attach_context(),
        )
        .expect("write the record");
        let identity = flashbrowse_core::DocumentIdentityHint {
            time_origin: Some("42".to_string()),
            url: Some("https://example.com/after".to_string()),
        };
        super::update_session_after_action(
            id,
            Some(("target-2", "https://example.com/after")),
            super::SettledIdentity::Set(identity.clone()),
            Some(flashbrowse_core::tree::ActionSpaceSnapshot::default()),
        )
        .expect("update the record");
        let record = super::read_session(id)
            .expect("read the record")
            .expect("the record exists");
        assert_eq!(record.target_id, "target-2");
        assert_eq!(
            record.target_url.as_deref(),
            Some("https://example.com/after")
        );
        assert_eq!(record.settled_identity, Some(identity));
        assert!(record.action_space.is_some());
        // Nothing new to persist leaves the stored values untouched.
        super::update_session_after_action(id, None, super::SettledIdentity::Leave, None)
            .expect("no-op update");
        let record = super::read_session(id)
            .expect("read the record")
            .expect("the record exists");
        assert_eq!(record.target_id, "target-2");
        assert!(record.action_space.is_some());
    }
}

#[cfg(test)]
mod readable_tests {
    use super::{read_session, SESSION_SCHEMA_VERSION};

    /// A record written by a newer build is refused, not rewritten.
    ///
    /// Serde ignores the fields it does not know, so the next write would drop
    /// the connection settings and action-ID blocks the newer build stored.
    /// The refusal has to leave the file where it is: it is not corrupt, and
    /// the build that wrote it still needs it.
    #[test]
    fn a_newer_record_is_refused_and_kept() {
        let _scope = super::tests::isolated_sessions("future-schema");
        let id = "future-schema";
        std::fs::create_dir_all(super::sessions_dir()).expect("create the sessions dir");
        let path = super::session_file(id);
        let future = SESSION_SCHEMA_VERSION + 1;
        std::fs::write(
            &path,
            format!(
                r#"{{"schema":{future},"engine":"chrome","browser_ws_url":"ws://127.0.0.1:1/devtools/browser/x","target_id":"t","pid":1,"user_data_dir":"/tmp/p","created_at":1}}"#
            ),
        )
        .expect("write the future record");
        let error = read_session(id).expect_err("a newer schema is refused");
        assert!(
            error.to_string().contains("newer flashbrowse"),
            "the refusal names the version: {error}"
        );
        assert!(
            path.is_file(),
            "a record this build cannot read is not corrupt and must stay"
        );
        assert!(
            !super::sessions_dir()
                .join(format!("{id}.json.corrupt"))
                .exists(),
            "a newer record must not be quarantined"
        );
        std::fs::remove_file(&path).expect("clean up");
    }

    /// A record this build understands still reads, and a corrupt one is
    /// quarantined, including a second corruption of the same id.
    #[test]
    fn a_current_record_reads_and_a_corrupt_one_is_quarantined() {
        let _scope = super::tests::isolated_sessions("current-schema");
        let id = "current-schema";
        std::fs::create_dir_all(super::sessions_dir()).expect("create the sessions dir");
        std::fs::write(
            super::session_file(id),
            format!(
                r#"{{"schema":{SESSION_SCHEMA_VERSION},"engine":"chrome","browser_ws_url":"ws://127.0.0.1:1/devtools/browser/x","target_id":"t","pid":1,"user_data_dir":"/tmp/p","created_at":1}}"#
            ),
        )
        .expect("write the record");
        assert!(read_session(id).expect("read").is_some());
        for _ in 0..2 {
            std::fs::write(super::session_file(id), "{\"writer\":\"B").expect("corrupt the record");
            assert!(read_session(id)
                .expect("quarantine reads as none")
                .is_none());
        }
        assert!(
            super::sessions_dir()
                .join(format!("{id}.json.corrupt"))
                .is_file(),
            "the quarantined record is kept for inspection"
        );
    }

    /// Two temp names in one process, one nanosecond apart, must differ.
    #[test]
    fn the_temp_suffix_is_injective_for_close_writes() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1000 {
            assert!(seen.insert(super::unique_suffix()), "a suffix repeated");
        }
    }
}
