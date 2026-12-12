use super::*;

/// Parse an optional strictly-positive float (inches). Missing uses `default`;
/// a present-but-invalid value is an error rather than a silent fallback.
fn arg_positive_f64(args: &Args, key: &str, default: f64) -> Result<f64, McpError> {
    let n = arg_opt_number(args, key)?.unwrap_or(default);
    if n <= 0.0 {
        return Err(McpError::InvalidParams(format!(
            "'{}' must be a positive number, got {n}",
            args.name(key)
        )));
    }
    Ok(n)
}

/// Parse an optional non-negative float (inches). Missing uses `default`.
fn arg_non_negative_f64(args: &Args, key: &str, default: f64) -> Result<f64, McpError> {
    let n = arg_opt_number(args, key)?.unwrap_or(default);
    if n < 0.0 {
        return Err(McpError::InvalidParams(format!(
            "'{}' must be a non-negative number, got {n}",
            args.name(key)
        )));
    }
    Ok(n)
}

/// The longest file name the tool accepts.
///
/// A file name component is 255 bytes on the common file systems, so a
/// longer name can never be written. The limit is checked before the file
/// system is touched, so the caller gets a message it can act on.
const MAX_FILE_NAME_LEN: usize = 200;

pub(super) fn is_windows_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(super) async fn call_pdf(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let name = arg_string(arguments, "name")?;
    // A caller that passes the file name it wants may carry the extension
    // itself, so "report.pdf" is the same request as "report".
    let stem = name.strip_suffix(".pdf").unwrap_or(&name);
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || is_windows_reserved_stem(stem)
    {
        return Err(McpError::InvalidParams(
            "pdf 'name' must use only letters, digits, '-' or '_' and not be a reserved device name"
                .to_string(),
        ));
    }
    // The name becomes a file name, so it is checked against the length the
    // file system can hold. A name that is too long is refused here, with
    // the limit named, instead of reaching the file system and failing
    // with an operating system error the caller cannot act on.
    if stem.len() > MAX_FILE_NAME_LEN {
        return Err(McpError::InvalidParams(format!(
            "pdf 'name' must be at most {MAX_FILE_NAME_LEN} characters, got {}",
            stem.len()
        )));
    }
    let name = stem.to_string();
    let root = mcp_file_root(default_config)?;
    let pdf_dir = root.join("pdfs");
    tokio::fs::create_dir_all(&pdf_dir)
        .await
        .map_err(|e| McpError::Internal(format!("cannot create pdf directory: {e}")))?;
    let pdf_dir = tokio::fs::canonicalize(&pdf_dir)
        .await
        .map_err(|e| McpError::Internal(format!("cannot resolve pdf directory: {e}")))?;
    if !pdf_dir.starts_with(&root) {
        return Err(McpError::InvalidParams(
            "pdf directory resolves outside the configured root".to_string(),
        ));
    }
    let path = pdf_dir.join(format!("{name}.pdf"));

    let scale = arg_opt_number(arguments, "scale")?.unwrap_or(1.0);
    if !(0.1..=2.0).contains(&scale) {
        return Err(McpError::InvalidParams(
            "pdf 'scale' must be a number in 0.1..=2.0".to_string(),
        ));
    }
    let defaults = PdfExportOptions::default();
    let paper_width = arg_positive_f64(arguments, "paper_width", defaults.paper_width)?;
    let paper_height = arg_positive_f64(arguments, "paper_height", defaults.paper_height)?;
    let margin_top = arg_non_negative_f64(arguments, "margin_top", defaults.margin_top)?;
    let margin_right = arg_non_negative_f64(arguments, "margin_right", defaults.margin_right)?;
    let margin_bottom = arg_non_negative_f64(arguments, "margin_bottom", defaults.margin_bottom)?;
    let margin_left = arg_non_negative_f64(arguments, "margin_left", defaults.margin_left)?;
    // The margins have to fit on the paper. A margin set wider than the
    // sheet is refused here, with the numbers, rather than reaching the
    // browser as a request it answers with an error of its own.
    let margin_width = margin_left + margin_right;
    let margin_height = margin_top + margin_bottom;
    if margin_width >= paper_width || margin_height >= paper_height {
        return Err(McpError::InvalidParams(format!(
            "the margins ({margin_width} x {margin_height} inches) do not fit on the paper ({paper_width} x {paper_height} inches)"
        )));
    }
    let opts = PdfExportOptions {
        landscape: arg_bool(arguments, "landscape")?,
        print_background: arg_bool_or(arguments, "print_background", true)?,
        scale,
        paper_width,
        paper_height,
        margin_top,
        margin_right,
        margin_bottom,
        margin_left,
        prefer_css_page_size: arg_bool(arguments, "prefer_css_page_size")?,
        prepare_lazy_content: arg_bool_or(arguments, "prepare_lazy_content", true)?,
        timeout_ms: arg_opt_u64(arguments, "timeout_ms")?
            .unwrap_or(SCREENSHOT_PREPARE_MS_DEFAULT)
            .clamp(500, SCREENSHOT_PREPARE_MS_MAX),
    };
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match session.print_to_pdf_with_options(opts).await {
        Ok(bytes) => {
            // Write to a new file and replace the destination atomically.
            // Renaming replaces a destination symlink instead of following it.
            let size = bytes.len();
            let result = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
                use std::io::Write;
                let mut temp = tempfile::NamedTempFile::new_in(pdf_dir)?;
                temp.write_all(&bytes)?;
                temp.persist(&path).map_err(|error| error.error)?;
                Ok(path)
            })
            .await
            .map_err(|e| McpError::Internal(format!("pdf write task failed: {e}")))?;
            let path = result.map_err(|e| McpError::Internal(format!("cannot write pdf: {e}")))?;
            let resp = serde_json::json!({
                "path": path.to_string_lossy(),
                "bytes": size,
            });
            Ok(ToolResult::text(resp.to_string()))
        }
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

pub(super) fn storage_state_path(
    config: &flashbrowse_core::SessionConfig,
    name: &str,
) -> Result<std::path::PathBuf, McpError> {
    // A caller that passes the file name it wants may carry the extension
    // itself, so "state.json" is the same request as "state".
    let stem = name.strip_suffix(".json").unwrap_or(name);
    if stem.is_empty()
        || stem == "."
        || stem == ".."
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || is_windows_reserved_stem(stem)
    {
        return Err(McpError::InvalidParams(
            "name must be a simple file name without a path or extension and not a reserved device name"
                .into(),
        ));
    }
    // The name becomes a file name, so it is checked against the length the
    // file system can hold. A name that is too long is refused here, with
    // the limit named, instead of reaching the file system and failing
    // with an operating system error the caller cannot act on.
    if stem.len() > MAX_FILE_NAME_LEN {
        return Err(McpError::InvalidParams(format!(
            "name must be at most {MAX_FILE_NAME_LEN} characters, got {}",
            stem.len()
        )));
    }
    let name = stem;
    let root = config
        .storage_state_root
        .clone()
        .unwrap_or_else(|| flashbrowse_core::paths::cache_dir().join("storage-state"));
    std::fs::create_dir_all(&root).map_err(|error| McpError::Internal(error.to_string()))?;
    let root =
        std::fs::canonicalize(&root).map_err(|error| McpError::Internal(error.to_string()))?;
    let path = root.join(format!("{name}.json"));
    if path.exists() {
        let canonical =
            std::fs::canonicalize(&path).map_err(|error| McpError::Internal(error.to_string()))?;
        if !canonical.starts_with(&root) {
            return Err(McpError::InvalidParams(
                "storage-state file resolves outside the configured root".into(),
            ));
        }
    }
    Ok(path)
}

/// Write a rendered tree to a file named by the caller.
///
/// The name is a single component checked like a PDF name: letters, digits,
/// `-` and `_`, with an optional `.txt`/`.md` extension. The file lands in
/// `<file root>/trees/`, which is canonicalized and must stay inside the
/// root, so no `..` or absolute path can escape it. The summary names the
/// path, the size and the action count, which is all an agent needs in
/// context while the tree itself sits in the file.
/// Refuse a tree file name the tool would not write.
///
/// The check needs no browser, so a handler runs it before it opens or reads
/// a page: a bad name then costs nothing.
pub(super) fn check_tree_filename(filename: &str) -> Result<(), McpError> {
    let stem = filename
        .strip_suffix(".txt")
        .or_else(|| filename.strip_suffix(".md"))
        .unwrap_or(filename);
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || is_windows_reserved_stem(stem)
    {
        return Err(McpError::InvalidParams(
            "'filename' must use only letters, digits, '-' or '_' and not be a reserved device name"
                .to_string(),
        ));
    }
    if stem.len() > MAX_FILE_NAME_LEN {
        return Err(McpError::InvalidParams(format!(
            "'filename' must be at most {MAX_FILE_NAME_LEN} characters, got {}",
            stem.len()
        )));
    }
    Ok(())
}

/// Write a tree under the file root's `trees` directory and answer with one
/// summary line.
pub(super) async fn write_tree_file(
    config: &flashbrowse_core::SessionConfig,
    filename: &str,
    tree: &str,
) -> Result<String, McpError> {
    check_tree_filename(filename)?;
    let root = mcp_file_root(config)?;
    let directory = root.join("trees");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|e| McpError::Internal(format!("cannot create trees directory: {e}")))?;
    let directory = tokio::fs::canonicalize(&directory)
        .await
        .map_err(|e| McpError::Internal(format!("cannot resolve trees directory: {e}")))?;
    if !directory.starts_with(&root) {
        return Err(McpError::InvalidParams(
            "trees directory resolves outside the configured root".to_string(),
        ));
    }
    let path = directory.join(filename);
    write_private_file(&path, tree.as_bytes()).await?;
    Ok(format!(
        "tree written to {} ({} bytes, {} lines, {} action ids)",
        path.display(),
        tree.len(),
        tree.lines().count(),
        flashbrowse_core::observability::count_actions(tree)
    ))
}

pub(super) fn mcp_file_root(
    config: &flashbrowse_core::SessionConfig,
) -> Result<std::path::PathBuf, McpError> {
    let root = config
        .mcp_file_root
        .clone()
        .unwrap_or_else(|| flashbrowse_core::paths::cache_dir().join("files"));
    std::fs::create_dir_all(&root).map_err(|error| McpError::Internal(error.to_string()))?;
    std::fs::canonicalize(root).map_err(|error| McpError::Internal(error.to_string()))
}

pub(super) fn resolve_upload_files(
    config: &flashbrowse_core::SessionConfig,
    values: &[Value],
) -> Result<Vec<std::path::PathBuf>, McpError> {
    if values.is_empty() || values.len() > 20 {
        return Err(McpError::InvalidParams(
            "files must contain between 1 and 20 file paths".into(),
        ));
    }
    let root = mcp_file_root(config)?;
    values
        .iter()
        .map(|value| {
            let raw = value.as_str().ok_or_else(|| {
                McpError::InvalidParams("each files item must be a path string".into())
            })?;
            let candidate = std::path::Path::new(raw);
            let candidate = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                root.join(candidate)
            };
            let canonical = std::fs::canonicalize(candidate).map_err(|error| {
                McpError::InvalidParams(format!("cannot access upload file: {error}"))
            })?;
            if !canonical.starts_with(&root) || !canonical.is_file() {
                return Err(McpError::InvalidParams(
                    "upload files must be regular files within the configured MCP file root".into(),
                ));
            }
            Ok(canonical)
        })
        .collect()
}

/// Write a file that only the owner can read.
///
/// The file is created with mode 0600 from birth, so there is no moment in
/// which it exists with a wider mode, and it is written through a temporary
/// file in the same directory so a reader never sees a half-written file.
async fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), McpError> {
    let directory = path
        .parent()
        .ok_or_else(|| McpError::Internal(format!("{} has no parent directory", path.display())))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| McpError::Internal(format!("{} has no file name", path.display())))?;
    let temporary = directory.join(format!(".{name}.tmp"));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| {
                McpError::Internal(format!("cannot write {}: {error}", temporary.display()))
            })?;
        file.write_all(bytes).map_err(|error| {
            McpError::Internal(format!("cannot write {}: {error}", temporary.display()))
        })?;
        file.sync_all().map_err(|error| {
            McpError::Internal(format!("cannot write {}: {error}", temporary.display()))
        })?;
    }
    #[cfg(not(unix))]
    {
        tokio::fs::write(&temporary, bytes).await.map_err(|error| {
            McpError::Internal(format!("cannot write {}: {error}", temporary.display()))
        })?;
    }
    tokio::fs::rename(&temporary, path)
        .await
        .map_err(|error| McpError::Internal(format!("cannot write {}: {error}", path.display())))?;
    Ok(())
}
pub(super) async fn call_storage_state(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action = arg_string(arguments, "action")?;
    let name = arg_string(arguments, "name")?;
    let path = storage_state_path(config, &name)?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match action.as_str() {
        "export" => {
            let state = session
                .export_storage_state()
                .await
                .map_err(|error| McpError::Internal(error.to_string()))?;
            let encoded = serde_json::to_vec_pretty(&state)
                .map_err(|error| McpError::Internal(error.to_string()))?;
            // The file carries plaintext cookies, so it is created 0600
            // from birth: there must be no window in which another user on the
            // machine can read it. The write goes to a temporary file in the
            // same directory and is renamed over the final path.
            write_private_file(&path, &encoded).await?;
            Ok(ToolResult::text(format!(
                "Storage state exported as {name}"
            )))
        }
        "import" => {
            let encoded = tokio::fs::read(&path).await.map_err(|error| {
                McpError::InvalidParams(format!("cannot read storage state: {error}"))
            })?;
            let state: Value = serde_json::from_slice(&encoded).map_err(|error| {
                McpError::InvalidParams(format!("invalid storage-state JSON: {error}"))
            })?;
            match session.import_storage_state(&state).await {
                Ok(tree) => Ok(ToolResult::text(tree)),
                // A state the session refuses is the caller's file, not a
                // server fault, and the message must name the file instead of
                // blaming a navigation that never happened.
                Err(flashbrowse_core::CoreError::StorageState(message)) => {
                    Err(McpError::InvalidParams(message))
                }
                Err(error) => Err(McpError::Internal(error.to_string())),
            }
        }
        _ => Err(McpError::InvalidParams(
            "action must be import or export".into(),
        )),
    }
}

pub(super) async fn call_upload(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action_id = arg_u32(arguments, "action_id")?;
    let values = match arguments.get("files")? {
        Some(Value::Array(values)) => values,
        Some(other) if !other.is_null() => {
            return Err(arguments.wrong_type("files", "an array of paths", other))
        }
        _ => {
            return Err(McpError::InvalidParams(
                "files must be an array of paths".into(),
            ))
        }
    };
    let files = resolve_upload_files(config, values)?;
    let options = arg_snapshot_options(arguments)?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    session.set_snapshot_options(options);
    // A file the browser has picked up cannot be taken back, so a scope that
    // is not in the tree is refused before the input is touched.
    if let Some(refusal) = refuse_unknown_scope(session, options) {
        return Ok(refusal);
    }
    let uploaded = session.upload_files(action_id, &files).await;
    match uploaded {
        Ok(tree) => {
            let meta = session.snapshot_meta();
            Ok(tree_result(tree, meta, options))
        }
        Err(error) => Err(McpError::InvalidParams(error.to_string())),
    }
}

pub(super) async fn call_downloads(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_opt_string(arguments, "action")?.unwrap_or_else(|| "list".into());
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    if action == "wait" {
        let guid = arg_string(arguments, "guid")?;
        let timeout_ms = arg_opt_u64(arguments, "timeout_ms")?
            .unwrap_or(10_000)
            .clamp(100, 20_000);
        let now = tokio::time::Instant::now();
        let deadline = now
            .checked_add(std::time::Duration::from_millis(timeout_ms))
            .unwrap_or(now);
        loop {
            if let Some(download) = session
                .downloads()
                .into_iter()
                .find(|item| item.guid == guid)
            {
                if download.state != "inProgress" || tokio::time::Instant::now() >= deadline {
                    return Ok(ToolResult::text(
                        serde_json::to_string(&download).unwrap_or_default(),
                    ));
                }
            } else if tokio::time::Instant::now() >= deadline {
                return Err(McpError::InvalidParams(format!(
                    "unknown download guid: {guid}"
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    if action != "list" {
        return Err(McpError::InvalidParams(
            "action must be list or wait".into(),
        ));
    }
    let result = serde_json::json!({
        "download_dir": session.download_dir(),
        "downloads": session.downloads(),
    });
    Ok(ToolResult::text(
        serde_json::to_string(&result).unwrap_or_default(),
    ))
}
