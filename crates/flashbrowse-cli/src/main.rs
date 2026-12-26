//! `flashbrowse` CLI binary.
//!
//! ```text
//! flashbrowse mcp                                   # MCP stdio server
//! flashbrowse open https://github.com                 # ephemeral tree
//! flashbrowse open https://github.com --session-id s1 # persistent tab
//! flashbrowse act 3 --session-id s1 --action click    # click [3] on s1
//! flashbrowse dump https://example.com --format markdown
//! flashbrowse dump https://example.com --format raw   # uncompressed AX tree
//! flashbrowse bench https://example.com
//! flashbrowse setup                                  # managed Chrome
//! flashbrowse setup --browser firefox,blood          # the other browsers
//! flashbrowse close --session-id s1
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::string_slice,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used
    )
)]

#[cfg(all(not(test), panic = "abort"))]
compile_error!("flashbrowse requires panic unwinding for MCP recovery.");

mod commands;
mod resource_policy;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use flashbrowse_core::{parse_section_handle, SnapshotOptions};
use std::path::PathBuf;

fn main() -> std::process::ExitCode {
    std::panic::set_hook(Box::new(|info| {
        if let Some(location) = info.location() {
            write_stderr_raw(format_args!(
                "flashbrowse: unexpected internal panic at {}:{}\n",
                location.file(),
                location.line()
            ));
        } else {
            write_stderr_raw(format_args!("flashbrowse: unexpected internal panic\n"));
        }
    }));

    let Some(result) = run_command() else {
        return std::process::ExitCode::FAILURE;
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err)
            if err
                .downcast_ref::<OutputError>()
                .is_some_and(|err| err.0.kind() == std::io::ErrorKind::BrokenPipe) =>
        {
            std::process::ExitCode::SUCCESS
        }
        Err(err) => {
            write_stderr(format_args!("flashbrowse: {err:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}

/// The stack the command runs on.
///
/// Clap builds the whole command tree on the stack, and a Windows main
/// thread has 1 MiB of it. The tree does not fit there, and the overflow
/// happens while the command line is parsed, before the command runs at
/// all. The command therefore runs on a thread with room for the tree, so
/// the command line parses the same way on every platform.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Run the command and shut the runtime down.
///
/// Returns the result of the command, or `None` when the runtime, the
/// command or the shutdown failed in a way the caller reports as a failure.
fn run_command() -> Option<Result<(), anyhow::Error>> {
    let spawned = std::thread::Builder::new()
        .name("flashbrowse".to_string())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(|| {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
            }));
            let runtime = match built {
                Ok(Ok(runtime)) => runtime,
                Ok(Err(err)) => {
                    write_stderr(format_args!(
                        "flashbrowse: could not start the async runtime: {err}"
                    ));
                    return None;
                }
                Err(payload) => {
                    flashbrowse_core::async_runtime::discard_panic_payload(payload);
                    write_stderr(format_args!(
                        "flashbrowse: could not start the async runtime because of an internal failure"
                    ));
                    return None;
                }
            };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(run_cli())));
            let result = match result {
                Ok(result) => Some(result),
                Err(payload) => {
                    flashbrowse_core::async_runtime::discard_panic_payload(payload);
                    None
                }
            };
            let shutdown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.shutdown_timeout(std::time::Duration::from_secs(5));
            }));
            if let Err(payload) = shutdown {
                flashbrowse_core::async_runtime::discard_panic_payload(payload);
                write_stderr(format_args!(
                    "flashbrowse: async runtime shutdown had an internal failure"
                ));
                return None;
            }
            result
        });
    match spawned {
        Ok(handle) => match handle.join() {
            Ok(result) => result,
            Err(payload) => {
                flashbrowse_core::async_runtime::discard_panic_payload(payload);
                None
            }
        },
        Err(error) => {
            write_stderr(format_args!(
                "flashbrowse: could not start the worker thread: {error}"
            ));
            None
        }
    }
}
#[derive(Debug)]
struct OutputError(std::io::Error);

impl std::fmt::Display for OutputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "could not write stdout: {}", self.0)
    }
}

impl std::error::Error for OutputError {}

fn write_stdout(message: std::fmt::Arguments<'_>) -> Result<(), OutputError> {
    use std::io::Write;
    let mut output = std::io::stdout().lock();
    writeln!(output, "{message}")
        .and_then(|()| output.flush())
        .map_err(OutputError)
}

fn write_stderr_raw(message: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = std::io::stderr().lock().write_fmt(message);
}

fn write_stderr(message: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

/// Write `bytes` to `path` atomically: a sibling temp file, fsync, then rename.
///
/// A plain `fs::write` truncates the target first, so a write that fails
/// halfway (a full disk, a killed process) leaves a truncated file at the
/// destination that looks like a complete tree. The rename makes the swap
/// all-or-nothing: on any failure the target keeps its previous contents (or
/// stays absent) and nothing half-written is ever published under the name the
/// caller asked for.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // A rename over a symbolic link replaces the link and leaves its target
    // untouched, which reads as a successful write to the caller and is not
    // one. The link is named and refused instead.
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(path)
                .map(|target| target.display().to_string())
                .unwrap_or_else(|_| "an unreadable path".to_string());
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "it is a symbolic link to {target}; write to the link's target, or replace the link with a regular file first"
                ),
            ));
        }
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let directory = parent.unwrap_or_else(|| std::path::Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?;
    let temporary = directory.join(format!(".{name}.tmp.{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Write a rendered tree, either to stdout or to a file.
///
/// `--out` exists because a large page's tree is the expensive part of the
/// context budget: written to a file it costs one line of context and the
/// caller can read the region it needs. The tree itself is written whole and
/// unwrapped, and the summary says where it went and what is in it.
fn write_tree(tree: &str, out: Option<&std::path::Path>) -> anyhow::Result<()> {
    let Some(path) = out else {
        write_stdout(format_args!("{tree}"))?;
        return Ok(());
    };
    write_atomic(path, tree.as_bytes())
        .map_err(|e| anyhow::anyhow!("could not write the tree to {}: {e}", path.display()))?;
    let lines = tree.lines().count();
    let ids = flashbrowse_core::observability::count_actions(tree);
    write_stdout(format_args!(
        "tree written to {} ({} bytes, {} lines, {} action ids)",
        path.display(),
        tree.len(),
        lines,
        ids
    ))?;
    Ok(())
}

/// Parse `FLASHBROWSE_TEXT_ONLY` truthy values (`1|true|yes|on`).
fn env_text_only() -> bool {
    std::env::var("FLASHBROWSE_TEXT_ONLY")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Parse `FLASHBROWSE_WSS_INSECURE` truthy values (`1|true|yes|on`).
fn env_wss_insecure() -> bool {
    std::env::var("FLASHBROWSE_WSS_INSECURE")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

#[derive(Debug, Parser)]
#[command(name = "flashbrowse", version, about)]
struct Cli {
    /// Browser engine: `chrome` (default, CDP), `firefox` (WebDriver BiDi) or
    /// `ladybird` (WebDriver BiDi, gated: see docs/ladybird.md).
    #[arg(long, global = true, env = "FLASHBROWSE_ENGINE", default_value = "chrome", value_parser = ["chrome", "chromium", "firefox", "ladybird"])]
    engine: String,

    /// Explicit Chromium path (overrides `CHROME_PATH`/`CHROME_BINARY`).
    #[arg(long, global = true, env = "CHROME_PATH")]
    chrome_path: Option<PathBuf>,

    /// Explicit Firefox path (overrides `FIREFOX_PATH`).
    #[arg(long, global = true, env = "FIREFOX_PATH")]
    firefox_path: Option<PathBuf>,

    /// Explicit Ladybird WebDriver service path (overrides `LADYBIRD_PATH`).
    /// Without it the managed install under the cache directory and then
    /// `PATH` are tried.
    #[arg(long, global = true, env = "LADYBIRD_PATH")]
    ladybird_path: Option<PathBuf>,

    /// Start the Ladybird WebDriver service with `--disable-sandbox`.
    /// The sandbox stays on unless a container needs it off.
    #[arg(long, global = true)]
    ladybird_no_sandbox: bool,

    /// Which Chromium build to prefer: `shell` (the small headless shell)
    /// or `full` (the full Chrome for Testing build, which separates a
    /// cross-site frame into its own process). Env
    /// `FLASHBROWSE_CHROME_VARIANT` sets it too.
    #[arg(long, global = true, env = "FLASHBROWSE_CHROME_VARIANT", value_parser = ["shell", "full"])]
    chrome_variant: Option<String>,

    /// Block decorative media in addition to fonts/trackers.
    /// Env `FLASHBROWSE_TEXT_ONLY=1|true|yes` enables it; `0|false|no` disables
    /// (bare clap bool-env would treat "false" as true - parsed manually).
    #[arg(long, global = true)]
    text_only: bool,

    /// Load images and fonts (trackers still blocked) for faithful screenshots.
    #[arg(long, global = true, conflicts_with = "text_only")]
    full_render: bool,

    /// Resource load policy: `agent-default`, `text-only`, or `full-render`.
    /// Env `FLASHBROWSE_RESOURCE_POLICY` is used when this flag is absent.
    ///
    /// The value is checked while the command line is parsed, so an unusable
    /// value fails with the usage error and the exit code an unknown flag
    /// gets, instead of a different exit code for the same kind of mistake.
    #[arg(long, global = true, value_parser = resource_policy::validate_policy)]
    resource_policy: Option<String>,

    /// Stealth User-Agent/platform/Client-Hints profile: `host-native` (default) or `windows`.
    #[arg(long, global = true, default_value = "host-native", value_parser = ["host-native", "windows"])]
    stealth_profile: String,

    /// Extra certificate authorities for an encrypted `wss://` endpoint.
    ///
    /// The file is a PEM bundle. The certificates are trusted in addition to
    /// the system roots and the bundled web roots.
    #[arg(long, global = true, env = "FLASHBROWSE_WSS_CA_FILE")]
    wss_ca_file: Option<PathBuf>,

    /// Accept any certificate for an encrypted `wss://` endpoint.
    ///
    /// This switches the authentication of the server off, so it belongs to a
    /// self-signed development endpoint and nowhere else. The endpoint is
    /// never downgraded to a plain `ws://` connection.
    #[arg(long, global = true)]
    wss_insecure: bool,

    /// Disable the browser sandbox (containers, CI, or a host where the
    /// sandbox cannot start). Env `FLASHBROWSE_NO_SANDBOX=1` does the same,
    /// and this flag wins over that variable: `--no-sandbox=false` keeps the
    /// sandbox on even when the variable says otherwise.
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    no_sandbox: Option<bool>,

    /// Open a `file://` URL.
    ///
    /// Local files are closed by default on every surface, because a
    /// `file://` URL is a way to read the machine the browser runs on.
    /// This flag is the explicit opt-in, and it is the same switch for the
    /// CLI and for the MCP server. Env `FLASHBROWSE_ALLOW_FILE=1` does the
    /// same.
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    allow_file: Option<bool>,

    /// Open a link-local or cloud metadata address from the MCP server.
    ///
    /// The instance metadata service answers on a link-local address, and its
    /// answer is the instance's credentials, so it is closed by default: an
    /// agent that reads a hostile page can be told to open it. This flag is
    /// the explicit opt-in, and it is the same switch the library reads. Env
    /// `FLASHBROWSE_ALLOW_LINK_LOCAL=1` does the same.
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    allow_link_local: Option<bool>,

    /// Enable debug logging to stderr.
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Log format on stderr: `text` (default) or `json` (one object per line).
    #[arg(long, global = true, default_value = "text", value_parser = ["text", "json"])]
    log_format: String,

    /// Text grammar for a rendered tree: `text` (the default, unchanged since
    /// 1.8) or `compact` (role codes, decimal action ids, one-space indent).
    /// A compact tree spends about 13 percent fewer tokens for the same
    /// content. Env `FLASHBROWSE_TREE_FORMAT` sets it too.
    #[arg(
        long,
        global = true,
        env = "FLASHBROWSE_TREE_FORMAT",
        default_value = "text",
        value_parser = ["text", "compact"]
    )]
    tree_format: String,

    #[command(subcommand)]
    command: Commands,
}

fn parse_section_arg(value: &str) -> Result<u32, String> {
    parse_section_handle(value)
        .ok_or_else(|| format!("invalid section '{value}' (expected s1, s2, ...)"))
}

/// CLI subcommands.
#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the Model Context Protocol stdio server for AI agents.
    Mcp {
        /// Attach to an existing Chrome debugging endpoint instead of launching.
        #[arg(long, conflicts_with_all = ["user_data_dir", "bidi_url"])]
        cdp_url: Option<String>,
        /// Attach to an existing Firefox WebDriver BiDi endpoint instead of launching.
        #[arg(long, conflicts_with_all = ["user_data_dir", "cdp_url"])]
        bidi_url: Option<String>,
        /// Launch browser with this profile directory.
        #[arg(long)]
        user_data_dir: Option<PathBuf>,
        /// Confine MCP browser storage-state files to this directory.
        #[arg(long)]
        storage_state_root: Option<PathBuf>,
        /// Confine MCP uploads and downloads to this directory.
        #[arg(long)]
        file_root: Option<PathBuf>,
    },
    /// Open a URL and display the token-compressed action tree.
    Open {
        /// Target URL. The scheme may be omitted: https is assumed, and local
        /// hosts (localhost, 127.0.0.1, LAN addresses) use http.
        url: String,
        /// Keep the browser alive for `act` (session id).
        #[arg(long)]
        session_id: Option<String>,
        /// Attach to an existing Chrome debugging endpoint instead of launching.
        #[arg(long, conflicts_with_all = ["user_data_dir", "bidi_url"])]
        cdp_url: Option<String>,
        /// Attach to an existing Firefox WebDriver BiDi endpoint instead of launching.
        #[arg(long, conflicts_with_all = ["user_data_dir", "cdp_url"])]
        bidi_url: Option<String>,
        /// Launch browser with this profile directory.
        #[arg(long)]
        user_data_dir: Option<PathBuf>,
        /// Append a bounding box to every actionable line, in viewport CSS
        /// pixels.
        #[arg(long)]
        geometry: bool,
        /// Drop nodes deeper than this level from the tree. The output
        /// states how many nodes were omitted.
        #[arg(long)]
        max_depth: Option<u32>,
        /// Render only this action ID and its descendants. The output states
        /// how many lines fell outside the scope.
        #[arg(long)]
        target: Option<u32>,
        /// Render structural sections and headings with exact omission counts.
        #[arg(long)]
        outline: bool,
        /// Return the full tree within this estimated token budget, otherwise an outline.
        #[arg(long)]
        auto_outline_tokens: Option<usize>,
        /// Render only the structural section identified by a handle such as s2.
        #[arg(long, value_parser = parse_section_arg, conflicts_with = "target")]
        section: Option<u32>,
        /// Start at this line of the untruncated tree. It is the `page=` cursor a
        /// paged output reports, and it reads the next page of the same tree in
        /// the compact grammar a page is always written in.
        #[arg(long, conflicts_with = "outline")]
        page: Option<usize>,
        /// Write the tree to this file and print one summary line, instead
        /// of writing the whole tree to stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Execute a direct action against a persistent tab session.
    Act {
        /// Action id, e.g. `3` for `[3]`.
        action_id: u32,
        /// Persistent session id (from `open --session-id`).
        #[arg(long)]
        session_id: String,
        /// Action to perform.
        ///
        /// The value is checked while the command line is parsed, so an
        /// unusable action fails with the usage error and the exit code an
        /// unknown flag gets, instead of a different exit code for the same
        /// kind of mistake.
        #[arg(
            long,
            default_value = "click",
            value_parser = [
                "click",
                "tap",
                "double_click",
                "right_click",
                "drag_and_drop",
                "fill",
                "hover",
                "press_key",
                "scroll",
                "select",
                "upload"
            ]
        )]
        action: String,
        /// Text payload for `fill`, key for `press_key`, direction for `scroll`, or file path for `upload`.
        #[arg(long)]
        value: Option<String>,
        /// Render structural sections and headings with exact omission counts.
        #[arg(long)]
        outline: bool,
        /// Return the full tree within this estimated token budget, otherwise an outline.
        #[arg(long)]
        auto_outline_tokens: Option<usize>,
        /// Render only the structural section identified by a handle such as s2.
        #[arg(long, value_parser = parse_section_arg)]
        section: Option<u32>,
        /// Start at this line of the untruncated tree. It is the `page=` cursor a
        /// paged output reports, and it reads the next page of the same tree in
        /// the compact grammar a page is always written in.
        #[arg(long, conflicts_with = "outline")]
        page: Option<usize>,
    },
    /// Extract Markdown, the compressed AXTree, or the raw CDP AX tree.
    Dump {
        /// Target URL. The scheme may be omitted: https is assumed, and local
        /// hosts (localhost, 127.0.0.1, LAN addresses) use http.
        url: String,
        /// Output format: `markdown`, `axtree` (compressed flat list),
        /// `axtree-nested` (compressed, indented by depth), `raw`, or
        /// `fidelity` (raw and rendered snapshots from one open)
        /// (uncompressed CDP AX tree as JSON).
        #[arg(
            long,
            default_value = "markdown",
            value_parser = ["markdown", "axtree", "axtree-nested", "raw", "fidelity"]
        )]
        format: String,
        /// Skip compressor pruning (eval arm C/D): every non-ignored AX node.
        #[arg(long)]
        no_prune: bool,
        /// Fail with a non-zero exit code when the extraction looks
        /// incomplete: the Markdown covers less than 95% of the page text.
        #[arg(long)]
        strict: bool,
        /// Fail with a non-zero exit code when the Markdown carries fewer
        /// words than this. 0 (the default) does not check the size.
        #[arg(long, default_value_t = 0)]
        min_words: usize,
        /// Append a bounding box to every actionable line, in viewport CSS
        /// pixels. Only the tree formats carry a tree.
        #[arg(long)]
        geometry: bool,
        /// Drop nodes deeper than this level from the tree. The output
        /// states how many nodes were omitted, and --strict fails on a
        /// depth-limited extraction.
        #[arg(long)]
        max_depth: Option<u32>,
        /// Render only this action ID and its descendants.
        #[arg(long)]
        target: Option<u32>,
        /// Render structural sections and headings with exact omission counts.
        #[arg(long)]
        outline: bool,
        /// Return the full tree within this estimated token budget, otherwise an outline.
        #[arg(long)]
        auto_outline_tokens: Option<usize>,
        /// Render only the structural section identified by a handle such as s2.
        #[arg(long, value_parser = parse_section_arg, conflicts_with = "target")]
        section: Option<u32>,
        /// Start at this line of the untruncated tree. It is the `page=` cursor a
        /// paged output reports, and it reads the next page of the same tree in
        /// the compact grammar a page is always written in.
        #[arg(long, conflicts_with = "outline")]
        page: Option<usize>,
        /// Write the payload to this file instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Run token and latency benchmarks against targets.
    Bench {
        /// URLs to benchmark (defaults to `https://example.com`). The scheme
        /// may be omitted: https is assumed, and local hosts use http.
        urls: Vec<String>,
        /// Also measure the cost of the opt-in geometry, with sequential
        /// rebuilds of the same page.
        #[arg(long)]
        geometry: bool,
    },
    /// Download the browsers flashbrowse drives (managed Chrome by default).
    Setup {
        /// Re-download even if already installed.
        #[arg(long)]
        force: bool,
        /// Which build to download: `shell` (the small headless shell, the
        /// default) or `full` (the full Chrome for Testing build, which
        /// separates a cross-site frame into its own process). It only
        /// applies when Chrome is one of the installed browsers.
        #[arg(long, default_value = "shell", value_parser = ["shell", "full"])]
        chrome: String,
        /// Which browsers to install: `chrome` (the default), `firefox`,
        /// `blood` or `ladybird`. Repeat the flag or separate names with
        /// commas. Without it, managed Chrome is installed and nothing else.
        #[arg(long = "browser", value_delimiter = ',')]
        browser: Vec<String>,
    },
    /// Diagnose the environment (Chrome, cache, disk, memory, sessions).
    Doctor {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Show aggregated metrics (latency, tokens, error rate).
    Stats {
        /// How many recent operations to include.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Update flashbrowse to the latest release (respects FLASHBROWSE_UPDATE_CHANNEL).
    Update {
        /// Only check if a newer release is available without installing.
        #[arg(long)]
        check: bool,
    },
    /// Stop a persistent `--session-id` browser.
    Close {
        /// Persistent session id.
        #[arg(long)]
        session_id: String,
    },
}

/// True when `id` was given on the command line (not from env or a default).
///
/// Global args are propagated to subcommand matches, so both levels are
/// checked: `flashbrowse --engine firefox act ...` and
/// `flashbrowse act ... --engine firefox` must behave the same.
fn flag_was_explicit(matches: &clap::ArgMatches, id: &str) -> bool {
    let from_cli = |m: &clap::ArgMatches| {
        matches!(
            m.value_source(id),
            Some(clap::parser::ValueSource::CommandLine)
        )
    };
    if from_cli(matches) {
        return true;
    }
    matches
        .subcommand()
        .map(|(_, sub)| from_cli(sub))
        .unwrap_or(false)
}

/// The session configuration every browser-launching command shares.
///
/// `--no-sandbox` is set here, so every path that launches or attaches a
/// browser gets it. `None` leaves the decision to `FLASHBROWSE_NO_SANDBOX`,
/// which the launcher reads when the flag is absent.
fn build_session_config(
    cli: &Cli,
    engine: flashbrowse_core::BrowserEngine,
    chrome_variant: Option<flashbrowse_cdp::ChromeVariant>,
    resource_policy: flashbrowse_core::ResourcePolicy,
    stealth_profile: flashbrowse_core::StealthProfile,
) -> flashbrowse_core::EngineSessionConfig {
    flashbrowse_core::EngineSessionConfig {
        base: flashbrowse_core::SessionConfig {
            engine,
            chrome_path: cli.chrome_path.clone(),
            chrome_variant,
            resource_policy,
            stealth_profile,
            wss_ca_file: cli.wss_ca_file.clone(),
            wss_insecure: cli.wss_insecure || env_wss_insecure(),
            // The flag wins over the environment variable: `Some(false)` keeps
            // the sandbox on even when `FLASHBROWSE_NO_SANDBOX=1` is set.
            no_sandbox: cli.no_sandbox,
            // The flag wins over the environment variable, so
            // `--allow-file=false` keeps local files closed even when
            // `FLASHBROWSE_ALLOW_FILE=1` is set.
            allow_file: flashbrowse_core::url_norm::file_urls_allowed(cli.allow_file),
            // The same precedence as `--allow-file`: the flag wins over the
            // environment variable, so `--allow-link-local=false` keeps the
            // metadata service closed even when the variable opens it.
            allow_link_local: flashbrowse_core::url_norm::link_local_urls_allowed(
                cli.allow_link_local,
            ),
            ..Default::default()
        },
        firefox_path: cli.firefox_path.clone(),
        ladybird_path: cli.ladybird_path.clone(),
        ladybird_no_sandbox: cli.ladybird_no_sandbox,
        ..Default::default()
    }
}

async fn run_cli() -> anyhow::Result<()> {
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let engine_explicit = flag_was_explicit(&matches, "engine");
    let chrome_path_explicit = flag_was_explicit(&matches, "chrome_path");
    let firefox_path_explicit = flag_was_explicit(&matches, "firefox_path");
    let ladybird_path_explicit = flag_was_explicit(&matches, "ladybird_path");
    let text_only = cli.text_only || env_text_only();
    let resource_policy = resource_policy::resolve_resource_policy(
        text_only,
        cli.full_render,
        cli.resource_policy.as_deref(),
        std::env::var("FLASHBROWSE_RESOURCE_POLICY").ok().as_deref(),
    )?;
    let log_format = cli
        .log_format
        .parse::<flashbrowse_core::observability::LogFormat>()
        .map_err(|e| anyhow::anyhow!(e))?;
    let engine = cli
        .engine
        .parse::<flashbrowse_core::BrowserEngine>()
        .map_err(|e| anyhow::anyhow!(e))?;
    let tree_format = flashbrowse_core::tree::snapshot::TreeFormat::parse(&cli.tree_format)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unknown --tree-format '{}' (expected text|compact)",
                cli.tree_format
            )
        })?;
    // The duplicate-removal switch is a process-wide setting: the MCP server,
    // `open`, `act` and `dump` all render trees through it. A value this build
    // does not know is refused here, once, instead of quietly leaving dedupe
    // on for the run that asked to turn it off.
    let dedupe = flashbrowse_core::tree::dedupe_from_env().map_err(anyhow::Error::msg)?;
    flashbrowse_core::tree::set_default_dedupe(dedupe);
    // A binary path for the engine that is NOT selected can only be ignored, so
    // reject it when the user typed it. Values that merely came from the
    // environment (`CHROME_PATH` is often set globally) stay tolerated.
    // `doctor` is exempt: it probes BOTH browsers, so it legitimately takes a
    // path for each one whatever `--engine` says.
    let probes_both_engines = matches
        .subcommand()
        .is_some_and(|(name, _)| name == "doctor");
    if !probes_both_engines {
        match engine {
            flashbrowse_core::BrowserEngine::Chrome if firefox_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--firefox-path requires --engine firefox (selected engine: chrome)"
                ));
            }
            flashbrowse_core::BrowserEngine::Firefox if chrome_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--chrome-path requires --engine chrome (selected engine: firefox)"
                ));
            }
            flashbrowse_core::BrowserEngine::Firefox if ladybird_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--ladybird-path requires --engine ladybird (selected engine: firefox)"
                ));
            }
            flashbrowse_core::BrowserEngine::Chrome if ladybird_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--ladybird-path requires --engine ladybird (selected engine: chrome)"
                ));
            }
            flashbrowse_core::BrowserEngine::Ladybird if chrome_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--chrome-path requires --engine chrome (selected engine: ladybird)"
                ));
            }
            flashbrowse_core::BrowserEngine::Ladybird if firefox_path_explicit => {
                return Err(anyhow::anyhow!(
                    "--firefox-path requires --engine firefox (selected engine: ladybird)"
                ));
            }
            _ => {}
        }
    }
    let stealth_profile = cli
        .stealth_profile
        .parse::<flashbrowse_core::StealthProfile>()
        .map_err(|e| anyhow::anyhow!(e))?;
    // An unknown build name is an error, never a silent fallback to another
    // browser: the user asked for a build that does not exist.
    let chrome_variant = match cli.chrome_variant.as_deref() {
        Some(name) => Some(
            flashbrowse_cdp::ChromeVariant::parse(name)
                .ok_or_else(|| anyhow::anyhow!("unknown chrome build '{name}'"))?,
        ),
        None => None,
    };

    // Stderr-only logging; stdout stays pure (critical for `mcp`).
    // With `--log-format json` every tracing line is a JSON object too, so a
    // log shipper sees one consistent format.
    let level = if cli.verbose {
        tracing::Level::DEBUG
    } else {
        tracing::Level::WARN
    };
    match log_format {
        flashbrowse_core::observability::LogFormat::Json => {
            tracing_subscriber::fmt()
                .log_internal_errors(false)
                .with_writer(std::io::stderr)
                .with_max_level(level)
                .json()
                .flatten_event(true)
                .try_init()
                .ok();
        }
        // The text log is the fallback: a format this build does not know
        // still gets a subscriber rather than silence.
        _ => {
            tracing_subscriber::fmt()
                .log_internal_errors(false)
                .with_writer(std::io::stderr)
                .with_max_level(level)
                .try_init()
                .ok();
        }
    }

    // Handle SIGINT and SIGTERM so owned browser process guards can run.
    //
    // `tokio::signal::unix` only exists on unix; Windows has no SIGTERM, so
    // console Ctrl+C (`ctrl_c`) is the only shutdown signal it can receive.
    let shutdown = async {
        #[cfg(unix)]
        {
            let mut term =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                        return;
                    }
                };
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    };

    let op_name = command_op_name(&cli.command);

    let base_config = build_session_config(
        &cli,
        engine,
        chrome_variant,
        resource_policy,
        stealth_profile,
    );

    let run = async {
        match cli.command {
            Commands::Mcp {
                cdp_url,
                bidi_url,
                user_data_dir,
                storage_state_root,
                file_root,
            } => {
                let mut config = base_config;
                config.base.cdp_url = cdp_url;
                config.bidi_url = bidi_url;
                config.base.user_data_dir = user_data_dir;
                config.base.storage_state_root = storage_state_root;
                config.base.mcp_file_root = file_root;
                // The grammar is a property of this server, not of a browser,
                // so it is handed over here rather than carried in the config.
                flashbrowse_mcp::tools::set_default_tree_format(tree_format);
                commands::mcp::run(config).await
            }
            Commands::Open {
                url,
                session_id,
                cdp_url,
                bidi_url,
                user_data_dir,
                geometry,
                max_depth,
                target,
                outline,
                auto_outline_tokens,
                section,
                page,
                out,
            } => {
                let mut config = base_config;
                config.base.cdp_url = cdp_url;
                config.bidi_url = bidi_url;
                config.base.user_data_dir = user_data_dir;
                let options = SnapshotOptions {
                    geometry,
                    max_depth,
                    format: tree_format,
                    target,
                    outline,
                    auto_outline_tokens,
                    section,
                    page,
                };
                commands::open::run(url, session_id, options, out, config).await
            }
            Commands::Act {
                action_id,
                session_id,
                action,
                value,
                outline,
                auto_outline_tokens,
                section,
                page,
            } => {
                commands::act::run(
                    session_id,
                    action_id,
                    action,
                    value,
                    commands::act::ActOverrides {
                        chrome_path: cli.chrome_path.clone(),
                        firefox_path: cli.firefox_path.clone(),
                        requested_engine: engine_explicit.then_some(engine),
                        // The flag carries an environment fallback, and a
                        // value from it is as explicit as one typed on the
                        // command line: `open` accepts either, so `act` must
                        // re-attach with the same one. `flag_was_explicit`
                        // alone dropped the environment value.
                        wss_ca_file: (flag_was_explicit(&matches, "wss_ca_file")
                            || cli.wss_ca_file.is_some())
                        .then(|| cli.wss_ca_file.clone())
                        .flatten(),
                        wss_insecure: (flag_was_explicit(&matches, "wss_insecure")
                            || env_wss_insecure())
                        .then_some(true),
                        stealth_profile: flag_was_explicit(&matches, "stealth_profile")
                            .then_some(stealth_profile),
                    },
                    SnapshotOptions {
                        outline,
                        auto_outline_tokens,
                        section,
                        page,
                        format: tree_format,
                        ..SnapshotOptions::default()
                    },
                )
                .await
            }
            Commands::Dump {
                url,
                format,
                no_prune,
                strict,
                min_words,
                geometry,
                max_depth,
                target,
                outline,
                auto_outline_tokens,
                section,
                page,
                out,
            } => {
                let options = SnapshotOptions {
                    geometry,
                    max_depth,
                    format: tree_format,
                    target,
                    outline,
                    auto_outline_tokens,
                    section,
                    page,
                };
                commands::dump::run(
                    commands::dump::DumpRequest {
                        url,
                        format,
                        no_prune,
                        strict,
                        min_words,
                        options,
                        out_path: out,
                    },
                    base_config,
                )
                .await
            }
            Commands::Bench { urls, geometry } => {
                commands::bench::run(urls, geometry, base_config).await
            }
            Commands::Setup {
                force,
                chrome,
                browser,
            } => {
                let variant = flashbrowse_cdp::ChromeVariant::parse(&chrome)
                    .ok_or_else(|| anyhow::anyhow!("unknown chrome build '{chrome}'"))?;
                commands::setup::run(force, variant, &browser).await
            }
            Commands::Doctor { json } => {
                let ok = commands::doctor::run(commands::doctor::DoctorOptions {
                    json_output: json,
                    engine,
                    chrome_path: cli.chrome_path,
                    firefox_path: cli.firefox_path,
                    wss_ca_file: cli.wss_ca_file.as_deref(),
                    wss_insecure: cli.wss_insecure || env_wss_insecure(),
                    chrome_variant,
                    no_sandbox: cli.no_sandbox,
                })
                .await?;
                if !ok {
                    std::process::exit(1);
                }
                Ok(())
            }
            Commands::Stats { limit, json } => commands::stats::run(limit, json),
            Commands::Update { check } => commands::update::run(check).await,
            Commands::Close { session_id } => commands::close::run(session_id).await,
        }
    };

    let started = std::time::Instant::now();
    flashbrowse_core::observability::log_event(
        log_format,
        "info",
        "start",
        &[
            ("op", op_name.clone()),
            ("pid", std::process::id().to_string()),
        ],
    );

    let outcome = tokio::select! {
        result = run => result,
        _ = shutdown => {
            tracing::warn!("interrupted - shutting down");
            flashbrowse_core::observability::log_event(
                log_format,
                "warn",
                "interrupted",
                &[("op", op_name.clone())],
            );
            Ok(())
        }
    };

    let ms = started.elapsed().as_millis() as u64;
    if outcome
        .as_ref()
        .err()
        .and_then(|err| err.downcast_ref::<OutputError>())
        .is_some_and(|err| err.0.kind() == std::io::ErrorKind::BrokenPipe)
    {
        return outcome;
    }
    match &outcome {
        Ok(()) => flashbrowse_core::observability::log_event(
            log_format,
            "info",
            "done",
            &[("op", op_name.clone()), ("ms", ms.to_string())],
        ),
        Err(e) => flashbrowse_core::observability::log_event(
            log_format,
            "error",
            "failed",
            &[
                ("op", op_name.clone()),
                ("ms", ms.to_string()),
                ("error", e.to_string()),
            ],
        ),
    }

    outcome
}

/// Stable operation name for logs and metrics.
fn command_op_name(cmd: &Commands) -> String {
    match cmd {
        Commands::Mcp { .. } => "mcp".into(),
        Commands::Open { .. } => "open".into(),
        Commands::Act { action, .. } => format!("act:{action}"),
        Commands::Dump { format, .. } => format!("dump:{format}"),
        Commands::Bench { .. } => "bench".into(),
        Commands::Setup { .. } => "setup".into(),
        Commands::Doctor { .. } => "doctor".into(),
        Commands::Stats { .. } => "stats".into(),
        Commands::Update { .. } => "update".into(),
        Commands::Close { .. } => "close".into(),
    }
}

#[cfg(test)]
mod cli_tests {
    use super::{build_session_config, Cli, Commands};
    use clap::{CommandFactory, FromArgMatches};

    /// Parse a command line the way `main` does.
    fn cli_from(args: &[&str]) -> Cli {
        let matches = Cli::command()
            .try_get_matches_from(args)
            .expect("the command line must parse");
        Cli::from_arg_matches(&matches).expect("the command line must be usable")
    }

    /// The flag is global, so it has to work on more than one subcommand,
    /// before the subcommand and after it.
    #[test]
    fn the_no_sandbox_flag_is_accepted_on_more_than_one_subcommand() {
        for args in [
            vec!["flashbrowse", "--no-sandbox", "open", "https://example.com"],
            vec!["flashbrowse", "open", "https://example.com", "--no-sandbox"],
            vec!["flashbrowse", "dump", "https://example.com", "--no-sandbox"],
            vec!["flashbrowse", "doctor", "--no-sandbox"],
            vec![
                "flashbrowse",
                "bench",
                "https://example.com",
                "--no-sandbox",
            ],
        ] {
            let cli = cli_from(&args);
            assert_eq!(
                cli.no_sandbox,
                Some(true),
                "the flag was not accepted for {args:?}"
            );
        }
    }

    /// An absent flag stays absent, so the environment variable can decide.
    #[test]
    fn an_absent_no_sandbox_flag_stays_absent() {
        let cli = cli_from(&["flashbrowse", "open", "https://example.com"]);
        assert_eq!(cli.no_sandbox, None);
    }

    /// An explicit `--no-sandbox=false` is a choice, not an absence, so it
    /// can turn the sandbox back on.
    #[test]
    fn an_explicit_false_is_kept() {
        let cli = cli_from(&[
            "flashbrowse",
            "--no-sandbox=false",
            "open",
            "https://example.com",
        ]);
        assert_eq!(cli.no_sandbox, Some(false));
    }

    /// The flag has to reach the configuration every browser-launching
    /// command shares.
    #[test]
    fn the_no_sandbox_flag_reaches_the_session_config() {
        let cli = cli_from(&["flashbrowse", "--no-sandbox", "open", "https://example.com"]);
        let config = build_session_config(
            &cli,
            flashbrowse_core::BrowserEngine::Chrome,
            None,
            flashbrowse_core::ResourcePolicy::AgentDefault,
            flashbrowse_core::StealthProfile::HostNative,
        );
        assert_eq!(
            config.base.no_sandbox,
            Some(true),
            "the flag did not reach the session config"
        );
    }

    #[test]
    fn outline_flags_work_on_every_tree_returning_command() {
        for args in [
            vec![
                "flashbrowse",
                "open",
                "https://example.com",
                "--outline",
                "--auto-outline-tokens",
                "4000",
                "--section",
                "s2",
            ],
            vec![
                "flashbrowse",
                "dump",
                "https://example.com",
                "--outline",
                "--auto-outline-tokens",
                "4000",
                "--section",
                "s2",
            ],
            vec![
                "flashbrowse",
                "act",
                "1",
                "--session-id",
                "test",
                "--outline",
                "--auto-outline-tokens",
                "4000",
                "--section",
                "s2",
            ],
        ] {
            let cli = cli_from(&args);
            let (outline, budget, section, page) = match cli.command {
                Commands::Open {
                    outline,
                    auto_outline_tokens,
                    section,
                    page,
                    ..
                }
                | Commands::Dump {
                    outline,
                    auto_outline_tokens,
                    section,
                    page,
                    ..
                }
                | Commands::Act {
                    outline,
                    auto_outline_tokens,
                    section,
                    page,
                    ..
                } => (outline, auto_outline_tokens, section, page),
                _ => panic!("wrong command"),
            };
            assert!(outline, "{args:?}");
            assert_eq!(budget, Some(4000), "{args:?}");
            assert_eq!(section, Some(2), "{args:?}");
            assert_eq!(page, None, "{args:?}");
        }
        assert!(Cli::command()
            .try_get_matches_from([
                "flashbrowse",
                "open",
                "https://example.com",
                "--section",
                "main",
            ])
            .is_err());
        assert!(Cli::command()
            .try_get_matches_from([
                "flashbrowse",
                "open",
                "https://example.com",
                "--target",
                "2",
                "--section",
                "s2",
            ])
            .is_err());
    }

    /// An atomic write publishes the whole file or nothing: a failed write must
    /// never leave a truncated file under the requested name.
    #[test]
    fn atomic_write_is_all_or_nothing() {
        let dir = std::env::temp_dir().join(format!("fb-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("tree.txt");
        super::write_atomic(&target, b"first version").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first version");
        // A second write replaces the whole file.
        super::write_atomic(&target, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "second");
        // Writing to a path whose parent is a file fails loudly and leaves no
        // temp file behind; the original target keeps its contents.
        let not_a_dir = dir.join("blocker");
        std::fs::write(&not_a_dir, b"x").unwrap();
        let bad = not_a_dir.join("child.txt");
        assert!(super::write_atomic(&bad, b"payload").is_err());
        assert_eq!(std::fs::read_to_string(&not_a_dir).unwrap(), "x");
        // No leftover temp file in the directory.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "a temp file was left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
