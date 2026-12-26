//! `flashbrowse doctor` - environment diagnostics.
//!
//! Answers the questions an operator asks before a run: is Chrome there,
//! is the cache writable, is there disk/memory headroom, are there stale
//! sessions or orphaned browsers.

use std::path::{Path, PathBuf};

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};
use serde_json::json;

use super::session_file::{flashbrowse_cache_dir, sessions_dir};

/// One diagnostic line.
#[derive(Clone)]
struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
    /// `ok` (good), `warn` (usable but noteworthy), `fail` (blocking).
    level: &'static str,
}

/// Chrome's own wording when its sandbox cannot start.
///
/// These are the messages Chromium prints when the sandbox cannot be set up.
/// The doctor reads them instead of guessing why a browser did not start.
const SANDBOX_ERRORS: &[&str] = &[
    "No usable sandbox!",
    "Running as root without --no-sandbox is not supported",
    "SUID sandbox helper binary was found, but is not configured correctly",
];

/// The sandbox failure in Chrome's own words, if that is what stopped it.
fn sandbox_error(text: &str) -> Option<&'static str> {
    SANDBOX_ERRORS
        .iter()
        .copied()
        .find(|marker| text.contains(marker))
}

/// Run the browser once, briefly, and return what it printed on stderr.
///
/// The launch path does not keep Chrome's own output, so the doctor asks
/// the browser directly when a session failed: the reason is in the words
/// the browser used.
async fn browser_stderr(path: &Path, no_sandbox: bool) -> Option<(String, bool)> {
    let profile = std::env::temp_dir().join(format!(
        "flashbrowse-doctor-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&profile);
    let mut command = tokio::process::Command::new(path);
    command
        .arg("--headless=new")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--dump-dom")
        .arg("about:blank");
    if no_sandbox {
        command.arg("--no-sandbox");
    }
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let output =
        match tokio::time::timeout(std::time::Duration::from_secs(20), command.output()).await {
            Ok(Ok(output)) => output,
            _ => {
                let _ = std::fs::remove_dir_all(&profile);
                return None;
            }
        };
    let _ = std::fs::remove_dir_all(&profile);
    let failed = !output.status.success();
    Some((String::from_utf8_lossy(&output.stderr).to_string(), failed))
}

/// The one-line reason a browser session could not start.
///
/// The sandbox gets its own remedy, because "install the shared libraries"
/// never helps a browser that could not start its sandbox.
fn failure_detail(path: &Path, error: &str, probe: Option<&(String, bool)>) -> String {
    let generic = || {
        format!(
            "{} could not start a browser session: {error}. On Linux, install the browser's shared libraries (see the README).",
            path.display()
        )
    };
    let Some((text, failed)) = probe else {
        return generic();
    };
    // The sandbox message is the cause, so it is named whatever the probe's
    // exit status was.
    if let Some(marker) = sandbox_error(text) {
        return format!(
            "{} could not start a browser session: the browser sandbox could not start ({marker}). The sandbox keeps the browser's renderer processes apart from the rest of the system; run with --no-sandbox, or set FLASHBROWSE_NO_SANDBOX=1, to turn it off.",
            path.display()
        );
    }
    // The probe output only counts when the probe itself failed. A browser
    // that started fine prints warnings on stderr, and those are not the
    // reason the session failed.
    if !failed {
        return generic();
    }
    let said = first_line(text);
    if said == "no output" {
        return generic();
    }
    format!(
        "{} could not start a browser session: {error}. Chrome said: {said}. On Linux, install the browser's shared libraries (see the README).",
        path.display()
    )
}

/// Verify Chromium can open a real flashbrowse CDP session.
async fn chromium_check(
    chrome_override: Option<&PathBuf>,
    required: bool,
    variant: Option<flashbrowse_cdp::ChromeVariant>,
    no_sandbox: Option<bool>,
) -> Check {
    let fail_level = if required { "fail" } else { "warn" };
    let path = match flashbrowse_cdp::find_chrome_for(chrome_override, variant) {
        Ok(path) => path,
        Err(error) => {
            return Check {
                name: "chromium",
                ok: !required,
                level: fail_level,
                detail: format!("not found: {error}. Run 'flashbrowse setup'."),
            };
        }
    };

    let session = match EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            chrome_path: Some(path.clone()),
            no_sandbox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    {
        Ok(session) => session,
        Err(error) => {
            // The browser's own output names the cause; the sandbox gets its
            // own remedy, because "install the shared libraries" never
            // helps a browser that could not start its sandbox.
            let probe = browser_stderr(
                &path,
                flashbrowse_cdp::launcher::resolve_no_sandbox(no_sandbox),
            )
            .await;
            return Check {
                name: "chromium",
                ok: !required,
                level: fail_level,
                detail: failure_detail(&path, &error.to_string(), probe.as_ref()),
            };
        }
    };
    session.shutdown().await;

    match std::process::Command::new(&path).arg("--version").output() {
        Ok(out) if out.status.success() => {
            let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Check {
                name: "chromium",
                ok: true,
                level: "ok",
                detail: format!(
                    "{} ({version}; {}; session launch passed)",
                    path.display(),
                    build_kind(&path)
                ),
            }
        }
        Ok(out) => Check {
            name: "chromium",
            ok: !required,
            level: fail_level,
            detail: format!(
                "{} session launch passed but --version failed (exit {:?}): {}",
                path.display(),
                out.status.code(),
                first_line(&String::from_utf8_lossy(&out.stderr))
            ),
        },
        Err(error) => Check {
            name: "chromium",
            ok: !required,
            level: fail_level,
            detail: format!("{} could not run --version: {error}", path.display()),
        },
    }
}

/// Which build a binary is: the headless shell, the full Chrome, or unknown.
///
/// The two behave differently for a cross-site frame, so the operator needs
/// to know which one is in use.
fn build_kind(path: &std::path::Path) -> &'static str {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains("chrome-headless-shell") {
        "chrome-headless-shell"
    } else if name.contains("chrome") || name.contains("chromium") {
        "full Chrome"
    } else {
        "unknown build"
    }
}

/// Serve one page on a loopback port and return the port.
///
/// The pages are served on two different host names (`127.0.0.1` and
/// `localhost`), which are different sites, so a frame between them is
/// cross-site.
fn spawn_page(body: String) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener};
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(_) => return 0,
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(_) => return 0,
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let body = body.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// Check whether the browser can put a cross-site frame in its own process.
///
/// The answer is measured, not assumed: a parent page on `localhost` embeds
/// a frame from `127.0.0.1`, and the browser is asked for its target list.
/// A frame that got its own target was separated into another process.
async fn cross_site_frame_check(chrome_path: &std::path::Path, no_sandbox: Option<bool>) -> Check {
    use flashbrowse_cdp::protocol::target;

    let child_port =
        spawn_page("<!doctype html><html><body><p>Child frame</p></body></html>".to_string());
    if child_port == 0 {
        return Check {
            name: "cross-site-frames",
            ok: false,
            level: "warn",
            detail: "could not start a local test server, so the check could not run".to_string(),
        };
    }
    let parent = format!(
        "<!doctype html><html><body><iframe style=\"width:200px;height:80px\" \
src=\"http://127.0.0.1:{child_port}/child\"></iframe></body></html>"
    );
    let parent_port = spawn_page(parent);
    if parent_port == 0 {
        return Check {
            name: "cross-site-frames",
            ok: false,
            level: "warn",
            detail: "could not start a local test server, so the check could not run".to_string(),
        };
    }

    let mut session = match EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            chrome_path: Some(chrome_path.to_path_buf()),
            no_sandbox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    {
        Ok(session) => session,
        Err(error) => {
            return Check {
                name: "cross-site-frames",
                ok: false,
                level: "warn",
                detail: format!("the browser session could not start: {error}"),
            };
        }
    };
    let url = format!("http://localhost:{parent_port}/");
    let tree = match session.open(&url).await {
        Ok(tree) => tree,
        Err(error) => {
            session.shutdown().await;
            return Check {
                name: "cross-site-frames",
                ok: false,
                level: "warn",
                detail: format!("the test page could not be opened: {error}"),
            };
        }
    };

    let Some(client) = session.client() else {
        session.shutdown().await;
        return Check {
            name: "cross-site-frames",
            ok: false,
            level: "warn",
            detail: "this engine exposes no browser target list, so the check could not run"
                .to_string(),
        };
    };
    let deadline = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(5))
        .unwrap_or(std::time::Instant::now());
    let mut separated = false;
    while std::time::Instant::now() < deadline {
        if let Ok(targets) = target::get_targets(&client).await {
            if targets
                .target_infos
                .iter()
                .any(|info| info.kind == "iframe" && info.url.contains("/child"))
            {
                separated = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    session.shutdown().await;

    // Being separated is not the same as being readable: the content of the
    // frame has to be in the tree. The check measures that instead of
    // assuming it.
    let in_tree = tree.contains("Child frame");
    if separated && in_tree {
        Check {
            name: "cross-site-frames",
            ok: true,
            level: "ok",
            detail: "a cross-site frame is separated into its own process and its content is in the tree; a cross-site frame nested inside another cross-site frame is counted but not read yet"
                .to_string(),
        }
    } else if separated {
        Check {
            name: "cross-site-frames",
            ok: false,
            level: "warn",
            detail: "the browser separates a cross-site frame into its own process, but the content of the frame is not in the tree"
                .to_string(),
        }
    } else {
        Check {
            name: "cross-site-frames",
            ok: false,
            level: "warn",
            detail: format!(
                "{} keeps a cross-site frame in the parent process, so its content cannot be \
addressed. Install the full build with 'flashbrowse setup --chrome full' and run with \
FLASHBROWSE_CHROME_VARIANT=full.",
                build_kind(chrome_path)
            ),
        }
    }
}

/// Verify Firefox can open a real flashbrowse WebDriver BiDi session.
async fn firefox_check(firefox_override: Option<&PathBuf>, required: bool) -> Check {
    let fail_level = if required { "fail" } else { "warn" };
    let path = match flashbrowse_bidi::find_firefox(firefox_override) {
        Ok(path) => path,
        Err(error) => {
            return Check {
                name: "firefox",
                ok: !required,
                level: fail_level,
                detail: format!("not found ({error}) - optional unless using --engine firefox"),
            };
        }
    };

    // Probe `--version` BEFORE launching: it is cheap, needs no session, and a
    // wrapper script that cannot answer it is broken whatever a launch would
    // say. Reporting "unknown version" as healthy hides exactly that, and the
    // probe is time-bounded so a hanging wrapper cannot stall doctor.
    let Some(version) = flashbrowse_bidi::firefox_version(&path).await else {
        return Check {
            name: "firefox",
            ok: !required,
            level: fail_level,
            detail: format!(
                "{} could not report its version (--version failed)",
                path.display()
            ),
        };
    };

    let session = match EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        firefox_path: Some(path.clone()),
        ..EngineSessionConfig::default()
    })
    .await
    {
        Ok(session) => session,
        Err(error) => {
            return Check {
                name: "firefox",
                ok: !required,
                level: fail_level,
                detail: format!("{} could not start a BiDi session: {error}", path.display()),
            };
        }
    };
    session.shutdown().await;

    Check {
        name: "firefox",
        ok: true,
        level: "ok",
        detail: format!("{} ({version}; BiDi session launch passed)", path.display()),
    }
}

/// What the diagnostics run needs to know.
///
/// The checks are configured from the command line, so the inputs are
/// collected in one place instead of being passed one by one.
pub struct DoctorOptions<'a> {
    /// Machine-readable output.
    pub json_output: bool,
    /// The engine the session would use.
    pub engine: BrowserEngine,
    /// An explicit Chrome binary.
    pub chrome_path: Option<PathBuf>,
    /// An explicit Firefox binary.
    pub firefox_path: Option<PathBuf>,
    /// A CA file for a wss endpoint.
    pub wss_ca_file: Option<&'a std::path::Path>,
    /// Whether an unverified wss endpoint is allowed.
    pub wss_insecure: bool,
    /// The managed Chrome variant to look for.
    pub chrome_variant: Option<flashbrowse_cdp::ChromeVariant>,
    /// Whether Chrome runs without its sandbox.
    pub no_sandbox: Option<bool>,
}

/// Run all diagnostics and print them. Returns true when nothing failed.
pub async fn run(options: DoctorOptions<'_>) -> anyhow::Result<bool> {
    let DoctorOptions {
        json_output,
        engine,
        chrome_path,
        firefox_path,
        wss_ca_file,
        wss_insecure,
        chrome_variant,
        no_sandbox,
    } = options;
    let mut checks: Vec<Check> = Vec::new();

    // The orphan snapshot is taken BEFORE the launch checks below: the
    // browsers those probes launch are flashbrowse-managed too, and a scan
    // taken after them used to report the doctor's own probe browsers as
    // orphans.
    let orphan_snapshot = snapshot_orphan_candidates();

    // --- browsers --------------------------------------------------------
    let chromium = chromium_check(
        chrome_path.as_ref(),
        engine == BrowserEngine::Chrome,
        chrome_variant,
        no_sandbox,
    )
    .await;
    checks.push(chromium.clone());
    checks.push(firefox_check(firefox_path.as_ref(), engine == BrowserEngine::Firefox).await);

    // The cross-site frame check needs a browser, so it runs only when one
    // was found and the Chrome engine is the one in use.
    if engine == BrowserEngine::Chrome {
        if let Ok(path) = flashbrowse_cdp::find_chrome_for(chrome_path.as_ref(), chrome_variant) {
            checks.push(cross_site_frame_check(&path, no_sandbox).await);
        }
    }

    // --- managed install -------------------------------------------------
    let shell_root = super::setup::managed_chrome_dir(flashbrowse_cdp::ChromeVariant::Shell);
    let full_root = super::setup::managed_chrome_dir(flashbrowse_cdp::ChromeVariant::Full);
    let shell_ok =
        super::setup::find_managed_binary(flashbrowse_cdp::ChromeVariant::Shell).is_some();
    let full_ok = super::setup::find_managed_binary(flashbrowse_cdp::ChromeVariant::Full).is_some();
    checks.push(Check {
        name: "managed-chrome",
        ok: true,
        level: if shell_ok || full_ok { "ok" } else { "warn" },
        detail: if shell_ok || full_ok {
            format!(
                "shell: {}; full: {}",
                if shell_ok {
                    "installed"
                } else {
                    "not installed"
                },
                if full_ok {
                    "installed"
                } else {
                    "not installed"
                }
            )
        } else {
            format!(
                "not installed (shell: {}, full: {}); system Chrome will be used",
                shell_root.display(),
                full_root.display()
            )
        },
    });

    // --- cache dirs ------------------------------------------------------
    let cache = flashbrowse_cache_dir();
    let writable = std::fs::create_dir_all(&cache).is_ok()
        && std::fs::write(cache.join(".write-test"), b"").is_ok();
    let _ = std::fs::remove_file(cache.join(".write-test"));
    checks.push(Check {
        name: "cache-dir",
        ok: writable,
        level: if writable { "ok" } else { "fail" },
        detail: format!("{} (writable={writable})", cache.display()),
    });

    // --- disk space ------------------------------------------------------
    let tmp = std::env::temp_dir();
    let tmp_free = fs_free_mb(&tmp);
    checks.push(match tmp_free {
        Some(free) if free < 200 => Check {
            name: "temp-space",
            ok: false,
            level: "fail",
            detail: format!("only {free} MB free in {}", tmp.display()),
        },
        Some(free) => Check {
            name: "temp-space",
            ok: true,
            level: "ok",
            detail: format!("{free} MB free in {}", tmp.display()),
        },
        None => Check {
            name: "temp-space",
            ok: true,
            level: "warn",
            detail: "unknown".to_string(),
        },
    });

    // --- memory ----------------------------------------------------------
    let mem = mem_available_mb();
    checks.push(match mem {
        Some(m) if m < 512 => Check {
            name: "memory",
            ok: false,
            level: "fail",
            detail: format!("only {m} MB available"),
        },
        Some(m) => Check {
            name: "memory",
            ok: true,
            level: "ok",
            detail: format!("{m} MB available"),
        },
        None => Check {
            name: "memory",
            ok: true,
            level: "warn",
            detail: "unknown".to_string(),
        },
    });

    // --- encrypted endpoints ---------------------------------------------
    // A CA file that cannot be read would fail every later handshake, so the
    // doctor says so here rather than at the first connection.
    // A file that exists is not a file that works: the certificates are
    // parsed here, so a file that cannot be parsed is reported now instead of
    // at the first handshake.
    let ca_file_problem: Option<String> = wss_ca_file
        .and_then(|path| flashbrowse_cdp::protocol::browser::ca_file_certificates(path).err());
    let ca_file_unreadable = ca_file_problem.is_some();
    checks.push(Check {
        name: "tls-backend",
        ok: !wss_insecure && !ca_file_unreadable,
        level: if wss_insecure || ca_file_unreadable {
            "warn"
        } else {
            "ok"
        },
        detail: if wss_insecure {
            "certificate validation is DISABLED for wss:// endpoints (--wss-insecure)".to_string()
        } else if let Some((path, problem)) = wss_ca_file.zip(ca_file_problem.as_ref()) {
            format!(
                "the CA file {} cannot be used, so an encrypted endpoint would fail to connect: {problem}",
                path.display()
            )
        } else {
            match wss_ca_file {
                Some(path) => format!(
                    "rustls with system roots, bundled web roots and the CA file {}",
                    path.display()
                ),
                None => "rustls with system roots and bundled web roots".to_string(),
            }
        },
    });

    // --- sessions --------------------------------------------------------
    let sessions = std::fs::read_dir(sessions_dir())
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                .count()
        })
        .unwrap_or(0);
    // A quarantined record is the residue of a corrupt write that used to
    // wedge the id; the number is worth one glance, not a warning.
    let quarantined = std::fs::read_dir(sessions_dir())
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json.corrupt"))
                .count()
        })
        .unwrap_or(0);
    let mut sessions_detail =
        format!("{sessions} stored (flashbrowse close --session-id <id> to stop)");
    if quarantined > 0 {
        sessions_detail.push_str(&format!(
            "; {quarantined} corrupt record(s) quarantined as .json.corrupt"
        ));
    }
    checks.push(Check {
        name: "sessions",
        ok: true,
        level: if sessions > 0 { "warn" } else { "ok" },
        detail: sessions_detail,
    });

    // --- orphaned browsers ----------------------------------------------
    let orphans = count_orphan_browsers_from(&orphan_snapshot);
    checks.push(Check {
        name: "orphan-browsers",
        ok: orphans == 0,
        level: if orphans == 0 { "ok" } else { "warn" },
        detail: format!("{orphans} flashbrowse-managed browser(s) still running"),
    });

    // --- report ----------------------------------------------------------
    let failed = checks.iter().any(|c| c.level == "fail");
    if json_output {
        let items: Vec<_> = checks
            .iter()
            .map(|c| json!({"check": c.name, "level": c.level, "ok": c.ok, "detail": c.detail}))
            .collect();
        let output = serde_json::to_string_pretty(&json!({"ok": !failed, "checks": items}))?;
        crate::write_stdout(format_args!("{output}"))?;
    } else {
        crate::write_stdout(format_args!(
            "flashbrowse doctor  (v{})",
            env!("CARGO_PKG_VERSION")
        ))?;
        for c in &checks {
            let mark = match c.level {
                "ok" => "PASS",
                "warn" => "WARN",
                _ => "FAIL",
            };
            crate::write_stdout(format_args!("  [{mark}] {:<16} {}", c.name, c.detail))?;
        }
        crate::write_stdout(format_args!(
            "\n{}",
            if failed {
                "one or more checks failed - fix them before running agents"
            } else {
                "all checks passed"
            }
        ))?;
    }
    Ok(!failed)
}

/// The first non-empty line of `text`, trimmed, for one-line diagnostics.
///
/// The browser's failure output is multi-line; a `doctor` check is one line, so
/// the reason is the first line and the rest is dropped.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no output")
        .to_string()
}

/// Free space in MB on the filesystem holding `path`.
///
/// Uses `df -m` (1 MiB blocks), which is portable across GNU coreutils and
/// BSD/macOS, and locates the "Available"/"Avail" column from the header
/// instead of assuming a fixed index.
fn fs_free_mb(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("df")
            .arg("-m")
            .arg(path)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header = lines.next()?;
        let row = lines.next()?;
        let cols: Vec<&str> = header.split_whitespace().collect();
        let idx = cols
            .iter()
            .position(|c| c.eq_ignore_ascii_case("available") || c.eq_ignore_ascii_case("avail"))?;
        let cell = row.split_whitespace().nth(idx)?;
        let digits: String = cell.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u64>().ok()
    }
    #[cfg(windows)]
    {
        // Integer math inside PowerShell keeps the output locale-invariant.
        let letter = drive_letter(path)?;
        let script = format!(
            "[int64][math]::Floor((New-Object System.IO.DriveInfo '{letter}').AvailableFreeSpace / 1MB)"
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Drive letter of a `C:\...` or `\\?\C:\...` path (`None` for UNC paths).
#[cfg(any(test, windows))]
fn drive_letter(path: &std::path::Path) -> Option<char> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut chars = s.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then_some(letter.to_ascii_uppercase())
}

fn mem_available_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                let kb: u64 = rest.trim().trim_end_matches(" kB").trim().parse().ok()?;
                return Some(kb / 1024);
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        mem_available_mb_macos()
    }
    #[cfg(target_os = "windows")]
    {
        mem_available_mb_windows()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn mem_available_mb_macos() -> Option<u64> {
    let out = std::process::Command::new("vm_stat").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let page_size: u64 = std::process::Command::new("sysctl")
        .args(["-n", "hw.pagesize"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(4096);
    let mut free_pages: u64 = 0;
    for line in text.lines() {
        let (label, rest) = line.split_once(':')?;
        let label = label.trim();
        if label == "Pages free" || label == "Pages inactive" {
            let n: u64 = rest.trim().trim_end_matches('.').parse().ok()?;
            free_pages = free_pages.saturating_add(n);
        }
    }
    if free_pages == 0 {
        return None;
    }
    Some((free_pages.saturating_mul(page_size)) / (1024 * 1024))
}

#[cfg(target_os = "windows")]
fn mem_available_mb_windows() -> Option<u64> {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<u64>().ok().map(|kb| kb / 1024)
}

// Only the `ps`-based orphan scan uses this; Windows counts via PowerShell.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn chrome_cmdline_has_flashbrowse_profile(cmdline: &str) -> bool {
    let lower = cmdline.to_ascii_lowercase();
    ((lower.contains("chrome") || lower.contains("chromium")) && lower.contains("flashbrowse-"))
        || (lower.contains("firefox") && lower.contains("flashbrowse-ff-"))
}

/// One flashbrowse-managed browser process a scan matched.
#[derive(Debug, Clone)]
struct OrphanCandidate {
    pid: u32,
    cmdline: String,
}

/// One `ps` scan of the flashbrowse-managed browsers.
///
/// This is a snapshot, not a verdict: the checks that launch probe browsers
/// run after it, so a browser doctor started itself is never in the
/// snapshot and can never be reported as an orphan.
fn snapshot_orphan_candidates() -> Vec<OrphanCandidate> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "pid,args"])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let (pid, args) = line.trim().split_once(char::is_whitespace)?;
                let pid = pid.trim().parse::<u32>().ok()?;
                let cmdline = args.to_string();
                chrome_cmdline_has_flashbrowse_profile(&cmdline)
                    .then_some(OrphanCandidate { pid, cmdline })
            })
            .collect()
    }
    #[cfg(target_os = "windows")]
    {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                // Match on the image name, not just the command line: the
                // powershell.exe running this query (and any other tool whose
                // arguments mention "flashbrowse-" and "chrome") must not count.
                // Match on the image name, not just the command line: the
                // powershell.exe running this query (and any other tool whose
                // arguments mention "flashbrowse-" and "chrome") must not count.
                "Get-CimInstance Win32_Process | Where-Object { $_.ProcessId -ne $PID -and ((($_.Name -like 'chrome*' -or $_.Name -like 'chromium*') -and $_.CommandLine -match 'flashbrowse-') -or ($_.Name -like 'firefox*' -and $_.CommandLine -match 'flashbrowse-ff-')) } | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }",
            ])
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|line| {
                    let (pid, args) = line.trim().split_once(char::is_whitespace)?;
                    let pid = pid.trim().parse::<u32>().ok()?;
                    Some(OrphanCandidate {
                        pid,
                        cmdline: args.to_string(),
                    })
                })
                .collect(),
            _ => Vec::new(),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// The pids of this process and every ancestor of it.
///
/// A browser this process (or something above it, such as the agent host
/// that started doctor) is responsible for is not an orphan.
fn self_and_ancestry_pids() -> std::collections::HashSet<u32> {
    let mut pids = std::collections::HashSet::new();
    pids.insert(std::process::id());
    // Only the Unix readers can name a parent, so the walk exists only there
    // and the set holds this process alone on a platform without one.
    #[cfg(unix)]
    {
        let mut pid = std::process::id();
        for _ in 0..64 {
            match parent_pid(pid) {
                Some(parent) => pid = parent,
                None => break,
            }
            if !pids.insert(pid) {
                break;
            }
        }
    }
    pids
}

/// The parent pid of `pid`, best effort.
#[cfg(target_os = "linux")]
fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the process name (which can contain spaces) the fields are
    // "state ppid ...", so read from the last ')' backwards.
    let after_name = stat.rsplit_once(')').map(|(_, rest)| rest)?;
    after_name.split_whitespace().nth(1)?.parse::<u32>().ok()
}

/// The parent pid of `pid`, best effort (macOS `ps`).
#[cfg(all(unix, not(target_os = "linux")))]
fn parent_pid(pid: u32) -> Option<u32> {
    let out = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u32>()
        .ok()
}

/// Whether a matched command line still names a profile directory on disk.
///
/// A browser whose profile directory was already removed is exiting or
/// dead: `close` removes the owned profile, so a `ps` line read a moment
/// too late must not count as an orphan. A line with no profile-shaped
/// token cannot be checked either way and is kept.
fn profile_dir_still_exists(cmdline: &str) -> bool {
    let tokens: Vec<&str> = cmdline.split_whitespace().collect();
    let mut profile_dirs = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(dir) = token.strip_prefix("--user-data-dir=") {
            profile_dirs.push(dir);
        }
        if *token == "--profile" || *token == "-profile" || *token == "-P" {
            if let Some(next) = tokens.get(index.saturating_add(1)) {
                profile_dirs.push(next);
            }
        }
    }
    if profile_dirs.is_empty() {
        return true;
    }
    profile_dirs
        .iter()
        .any(|dir| std::path::Path::new(dir).exists())
}

/// Count the orphans in a snapshot: not this process or its ancestry, and
/// still holding a profile directory on disk.
fn count_orphan_browsers_from(candidates: &[OrphanCandidate]) -> usize {
    let mine = self_and_ancestry_pids();
    candidates
        .iter()
        .filter(|candidate| !mine.contains(&candidate.pid))
        .filter(|candidate| profile_dir_still_exists(&candidate.cmdline))
        .count()
}

/// Count the flashbrowse-managed browsers that look orphaned right now.
#[cfg(test)]
#[allow(dead_code)] // used by `windows_tests::non_browser_process_with_matching_cmdline_is_not_an_orphan`
fn count_orphan_browsers() -> usize {
    count_orphan_browsers_from(&snapshot_orphan_candidates())
}

#[cfg(test)]
mod tests {
    use super::first_line;

    #[cfg(unix)]
    use super::chromium_check;
    #[cfg(unix)]
    use super::firefox_check;

    #[test]
    fn first_line_skips_leading_blank_lines() {
        assert_eq!(first_line("\n\n  boom  \nmore\n"), "boom");
        assert_eq!(first_line(""), "no output");
        assert_eq!(first_line("   \n\t\n"), "no output");
    }

    /// A binary that only responds to `--version` must not pass doctor.
    #[cfg(unix)]
    #[tokio::test]
    async fn browser_check_rejects_version_only_stub_and_honors_override() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "flashbrowse-doctor-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let fake = dir.join("chrome-headless-shell");
        std::fs::write(
            &fake,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Google Chrome 999'; exit 0; fi\nexit 1\n",
        )
        .expect("write fake browser");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let check = chromium_check(Some(&fake), true, None, None).await;
        assert!(!check.ok, "version-only stub must fail the browser check");
        assert!(check.detail.contains(fake.to_string_lossy().as_ref()));
        assert!(check.detail.contains("could not start a browser session"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Firefox that cannot answer `--version` must not be reported as
    /// healthy: the version probe is the only thing that catches a broken
    /// wrapper. The probe runs before any launch, so this needs no real
    /// Firefox and no browser session.
    #[cfg(unix)]
    #[tokio::test]
    async fn firefox_check_rejects_a_browser_that_cannot_report_its_version() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "flashbrowse-doctor-ff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let stub = dir.join("firefox");
        std::fs::write(
            &stub,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 1; fi\nexit 1\n",
        )
        .expect("write stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let check = firefox_check(Some(&stub), true).await;
        assert!(
            !check.ok,
            "a Firefox that cannot report its version must not be ok: {}",
            check.detail
        );
        assert!(
            check.detail.contains("--version failed"),
            "unexpected detail: {}",
            check.detail
        );
        assert!(
            check.detail.contains(stub.to_string_lossy().as_ref()),
            "the detail must name the binary: {}",
            check.detail
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod orphan_tests {
    use super::{
        chrome_cmdline_has_flashbrowse_profile, count_orphan_browsers_from,
        profile_dir_still_exists, self_and_ancestry_pids, snapshot_orphan_candidates,
        OrphanCandidate,
    };
    use std::sync::Mutex;

    static ORPHAN_SCAN_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn recognizes_flashbrowse_chrome_cmdline() {
        assert!(chrome_cmdline_has_flashbrowse_profile(
            "/usr/bin/chrome-headless-shell --user-data-dir=/tmp/flashbrowse-42-deadbeef"
        ));
        assert!(chrome_cmdline_has_flashbrowse_profile(
            "/usr/bin/firefox --headless --profile /tmp/flashbrowse-ff-42-deadbeef"
        ));
        assert!(!chrome_cmdline_has_flashbrowse_profile(
            "/usr/bin/chrome --user-data-dir=/tmp/my-profile"
        ));
    }

    #[test]
    fn a_profile_directory_that_is_gone_is_not_an_orphan() {
        assert!(profile_dir_still_exists(
            "/usr/bin/chrome --user-data-dir=/tmp"
        ));
        assert!(!profile_dir_still_exists(
            "/usr/bin/chrome --user-data-dir=/tmp/flashbrowse-doctor-missing-dir"
        ));
        assert!(!profile_dir_still_exists(
            "/usr/bin/firefox --headless --profile /tmp/flashbrowse-ff-doctor-missing-dir"
        ));
        // Nothing profile-shaped: the match cannot be verified and is kept.
        assert!(profile_dir_still_exists("/usr/bin/chrome flashbrowse-x"));
    }

    #[test]
    fn the_current_process_is_its_own_ancestor() {
        let mine = self_and_ancestry_pids();
        assert!(mine.contains(&std::process::id()));
    }

    #[test]
    fn a_probe_browser_is_not_counted_as_an_orphan() {
        let _guard = ORPHAN_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A process that matches the cmdline pattern but whose profile
        // directory does not exist is what the doctor's own launched-and-
        // closed probe browsers look like in a ps scan read too late.
        let decoys = vec![
            OrphanCandidate {
                pid: u32::MAX - 1,
                cmdline: "/usr/bin/chrome-headless-shell --user-data-dir=/tmp/flashbrowse-doctor-missing-a"
                    .to_string(),
            },
            OrphanCandidate {
                pid: u32::MAX - 2,
                cmdline: "/usr/bin/firefox --headless --profile /tmp/flashbrowse-ff-doctor-missing-b"
                    .to_string(),
            },
            // This process itself is excluded by the ancestry check even
            // though the cmdline pattern matches.
            OrphanCandidate {
                pid: std::process::id(),
                cmdline: "/usr/bin/chrome-headless-shell --user-data-dir=/tmp".to_string(),
            },
        ];
        assert_eq!(count_orphan_browsers_from(&decoys), 0);
        let real = snapshot_orphan_candidates();
        let baseline = count_orphan_browsers_from(&real);
        let mut mixed = real;
        mixed.extend(decoys);
        assert_eq!(
            count_orphan_browsers_from(&mixed),
            baseline,
            "probe-shaped rows with missing profile dirs must not raise the orphan count"
        );
        for candidate in snapshot_orphan_candidates() {
            if profile_dir_still_exists(&candidate.cmdline) {
                continue;
            }
            assert_eq!(
                count_orphan_browsers_from(core::slice::from_ref(&candidate)),
                0,
                "live probe-shaped process must not count as orphan: pid={} cmdline={}",
                candidate.pid,
                candidate.cmdline
            );
        }
    }
}

#[cfg(test)]
mod drive_tests {
    use super::drive_letter;
    use std::path::Path;

    #[test]
    fn extracts_drive_letter() {
        assert_eq!(drive_letter(Path::new(r"c:\Users\x\Temp")), Some('C'));
        assert_eq!(drive_letter(Path::new(r"\\?\D:\tmp")), Some('D'));
        assert_eq!(drive_letter(Path::new(r"\\server\share\tmp")), None);
        assert_eq!(drive_letter(Path::new("/tmp")), None);
    }

    #[cfg(windows)]
    #[test]
    fn reports_free_space_for_temp_dir() {
        let free = super::fs_free_mb(&std::env::temp_dir());
        assert!(free.is_some_and(|mb| mb > 0), "got {free:?}");
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use super::count_orphan_browsers;

    /// A process whose command line mentions "flashbrowse-" and "chrome" but
    /// whose image is not a browser must not be counted as an orphan.
    #[test]
    fn non_browser_process_with_matching_cmdline_is_not_an_orphan() {
        let before = count_orphan_browsers();
        let mut decoy = std::process::Command::new("cmd")
            .args(["/C", "set /p x=flashbrowse-chrome"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn decoy cmd.exe");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let after = count_orphan_browsers();
        let _ = decoy.kill();
        let _ = decoy.wait();
        assert_eq!(before, after, "decoy cmd.exe was counted as an orphan");
    }
}
