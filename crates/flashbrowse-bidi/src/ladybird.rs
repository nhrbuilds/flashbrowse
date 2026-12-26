//! Discover, launch and manage a Ladybird WebDriver service with WebDriver BiDi.
//!
//! Ladybird has no BiDi-only sessions. Its WebDriver service (`ladybird-driver`)
//! creates a classic WebDriver session, and a session that asks for the
//! `webSocketUrl` capability is given a per-session BiDi endpoint on the
//! loopback address. `session.new` is refused on that endpoint, so the session
//! is created here over classic HTTP and the BiDi socket is opened against the
//! URL the service returned.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

use crate::error::{BidiError, LadybirdNotAvailable};
use crate::transport::BidiClient;

/// How long the service is given to listen and to answer one classic request.
const SERVICE_TIMEOUT: Duration = Duration::from_secs(30);
/// How much of the service's stderr is kept for a failure message.
const STDERR_TAIL_BYTES: usize = 8 * 1024;
/// The classic session body: a BiDi endpoint, and no window.
const SESSION_BODY: &str =
    r#"{"capabilities":{"alwaysMatch":{"webSocketUrl":true,"ladybird:headless":true}}}"#;

/// Options for launching a managed Ladybird WebDriver service.
#[derive(Debug, Clone)]
pub struct LadybirdLaunchOptions {
    /// Explicit `ladybird-driver` path. `LADYBIRD_PATH`, the managed install
    /// and `PATH` are tried when this is `None`.
    pub driver_path: Option<PathBuf>,
    /// Opt-in: start the service with `--disable-sandbox`. The sandbox stays
    /// on unless a container needs it off.
    pub no_sandbox: bool,
    /// Directory the browser writes downloads into (`XDG_DOWNLOAD_DIR`).
    pub download_dir: PathBuf,
}

/// Handle to a running flashbrowse-managed Ladybird WebDriver service.
///
/// Holds the classic session it created, so [`LadybirdProcess::shutdown`]
/// deletes that session and stops the service.
pub struct LadybirdProcess {
    child: Option<Child>,
    port: u16,
    session_id: String,
    ws_url: String,
    capabilities: serde_json::Value,
    driver_path: PathBuf,
    runtime_dir: PathBuf,
    owned_runtime_dir: bool,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
}

impl LadybirdProcess {
    /// The per-session WebDriver BiDi endpoint
    /// (`ws://127.0.0.1:<port>/session/<id>`).
    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    /// The classic session id the service minted.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The capabilities the service reported for the session.
    pub fn capabilities(&self) -> &serde_json::Value {
        &self.capabilities
    }

    /// Resolved `ladybird-driver` path.
    pub fn driver_path(&self) -> &PathBuf {
        &self.driver_path
    }

    /// The `XDG_RUNTIME_DIR` the service was started with.
    pub fn runtime_dir(&self) -> &PathBuf {
        &self.runtime_dir
    }

    /// OS process id of the service.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|child| child.id())
    }

    /// The last 8 KiB the service wrote to stderr, trimmed.
    pub fn stderr_tail(&self) -> String {
        let Ok(buf) = self.stderr_tail.lock() else {
            return String::new();
        };
        String::from_utf8_lossy(&buf).trim_end().to_string()
    }

    /// Delete the classic session, which closes its browser.
    pub async fn delete_session(&self) -> Result<(), BidiError> {
        let path = format!("/session/{}", self.session_id);
        let (status, body) = classic_request(self.port, "DELETE", &path, None).await?;
        if status != 200 {
            return Err(BidiError::LadybirdService(format!(
                "DELETE {path} answered {status}: {}",
                summarize(&body)
            )));
        }
        Ok(())
    }

    /// Delete the session, stop the service and remove the runtime directory.
    pub async fn shutdown(&mut self) {
        if let Err(error) = self.delete_session().await {
            tracing::warn!(target: "flashbrowse_bidi::ladybird", %error, "could not delete the Ladybird session");
        }
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            let _ = child.start_kill();
            if tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .is_err()
            {
                tracing::warn!(target: "flashbrowse_bidi::ladybird", pid = child.id(), "the Ladybird WebDriver service did not stop within 5 seconds");
            }
            kill_service_tree(pid);
        }
        if std::mem::take(&mut self.owned_runtime_dir) {
            let _ = std::fs::remove_dir_all(&self.runtime_dir);
        }
    }

    /// Keep the service and its session alive for a later attach.
    ///
    /// The caller owns the child from here: a persistent session leaves the
    /// service running and the next process attaches to the same endpoint.
    pub fn detach(mut self) -> Option<(Child, PathBuf)> {
        self.owned_runtime_dir = false;
        let child = self.child.take();
        child.map(|child| (child, self.runtime_dir.clone()))
    }
}

impl Drop for LadybirdProcess {
    /// A process that is dropped without `shutdown` still stops its browser:
    /// a browser left behind keeps a profile, a socket and memory alive for
    /// the rest of the run.
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            stop_service_now(&mut child);
        }
        if std::mem::take(&mut self.owned_runtime_dir) {
            let _ = std::fs::remove_dir_all(&self.runtime_dir);
        }
    }
}

/// Stop the service and every process it started.
fn stop_service_now(child: &mut Child) {
    let pid = child.id();
    let _ = child.start_kill();
    kill_service_tree(pid);
}

/// Signal the service's process group, which is where its browser lives.
#[cfg(unix)]
fn kill_service_tree(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let Ok(raw_pid) = i32::try_from(pid) else {
        return;
    };
    let Some(process_id) = rustix::process::Pid::from_raw(raw_pid) else {
        return;
    };
    let _ = rustix::process::kill_process_group(process_id, rustix::process::Signal::KILL);
}

#[cfg(not(unix))]
fn kill_service_tree(_pid: Option<u32>) {}

/// Resolve `ladybird-driver` from an explicit path, `LADYBIRD_PATH`, the
/// managed install, or `PATH`.
pub fn find_ladybird_driver(explicit: Option<&PathBuf>) -> Result<PathBuf, LadybirdNotAvailable> {
    let mut searched = Vec::new();
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.clone());
        }
        searched.push(path.display().to_string());
    }
    if let Ok(env_path) = std::env::var("LADYBIRD_PATH") {
        if !env_path.is_empty() {
            let path = PathBuf::from(&env_path);
            if path.is_file() {
                return Ok(path);
            }
            searched.push(env_path);
        }
    }
    if let Some(managed) = managed_driver_path() {
        if managed.is_file() {
            return Ok(managed);
        }
        searched.push(managed.display().to_string());
    }
    if let Ok(found) = which::which("ladybird-driver") {
        return Ok(found);
    }
    searched.push("ladybird-driver on PATH".to_string());
    Err(LadybirdNotAvailable { searched })
}

/// The managed install path.
///
/// Deliberately a local copy of the cache-dir rule rather than an import of
/// the setup module: the installer that owns that module is maintained
/// separately, and this crate must not depend on it.
fn managed_driver_path() -> Option<PathBuf> {
    let xdg = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let cache =
        xdg.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(
        cache
            .join("flashbrowse")
            .join("ladybird")
            .join("squashfs-root")
            .join("usr")
            .join("bin")
            .join("ladybird-driver"),
    )
}

/// Start the service, create a classic session with a BiDi endpoint, and
/// connect to that endpoint.
pub async fn launch_connected_ladybird(
    options: LadybirdLaunchOptions,
) -> Result<(LadybirdProcess, BidiClient), BidiError> {
    crate::runtime::run(launch_connected_ladybird_inner(options)).await?
}

async fn launch_connected_ladybird_inner(
    options: LadybirdLaunchOptions,
) -> Result<(LadybirdProcess, BidiClient), BidiError> {
    crate::transport::require_runtime()?;
    let driver_path = find_ladybird_driver(options.driver_path.as_ref())?;
    let port = free_port()?;
    let runtime_dir = create_runtime_dir()?;
    std::fs::create_dir_all(&options.download_dir)?;

    let mut command = Command::new(&driver_path);
    command
        .arg("--headless")
        .arg("--listen-address")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("XDG_DOWNLOAD_DIR", &options.download_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if options.no_sandbox {
        command.arg("--disable-sandbox");
    }
    // The service starts the browser as a child of its own. Its own process
    // group is what lets a failure path stop both without touching this
    // process's group.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|source| BidiError::LadybirdSpawnFailed {
            path: driver_path.clone(),
            source,
        })?;

    // Both pipes are drained for the life of the service: a service that
    // filled one would block, and a blocked service never answers.
    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    if let Some(stdout) = child.stdout.take() {
        let _ = crate::runtime::spawn(drain(stdout, None));
    }
    if let Some(stderr) = child.stderr.take() {
        let _ = crate::runtime::spawn(drain(stderr, Some(Arc::clone(&stderr_tail))));
    }

    if let Err(error) = wait_for_service(&mut child, port, &stderr_tail).await {
        stop_service_now(&mut child);
        let _ = std::fs::remove_dir_all(&runtime_dir);
        return Err(error);
    }

    let created = match create_session(port).await {
        Ok(created) => created,
        Err(error) => {
            stop_service_now(&mut child);
            let _ = std::fs::remove_dir_all(&runtime_dir);
            // The service's own log is where a browser that never reached the
            // session socket says so.
            return Err(BidiError::LadybirdService(format!(
                "{error}; service stderr: {}",
                format_stderr(None, &stderr_tail)
            )));
        }
    };

    let mut process = LadybirdProcess {
        child: Some(child),
        port,
        session_id: created.session_id,
        ws_url: created.ws_url,
        capabilities: created.capabilities,
        driver_path,
        runtime_dir,
        owned_runtime_dir: true,
        stderr_tail,
    };
    match BidiClient::connect(process.ws_url()).await {
        Ok(client) => Ok((process, client)),
        Err(error) => {
            process.shutdown().await;
            Err(error)
        }
    }
}

struct CreatedSession {
    session_id: String,
    ws_url: String,
    capabilities: serde_json::Value,
}

async fn create_session(port: u16) -> Result<CreatedSession, BidiError> {
    let (status, body) = classic_request(port, "POST", "/session", Some(SESSION_BODY)).await?;
    if status != 200 {
        return Err(BidiError::LadybirdService(format!(
            "POST /session answered {status}: {}",
            summarize(&body)
        )));
    }
    let parsed: serde_json::Value = serde_json::from_str(&body)?;
    let value = parsed
        .get("value")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let session_id = value
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let capabilities = value
        .get("capabilities")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let ws_url = capabilities
        .get("webSocketUrl")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    match (session_id, ws_url) {
        (Some(session_id), Some(ws_url)) => Ok(CreatedSession {
            session_id,
            ws_url,
            capabilities,
        }),
        _ => Err(BidiError::LadybirdService(format!(
            "POST /session did not return a session id and a webSocketUrl: {}",
            summarize(&body)
        ))),
    }
}

async fn wait_for_service(
    child: &mut Child,
    port: u16,
    stderr_tail: &Arc<Mutex<Vec<u8>>>,
) -> Result<(), BidiError> {
    let now = tokio::time::Instant::now();
    let deadline = now.checked_add(SERVICE_TIMEOUT).unwrap_or(now);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(BidiError::LadybirdLaunchTimeout {
                port,
                seconds: SERVICE_TIMEOUT.as_secs(),
                stderr: format_stderr(status.code(), stderr_tail),
            });
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(BidiError::LadybirdLaunchTimeout {
                port,
                seconds: SERVICE_TIMEOUT.as_secs(),
                stderr: format_stderr(None, stderr_tail),
            });
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn format_stderr(code: Option<i32>, stderr_tail: &Arc<Mutex<Vec<u8>>>) -> String {
    let tail = stderr_tail
        .lock()
        .map(|buf| String::from_utf8_lossy(&buf).trim_end().to_string())
        .unwrap_or_default();
    if tail.is_empty() {
        return String::new();
    }
    match code {
        Some(code) => format!(" (the service exited with code {code}; stderr: {tail})"),
        None => format!(" (stderr: {tail})"),
    }
}

async fn drain<R>(reader: R, tail: Option<Arc<Mutex<Vec<u8>>>>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Some(tail) = tail.as_ref() else {
            continue;
        };
        if let Ok(mut buf) = tail.lock() {
            buf.extend_from_slice(line.as_bytes());
            buf.push(b'\n');
            if buf.len() > STDERR_TAIL_BYTES {
                let excess = buf.len().saturating_sub(STDERR_TAIL_BYTES);
                buf.drain(..excess);
            }
        }
    }
}

fn free_port() -> Result<u16, BidiError> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// A private runtime directory for the service.
///
/// Ladybird's WebDriver service creates its session socket under
/// `XDG_RUNTIME_DIR`, and a directory it cannot create is a startup failure.
/// The browser connects to that socket by path, so the directory name is
/// short on purpose: a path that does not fit in a `sockaddr_un` leaves the
/// browser unable to reach the service, and the service then never answers
/// `POST /session`.
fn create_runtime_dir() -> Result<PathBuf, BidiError> {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!(
        "fb-lb-{}-{:x}",
        std::process::id(),
        unique & 0xffff_ffff
    ));
    std::fs::create_dir_all(&dir)?;
    set_private_permissions(&dir)?;
    check_socket_path_budget(&dir)?;
    Ok(dir)
}

/// Longest path a Unix domain socket can carry, without its terminating NUL.
#[cfg(unix)]
const SOCKET_PATH_MAX: usize = 107;
/// What the service appends to the runtime directory for a session socket:
/// `/webdriver/session_<pid>_<uuid>`, with a ten digit process id and a 36
/// character uuid.
#[cfg(unix)]
const SOCKET_SUFFIX_MAX: usize = 66;

#[cfg(unix)]
fn check_socket_path_budget(dir: &Path) -> Result<(), BidiError> {
    let length = dir.to_string_lossy().len();
    if length.saturating_add(SOCKET_SUFFIX_MAX) > SOCKET_PATH_MAX {
        return Err(BidiError::LadybirdService(format!(
            "the runtime directory {} is {length} bytes long, which leaves no room for a session socket",
            dir.display()
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_socket_path_budget(_dir: &Path) -> Result<(), BidiError> {
    Ok(())
}

#[cfg(unix)]
fn set_private_permissions(dir: &Path) -> Result<(), BidiError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_permissions(_dir: &Path) -> Result<(), BidiError> {
    Ok(())
}

/// One classic WebDriver request over loopback HTTP/1.1.
///
/// The connection is closed after the response, so the body is read to the
/// end of the stream.
async fn classic_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String), BidiError> {
    let mut stream = tokio::time::timeout(SERVICE_TIMEOUT, TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|_| {
            BidiError::LadybirdService(format!(
                "timed out connecting to the WebDriver service on port {port}"
            ))
        })?
        .map_err(|error| {
            BidiError::LadybirdService(format!(
                "cannot reach the WebDriver service on port {port}: {error}"
            ))
        })?;
    let payload = body.unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let raw = read_response(&mut stream, method, path).await?;
    parse_http_response(&raw)
}

/// Read a response up to its own framing.
///
/// The service keeps the connection open after answering, even when the
/// request asked it to close, so waiting for the end of the stream waits for
/// a close that never comes.
async fn read_response(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
) -> Result<Vec<u8>, BidiError> {
    let mut raw = Vec::new();
    let mut chunk = vec![0_u8; 8 * 1024];
    let now = tokio::time::Instant::now();
    let deadline = now.checked_add(SERVICE_TIMEOUT).unwrap_or(now);
    loop {
        if response_complete(&raw) {
            return Ok(raw);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(BidiError::LadybirdService(format!(
                "the WebDriver service did not answer {method} {path} in time"
            )));
        }
        let remaining = deadline.saturating_duration_since(now);
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => return Ok(raw),
            Ok(Ok(read)) => {
                if let Some(part) = chunk.get(..read) {
                    raw.extend_from_slice(part);
                }
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {
                return Err(BidiError::LadybirdService(format!(
                    "the WebDriver service did not answer {method} {path} in time"
                )));
            }
        }
    }
}

/// Whether the bytes read so far hold a whole response.
fn response_complete(raw: &[u8]) -> bool {
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(raw.get(..split).unwrap_or_default()).to_ascii_lowercase();
    let body = raw.get(split.saturating_add(4)..).unwrap_or_default();
    if head
        .lines()
        .any(|line| line.starts_with("transfer-encoding:") && line.contains("chunked"))
    {
        return chunked_complete(body);
    }
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());
    if matches!(status, Some(204) | Some(304)) {
        return true;
    }
    match head
        .lines()
        .find(|line| line.starts_with("content-length:"))
        .and_then(|line| line.split(':').nth(1))
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        Some(length) => body.len() >= length,
        None => false,
    }
}

/// Whether a chunked body has reached its terminating zero-size chunk.
fn chunked_complete(body: &[u8]) -> bool {
    let mut rest = body;
    loop {
        let Some(line_end) = rest.iter().position(|byte| *byte == b'\n') else {
            return false;
        };
        let line = rest.get(..line_end).unwrap_or_default();
        let size_text = String::from_utf8_lossy(line);
        let size_hex = size_text.trim().split(';').next().unwrap_or_default();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            return false;
        };
        let after = rest.get(line_end.saturating_add(1)..).unwrap_or_default();
        if size == 0 {
            return true;
        }
        let next = size.saturating_add(2);
        if after.len() < next {
            return false;
        }
        rest = after.get(next..).unwrap_or_default();
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String), BidiError> {
    let text = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| {
        BidiError::LadybirdService(
            "the WebDriver service sent a response without a header block".to_string(),
        )
    })?;
    let status_line = head.lines().next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            BidiError::LadybirdService(format!(
                "the WebDriver service sent an unreadable status line: {status_line}"
            ))
        })?;
    let chunked = head.lines().skip(1).any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body = if chunked {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok((status, body))
}

/// Decode a chunked body. An unreadable chunk ends the body rather than
/// failing the call: the status line already said what happened.
fn dechunk(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rest) = bytes.get(cursor..) else {
            break;
        };
        let Some(line_end) = rest.iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let size_text = String::from_utf8_lossy(rest.get(..line_end).unwrap_or_default());
        let size_hex = size_text.trim().split(';').next().unwrap_or_default();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = cursor.saturating_add(line_end).saturating_add(1);
        let end = start.saturating_add(size);
        let Some(chunk) = bytes.get(start..end) else {
            break;
        };
        out.extend_from_slice(chunk);
        // Every chunk but the last one is followed by its own line break.
        cursor = end.saturating_add(2);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A short, single-line form of a response body for an error message.
fn summarize(body: &str) -> String {
    const MAX: usize = 300;
    let trimmed = body.trim();
    if trimmed.len() <= MAX {
        return trimmed.to_string();
    }
    let mut end = MAX;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}...", trimmed.get(..end).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::{chunked_complete, dechunk, parse_http_response, response_complete, summarize};

    #[test]
    fn a_content_length_response_keeps_its_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\n\r\n{\"value\":true}";
        let (status, body) = parse_http_response(raw).expect("parse");
        assert_eq!(status, 200);
        assert_eq!(body, "{\"value\":true}");
    }

    #[test]
    fn a_chunked_response_is_decoded() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(raw).expect("parse");
        assert_eq!(status, 200);
        assert_eq!(body, "hello world");
    }

    #[test]
    fn a_chunk_size_with_an_extension_is_read() {
        assert_eq!(dechunk("4;name=value\r\nabcd\r\n0\r\n\r\n"), "abcd");
    }

    #[test]
    fn an_unreadable_status_line_is_an_error() {
        assert!(parse_http_response(b"not http\r\n\r\n").is_err());
    }

    #[test]
    fn a_kept_open_response_is_complete_at_its_content_length() {
        let complete = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert!(response_complete(complete));
        let partial = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhel";
        assert!(!response_complete(partial));
        assert!(!response_complete(b"HTTP/1.1 200 OK\r\nContent-Len"));
    }

    #[test]
    fn a_chunked_response_is_complete_at_its_last_chunk() {
        assert!(chunked_complete(b"5\r\nhello\r\n0\r\n\r\n"));
        assert!(chunked_complete(b"4;name=value\r\nabcd\r\n0\r\n\r\n"));
        assert!(!chunked_complete(b"5\r\nhello\r\n"));
        assert!(!chunked_complete(b"5\r\nhel"));
        assert!(!chunked_complete(b"5"));
    }

    #[test]
    fn a_long_body_is_summarized_on_a_char_boundary() {
        let body = "é".repeat(400);
        let short = summarize(&body);
        assert!(short.ends_with("..."));
        assert!(short.len() <= 303);
    }
}
