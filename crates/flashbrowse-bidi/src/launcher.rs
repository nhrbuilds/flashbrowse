//! Discover, launch, and manage headless Firefox instances with WebDriver BiDi.

use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs::create_dir_all;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command as StdCommand;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::error::{BidiError, FirefoxNotAvailable};
use crate::transport::BidiClient;

const LAUNCH_TIMEOUT_SECS: u64 = 15;
static PROFILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Options for launching a managed headless Firefox instance with WebDriver BiDi.
#[derive(Debug, Clone)]
pub struct FirefoxLaunchOptions {
    pub firefox_path: Option<PathBuf>,
    pub headless: bool,
    pub remote_debugging_port: u16,
    pub user_data_dir: Option<PathBuf>,
    pub persistent: bool,
    pub extra_args: Vec<String>,
}

impl Default for FirefoxLaunchOptions {
    fn default() -> Self {
        Self {
            firefox_path: None,
            headless: true,
            remote_debugging_port: 0,
            user_data_dir: None,
            persistent: false,
            extra_args: Vec::new(),
        }
    }
}

/// Handle to a running flashbrowse-managed Firefox process.
///
/// Kills the process tree (and removes any temp profile dir) on `Drop`
/// unless detached for a persistent session (`flashbrowse open --session-id`).
pub struct FirefoxProcess {
    child: Option<Child>,
    process_group_id: Option<u32>,
    ws_url: String,
    firefox_path: PathBuf,
    user_data_dir: PathBuf,
    owned_dir: bool,
    stderr_tail: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl FirefoxProcess {
    /// WebDriver BiDi session WebSocket URL (`ws://127.0.0.1:<port>/session`).
    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    /// The last 8 KiB Firefox wrote to stderr, trimmed.
    ///
    /// Empty when Firefox wrote nothing. A timeout can quote this tail to show
    /// what the browser itself reported while it was running.
    pub fn stderr_tail(&self) -> String {
        let Ok(buf) = self.stderr_tail.lock() else {
            return String::new();
        };
        String::from_utf8_lossy(&buf).trim_end().to_string()
    }

    /// Resolved Firefox binary path.
    pub fn firefox_path(&self) -> &PathBuf {
        &self.firefox_path
    }

    /// Profile directory used for this instance.
    pub fn user_data_dir(&self) -> &PathBuf {
        &self.user_data_dir
    }

    /// OS process id.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|c| c.id())
    }

    /// Kill the whole Firefox process tree and remove any auto-created profile dir.
    pub async fn shutdown(&mut self) {
        if let Err(error) = crate::runtime::run(self.shutdown_inner()).await {
            tracing::warn!(target: "flashbrowse_bidi::launcher", %error, "could not complete Firefox shutdown");
        }
    }

    async fn shutdown_inner(&mut self) {
        self.kill_tree().await;
        if std::mem::take(&mut self.owned_dir) {
            remove_profile(&self.user_data_dir).await;
        }
    }

    async fn kill_tree(&mut self) {
        // A browser that already exited can have its process id reused before
        // this runs, and the tree kill would then land on an unrelated
        // process (`killpg` on Unix, `taskkill /T` on Windows). Reap the exit
        // status first: a reaped child needs no signal, and the recorded id
        // belongs to someone else by then.
        if let Some(child) = self.child.as_mut() {
            if child.try_wait().ok().flatten().is_some() {
                self.child.take();
                return;
            }
        }
        if let Some(group_id) = self.process_group_id {
            if let Err(err) = kill_firefox_process_tree(group_id) {
                tracing::debug!(target: "flashbrowse_bidi::launcher", %err, group_id, "could not signal Firefox process group");
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            if tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .is_err()
            {
                tracing::warn!(target: "flashbrowse_bidi::launcher", pid = child.id(), "Firefox did not reap within 5 seconds");
            }
        }
    }

    /// Detach the child process so it survives CLI exit, suppressing the `Drop` kill.
    pub fn detach(mut self) -> Option<(Child, PathBuf)> {
        let child = self.child.take()?;
        let dir = std::mem::take(&mut self.user_data_dir);
        std::mem::forget(self);
        Some((child, dir))
    }
}

impl Drop for FirefoxProcess {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(group_id) = self.process_group_id {
                kill_firefox_process_tree_without_panicking(group_id);
            }
            if self.owned_dir {
                let _ = std::fs::remove_dir_all(&self.user_data_dir);
            }
            return;
        }
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(group_id) = self.process_group_id {
                if let Err(err) = kill_firefox_process_tree(group_id) {
                    tracing::debug!(target: "flashbrowse_bidi::launcher", %err, group_id, "could not signal Firefox process group during drop");
                }
            }
            if let Some(mut child) = self.child.take() {
                let _ = child.start_kill();
                drop(child);
            }
            if self.owned_dir {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let path = std::mem::take(&mut self.user_data_dir);
                    runtime.spawn_blocking(move || {
                        if let Err(err) = std::fs::remove_dir_all(&path) {
                            log_profile_cleanup_error(&path, err);
                        }
                    });
                } else if let Err(err) = std::fs::remove_dir_all(&self.user_data_dir) {
                    log_profile_cleanup_error(&self.user_data_dir, err);
                }
            }
        })) {
            std::mem::forget(payload);
        }
    }
}

const CANDIDATES: &[&str] = &[
    "firefox",
    "firefox-esr",
    "mozilla-firefox",
    "Mozilla Firefox",
];

/// The directory `flashbrowse setup --browser firefox` installs into.
///
/// The cache base mirrors `flashbrowse_core::paths::cache_dir`, which this
/// crate cannot depend on. The CLI writes the managed install through this
/// function, so the installer and this discovery name one directory.
pub fn managed_firefox_root() -> PathBuf {
    managed_cache_base().join("firefox")
}

fn managed_cache_base() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = env::var("LOCALAPPDATA") {
            if !local.is_empty() {
                return PathBuf::from(local).join("flashbrowse");
            }
        }
    }
    if let Ok(xdg) = env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("flashbrowse");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".cache").join("flashbrowse")
}

/// The executables a managed Firefox install can have.
///
/// The Linux archive unpacks to `firefox/firefox` next to the install root,
/// the macOS disk image to `Firefox.app` inside it.
fn managed_firefox_paths() -> Vec<PathBuf> {
    let root = managed_firefox_root();
    vec![
        root.join("firefox"),
        root.join("firefox.exe"),
        root.join("Firefox.app")
            .join("Contents")
            .join("MacOS")
            .join("firefox"),
    ]
}

/// Resolve Firefox using explicit path, `FIREFOX_PATH`, PATH, or the managed
/// install `flashbrowse setup --browser firefox` writes.
///
/// A system Firefox wins over the managed one: the managed install exists so
/// that a machine without Firefox has one, not to replace an install the
/// caller already chose.
pub fn find_firefox(explicit: Option<&PathBuf>) -> Result<PathBuf, FirefoxNotAvailable> {
    let mut searched = Vec::new();
    if let Some(p) = explicit {
        searched.push(p.display().to_string());
        if p.is_file() {
            return Ok(p.clone());
        }
        return Err(FirefoxNotAvailable { searched });
    }
    if let Ok(env) = std::env::var("FIREFOX_PATH") {
        let p = PathBuf::from(&env);
        searched.push(env);
        if p.is_file() {
            return Ok(p);
        }
    }
    for name in CANDIDATES {
        searched.push((*name).to_string());
        if let Ok(p) = which::which(name) {
            return Ok(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let app = PathBuf::from("/Applications/Firefox.app/Contents/MacOS/firefox");
        searched.push(app.display().to_string());
        if app.is_file() {
            return Ok(app);
        }
    }
    for candidate in managed_firefox_paths() {
        searched.push(candidate.display().to_string());
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(FirefoxNotAvailable { searched })
}

/// Upper bound for the `--version` probe.
///
/// A wrapper script that never exits, or a Firefox blocked on a locked profile,
/// would otherwise park a runtime worker forever and hang `flashbrowse doctor`.
const VERSION_PROBE_TIMEOUT_SECS: u64 = 10;

/// Cap on the bytes read from the probe's stdout.
const MAX_VERSION_BYTES: u64 = 64 * 1024;

/// Best-effort `--version` probe for doctor/diagnostics.
///
/// Bounded in both time and output: the child is killed when the timeout fires
/// and when it is dropped, so a hanging or chatty wrapper cannot stall the
/// caller.
pub async fn firefox_version(path: &Path) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;

    let probe = async {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take(MAX_VERSION_BYTES);
        limited.read_to_end(&mut buf).await.ok()?;
        let status = child.wait().await.ok()?;
        Some((buf, status))
    };
    let (buf, status) = timeout(Duration::from_secs(VERSION_PROBE_TIMEOUT_SECS), probe)
        .await
        .ok()??;
    if !status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&buf);
    let first = line.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

/// Startup preferences for owned temporary profiles only. Firefox 141 removed
/// `remote.active-protocols`; the `--remote-debugging-port` flag starts BiDi.
const TEMP_PROFILE_PREFS: &str = r#"user_pref("browser.startup.page", 0);
user_pref("browser.startup.homepage", "about:blank");
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("datareporting.policy.firstRunURL", "");
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("dom.disable_open_during_load", false);
"#;

/// RemoteAgent log level names accepted by `remote.log.level`, which Firefox
/// compares case-sensitively.
const REMOTE_LOG_LEVELS: &[&str] = &["Trace", "Debug", "Config", "Info", "Warn", "Error", "Fatal"];

/// Environment variable that asks an owned temporary profile for RemoteAgent
/// protocol logging. The value is a `remote.log.level` name; unset or invalid
/// values leave the profile at Firefox's default.
const FIREFOX_LOG_ENV: &str = "FLASHBROWSE_FIREFOX_LOG";

fn known_remote_log_level(value: &str) -> Option<&'static str> {
    REMOTE_LOG_LEVELS
        .iter()
        .copied()
        .find(|level| *level == value)
}

fn configured_remote_log_level() -> Option<&'static str> {
    let raw = env::var(FIREFOX_LOG_ENV).ok()?;
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    match known_remote_log_level(value) {
        Some(level) => Some(level),
        None => {
            tracing::warn!(
                target: "flashbrowse_bidi::launcher",
                value,
                "FLASHBROWSE_FIREFOX_LOG is not a remote.log.level name; ignoring"
            );
            None
        }
    }
}

fn temp_profile_prefs(remote_log_level: Option<&str>) -> String {
    let mut prefs = TEMP_PROFILE_PREFS.to_string();
    if let Some(level) = remote_log_level {
        prefs.push_str(&format!("user_pref(\"remote.log.level\", \"{level}\");\n"));
    }
    prefs
}

fn prepare_profile_prefs(profile_dir: &Path, owned: bool) -> std::io::Result<()> {
    if owned {
        let prefs = temp_profile_prefs(configured_remote_log_level());
        std::fs::write(profile_dir.join("user.js"), prefs)?;
    }
    Ok(())
}

/// Launch headless Firefox with WebDriver BiDi enabled on a temporary or caller profile.
pub(crate) async fn launch_firefox(
    opts: FirefoxLaunchOptions,
) -> Result<FirefoxProcess, BidiError> {
    crate::runtime::run(launch_firefox_inner(opts)).await?
}

/// Launch headless Firefox and connect a [`BidiClient`].
pub async fn launch_connected_firefox(
    opts: FirefoxLaunchOptions,
) -> Result<(FirefoxProcess, BidiClient), BidiError> {
    crate::runtime::run(launch_connected_firefox_inner(opts)).await?
}

async fn launch_connected_firefox_inner(
    opts: FirefoxLaunchOptions,
) -> Result<(FirefoxProcess, BidiClient), BidiError> {
    let mut process = launch_firefox(opts).await?;
    match BidiClient::connect(process.ws_url()).await {
        Ok(client) => Ok((process, client)),
        Err(err) => {
            process.shutdown().await;
            Err(err)
        }
    }
}

async fn launch_firefox_inner(opts: FirefoxLaunchOptions) -> Result<FirefoxProcess, BidiError> {
    crate::transport::require_runtime()?;
    let firefox_path = find_firefox(opts.firefox_path.as_ref())?;
    #[cfg(windows)]
    protect_parent_stdio()?;
    let (user_data_dir, owned_dir) = match opts.user_data_dir {
        Some(dir) => {
            create_dir_all(&dir)?;
            (dir, false)
        }
        None => (fresh_user_data_dir()?, true),
    };
    if let Err(err) = prepare_profile_prefs(&user_data_dir, owned_dir) {
        if owned_dir {
            remove_profile(&user_data_dir).await;
        }
        return Err(err.into());
    }

    let port_str = opts.remote_debugging_port.to_string();
    let mut command = Command::new(&firefox_path);
    if opts.headless {
        command.arg("--headless");
    }
    command
        .arg("--no-remote")
        .arg("--profile")
        .arg(&user_data_dir)
        .arg("--remote-debugging-port")
        .arg(&port_str)
        .args(&opts.extra_args)
        .arg("about:blank")
        .kill_on_drop(true);
    configure_firefox_stdio(&mut command);
    #[cfg(unix)]
    configure_process_group(&mut command);
    #[cfg(windows)]
    {
        if opts.persistent {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
    }

    let child = match command.spawn() {
        Ok(child) => child,
        Err(source) => {
            if owned_dir {
                remove_profile(&user_data_dir).await;
            }
            return Err(BidiError::SpawnFailed {
                path: firefox_path,
                source,
            });
        }
    };
    let process_group_id = child.id();

    // Install the process guard before the first await. If this launch future
    // is cancelled while Firefox starts, Drop signals the captured process
    // group even if Tokio has already reaped the direct child.
    let mut process = FirefoxProcess {
        child: Some(child),
        process_group_id,
        ws_url: String::new(),
        firefox_path,
        user_data_dir,
        owned_dir,
        stderr_tail: Arc::new(std::sync::Mutex::new(Vec::new())),
    };

    let stderr_tail = Arc::clone(&process.stderr_tail);
    let ws_url = match await_bidi_ws_url(
        process.child.as_mut().ok_or_else(|| {
            BidiError::Io(std::io::Error::other("Firefox process was already stopped"))
        })?,
        stderr_tail,
    )
    .await
    {
        Ok(url) => url,
        Err(err) => {
            process.shutdown().await;
            return Err(err);
        }
    };

    tracing::debug!(
        target: "flashbrowse_bidi::launcher",
        firefox = %process.firefox_path.display(),
        ws = %ws_url,
        "Firefox launched with WebDriver BiDi"
    );

    process.ws_url = ws_url;
    Ok(process)
}

/// Give Firefox real pipes for stdout and stderr, and no stdin.
///
/// A NUL stdout is a character device, and Firefox's Windows launcher only
/// passes file and pipe handles to the browser: the browser then started with
/// a stale `STD_OUTPUT_HANDLE` number that its own child launch put into a
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` once another handle reused the number,
/// failing `CreateProcess` with ERROR_INVALID_PARAMETER (Windows run
/// 51458982409 job 159019350055). A pipe is inherited with the inheritable
/// flag set, so both standard streams stay valid in the browser and in the
/// child processes it launches.
fn configure_firefox_stdio(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

/// Cap on the bytes kept from Firefox stderr over the life of a process.
const MAX_STDERR_TAIL: usize = 8 * 1024;

/// Drain a readable stream until EOF so the writer can never block on a full
/// pipe. Reads use one fixed buffer, so memory does not grow with the output.
fn spawn_stdout_drain<R>(mut stdout: R) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buffer = [0u8; 8 * 1024];
        loop {
            match stdout.read(&mut buffer).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(
                        target: "flashbrowse_bidi::launcher",
                        %error,
                        "Firefox stdout read failed"
                    );
                    break;
                }
            }
        }
    })
}

async fn await_bidi_ws_url(
    child: &mut Child,
    tail: Arc<std::sync::Mutex<Vec<u8>>>,
) -> Result<String, BidiError> {
    let stderr = child.stderr.take().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "Firefox stderr pipe unavailable",
        )
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "Firefox stdout pipe unavailable",
        )
    })?;
    drop(spawn_stdout_drain(stdout));
    let (tx, rx) = oneshot::channel::<String>();
    let tail_task = Arc::clone(&tail);

    // The reader keeps draining for as long as this process lives. Closing the
    // read end right after the endpoint line would make every later Firefox
    // stderr write fail with EPIPE and would throw away all post-launch
    // diagnostics. A detached (`open --session-id`) browser outlives this
    // process, so its pipe still closes when the CLI exits; Firefox ignores
    // SIGPIPE and keeps running, but stderr after that point is lost.
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        const MAX_LINE: usize = 64 * 1024;
        let mut line = Vec::new();
        let mut discard = false;
        let mut sent = false;
        let mut tx = Some(tx);
        loop {
            let bytes = match reader.fill_buf().await {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::debug!(
                        target: "flashbrowse_bidi::launcher",
                        %error,
                        "Firefox stderr read failed"
                    );
                    break;
                }
            };
            if bytes.is_empty() {
                // EOF: Firefox exited. A URL printed without a trailing newline
                // still counts, so parse the final partial line before giving up.
                // Keep that line in the tail too: it is usually why the process
                // died, and the error message quotes the tail.
                if !discard && !line.is_empty() {
                    if let Ok(mut buf) = tail_task.lock() {
                        buf.extend_from_slice(&line);
                        if buf.len() > MAX_STDERR_TAIL {
                            let excess = buf.len().saturating_sub(MAX_STDERR_TAIL);
                            buf.drain(..excess);
                        }
                    }
                }
                if !sent && !discard {
                    if let Some(url) = std::str::from_utf8(&line).ok().and_then(parse_bidi_ws_url) {
                        if let Some(sender) = tx.take() {
                            let _ = sender.send(url);
                        }
                    }
                }
                break;
            }
            let delimiter = bytes.iter().position(|byte| *byte == b'\n');
            let Some(chunk) = bytes.get(..delimiter.unwrap_or(bytes.len())) else {
                break;
            };
            if !discard {
                if chunk.len() <= MAX_LINE.saturating_sub(line.len()) {
                    line.extend_from_slice(chunk);
                } else {
                    discard = true;
                }
            }
            let consumed = chunk.len().saturating_add(usize::from(delimiter.is_some()));
            reader.consume(consumed);
            if delimiter.is_some() {
                if !discard {
                    if let Ok(mut buf) = tail_task.lock() {
                        buf.extend_from_slice(&line);
                        buf.push(b'\n');
                        if buf.len() > MAX_STDERR_TAIL {
                            let excess = buf.len().saturating_sub(MAX_STDERR_TAIL);
                            buf.drain(..excess);
                        }
                    }
                    if !sent {
                        if let Some(url) =
                            std::str::from_utf8(&line).ok().and_then(parse_bidi_ws_url)
                        {
                            if let Some(sender) = tx.take() {
                                let _ = sender.send(url);
                            }
                            sent = true;
                        }
                    }
                }
                discard = false;
                line.clear();
            }
        }
    });

    match timeout(Duration::from_secs(LAUNCH_TIMEOUT_SECS), rx).await {
        Ok(Ok(url)) => Ok(url),
        Ok(Err(_)) => {
            let code = child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|status| status.code());
            Err(BidiError::ExitedEarly {
                code,
                stderr: format_stderr_tail(&tail),
            })
        }
        Err(_) => Err(BidiError::LaunchTimeout {
            seconds: LAUNCH_TIMEOUT_SECS,
            stderr: format_stderr_tail(&tail),
        }),
    }
}

/// Render the captured stderr tail as an error-message suffix.
///
/// Returns `""` when nothing was captured so the error stays readable.
fn format_stderr_tail(tail: &std::sync::Mutex<Vec<u8>>) -> String {
    let Ok(buf) = tail.lock() else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&buf);
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return String::new();
    }
    format!("\nFirefox stderr tail:\n{trimmed}")
}

/// Extract WebDriver BiDi endpoint from Firefox stderr output.
///
/// Firefox prints `WebDriver BiDi listening on ws://127.0.0.1:<port>`.
/// The WebSocket session path is `<base>/session`.
pub(crate) fn parse_bidi_ws_url(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let (_, rest) = trimmed.split_once("WebDriver BiDi listening on ")?;
    let ws = rest.split_whitespace().next()?;
    if !ws.starts_with("ws://") && !ws.starts_with("wss://") {
        return None;
    }
    let normalized = ws.trim_end_matches('/');
    if normalized.ends_with("/session") {
        Some(normalized.to_string())
    } else {
        Some(format!("{normalized}/session"))
    }
}

/// Builder for the managed Firefox profile directory.
///
/// `DirBuilder::mode` exists only on unix, and it is the only call that needs
/// a mutable builder (`DirBuilder::create` takes `&self`). The `mut` binding
/// therefore has to stay unix-only: on Windows a `let mut` here is an
/// `unused_mut` and fails the workspace clippy gate under `-D warnings`.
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

fn fresh_user_data_dir() -> std::io::Result<PathBuf> {
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    seq.hash(&mut hasher);
    let hash = hasher.finish();
    let base = env::temp_dir().join(format!("flashbrowse-ff-{}-{:x}", std::process::id(), hash));
    for attempt in 0..10u32 {
        let dir = if attempt == 0 {
            base.clone()
        } else {
            env::temp_dir().join(format!("{}-{}", base.display(), attempt))
        };
        // The candidate name is predictable, so anything already sitting there
        // is a collision to step around, never something to delete.
        if std::fs::symlink_metadata(&dir).is_ok() {
            continue;
        }
        // `create`, never `create_dir_all`: the parent temp dir always exists,
        // and a non-recursive create fails with `AlreadyExists` when anything
        // appeared at this path since the check above. A directory or symlink
        // planted in that window is therefore stepped around instead of
        // adopted, and the `set_permissions` below only ever touches a
        // directory this process created.
        let builder = profile_dir_builder();
        match builder.create(&dir) {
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
    // Every candidate collided. Create the base name without adopting a path we
    // did not make: `create` (not `create_dir_all`) fails when it already
    // exists, and the mode is applied the same way as above.
    let builder = profile_dir_builder();
    builder.create(&base).map_err(|error| {
        std::io::Error::other(format!(
            "could not create a Firefox profile directory at {}: {error}",
            base.display()
        ))
    })?;
    Ok(base)
}

async fn remove_profile(path: &Path) {
    if let Err(err) = tokio::fs::remove_dir_all(path).await {
        log_profile_cleanup_error(path, err);
    }
}

fn log_profile_cleanup_error(path: &Path, err: std::io::Error) {
    if err.kind() != std::io::ErrorKind::NotFound {
        tracing::warn!(target: "flashbrowse_bidi::launcher", profile = %path.display(), %err, "could not remove Firefox profile");
    }
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.as_std_mut().process_group(0);
}

/// Drop the inherit flag from this process's own standard handles before the
/// browser is spawned.
///
/// Windows only. The Rust standard library always passes bInheritHandles =
/// TRUE to CreateProcessW, so every inheritable handle of this process is
/// copied into the browser, including the write end of a pipe this process
/// writes to. When the browser outlives the CLI (a detached, persistent
/// session), it keeps that pipe open and a reader that waits for the end of
/// the output never sees it: 'flashbrowse --engine firefox open URL | cat'
/// hangs forever on Windows. Clearing HANDLE_FLAG_INHERIT on the three
/// standard handles removes the leak at its source.
///
/// The browser still gets the standard handles it is meant to have: the
/// standard library duplicates the handles it passes to the child with the
/// inherit flag set, independently of the flag on the parent's own copy.
///
/// This mirrors flashbrowse-cdp, which does the same for Chromium.
#[cfg(windows)]
fn protect_parent_stdio() -> std::io::Result<()> {
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use win_handles_sys::{set_handle_information, HandleFlags};

    fn clear_inherit(handle: impl AsHandle + AsRawHandle) -> std::io::Result<()> {
        let raw = handle.as_raw_handle();
        if raw.is_null() || raw as isize == -1 {
            return Ok(());
        }
        set_handle_information(handle, HandleFlags::INHERIT, HandleFlags::from_bits(0))
    }

    clear_inherit(std::io::stdin())?;
    clear_inherit(std::io::stdout())?;
    clear_inherit(std::io::stderr())
}

#[cfg(unix)]
fn kill_firefox_process_tree(pid: u32) -> std::io::Result<()> {
    let raw_pid = i32::try_from(pid)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err.to_string()))?;
    let process_id = rustix::process::Pid::from_raw(raw_pid).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Firefox process id must be positive",
        )
    })?;
    rustix::process::kill_process_group(process_id, rustix::process::Signal::KILL)
        .map_err(std::io::Error::from)
}

#[cfg(unix)]
fn kill_firefox_process_tree_without_panicking(pid: u32) {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return;
    };
    let Some(process_id) = rustix::process::Pid::from_raw(raw_pid) else {
        return;
    };
    let _ = rustix::process::kill_process_group(process_id, rustix::process::Signal::KILL);
}

#[cfg(windows)]
fn kill_firefox_process_tree(pid: u32) -> std::io::Result<()> {
    let status = StdCommand::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("taskkill returned {status}")))
    }
}

#[cfg(windows)]
fn kill_firefox_process_tree_without_panicking(pid: u32) {
    let _ = kill_firefox_process_tree(pid);
}

#[cfg(not(any(unix, windows)))]
fn kill_firefox_process_tree(_pid: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "stopping Firefox process trees is unsupported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn kill_firefox_process_tree_without_panicking(_pid: u32) {}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use super::{find_firefox, parse_bidi_ws_url, prepare_profile_prefs};
    use super::{managed_firefox_paths, managed_firefox_root};
    // Only the unix-gated tests below build launch options.
    #[cfg(unix)]
    use super::FirefoxLaunchOptions;

    fn test_dir(name: &str) -> PathBuf {
        let seq = super::PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-{name}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test directory");
        dir
    }

    #[test]
    fn find_firefox_err_when_missing() {
        let err = find_firefox(Some(&PathBuf::from("/nonexistent/firefox"))).unwrap_err();
        assert_eq!(err.searched, vec!["/nonexistent/firefox".to_string()]);
    }

    /// The managed candidates are the ones `flashbrowse setup --browser
    /// firefox` writes, so a managed install is discoverable without a flag.
    #[test]
    fn the_managed_candidates_live_under_the_managed_root() {
        let root = managed_firefox_root();
        assert!(root.ends_with("firefox"), "{}", root.display());
        let candidates = managed_firefox_paths();
        assert!(!candidates.is_empty());
        for candidate in &candidates {
            assert!(
                candidate.starts_with(&root),
                "a managed candidate must name the managed root: {}",
                candidate.display()
            );
        }
        assert!(candidates.contains(&root.join("firefox")));
    }

    #[test]
    fn parse_bidi_ws_url_extracts_and_appends_session() {
        assert_eq!(
            parse_bidi_ws_url("WebDriver BiDi listening on ws://127.0.0.1:41234"),
            Some("ws://127.0.0.1:41234/session".to_string())
        );
        assert_eq!(
            parse_bidi_ws_url("  WebDriver BiDi listening on ws://127.0.0.1:41234/session  "),
            Some("ws://127.0.0.1:41234/session".to_string())
        );
        assert_eq!(parse_bidi_ws_url("unrelated log line"), None);
    }

    #[test]
    fn caller_profile_preferences_are_never_modified() {
        let profile = test_dir("caller-profile");
        let user_js = profile.join("user.js");
        let original = b"user_pref(\"browser.startup.homepage\", \"https://custom.example/\");\n";
        std::fs::write(&user_js, original).expect("write caller preferences");
        prepare_profile_prefs(&profile, false).expect("prepare caller profile");
        assert_eq!(
            std::fs::read(&user_js).expect("read caller preferences"),
            original
        );

        let empty_profile = test_dir("empty-caller-profile");
        prepare_profile_prefs(&empty_profile, false).expect("prepare empty caller profile");
        assert!(!empty_profile.join("user.js").exists());
        let _ = std::fs::remove_dir_all(profile);
        let _ = std::fs::remove_dir_all(empty_profile);
    }

    #[test]
    fn temporary_profile_preferences_do_not_use_removed_protocol_pref() {
        let profile = test_dir("temporary-profile");
        prepare_profile_prefs(&profile, true).expect("prepare temporary profile");
        let prefs = std::fs::read_to_string(profile.join("user.js")).expect("read preferences");
        assert!(prefs.contains("browser.startup.homepage"));
        assert!(!prefs.contains("remote.active-protocols"));
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn remote_log_level_is_written_only_when_requested() {
        let plain = super::temp_profile_prefs(None);
        assert!(!plain.contains("remote.log.level"));

        let trace = super::temp_profile_prefs(Some("Trace"));
        assert!(trace.contains("user_pref(\"remote.log.level\", \"Trace\");"));
        assert!(trace.starts_with(super::TEMP_PROFILE_PREFS));
    }

    #[test]
    fn remote_log_level_accepts_only_known_names() {
        for level in super::REMOTE_LOG_LEVELS {
            assert_eq!(super::known_remote_log_level(level), Some(*level));
        }
        assert_eq!(super::known_remote_log_level("trace"), None);
        assert_eq!(super::known_remote_log_level("verbose"), None);
        assert_eq!(
            super::known_remote_log_level("Trace\"); user_pref(\"x"),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_startup_kills_the_process_group() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("startup-cancel");
        let marker = dir.join("orphan-ran");
        let started = dir.join("started");
        let descendant_ready = dir.join("descendant-ready");
        let release = dir.join("release");
        let script = dir.join("fake-firefox");
        // The descendant writes the marker only after the test creates the
        // release file, so a slow runner cannot fail the assertion by
        // cancelling late, and a descendant that outlives the kill still
        // writes the marker.
        let body = format!(
            "#!/bin/sh\ntouch '{}'\n(touch '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; touch '{}') >/dev/null 2>&1 &\nexec sleep 30\n",
            started.display(),
            descendant_ready.display(),
            release.display(),
            marker.display(),
        );
        std::fs::write(&script, body).expect("write fake Firefox");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("make fake Firefox executable");

        let launch = tokio::spawn(super::launch_firefox(FirefoxLaunchOptions {
            firefox_path: Some(script),
            ..FirefoxLaunchOptions::default()
        }));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !started.exists() || !descendant_ready.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fake Firefox started");
        launch.abort();
        let _ = launch.await;
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        std::fs::write(&release, b"").expect("release the descendant");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(
            !marker.exists(),
            "a Firefox descendant survived cancellation"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_startup_kills_descendants_before_returning() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("startup-failure");
        let marker = dir.join("orphan-ran");
        let script = dir.join("fake-firefox");
        let body = format!(
            "#!/bin/sh\n(sleep 1; touch '{}') >/dev/null 2>&1 &\nexit 1\n",
            marker.display()
        );
        std::fs::write(&script, body).expect("write fake Firefox");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("make fake Firefox executable");

        let result = super::launch_firefox(FirefoxLaunchOptions {
            firefox_path: Some(script),
            ..FirefoxLaunchOptions::default()
        })
        .await;
        assert!(
            result.is_err(),
            "fake Firefox should not expose a BiDi endpoint"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        assert!(
            !marker.exists(),
            "a Firefox descendant survived failed startup"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A wrapper script that never exits must not stall the version probe:
    /// `flashbrowse doctor` would otherwise hang on it forever. Multi-threaded
    /// so a regression fails the outer timeout instead of parking the only
    /// worker.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn firefox_version_gives_up_on_a_hanging_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("version-hang");
        let script = dir.join("fake-firefox");
        std::fs::write(&script, "#!/bin/sh\nsleep 60\n").expect("write fake Firefox");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("make fake Firefox executable");

        let version = tokio::time::timeout(
            std::time::Duration::from_secs(super::VERSION_PROBE_TIMEOUT_SECS + 20),
            super::firefox_version(&script),
        )
        .await
        .expect("the version probe must give up on a hanging binary instead of blocking");
        assert!(
            version.is_none(),
            "a hanging binary has no version: {version:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    const FAKE_STDOUT_CHILD_ENV: &str = "FLASHBROWSE_TEST_FAKE_STDOUT_CHILD";

    /// When the test binary is re-run with `FAKE_STDOUT_CHILD_ENV` set, this
    /// test acts as a child that writes far more than a pipe buffer to
    /// stdout. In the normal suite run it returns immediately.
    #[test]
    fn fake_firefox_stdout_writer() {
        if std::env::var(FAKE_STDOUT_CHILD_ENV).as_deref() != Ok("1") {
            return;
        }
        use std::io::Write;

        let mut stdout = std::io::stdout().lock();
        let chunk = [b'x'; 64 * 1024];
        for _ in 0..64 {
            stdout.write_all(&chunk).expect("write to stdout");
        }
        stdout.flush().expect("flush stdout");
    }

    /// A real child process that writes 4 MiB to stdout must not block: the
    /// launcher's stdio wiring gives it a pipe and the drain task consumes it
    /// while the test waits. Four MiB is far past any pipe buffer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_child_writing_more_than_a_pipe_buffer_to_stdout_does_not_block() {
        let exe = std::env::current_exe().expect("current test executable");
        let mut command = tokio::process::Command::new(exe);
        command
            .arg("--exact")
            .arg("launcher::tests::fake_firefox_stdout_writer")
            .arg("--nocapture")
            .env(FAKE_STDOUT_CHILD_ENV, "1");
        super::configure_firefox_stdio(&mut command);

        let mut child = command.spawn().expect("spawn the stdout-writing child");
        let stdout = child
            .stdout
            .take()
            .expect("configure_firefox_stdio must give the child a stdout pipe");
        let drain = super::spawn_stdout_drain(stdout);
        let stderr_drain = child.stderr.take().map(super::spawn_stdout_drain);

        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
            .await
            .expect("the child must not block writing to stdout")
            .expect("wait for the child");
        assert!(status.success(), "fake stdout child failed: {status:?}");
        tokio::time::timeout(std::time::Duration::from_secs(5), drain)
            .await
            .expect("the stdout drain must finish at EOF")
            .expect("join the stdout drain");
        if let Some(stderr_drain) = stderr_drain {
            tokio::time::timeout(std::time::Duration::from_secs(5), stderr_drain)
                .await
                .expect("the stderr drain must finish at EOF")
                .expect("join the stderr drain");
        }
    }

    /// Launching through the real path must drain a child that fills stdout
    /// before it prints its WebDriver BiDi endpoint. The child first verifies
    /// that stdout is a pipe on Linux, which catches a regression back to
    /// `Stdio::null()`.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn launch_firefox_drains_a_child_that_fills_stdout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("stdout-drain");
        let script = dir.join("fake-firefox");
        let body = r#"#!/bin/sh
if [ -r /proc/self/fd/1 ]; then
  case "$(readlink /proc/self/fd/1)" in
    pipe:*) ;;
    *) echo "stdout is not a pipe" >&2; exit 3 ;;
  esac
fi
dd if=/dev/zero bs=1024 count=2048 2>/dev/null
echo "WebDriver BiDi listening on ws://127.0.0.1:41234" >&2
sleep 30
"#;
        std::fs::write(&script, body).expect("write fake Firefox");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("make fake Firefox executable");

        let launched = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::launch_firefox(FirefoxLaunchOptions {
                firefox_path: Some(script),
                ..FirefoxLaunchOptions::default()
            }),
        )
        .await
        .expect("the launch must not wait on a full stdout pipe");
        let mut process = launched.expect("the launch must succeed with a drained stdout");
        assert!(
            process
                .stderr_tail()
                .contains("WebDriver BiDi listening on ws://127.0.0.1:41234"),
            "the endpoint line must be in the stderr tail: {}",
            process.stderr_tail()
        );
        process.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
