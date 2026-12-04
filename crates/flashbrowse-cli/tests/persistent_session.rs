//! Regression test for GitHub issue #1:
//! `open --session-id <id>` must keep Chromium alive after the CLI exits

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct SessionGuard {
    bin: &'static str,
    id: String,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = Command::new(self.bin)
            .args(["close", "--session-id", &self.id])
            .output();
    }
}

struct ProfileGuard(PathBuf);

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        remove_dir_all_retrying(&self.0);
    }
}

/// The output of one CLI invocation.
struct CliOutput {
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// The CLI did not exit within its deadline and was killed.
    timed_out: bool,
    /// The CLI exited but its output pipes stayed open, so something it
    /// started still holds the write end.
    pipes_open: bool,
}

impl CliOutput {
    fn success(&self) -> bool {
        self.status == Some(0)
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }

    /// Panic with everything the child wrote, so a failure says where it
    /// stopped instead of only that it stopped.
    fn expect_success(&self, what: &str) {
        assert!(
            !self.timed_out,
            "{what} did not finish within the timeout; stdout={}, stderr={}",
            self.stdout(),
            self.stderr()
        );
        assert!(
            !self.pipes_open,
            "{what} exited but its output pipe stayed open, so something it started still holds the write end; stdout={}, stderr={}",
            self.stdout(),
            self.stderr()
        );
        assert!(
            self.success(),
            "{what} failed: stdout={}, stderr={}",
            self.stdout(),
            self.stderr()
        );
    }
}

/// Collect what a pipe delivered, and whether it ever closed.
///
/// The chunks are collected as they arrive, so the output survives a pipe
/// that never reaches EOF. That case is reported instead of being hidden
/// behind an empty buffer: a CLI that exits while something it started
/// still holds the write end leaves the pipe open forever.
fn drain_pipe(rx: mpsc::Receiver<Vec<u8>>, grace: Duration) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let deadline = Instant::now() + grace;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => return (out, false),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    return (out, true);
                }
            }
        }
    }
}

/// Run the CLI and collect its output, with a hard limit.
///
/// `Command::output()` waits for the child to exit and for its pipes to
/// close, so a CLI that never finishes blocks the test binary until the CI
/// job timeout kills it, with nothing in the log to show where it stopped.
/// The limit turns that into a failure that names the child and prints what
/// it managed to write.
fn run_cli(bin: &str, args: &[&str], limit: Duration) -> CliOutput {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("run {bin} {args:?}: {error}"));
    let mut out_pipe = child.stdout.take().expect("stdout pipe");
    let mut err_pipe = child.stderr.take().expect("stderr pipe");
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match out_pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match err_pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if err_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let deadline = Instant::now() + limit;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };
    // The pipes are read on their own threads, so a child that was killed
    // cannot leave this test waiting on an inherited pipe handle.
    let (stdout, stdout_open) = drain_pipe(out_rx, Duration::from_secs(5));
    let (stderr, stderr_open) = drain_pipe(err_rx, Duration::from_secs(5));
    CliOutput {
        status,
        stdout,
        stderr,
        timed_out,
        pipes_open: stdout_open || stderr_open,
    }
}

/// How long a single CLI invocation may take.
///
/// Generous enough for a loaded runner, short enough that a hang fails the
/// test instead of the whole job.
const CLI_TIMEOUT: Duration = Duration::from_secs(120);
fn firefox_available(test_name: &str) -> bool {
    match flashbrowse_bidi::find_firefox(None) {
        Ok(_) => true,
        Err(error) if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") => {
            panic!("{test_name} requires Firefox, but discovery failed: {error:?}");
        }
        Err(error) => {
            eprintln!("skipping {test_name}: Firefox not found ({error:?})");
            false
        }
    }
}

/// Firefox launches spawn a full browser process plus the WebDriver BiDi
/// handshake; the suite runs one launch per test, so launches must not race
/// each other on a loaded CI runner.
static FIREFOX_SESSION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_firefox_session() -> std::sync::MutexGuard<'static, ()> {
    FIREFOX_SESSION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn persistent_session_survives_cli_exit_and_accepts_act() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let session_id = format!("test-persist-{}", std::process::id());
    let _guard = SessionGuard {
        bin,
        id: session_id.clone(),
    };

    let url = "data:text/html,<button onclick=\"document.body.append('clicked')\">Go</button>";
    let open = Command::new(bin)
        .args(["open", url, "--session-id", &session_id])
        .output()
        .expect("run flashbrowse open");
    assert!(
        open.status.success(),
        "open failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&open.stdout),
        String::from_utf8_lossy(&open.stderr)
    );
    let open_out = String::from_utf8_lossy(&open.stdout);
    assert!(open_out.contains("[1] Button: \"Go\""), "{open_out}");

    // The `open` CLI process has now exited; `act` must still reach Chromium.
    let act = Command::new(bin)
        .args(["act", "1", "--session-id", &session_id, "--action", "click"])
        .output()
        .expect("run flashbrowse act");
    assert!(
        act.status.success(),
        "act failed after open exited: stdout={}, stderr={}",
        String::from_utf8_lossy(&act.stdout),
        String::from_utf8_lossy(&act.stderr)
    );
    let act_out = String::from_utf8_lossy(&act.stdout);
    assert!(act_out.contains("clicked"), "{act_out}");

    let close = Command::new(bin)
        .args(["close", "--session-id", &session_id])
        .output()
        .expect("run flashbrowse close");
    assert!(
        close.status.success(),
        "close failed: stderr={}",
        String::from_utf8_lossy(&close.stderr)
    );
}

#[test]
fn firefox_persistent_session_recovers_after_invalid_action_id() {
    if !firefox_available("firefox_persistent_session_recovers_after_invalid_action_id") {
        return;
    }

    let _ff_session_guard = lock_firefox_session();
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let session_id = format!("test-firefox-persist-{}", std::process::id());
    let _guard = SessionGuard {
        bin,
        id: session_id.clone(),
    };
    let url = "data:text/html,<button onclick=\"document.body.append('clicked')\">Go</button>";

    let open = run_cli(
        bin,
        &[
            "--engine",
            "firefox",
            "open",
            url,
            "--session-id",
            &session_id,
        ],
        CLI_TIMEOUT,
    );
    open.expect_success("flashbrowse Firefox open");
    let open_out = open.stdout();
    assert!(
        open_out.contains("Button: \"Go\""),
        "the open must print the action tree; stdout={open_out:?}, stderr={:?}, pipes_open={}",
        open.stderr(),
        open.pipes_open
    );

    // The invalid id still attaches to Firefox. Its BiDi session must end on
    // the error path so the following CLI invocation can create a new one.
    let invalid = run_cli(
        bin,
        &[
            "--engine",
            "firefox",
            "act",
            "4294967295",
            "--session-id",
            &session_id,
            "--action",
            "click",
        ],
        CLI_TIMEOUT,
    );
    assert!(
        !invalid.timed_out,
        "flashbrowse Firefox act with invalid action id did not finish within the timeout; stdout={}, stderr={}",
        invalid.stdout(),
        invalid.stderr()
    );
    assert!(
        !invalid.pipes_open,
        "flashbrowse Firefox act with invalid action id exited but its output pipe stayed open, so something it started still holds the write end; stdout={}, stderr={}",
        invalid.stdout(),
        invalid.stderr()
    );
    assert!(
        !invalid.success(),
        "invalid action id should fail: stdout={}, stderr={}",
        invalid.stdout(),
        invalid.stderr()
    );

    let act = run_cli(
        bin,
        &[
            "--engine",
            "firefox",
            "act",
            "1",
            "--session-id",
            &session_id,
            "--action",
            "click",
        ],
        CLI_TIMEOUT,
    );
    act.expect_success("flashbrowse Firefox act after invalid action id");
    assert!(act.stdout().contains("clicked"), "{}", act.stdout());
}

/// `--engine` on `act` must not be silently ignored: the session record is
/// authoritative, so an explicit mismatch is a user error.
#[test]
fn act_rejects_an_engine_that_disagrees_with_the_session_record() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let cache = std::env::temp_dir().join(format!("flashbrowse-act-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let sessions = cache.join("flashbrowse").join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions dir");
    let session_id = "engine-mismatch";
    // No live browser matches this record, so the guard has to fire before any
    // attach is attempted.
    std::fs::write(
        sessions.join(format!("{session_id}.json")),
        r#"{"engine":"firefox","browser_ws_url":"ws://127.0.0.1:1/session","target_id":"ctx","pid":0,"user_data_dir":"","owned_profile":false,"created_at":0}"#,
    )
    .expect("write session record");

    let mismatch = Command::new(bin)
        .env("XDG_CACHE_HOME", &cache)
        .env("LOCALAPPDATA", &cache)
        .args([
            "--engine",
            "chrome",
            "act",
            "1",
            "--session-id",
            session_id,
            "--action",
            "click",
        ])
        .output()
        .expect("run flashbrowse act with a mismatched engine");
    let stderr = String::from_utf8_lossy(&mismatch.stderr);
    assert!(
        !mismatch.status.success(),
        "a mismatched --engine must fail: stdout={}, stderr={stderr}",
        String::from_utf8_lossy(&mismatch.stdout)
    );
    assert!(
        stderr.contains("does not match session") && stderr.contains("firefox"),
        "expected an engine mismatch error, got: {stderr}"
    );

    // Without an explicit --engine the record stays authoritative, so the run
    // gets past the guard and fails later on the dead endpoint instead.
    let unspecified = Command::new(bin)
        .env("XDG_CACHE_HOME", &cache)
        .env("LOCALAPPDATA", &cache)
        .args(["act", "1", "--session-id", session_id, "--action", "click"])
        .output()
        .expect("run flashbrowse act without --engine");
    let unspecified_err = String::from_utf8_lossy(&unspecified.stderr);
    assert!(
        !unspecified_err.contains("does not match session"),
        "an unspecified --engine must not trip the guard: {unspecified_err}"
    );

    let _ = std::fs::remove_dir_all(&cache);
}

/// When `close` refuses to kill a live pid, the owned profile must survive:
/// deleting a running browser's profile is worse than leaking a temp directory.
///
/// Unix only: `pid_belongs_to_browser` cannot inspect a process on Windows and
/// returns `true` there, so `close` would try to kill the stand-in process.
#[cfg(unix)]
#[test]
fn close_keeps_the_profile_when_it_refuses_to_kill_a_live_pid() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let cache = std::env::temp_dir().join(format!("flashbrowse-close-keep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let sessions = cache.join("flashbrowse").join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions dir");

    let profile =
        std::env::temp_dir().join(format!("flashbrowse-close-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::create_dir_all(&profile).expect("create owned profile");
    std::fs::write(profile.join("marker.txt"), b"still in use").expect("write marker");

    // A live pid that is definitely not a browser, so `close` has to refuse to
    // kill it and must then leave the profile alone. This test's own pid would
    // risk `kill_pid` SIGKILLing the whole test process group if the harness
    // path ever contained "chrome" or "chromium".
    let mut stand_in = Command::new("sleep")
        .arg("30")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn a stand-in process");
    let live_pid = stand_in.id();

    let session_id = "close-keep-profile";
    let record = format!(
        r#"{{"schema":2,"engine":"chrome","browser_ws_url":"ws://127.0.0.1:1","target_id":"t","pid":{},"user_data_dir":"{}","owned_profile":true,"created_at":0}}"#,
        live_pid,
        profile.display()
    );
    std::fs::write(sessions.join(format!("{session_id}.json")), record).expect("write record");

    let out = Command::new(bin)
        .env("XDG_CACHE_HOME", &cache)
        .args(["close", "--session-id", session_id])
        .output()
        .expect("run flashbrowse close");
    assert!(
        out.status.success(),
        "close failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("refusing to kill"), "unexpected: {stdout}");
    assert!(
        stdout.contains("kept profile"),
        "close must report the kept profile: {stdout}"
    );
    assert!(
        !sessions.join(format!("{session_id}.json")).exists(),
        "the session record should still be removed"
    );
    assert!(
        profile.join("marker.txt").exists(),
        "the owned profile must survive a refused kill"
    );

    let _ = stand_in.kill();
    let _ = stand_in.wait();
    let _ = std::fs::remove_dir_all(&cache);
    let _ = std::fs::remove_dir_all(&profile);
}

/// `doctor` probes both browsers, so an explicit path for the engine it is not
/// otherwise using must not be rejected by the cross-engine path guard. Both
/// paths are nonexistent and both discovery functions fail fast on a missing
/// explicit path, so neither browser check launches anything.
#[test]
fn doctor_accepts_an_explicit_path_for_both_engines() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let out = Command::new(bin)
        .args([
            "doctor",
            "--json",
            "--chrome-path",
            "/nonexistent/flashbrowse-test-chrome",
            "--firefox-path",
            "/nonexistent/flashbrowse-test-firefox",
        ])
        .output()
        .expect("run flashbrowse doctor");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("requires --engine"),
        "doctor must accept a path for both engines, got: {stderr}"
    );
}

#[test]
fn firefox_open_keeps_caller_profile_preferences_unchanged() {
    if !firefox_available("firefox_open_keeps_caller_profile_preferences_unchanged") {
        return;
    }

    let _ff_session_guard = lock_firefox_session();
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let session_id = format!("test-firefox-profile-{}", std::process::id());
    let profile = std::env::temp_dir().join(&session_id);
    std::fs::create_dir_all(&profile).expect("create caller Firefox profile");
    let _profile_guard = ProfileGuard(profile.clone());
    let user_js = profile.join("user.js");
    let original = b"user_pref(\"browser.startup.homepage\", \"https://custom.example/\");\n";
    std::fs::write(&user_js, original).expect("write caller profile preferences");
    let _guard = SessionGuard {
        bin,
        id: session_id.clone(),
    };

    let profile_arg = profile.to_string_lossy().to_string();
    let open = run_cli(
        bin,
        &[
            "--engine",
            "firefox",
            "open",
            "data:text/html,<h1>Caller profile</h1>",
            "--session-id",
            &session_id,
            "--user-data-dir",
            &profile_arg,
        ],
        CLI_TIMEOUT,
    );
    open.expect_success("flashbrowse Firefox open with caller profile");
    assert_eq!(
        std::fs::read(&user_js).expect("read caller profile preferences after open"),
        original
    );

    let close = run_cli(bin, &["close", "--session-id", &session_id], CLI_TIMEOUT);
    close.expect_success("flashbrowse close for Firefox profile");
    assert_eq!(
        std::fs::read(&user_js).expect("caller profile should remain after close"),
        original
    );
}

#[test]
fn closing_persistent_session_preserves_caller_profile_in_temp() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let id = format!("test-profile-{}", std::process::id());
    let root =
        std::env::temp_dir().join(format!("flashbrowse-profile-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let marker = root.join("caller-data");
    std::fs::write(&marker, b"preserve").unwrap();
    let _guard = SessionGuard {
        bin,
        id: id.clone(),
    };
    let open = Command::new(bin)
        .args([
            "open",
            "data:text/html,<h1>Profile</h1>",
            "--session-id",
            &id,
            "--user-data-dir",
        ])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        open.status.success(),
        "{}",
        String::from_utf8_lossy(&open.stderr)
    );
    let close = Command::new(bin)
        .args(["close", "--session-id", &id])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );
    assert_eq!(std::fs::read(&marker).unwrap(), b"preserve");
    remove_dir_all_retrying(&root);
}

/// `open` always launches a fresh browser, so a second call under an id whose
/// browser is still alive would overwrite the session record and orphan the
/// first browser, leaving `close` unable to stop it. The guard must refuse and
/// must leave the live record alone. The stand-in is a script named `firefox`
/// running `sleep`, so `/proc/<pid>/cmdline` matches a managed browser without
/// launching one.
#[cfg(target_os = "linux")]
#[test]
fn open_refuses_to_orphan_a_live_session_with_the_same_id() {
    use std::os::unix::fs::PermissionsExt;

    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let cache = std::env::temp_dir().join(format!("flashbrowse-orphan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let sessions = cache.join("flashbrowse").join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions dir");

    // The directory is unique per process and per run: a second concurrent
    // run of this binary must never write the same script while this one
    // executes it.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let stand_in_dir = std::env::temp_dir().join(format!(
        "flashbrowse-orphan-bin-{}-{unique}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&stand_in_dir);
    std::fs::create_dir_all(&stand_in_dir).expect("create stand-in dir");
    let stand_in_path = stand_in_dir.join("firefox");
    std::fs::write(&stand_in_path, "#!/bin/sh\nsleep 30\n").expect("write stand-in script");
    std::fs::set_permissions(&stand_in_path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
    // Executing a file another process still has open for writing fails with
    // ETXTBSY, which is a race rather than a defect: retry briefly.
    let mut stand_in = loop {
        match Command::new(&stand_in_path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => break child,
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(error) => panic!("spawn a stand-in process: {error}"),
        }
    };
    let live_pid = stand_in.id();

    let session_id = "orphan-guard";
    let record = format!(
        r#"{{"schema":2,"engine":"firefox","browser_ws_url":"ws://127.0.0.1:1","target_id":"t","pid":{},"user_data_dir":"/tmp/flashbrowse-orphan-unused","owned_profile":false,"created_at":0}}"#,
        live_pid
    );
    std::fs::write(sessions.join(format!("{session_id}.json")), record).expect("write record");

    let out = Command::new(bin)
        .env("XDG_CACHE_HOME", &cache)
        .env("LOCALAPPDATA", &cache)
        .args([
            "--engine",
            "firefox",
            "open",
            "data:text/html,<p>hi</p>",
            "--session-id",
            session_id,
        ])
        .output()
        .expect("run flashbrowse open");

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "open must refuse an id whose browser is still alive: {combined}"
    );
    assert!(
        combined.contains("already has a live browser"),
        "unexpected output: {combined}"
    );
    assert!(
        sessions.join(format!("{session_id}.json")).exists(),
        "the live session record must be left alone"
    );

    let _ = stand_in.kill();
    let _ = stand_in.wait();
    let _ = std::fs::remove_dir_all(&cache);
    let _ = std::fs::remove_dir_all(&stand_in_dir);
}

/// A record whose browser is already gone is stale. `open` must drop it and
/// carry on, rather than refusing forever on a dead pid. The launch itself is
/// made to fail with a nonexistent browser path, so this stays hermetic.
#[cfg(target_os = "linux")]
#[test]
fn open_discards_a_stale_session_record() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let cache = std::env::temp_dir().join(format!("flashbrowse-stale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let sessions = cache.join("flashbrowse").join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions dir");

    // Spawn and reap a process so its pid is reliably dead.
    let mut dead = Command::new("sleep")
        .arg("30")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn a process to reap");
    let dead_pid = dead.id();
    let _ = dead.kill();
    let _ = dead.wait();

    let session_id = "stale-record";
    let record = format!(
        r#"{{"schema":2,"engine":"firefox","browser_ws_url":"ws://127.0.0.1:1","target_id":"t","pid":{},"user_data_dir":"/tmp/flashbrowse-stale-unused","owned_profile":false,"created_at":0}}"#,
        dead_pid
    );
    std::fs::write(sessions.join(format!("{session_id}.json")), record).expect("write record");

    let out = Command::new(bin)
        .env("XDG_CACHE_HOME", &cache)
        .env("LOCALAPPDATA", &cache)
        .args([
            "--engine",
            "chrome",
            "open",
            "data:text/html,<p>hi</p>",
            "--session-id",
            session_id,
            "--chrome-path",
            "/nonexistent/flashbrowse-test-chrome",
        ])
        .output()
        .expect("run flashbrowse open");

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !combined.contains("already has a live browser"),
        "a reaped pid must not be treated as live: {combined}"
    );
    assert!(
        !sessions.join(format!("{session_id}.json")).exists(),
        "the stale record must be discarded before launching"
    );

    let _ = std::fs::remove_dir_all(&cache);
}

/// `close` returns as soon as the browser tree is signalled, but Chromium
/// children can still be releasing profile files for a moment afterwards.
/// Windows reports a sharing violation (code 32) while that happens, so retry
/// briefly. Cleanup of the test's temp dir must never fail the assertion.
fn remove_dir_all_retrying(path: &Path) {
    let started = std::time::Instant::now();
    loop {
        match std::fs::remove_dir_all(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if started.elapsed() < std::time::Duration::from_secs(5) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return,
        }
    }
}
