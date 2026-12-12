//! `flashbrowse dump <url> --format markdown|axtree|axtree-nested|raw|fidelity`.

use flashbrowse_core::{
    compress_with_options, normalize_url, CompressOptions, EngineSession, EngineSessionConfig,
    SnapshotMeta, SnapshotOptions,
};

use flashbrowse_core::observability;

/// The dump-specific inputs: what to extract, how to render it, and where
/// (if anywhere) to write the payload. Bundled so the entry point stays a
/// single argument plus the session config.
pub struct DumpRequest {
    pub url: String,
    pub format: String,
    pub no_prune: bool,
    pub strict: bool,
    pub min_words: usize,
    pub options: SnapshotOptions,
    pub out_path: Option<std::path::PathBuf>,
}

/// Emit Markdown, a compressed tree, a raw CDP AX tree, or a same-open
/// raw-and-rendered bundle for fidelity diagnostics.
/// Format is validated BEFORE launch so a typo costs zero browsers (H7).
pub async fn run(request: DumpRequest, config: EngineSessionConfig) -> anyhow::Result<()> {
    let DumpRequest {
        url,
        format,
        no_prune,
        strict,
        min_words,
        options,
        out_path,
    } = request;
    let started = std::time::Instant::now();
    match format.as_str() {
        "markdown" | "axtree" | "axtree-nested" | "raw" | "fidelity" => {}
        other => {
            return Err(anyhow::anyhow!(
                "unknown --format '{other}' (expected markdown|axtree|axtree-nested|raw|fidelity)"
            ))
        }
    }
    // `--target` scopes a rendered tree. Markdown, raw and fidelity carry no
    // scoped tree, so the option can only be ignored there: it used to be
    // accepted and the whole page came back with exit 0, which is
    // indistinguishable from a scope that matched everything.
    if options.target.is_some() && matches!(format.as_str(), "markdown" | "raw" | "fidelity") {
        return Err(anyhow::anyhow!(
            "--target applies to the tree formats (axtree, axtree-nested); --format {format} \
             writes the whole page and cannot render one action id. Nothing was written."
        ));
    }
    let url = match normalize_url(&url) {
        Ok(u) => u,
        Err(e) => {
            observability::record_op("dump", &url, started, None, false, Some(e.to_string()));
            return Err(anyhow::anyhow!("{e}"));
        }
    };
    // A local file is closed by default, the same as in `open`. The
    // refusal happens before the browser launches.
    if let Err(e) = flashbrowse_core::url_norm::check_file_url(&url, config.base.allow_file) {
        observability::record_op("dump", &url, started, None, false, Some(e.to_string()));
        return Err(anyhow::anyhow!("{e}"));
    }
    let mut session = EngineSession::launch(config).await?;
    session.set_snapshot_options(options);
    let mut markdown_doc = None;
    let mut snapshot_meta = SnapshotMeta::default();
    let result = async {
        let (opened_tree, fidelity_raw) = if format == "fidelity" {
            session.open_with_raw_snapshot(&url).await?
        } else {
            (session.open(&url).await?, Vec::new())
        };
        let out = match format.as_str() {
            "markdown" => {
                if options.geometry || options.max_depth.is_some() {
                    crate::write_stderr(format_args!(
                        "flashbrowse: note: --geometry and --max-depth apply to the tree formats (axtree, axtree-nested). The Markdown payload carries the full page text."
                    ));
                }
                let doc = session.extract_markdown_document().await?;
                // The summary is printed for every Markdown extraction, not
                // only for a failing one: a reader has to be able to see what
                // the payload carries without comparing it by hand.
                crate::write_stderr(format_args!("flashbrowse: {}", doc.summary()));
                if doc.coverage.should_warn() {
                    crate::write_stderr(format_args!(
                        "flashbrowse: warning: {}",
                        doc.coverage.summary()
                    ));
                }
                if doc.stats.collapsed_sections > 0 {
                    crate::write_stderr(format_args!(
                        "flashbrowse: note: {} collapsed sections on the page were not opened, and the text behind them is not in the payload. Open the page and click the control that reveals them.",
                        doc.stats.collapsed_sections
                    ));
                }
                markdown_doc = Some(doc.clone());
                doc.markdown
            }
            "fidelity" => serde_json::to_string(&serde_json::json!({
                "raw_nodes": fidelity_raw,
                "tree": opened_tree,
            }))?,
            // `axtree` is the flat list and `axtree-nested` is indented, as the
            // help says. Do not short-circuit `axtree` to `last_tree()`: that
            // returns the session's nested rendering, so the two formats came
            // out byte-identical and the eval's flat/nested arms compared the
            // same payload.
            "axtree" | "axtree-nested" => {
                let raw = session.raw_ax_nodes().await?;
                // A/B switch for the 1.9.0 duplicate-removal passes: the sweep
                // sets FLASHBROWSE_NO_DEDUPE to render the same page with the
                // dedupe off, so the two trees can be diffed. Pruning otherwise
                // stays on, which is what isolates the dedupe from the rest.
                // Parsed once at startup by `main`, which refuses a value
                // this build does not know; here it is only read.
                let dedupe = flashbrowse_core::tree::default_dedupe();
                let opts = CompressOptions {
                    prune: !no_prune,
                    dedupe,
                };
                let (nodes, map) = compress_with_options(&raw, opts);
                let nested = format == "axtree-nested";
                let (text, meta) = session
                    .render_nodes_with_options(&nodes, &map, &options, nested)
                    .await;
                snapshot_meta = meta;
                // A `target` the tree does not have is an explicit failure. The
                // payload must not be written and the exit code must not be 0:
                // a caller that asked for one region would otherwise get a
                // file that only says it rendered nothing.
                if snapshot_meta.target_missing {
                    if let Some(target) = options.target {
                        return Err(flashbrowse_core::CoreError::ActionNotFound(target));
                    }
                }
                text
            }
            "raw" => {
                // The uncompressed tree Chromium returned, before any pruning.
                // Pretty-printed because this is a debugging and eval surface,
                // not something an agent consumes in a loop.
                let nodes = session.raw_ax_nodes().await?;
                serde_json::to_string_pretty(&nodes)?
            }
            _ => {
                return Err(flashbrowse_core::CoreError::NavigationFailed(format!(
                    "unsupported dump format '{format}'"
                )))
            }
        };
        Ok::<String, flashbrowse_core::CoreError>(out)
    }
    .await;
    session.shutdown().await;
    let out = match result {
        Ok(o) => o,
        Err(e) => {
            let msg = e.to_string();
            observability::record_op("dump", &url, started, None, false, Some(msg));
            return Err(e.into());
        }
    };
    if let Some(path) = out_path.as_deref() {
        crate::write_atomic(path, format!("{out}\n").as_bytes())
            .map_err(|e| anyhow::anyhow!("could not write to {}: {e}", path.display()))?;
        crate::write_stdout(format_args!(
            "payload written to {} ({} bytes, {} lines)",
            path.display(),
            out.len(),
            out.lines().count()
        ))?;
    } else {
        crate::write_stdout(format_args!("{out}"))?;
    }
    let actions = if format == "axtree" || format == "axtree-nested" {
        observability::count_actions(&out)
    } else {
        0
    };
    // The strict checks run after the payload is written, so a caller that
    // wants to see what was extracted still gets it. The exit code is what
    // an unattended workflow reads.
    let mut failures: Vec<String> = Vec::new();
    if let Some(doc) = &markdown_doc {
        // A page with fewer words than the coverage floor is exempt from the
        // strict coverage check: too little text to judge a ratio on. The
        // exemption is reported, because a caller that asked for a check and
        // got none has to know that.
        // The ratio is not judged at all under the floor, so the note
        // does not depend on the ratio: the check was skipped, and a caller
        // that asked for it has to know that it got none.
        if strict
            && doc.coverage.browser_words > 0
            && doc.coverage.browser_words < flashbrowse_core::markdown::COVERAGE_MIN_WORDS
        {
            crate::write_stderr(format_args!(
                "flashbrowse: note: the strict coverage check was skipped: the page has {} words, fewer than the {}-word floor, so the coverage ratio is not judged. --min-words N sets a floor of its own and applies to this page too.",
                doc.coverage.browser_words,
                flashbrowse_core::markdown::COVERAGE_MIN_WORDS
            ));
        }
        if strict && doc.coverage.should_warn() {
            failures.push(format!(
                "the payload covers {:.1}% of the page text",
                doc.coverage.ratio() * 100.0
            ));
        }
        let words = doc.page_words_carried();
        if min_words > 0 && words < min_words {
            failures.push(format!(
                "the payload carries {words} words, fewer than the {min_words} requested"
            ));
        }
    }
    // A depth-limited tree is an incomplete extraction, so --strict has to
    // fail on it: the payload is missing the text below the limit.
    if strict && snapshot_meta.truncated {
        failures.push(format!(
            "the tree was depth-limited to depth {}, and {} nodes were omitted",
            options.max_depth.unwrap_or_default(),
            snapshot_meta.omitted_nodes
        ));
    }
    if !failures.is_empty() {
        let msg = format!("strict check failed: {}", failures.join("; "));
        observability::record_op_with_extras(
            "dump",
            &url,
            started,
            Some((out.len(), actions)),
            false,
            Some(msg.clone()),
            observability::RecordExtras {
                settle: None,
                coverage: markdown_doc.as_ref().map(|doc| doc.coverage.clone()),
                tls_insecure: false,
            },
        );
        return Err(anyhow::anyhow!(msg));
    }
    let coverage = markdown_doc.as_ref().map(|doc| doc.coverage.clone());
    observability::record_op_with_extras(
        "dump",
        &url,
        started,
        Some((out.len(), actions)),
        true,
        None,
        observability::RecordExtras {
            settle: None,
            coverage,
            tls_insecure: false,
        },
    );
    Ok(())
}
