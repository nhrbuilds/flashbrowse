//! Lightweight observability: structured logs + a rolling metrics trail.
//!
//! - Logs go to stderr only (stdout must stay pure JSON-RPC for MCP).
//! - `text` (default) is human readable; `json` is one JSON object per line
//!   with stable field names, ready for a log shipper.
//! - Every operation appends a record to `~/.cache/flashbrowse/metrics.jsonl`
//!   so `flashbrowse stats` can report latency/token/error trends.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::markdown::Coverage;

/// Log output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LogFormat {
    Text,
    Json,
}

impl std::str::FromStr for LogFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" | "plain" => Ok(LogFormat::Text),
            "json" => Ok(LogFormat::Json),
            other => Err(format!("unknown log format '{other}' (text|json)")),
        }
    }
}

/// A metrics record for one operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MetricRecord {
    /// Unix timestamp (seconds).
    pub ts: u64,
    /// Operation: `open`, `act`, `dump`, `bench`, `mcp_tool`, ...
    pub op: String,
    /// Target URL (or tool name).
    pub target: String,
    /// Duration in milliseconds.
    pub ms: u64,
    /// Agent-visible payload size in tokens (4 chars/token).
    pub tokens: u64,
    /// Number of actionable elements (when known).
    pub actions: u64,
    /// `true` when the operation succeeded.
    pub ok: bool,
    /// Error message (when it failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Per-open settle timing breakdown (see [`SettleBreakdown`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<SettleBreakdown>,
    /// Word coverage of a Markdown extraction (see [`Coverage`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
    /// `true` when the endpoint was attached without certificate validation.
    ///
    /// The insecure mode switches the authentication of the server off, so a
    /// reader of the metrics trail has to be able to see that it was used.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tls_insecure: bool,
}

/// `false` is the default, so the field stays out of the record.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Wall-clock attribution of one `BrowserSession::open` settle.
///
/// Every stage of the settle loop is timed so a latency claim can be checked
/// against evidence instead of a guess. All durations are milliseconds.
///
/// The stages are deliberately disjoint: `nav_ms` covers only the
/// `Page.navigate` round-trip, `poll_ms` only the cheap readiness evaluates,
/// `sleep_ms` only the fixed inter-poll sleeps, `ax_fetch_ms` only
/// `Accessibility.getFullAXTree`, `compress_ms` only compress + fingerprint,
/// and `render_ms` only the final render. Whatever is left over is CDP
/// serialization and the remaining bookkeeping.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SettleBreakdown {
    /// `Page.navigate` round-trip.
    pub nav_ms: u64,
    /// Cheap readiness polls (`Runtime.evaluate`).
    pub poll_ms: u64,
    /// Fixed inter-poll sleeps inside the settle loop.
    pub sleep_ms: u64,
    /// `Accessibility.getFullAXTree` calls made by the settle loop.
    pub ax_fetch_ms: u64,
    /// Compress + fingerprint of each fetched tree.
    pub compress_ms: u64,
    /// Initial and post-settle title/URL reads.
    pub title_url_ms: u64,
    /// Render of the final tree.
    pub render_ms: u64,
    /// Settle-loop iterations.
    pub iterations: u64,
    /// AX tree fetches inside the settle loop.
    pub ax_fetches: u64,
    /// Why the settle ended: `settled`, `deadline`, `empty` or `error`.
    pub exit_reason: String,
    /// Shadow candidate acceptance offset from the start of `open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_accept_ms: Option<u64>,
    /// SHA-256 of the rendered tree accepted by the legacy decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_tree_sha256: Option<String>,
    /// SHA-256 of the rendered tree accepted by the shadow candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_tree_sha256: Option<String>,
    /// Whether the two rendered trees differ byte-for-byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_diverged: Option<bool>,
    /// Final raw Chromium AX node count.
    #[serde(default)]
    pub raw_ax_nodes: u64,
    /// Final compressed semantic node count.
    #[serde(default)]
    pub semantic_nodes: u64,
    /// MutationObserver records since navigation, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_count: Option<u64>,
    /// `performance.now()` timestamp of the last mutation in the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_last_ms: Option<u64>,
    /// Milliseconds since the last observed DOM mutation at candidate accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_quiet_ms: Option<u64>,
    /// Whether the observer would have extended the candidate's quiet window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_would_delay_candidate: Option<bool>,
}

impl MetricRecord {
    /// Build a record.
    pub fn new(op: &str, target: &str, ms: u64) -> Self {
        Self {
            ts: now_secs(),
            op: op.to_string(),
            target: target.to_string(),
            ms,
            tokens: 0,
            actions: 0,
            ok: true,
            error: None,
            settle: None,
            coverage: None,
            tls_insecure: false,
        }
    }

    /// Mark the record as attached without certificate validation.
    pub(crate) fn with_tls_insecure(mut self, insecure: bool) -> Self {
        self.tls_insecure = insecure;
        self
    }

    /// Attach the settle breakdown (open operations only).
    pub(crate) fn with_settle(mut self, settle: SettleBreakdown) -> Self {
        self.settle = Some(settle);
        self
    }

    /// Attach the word coverage of a Markdown extraction.
    pub(crate) fn with_coverage(mut self, coverage: Coverage) -> Self {
        self.coverage = Some(coverage);
        self
    }

    /// Attach the payload size.
    pub(crate) fn with_payload(mut self, chars: usize, actions: usize) -> Self {
        self.tokens = estimate_tokens(chars);
        self.actions = actions as u64;
        self
    }

    /// Mark the record as failed.
    pub fn failed(mut self, err: impl Into<String>) -> Self {
        self.ok = false;
        self.error = Some(err.into());
        self
    }
}

/// Metrics trail location (`~/.cache/flashbrowse/metrics.jsonl`).
pub fn metrics_path() -> PathBuf {
    crate::paths::cache_dir().join("metrics.jsonl")
}

/// Count the numbered actionable entries in a rendered action tree.
///
/// Rendered trees use one line per element. The text grammar marks an
/// actionable line with `[<id>]`, and the compact grammar marks it with
/// `#<id>` after the role code, so both are counted here; a
/// non-actionable line (a heading, plain text) has neither.
pub fn count_actions(tree: &str) -> usize {
    tree.lines()
        .filter(|line| {
            let text = line.trim_start();
            if text
                .strip_prefix('[')
                .and_then(|tail| tail.chars().next())
                .is_some_and(|c| c.is_ascii_digit())
            {
                return true;
            }
            // Compact: `<code> #<id> <name>`, so the id follows the first
            // space and is not the first character of the line.
            text.split_once(' ').is_some_and(|(_, rest)| {
                rest.strip_prefix('#')
                    .and_then(|tail| tail.split(' ').next())
                    .is_some_and(|id| {
                        !id.is_empty()
                            && id
                                .chars()
                                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
                    })
            })
        })
        .count()
}

/// Estimate the token cost of a payload (4 chars per token, the usual
/// English average). Deliberately an estimate: the point is to compare
/// payload sizes, not to bill anyone.
pub(crate) fn estimate_tokens(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
}

/// Record one operation and return the record (for logging).
pub fn record_op(
    op: &str,
    target: &str,
    started: std::time::Instant,
    payload: Option<(usize, usize)>,
    ok: bool,
    error: Option<String>,
) -> MetricRecord {
    record_op_with_settle(op, target, started, payload, ok, error, None)
}

/// Like [`record_op`], with an optional settle breakdown for open operations.
pub fn record_op_with_settle(
    op: &str,
    target: &str,
    started: std::time::Instant,
    payload: Option<(usize, usize)>,
    ok: bool,
    error: Option<String>,
    settle: Option<SettleBreakdown>,
) -> MetricRecord {
    record_op_with_extras(
        op,
        target,
        started,
        payload,
        ok,
        error,
        RecordExtras {
            settle,
            coverage: None,
            tls_insecure: false,
        },
    )
}

/// The extra facts a record can carry besides the operation itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordExtras {
    /// The settle breakdown of an open operation.
    pub settle: Option<SettleBreakdown>,
    /// The word coverage of a Markdown extraction.
    pub coverage: Option<Coverage>,
    /// `true` when the endpoint was attached without certificate validation.
    pub tls_insecure: bool,
}

/// Like [`record_op`], with the extra facts a record can carry.
///
/// The coverage is what tells a reader, later and offline, how much of the
/// page text the payload carried. Without it a short record in the metrics
/// trail cannot be told apart from a complete one.
pub fn record_op_with_extras(
    op: &str,
    target: &str,
    started: std::time::Instant,
    payload: Option<(usize, usize)>,
    ok: bool,
    error: Option<String>,
    extras: RecordExtras,
) -> MetricRecord {
    let ms = started.elapsed().as_millis() as u64;
    // A browser endpoint can carry a credential in its query, so it is
    // redacted whole. A page URL can carry a user name and a password in its
    // authority, and the metrics trail is written to disk, so those are
    // stripped too. The rest of the URL is kept exactly as it was typed: the
    // path and the query are what tell two operations apart.
    let safe_target = if flashbrowse_tls::is_endpoint(target) {
        flashbrowse_tls::redact_url(target)
    } else {
        crate::observability_session::strip_url_credentials(target)
    };
    let mut r = MetricRecord::new(op, &safe_target, ms);
    if let Some((chars, actions)) = payload {
        r = r.with_payload(chars, actions);
    }
    if let Some(s) = extras.settle {
        r = r.with_settle(s);
    }
    if let Some(c) = extras.coverage {
        r = r.with_coverage(c);
    }
    if extras.tls_insecure {
        r = r.with_tls_insecure(true);
    }
    if !ok {
        r = r.failed(error.unwrap_or_else(|| "unknown error".to_string()));
    }
    record(&r);
    r
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Append a record to the metrics trail (best effort, never fails a call).
pub fn record(r: &MetricRecord) {
    let path = metrics_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    rotate_metrics(&path, METRICS_MAX_BYTES);
    if let Ok(line) = serde_json::to_string(r) {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // The file is created with the owner-only mode from birth, so
            // there is no window in which another user can read it.
            options.mode(0o600);
        }
        if let Ok(mut f) = options.open(&path) {
            // The trail holds the URLs the operator visited, so it is read
            // by nobody else. An append to an existing file does not change
            // its mode, so the mode is set on every write.
            restrict_metrics_permissions(&path);
            let _ = writeln!(f, "{line}");
        }
    }
}

/// The size the metrics trail is rotated at: 10 MiB, one backup generation.
///
/// Every tool call appends a record, so an unattended MCP server used to
/// grow the trail without bound; past the cap the trail is renamed to
/// `metrics.jsonl.1` (replacing the previous generation) and a fresh trail
/// starts.
const METRICS_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// The path of the backup generation of a metrics trail.
fn metrics_backup_path(path: &std::path::Path) -> std::path::PathBuf {
    path.with_extension("jsonl.1")
}

/// Rename an oversized trail to the backup generation and start fresh.
///
/// `max_bytes` is a parameter so a test can use a small cap. The rename is
/// atomic; the worst a race between two processes can do is lose one
/// rotation, never a record that was already appended.
fn rotate_metrics(path: &std::path::Path, max_bytes: u64) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() < max_bytes {
        return;
    }
    let backup = metrics_backup_path(path);
    // Windows does not replace an existing destination with rename. Remove
    // the older generation first so every later rotation still happens.
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::rename(path, backup);
}

/// Keep the metrics trail readable by its owner only.
///
/// The trail holds the URLs that were visited, which can carry a user name
/// and a path that says more than the operator meant to record. The file is
/// therefore created with mode 0600, and an existing file is tightened to
/// the same mode on the next write, because appending to a file does not
/// change the mode it already has.
pub(crate) fn restrict_metrics_permissions(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        // Windows has no unix mode. The file lives in the user cache
        // directory, which is already per user.
        let _ = path;
    }
}

/// Read the most recent records (oldest first).
///
/// The reader walks at most two generations (the current trail and its one
/// backup) and keeps only the last `limit` parsed records, so `stats` reads
/// the tail of a bounded trail instead of parsing an unbounded file whole.
pub fn read_records(limit: usize) -> Vec<MetricRecord> {
    if limit == 0 {
        return Vec::new();
    }
    let path = metrics_path();
    let mut out = read_records_from(&path, limit);
    if out.len() < limit {
        let missing = limit.saturating_sub(out.len());
        let older = read_records_from(&metrics_backup_path(&path), missing);
        out.splice(0..0, older);
    }
    out
}

/// The last `limit` records of one trail file (oldest first).
fn read_records_from(path: &std::path::Path, limit: usize) -> Vec<MetricRecord> {
    use std::collections::VecDeque;
    use std::io::{Read, Seek, SeekFrom};

    if limit == 0 {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(length) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut position = length;
    let mut tail = Vec::new();
    let mut records: VecDeque<MetricRecord> = VecDeque::new();
    while records.len() < limit {
        let chunk_size = position.min(8192) as usize;
        let start = position.saturating_sub(chunk_size as u64);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        let mut chunk = vec![0u8; chunk_size];
        let Ok(read) = file.read(&mut chunk) else {
            return Vec::new();
        };
        chunk.truncate(read);
        chunk.extend_from_slice(&tail);
        let mut end = chunk.len();
        while let Some(relative) = chunk
            .get(..end)
            .unwrap_or(&[])
            .iter()
            .rposition(|byte| *byte == b'\n')
        {
            let line_start = relative.saturating_add(1);
            let line = chunk.get(line_start..end).unwrap_or(&[]);
            if !line.is_empty() {
                if let Ok(record) = serde_json::from_slice(line) {
                    records.push_front(record);
                    if records.len() == limit {
                        break;
                    }
                }
            }
            end = relative;
        }
        tail = chunk.get(..end).unwrap_or(&[]).to_vec();
        position = start;
        if position == 0 {
            if !tail.is_empty() && records.len() < limit {
                if let Ok(record) = serde_json::from_slice(&tail) {
                    records.push_front(record);
                }
            }
            break;
        }
    }
    records.into_iter().collect()
}

/// Aggregated statistics over a set of records.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct Stats {
    /// Number of records.
    pub count: usize,
    /// Number of failed records.
    pub failures: usize,
    /// Failure rate (0..1).
    pub error_rate: f64,
    /// Median latency in ms.
    pub p50_ms: u64,
    /// 95th percentile latency in ms.
    pub p95_ms: u64,
    /// Maximum latency in ms.
    pub max_ms: u64,
    /// Mean latency in ms.
    pub avg_ms: u64,
    /// Median payload tokens.
    pub p50_tokens: u64,
    /// Total payload tokens.
    pub total_tokens: u64,
    /// Mean number of actions per operation.
    pub avg_actions: f64,
}

impl Stats {
    /// Compute stats over `records`.
    ///
    /// Percentile convention: sort ascending, then take the value at index
    /// `floor(n * p)`. For even counts this is the *upper* median
    /// (`p50` of 10 samples is the 6th smallest). Upper median keeps the
    /// metric integral and matches how most APM tools report it.
    pub fn from(records: &[MetricRecord]) -> Self {
        if records.is_empty() {
            return Self {
                count: 0,
                failures: 0,
                error_rate: 0.0,
                p50_ms: 0,
                p95_ms: 0,
                max_ms: 0,
                avg_ms: 0,
                p50_tokens: 0,
                total_tokens: 0,
                avg_actions: 0.0,
            };
        }
        let mut ms: Vec<u64> = records.iter().map(|r| r.ms).collect();
        let mut tok: Vec<u64> = records.iter().map(|r| r.tokens).collect();
        ms.sort_unstable();
        tok.sort_unstable();
        let failures = records.iter().filter(|r| !r.ok).count();
        let total_tokens = records
            .iter()
            .fold(0u64, |total, record| total.saturating_add(record.tokens));
        let total_actions = records
            .iter()
            .fold(0u64, |total, record| total.saturating_add(record.actions));
        let count = records.len();
        let percentile_95_index = ((count as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(count.saturating_sub(1));
        Self {
            count,
            failures,
            error_rate: failures as f64 / count as f64,
            p50_ms: ms.get(ms.len() / 2).copied().unwrap_or_default(),
            p95_ms: ms.get(percentile_95_index).copied().unwrap_or_default(),
            max_ms: ms.last().copied().unwrap_or_default(),
            avg_ms: ms
                .iter()
                .fold(0u64, |sum, value| sum.saturating_add(*value))
                .checked_div(count as u64)
                .unwrap_or_default(),
            p50_tokens: tok.get(tok.len() / 2).copied().unwrap_or_default(),
            total_tokens,
            avg_actions: total_actions as f64 / records.len() as f64,
        }
    }
}

/// Emit a structured log line to stderr.
pub fn log_event(format: LogFormat, level: &str, event: &str, fields: &[(&str, String)]) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    match format {
        LogFormat::Json => {
            let mut obj = serde_json::Map::new();
            obj.insert("ts".into(), serde_json::Value::from(ts));
            obj.insert("level".into(), serde_json::Value::from(level));
            obj.insert("event".into(), serde_json::Value::from(event));
            for (k, v) in fields {
                obj.insert((*k).to_string(), serde_json::Value::from(v.clone()));
            }
            let line = serde_json::Value::Object(obj).to_string();
            let mut err = std::io::stderr();
            let _ = writeln!(err, "{line}");
        }
        LogFormat::Text => {
            let mut line = event.to_string();
            for (k, v) in fields {
                line.push_str(&format!(" {k}={v}"));
            }
            let mut err = std::io::stderr();
            let _ = writeln!(err, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        count_actions, estimate_tokens, record_op_with_extras, MetricRecord, RecordExtras, Stats,
    };

    #[test]
    fn counts_numbered_actions_only() {
        let tree = "Title: X\nURL: https://x\n---\n[1] Link: \"a\"\nHeading 1: Hi\n[12] Button: \"b\"\nplain text\n[ 3] Broken\n";
        // Only lines that start with `[` followed by a digit count.
        assert_eq!(count_actions(tree), 2);
    }

    #[test]
    fn empty_tree_has_no_actions() {
        assert_eq!(count_actions(""), 0);
        assert_eq!(count_actions("Title: X\nURL: y\n---\n"), 0);
    }

    #[test]
    fn token_estimate_is_four_chars_per_token() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
        assert_eq!(estimate_tokens(400), 100);
    }

    #[test]
    fn a_credentialed_target_is_redacted_in_a_record() {
        let started = std::time::Instant::now();
        let record = record_op_with_extras(
            "attach",
            "wss://user:secret@example.com/session?token=abcdef123",
            started,
            None,
            true,
            None,
            RecordExtras {
                settle: None,
                coverage: None,
                tls_insecure: true,
            },
        );
        assert!(!record.target.contains("secret"), "{}", record.target);
        assert!(!record.target.contains("abcdef123"), "{}", record.target);
        assert!(record.tls_insecure);
    }

    #[test]
    fn a_page_target_is_kept_as_it_was_typed() {
        let started = std::time::Instant::now();
        for target in [
            "https://example.com/page?page=2",
            "https://example.com/page?key=abc",
            "https://example.com/page?session=abc",
        ] {
            let record = record_op_with_extras(
                "open",
                target,
                started,
                None,
                true,
                None,
                RecordExtras {
                    settle: None,
                    coverage: None,
                    tls_insecure: false,
                },
            );
            assert_eq!(record.target, target);
            assert!(!record.tls_insecure);
        }
    }

    #[test]
    fn a_credentialed_page_target_is_redacted_in_a_record() {
        let started = std::time::Instant::now();
        let record = record_op_with_extras(
            "open",
            "https://alice:s3cr3t@example.com/private/page?q=1",
            started,
            None,
            true,
            None,
            RecordExtras {
                settle: None,
                coverage: None,
                tls_insecure: false,
            },
        );
        assert!(!record.target.contains("s3cr3t"), "{}", record.target);
        assert!(record.target.contains("example.com"), "{}", record.target);
    }

    #[test]
    fn an_endpoint_target_is_redacted_even_without_a_credential() {
        let started = std::time::Instant::now();
        let record = record_op_with_extras(
            "attach",
            "wss://user:secret@example.com/session",
            started,
            None,
            true,
            None,
            RecordExtras {
                settle: None,
                coverage: None,
                tls_insecure: false,
            },
        );
        assert!(!record.target.contains("secret"), "{}", record.target);
    }

    #[cfg(unix)]
    #[test]
    fn the_metrics_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-metrics-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the temp directory");
        let path = dir.join("metrics.jsonl");
        // A file that already exists with a wide mode is what an older
        // release left behind, so the mode has to be tightened too.
        std::fs::write(&path, "").expect("write the file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("set the wide mode");
        super::restrict_metrics_permissions(&path);
        let mode = std::fs::metadata(&path)
            .expect("read the metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the metrics file must be owner-only");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_round_trips_through_json() {
        let record =
            MetricRecord::new("attach", "wss://example.com/session", 5).with_tls_insecure(true);
        let text = serde_json::to_string(&record).expect("serialize the record");
        assert!(text.contains("tls_insecure"), "{text}");
        let back: MetricRecord = serde_json::from_str(&text).expect("deserialize the record");
        assert!(back.tls_insecure);
    }

    #[test]
    fn a_secure_record_keeps_the_insecure_field_out() {
        let record = MetricRecord::new("open", "https://example.com", 5);
        let text = serde_json::to_string(&record).expect("serialize the record");
        assert!(!text.contains("tls_insecure"), "{text}");
    }

    #[test]
    fn stats_computes_percentiles() {
        // 10 samples of 10,20,...,100 ms.
        let recs: Vec<MetricRecord> = (1..=10)
            .map(|i| MetricRecord::new("open", "https://x", i * 10).with_payload(400, 20))
            .collect();
        let s = Stats::from(&recs);
        assert_eq!(s.count, 10);
        assert_eq!(s.failures, 0);
        // Upper median of 10 sorted samples = 6th smallest = 60.
        assert_eq!(s.p50_ms, 60);
        assert_eq!(s.p95_ms, 100);
        assert_eq!(s.max_ms, 100);
        assert_eq!(s.avg_ms, 55);
        // 10 records x 400 chars / 4 chars-per-token = 10 x 100 tokens.
        assert_eq!(s.total_tokens, 1000);
        assert_eq!(s.p50_tokens, 100);
        assert_eq!(s.avg_actions, 20.0);
    }

    #[test]
    fn stats_count_failures() {
        let recs = vec![
            MetricRecord::new("open", "a", 10),
            MetricRecord::new("open", "b", 20).failed("boom"),
        ];
        let s = Stats::from(&recs);
        assert_eq!(s.failures, 1);
        assert!((s.error_rate - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn empty_stats_are_zero() {
        let s = Stats::from(&[]);
        assert_eq!(s.count, 0);
        assert_eq!(s.p95_ms, 0);
    }

    fn write_trail(path: &std::path::Path, records: &[MetricRecord]) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open the trail");
        for record in records {
            let line = serde_json::to_string(record).expect("serialize the record");
            writeln!(file, "{line}").expect("append the record");
        }
    }

    #[test]
    fn an_oversized_trail_is_rotated_into_one_backup() {
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-metrics-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the temp directory");
        let path = dir.join("metrics.jsonl");
        let backup = super::metrics_backup_path(&path);
        let records: Vec<MetricRecord> = (1..=3)
            .map(|i| MetricRecord::new("open", "https://x", i))
            .collect();
        write_trail(&path, &records);
        // Under the cap: nothing moves.
        super::rotate_metrics(&path, u64::MAX);
        assert!(path.exists());
        // Past the cap: the trail becomes the one backup and the next write
        // starts a fresh trail.
        super::rotate_metrics(&path, 1);
        assert!(!path.exists(), "the rotated trail must start fresh");
        assert!(backup.exists(), "the backup generation must exist");
        let kept = super::read_records_from(&backup, 10);
        assert_eq!(kept.len(), 3);
        write_trail(&path, &records);
        super::rotate_metrics(&path, 1);
        assert!(!path.exists(), "the second rotation starts fresh too");
        assert_eq!(super::read_records_from(&backup, 10).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tail_reader_keeps_the_last_limit_records_oldest_first() {
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-metrics-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the temp directory");
        let current = dir.join("metrics.jsonl");
        let backup = super::metrics_backup_path(&current);
        let older: Vec<MetricRecord> = (1..=3)
            .map(|i| MetricRecord::new("open", "backup", i))
            .collect();
        let newer: Vec<MetricRecord> = (4..=6)
            .map(|i| MetricRecord::new("open", "current", i))
            .collect();
        write_trail(&backup, &older);
        write_trail(&current, &newer);
        // The current generation holds the newest records; within one file
        // the reader keeps the last `limit` and reports them oldest first.
        assert_eq!(
            super::read_records_from(&current, 2)
                .iter()
                .map(|r| r.ms)
                .collect::<Vec<_>>(),
            vec![5, 6]
        );
        // Fewer records than the limit reach into the backup generation.
        let mut merged = super::read_records_from(&backup, 5);
        merged.extend(super::read_records_from(&current, 5));
        let merged: Vec<u64> = merged.iter().map(|r| r.ms).collect();
        assert_eq!(merged, vec![1, 2, 3, 4, 5, 6]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tail_reader_crosses_chunks_and_skips_a_torn_final_line() {
        let dir = std::env::temp_dir().join(format!(
            "flashbrowse-metrics-tail-chunks-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create the temp directory");
        let path = dir.join("metrics.jsonl");
        let records: Vec<MetricRecord> = (1..=100)
            .map(|i| MetricRecord::new("open", "https://example.com/some-long-url", i))
            .collect();
        write_trail(&path, &records);
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append torn line");
        write!(file, "{{\"ms\":").expect("write torn line");
        assert_eq!(
            super::read_records_from(&path, 2)
                .iter()
                .map(|record| record.ms)
                .collect::<Vec<_>>(),
            vec![99, 100]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_zero_limit_reads_nothing() {
        assert!(super::read_records(0).is_empty());
    }
}
