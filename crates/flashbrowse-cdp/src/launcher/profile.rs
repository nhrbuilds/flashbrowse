use super::*;

/// Hardened, leak-proof Chromium flags and profile preparation.
pub(super) fn hardened_args(
    user_data_dir: &std::path::Path,
    window_size: (u32, u32),
    no_sandbox: bool,
    use_pipe: bool,
    also_port: bool,
) -> Vec<String> {
    let mut args = vec![
        "--headless=new".to_string(),
        "--disable-gpu".to_string(),
        "--disable-dev-shm-usage".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-background-timer-throttling".to_string(),
        "--disable-client-side-phishing-detection".to_string(),
        "--disable-default-apps".to_string(),
        "--disable-extensions".to_string(),
        "--disable-sync".to_string(),
        "--mute-audio".to_string(),
        format!("--window-size={},{}", window_size.0, window_size.1),
        format!("--user-data-dir={}", user_data_dir.display()),
    ];
    if use_pipe {
        args.push("--remote-debugging-pipe".to_string());
        if also_port {
            args.push("--remote-debugging-port=0".to_string());
        }
    } else {
        args.push("--remote-debugging-port=0".to_string());
    }
    if no_sandbox {
        args.push("--no-sandbox".to_string());
    }
    // Verbose Chromium logs, only when asked for: they are large and only a
    // diagnosis needs them. The stderr reader forwards or files what follows
    // the DevTools line, where the network service and renderer failures are
    // named.
    if std::env::var("FLASHBROWSE_CHROME_LOG").is_ok_and(|value| !value.is_empty()) {
        args.push("--enable-logging=stderr".to_string());
        args.push("--v=1".to_string());
    }
    args
}

static PROFILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// A directory builder that creates the profile readable by its owner only.
#[cfg(unix)]
fn profile_dir_builder() -> std::fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder
}

#[cfg(not(unix))]
fn profile_dir_builder() -> std::fs::DirBuilder {
    std::fs::DirBuilder::new()
}

pub(super) fn fresh_user_data_dir() -> std::io::Result<PathBuf> {
    // Secure temp dir: 0700, exclusive-create, symlink-rejecting (H3 fix).
    // Falls back to hash naming only for the integer suffix; creation is
    // still O_EXCL via create_new semantics on the DirBuilder mode.
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    seq.hash(&mut hasher);
    let hash = hasher.finish();
    let base = env::temp_dir().join(format!("flashbrowse-{}-{:x}", std::process::id(), hash));
    // Try base, then base-N suffixes on collision.
    for attempt in 0..10u32 {
        let dir = if attempt == 0 {
            base.clone()
        } else {
            env::temp_dir().join(format!("{}-{}", base.display(), attempt))
        };
        // The candidate name is predictable, so anything already sitting
        // there is a collision to step around, never something to delete.
        // The Firefox launcher keeps the same rule for the same problem, and
        // two launch paths that disagree about adopting a path is how one of
        // them ends up deleting a directory it did not create.
        if std::fs::symlink_metadata(&dir).is_ok() {
            continue;
        }
        // `create`, never `create_dir_all`: the parent temp dir always
        // exists, and a non-recursive create fails with `AlreadyExists` when
        // anything appeared at this path since the check above. A directory
        // or symlink planted in that window is therefore stepped around
        // instead of adopted, and the `set_permissions` below only ever
        // touches a directory this process created.
        match profile_dir_builder().create(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    // Every candidate collided. Create the base name without adopting a path
    // this process did not make: `create` (not `create_dir_all`) fails when
    // it already exists, and the error names the profile directory.
    profile_dir_builder().create(&base).map_err(|error| {
        std::io::Error::other(format!(
            "could not create a Chromium profile directory at {}: {error}",
            base.display()
        ))
    })?;
    Ok(base)
}

pub(super) fn resolve_no_sandbox(opt: Option<bool>) -> bool {
    opt.unwrap_or_else(|| {
        env::var("FLASHBROWSE_NO_SANDBOX")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    })
}

/// Remove leftover profile dirs from crashed/killed runs.
///
/// Best-effort: only dirs that look like ours (`flashbrowse-<pid>-<hash>`),
/// whose pid is gone, that are older than `STALE_PROFILE_SECS`, and that no
/// session file still names.
///
/// The pid in the directory name is the process that launched the browser,
/// not the browser. A persistent session outlives that launcher, so the pid
/// proves nothing about a profile a live session is using; the session file
/// is what does. Liveness is asked of the platform rather than of
/// `/proc/<pid>`, which only exists on Linux: on macOS and Windows the old
/// probe never found a live process and the sweep removed the profile of a
/// running browser after an hour.
pub(super) fn cleanup_stale_profiles() {
    let tmp = env::temp_dir();
    let Ok(rd) = std::fs::read_dir(&tmp) else {
        return;
    };
    let now = SystemTime::now();
    let owned = session_owned_profiles();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if stale_profile_removable(name, &entry.path(), modified, now, &owned) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// True when one directory entry is a profile the sweep may remove.
///
/// Every condition is a guard of its own: the name proves the directory is
/// ours, the pid proves nothing is running from it, the session files prove
/// no live session still names it, and the age keeps a launch that is
/// starting right now out of reach.
fn stale_profile_removable(
    name: &str,
    path: &std::path::Path,
    modified: SystemTime,
    now: SystemTime,
    owned: &[PathBuf],
) -> bool {
    const STALE_PROFILE_SECS: u64 = 3600;
    if !name.starts_with("flashbrowse-") {
        return false;
    }
    // flashbrowse-<pid>-<hash>
    let mut parts = name.split('-');
    let _ = parts.next();
    let Some(pid) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    // Only remove if the owning process is gone.
    if process_is_alive(pid) {
        return false;
    }
    // A profile a session file still names belongs to a session that may
    // well be running, whatever the recorded pid says.
    if owned.iter().any(|dir| same_directory(dir, path)) {
        return false;
    }
    if !looks_like_profile(path) {
        return false;
    }
    match now.duration_since(modified) {
        Ok(age) => age.as_secs() > STALE_PROFILE_SECS,
        Err(_) => false,
    }
}

/// True when a process with this pid is still running.
///
/// Unix answers with signal 0, which the kernel resolves without touching
/// the process. Windows has no query without a handle to it, so the process
/// list is read; anything unreadable counts as running, because a stale
/// directory costs disk while deleting the profile of a live browser costs
/// the session.
fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return true;
        };
        let Some(pid) = rustix::process::Pid::from_raw(raw) else {
            return false;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) => true,
            // No such process, which is the one answer that is proof.
            Err(rustix::io::Errno::SRCH) => false,
            // EPERM means it exists and belongs to someone else; anything
            // else is unknown, and unknown is not dead.
            Err(_) => true,
        }
    }
    #[cfg(windows)]
    {
        windows_process_is_alive(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        // A platform with neither answer: nothing here can prove the process
        // is gone, so nothing is deleted.
        let _ = pid;
        true
    }
}

/// True when the Windows process list reports this pid.
#[cfg(windows)]
fn windows_process_is_alive(pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
    else {
        return true;
    };
    if !output.status.success() {
        return true;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .any(|line| tasklist_line_reports_pid(line, pid))
}

/// True when one `tasklist /FO CSV` line reports this pid.
///
/// The columns are `"image","pid","session","index","memory"`, so the pid is
/// the second quoted field.
#[cfg(any(windows, test))]
fn tasklist_line_reports_pid(line: &str, pid: u32) -> bool {
    line.split(',')
        .nth(1)
        .map(|field| field.trim().trim_matches('"'))
        .and_then(|field| field.parse::<u32>().ok())
        == Some(pid)
}

/// The profile directories the session files still name.
///
/// A session file is the record that a browser is expected to be alive even
/// though the pid in the profile directory name is gone, which is the normal
/// shape of a persistent session.
fn session_owned_profiles() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(sessions_dir()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(dir) = record
            .get("user_data_dir")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        if dir.is_empty() {
            continue;
        }
        out.push(PathBuf::from(dir));
    }
    out
}

/// The directory of the session descriptors.
///
/// It mirrors `flashbrowse_core::paths::sessions_dir`, which this crate
/// cannot call: the core crate depends on this one.
fn sessions_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = env::var("LOCALAPPDATA") {
            if !local.is_empty() {
                return PathBuf::from(local).join("flashbrowse").join("sessions");
            }
        }
    }
    if let Ok(xdg) = env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("flashbrowse").join("sessions");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home)
        .join(".cache")
        .join("flashbrowse")
        .join("sessions")
}

/// True when two paths name the same directory.
///
/// The recorded path and the directory entry can be spelled differently
/// (a symlinked temp dir, a trailing separator), so the comparison resolves
/// both when it can.
fn same_directory(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// True when a directory carries the files a Chromium profile has.
///
/// The name already proves the directory is ours. This is the second guard:
/// a directory that never became a profile is not something this sweep
/// should delete.
fn looks_like_profile(path: &std::path::Path) -> bool {
    path.join("Local State").exists() || path.join("Default").is_dir()
}

#[cfg(test)]
mod stale_profile_tests {
    use super::{stale_profile_removable, tasklist_line_reports_pid};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    /// A directory of this test's own, removed when the test ends.
    ///
    /// The crate has no temp-dir dependency, so the test names its own
    /// directory by process and a counter, which is unique inside the test
    /// binary and cannot collide with another run.
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "flashbrowse-profile-test-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create the test root");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A pid that cannot be running: a child that has been reaped.
    #[cfg(unix)]
    fn a_dead_pid() -> u32 {
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawn a short lived child");
        let pid = child.id();
        child.wait().expect("reap the child");
        pid
    }

    /// A directory that looks like a Chromium profile. Every test that builds
    /// one is Unix only, because the stale sweep proves a pid is dead through
    /// a reaped child.
    #[cfg(unix)]
    fn a_profile(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(&path).expect("create the profile dir");
        std::fs::write(path.join("Local State"), b"{}").expect("write Local State");
        path
    }

    fn an_hour_ago() -> SystemTime {
        SystemTime::now() - Duration::from_secs(7200)
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_whose_process_is_gone_and_that_no_session_names_is_removed() {
        let root = TempRoot::new();
        let path = a_profile(root.path(), &format!("flashbrowse-{}-abc", a_dead_pid()));
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(
            stale_profile_removable(name, &path, an_hour_ago(), SystemTime::now(), &[]),
            "an old profile of a dead process with no session is stale"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_a_session_file_still_names_is_kept() {
        let root = TempRoot::new();
        let path = a_profile(root.path(), &format!("flashbrowse-{}-abc", a_dead_pid()));
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        let owned = vec![path.clone()];
        assert!(
            !stale_profile_removable(name, &path, an_hour_ago(), SystemTime::now(), &owned),
            "a persistent session keeps its browser alive past the pid in the name, so its profile must survive the sweep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_that_is_not_old_enough_is_kept() {
        let root = TempRoot::new();
        let path = a_profile(root.path(), &format!("flashbrowse-{}-abc", a_dead_pid()));
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(
            !stale_profile_removable(name, &path, SystemTime::now(), SystemTime::now(), &[]),
            "a launch that just created its profile must not be swept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_of_a_live_process_is_kept() {
        let root = TempRoot::new();
        let path = a_profile(
            root.path(),
            &format!("flashbrowse-{}-abc", std::process::id()),
        );
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(
            !stale_profile_removable(name, &path, an_hour_ago(), SystemTime::now(), &[]),
            "the pid is alive on every platform, not only where /proc exists"
        );
    }

    #[test]
    fn a_directory_that_is_not_a_profile_is_kept() {
        let root = TempRoot::new();
        let path = root.path().join("flashbrowse-4242-abc");
        std::fs::create_dir_all(&path).expect("create the dir");
        assert!(
            !stale_profile_removable(
                "flashbrowse-4242-abc",
                &path,
                an_hour_ago(),
                SystemTime::now(),
                &[]
            ),
            "a directory that never became a profile is not swept"
        );
    }

    #[test]
    fn a_directory_that_is_not_ours_is_kept() {
        let root = TempRoot::new();
        let path = root.path().join("not-ours-4242");
        std::fs::create_dir_all(&path).expect("create the dir");
        std::fs::write(path.join("Local State"), b"{}").expect("write Local State");
        assert!(
            !stale_profile_removable(
                "not-ours-4242",
                &path,
                an_hour_ago(),
                SystemTime::now(),
                &[]
            ),
            "only the directories this launcher names are swept"
        );
    }

    #[test]
    fn the_windows_process_list_answer_names_the_pid_column() {
        let line = r#""chrome.exe","4242","Console","1","123,456 K""#;
        assert!(tasklist_line_reports_pid(line, 4242));
        assert!(!tasklist_line_reports_pid(line, 4243));
        assert!(!tasklist_line_reports_pid(
            "INFO: No tasks are running",
            4242
        ));
    }
}
