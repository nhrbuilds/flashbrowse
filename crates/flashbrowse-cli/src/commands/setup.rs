//! `flashbrowse setup` - download Chrome-for-Testing.
//!
//! Two builds are on offer, in separate directories:
//!
//! - `--chrome shell` (the default) downloads the small headless shell into
//!   `~/.cache/flashbrowse/chrome/` (Linux/macOS) or
//!   `%LOCALAPPDATA%\flashbrowse\chrome\` (Windows).
//! - `--chrome full` downloads the full Chrome for Testing build into
//!   `~/.cache/flashbrowse/chrome-full/`. Only that build separates a
//!   cross-site frame into its own process, so it is the one that can read a
//!   cross-site iframe.
//!
//! `find_chrome()` then falls back to these directories, so no separate
//! Chrome install is needed.
//!
//! This downloads a browser binary; it installs no system packages and does
//! not manage the browser's shared libraries. On a minimal Linux image the
//! browser's system library set has to be present first; see the Linux package
//! guidance in the README and your distribution's package documentation.
//!
//! Pin the CFT version with env `FLASHBROWSE_CHROME_VERSION` (e.g. `131.0.6778.85`).

use std::path::PathBuf;

use flashbrowse_cdp::ChromeVariant;
use futures_util::StreamExt;
use serde_json::Value;

/// Chrome-for-Testing channel metadata (Stable, Beta, Dev, Canary).
const VERSIONS_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

/// Chrome-for-Testing metadata for every published version, with downloads.
///
/// The channel document above publishes `channels` only, so a pinned version
/// has to be resolved from this one: it carries the `versions` array.
const ALL_VERSIONS_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/known-good-versions-with-downloads.json";

/// The cache dir of one managed build.
pub fn managed_chrome_dir(variant: ChromeVariant) -> PathBuf {
    flashbrowse_cdp::managed_chrome_root(variant)
}

/// Locate an already-installed managed binary, if any.
pub fn find_managed_binary(variant: ChromeVariant) -> Option<PathBuf> {
    flashbrowse_cdp::find_managed_binary(variant)
}

fn platform_key() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "mac-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "mac-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "win64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86"))]
    {
        "win32"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        "unsupported"
    }
}

/// Fetch and parse one Chrome-for-Testing metadata document.
async fn fetch_metadata(client: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// Pick a pinned version out of the Chrome-for-Testing `versions` array.
///
/// Returns `(version, downloads)`.
fn pinned_download(meta: &Value, want: &str) -> anyhow::Result<(String, Value)> {
    let versions = meta
        .get("versions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("no versions[] in {ALL_VERSIONS_URL} (pin {want})"))?;
    let entry = versions
        .iter()
        .find(|v| v.get("version").and_then(|x| x.as_str()) == Some(want))
        .ok_or_else(|| anyhow::anyhow!("Chrome version {want} not in CFT metadata"))?;
    let version = entry
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or(want)
        .to_string();
    let downloads = entry
        .get("downloads")
        .ok_or_else(|| anyhow::anyhow!("no downloads for pinned version {want}"))?
        .clone();
    Ok((version, downloads))
}

/// Pick the download URL for one variant and this platform.
///
/// The headless shell is preferred for the shell variant (it is much smaller
/// and has no renderer process separation anyway); the full variant needs the
/// full `chrome` download, which is the build that separates a cross-site
/// frame into its own process.
/// Returns `(url, version)`.
async fn resolve_download(
    client: &reqwest::Client,
    variant: ChromeVariant,
) -> anyhow::Result<(String, String)> {
    let pinned = std::env::var("FLASHBROWSE_CHROME_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (version, downloads) = if let Some(ref want) = pinned {
        // A pinned version is not in the channel document: that one lists the
        // four channels only, so resolve the pin from the full version list.
        let meta = fetch_metadata(client, ALL_VERSIONS_URL).await?;
        pinned_download(&meta, want)?
    } else {
        let meta = fetch_metadata(client, VERSIONS_URL).await?;
        let stable = meta
            .get("channels")
            .and_then(|c| c.get("Stable"))
            .ok_or_else(|| anyhow::anyhow!("unexpected metadata shape"))?;
        let version = stable
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let downloads = stable
            .get("downloads")
            .ok_or_else(|| anyhow::anyhow!("no downloads in metadata"))?
            .clone();
        (version, downloads)
    };
    let platform = platform_key();
    if platform == "unsupported" {
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        anyhow::bail!(
            "unsupported platform for managed Chrome ({os}/{arch}). \
             Install Chrome manually and pass --chrome-path."
        );
    }
    match pick_download(&downloads, platform, variant) {
        Some(url) => Ok((url, version)),
        None => anyhow::bail!(
            "no chrome download for {platform} (version {version}, variant {})",
            variant.as_str()
        ),
    }
}

/// Pick the download URL of one variant for one platform.
///
/// The metadata layout is `downloads[kind][]`, where every entry carries a
/// `platform` and a `url`. The shell variant takes the headless shell
/// first (it is much smaller) and falls back to the full build; the full
/// variant takes only the full build, because the shell cannot separate a
/// cross-site frame.
fn pick_download(downloads: &Value, platform: &str, variant: ChromeVariant) -> Option<String> {
    let kinds: &[&str] = match variant {
        ChromeVariant::Shell => &["chrome-headless-shell", "chrome"],
        ChromeVariant::Full => &["chrome"],
        // An unknown variant downloads the full build, which can run every
        // page the shell can.
        _ => &["chrome"],
    };
    for kind in kinds {
        let Some(arr) = downloads.get(kind).and_then(|v| v.as_array()) else {
            continue;
        };
        for entry in arr {
            if entry.get("platform").and_then(|p| p.as_str()) != Some(platform) {
                continue;
            }
            if let Some(url) = entry.get("url").and_then(|u| u.as_str()) {
                return Some(url.to_string());
            }
        }
    }
    None
}

/// `flashbrowse setup [--force] [--chrome shell|full]` - download
/// Chrome-for-Testing.
///
/// The variant decides which build is downloaded and where it lands: the
/// headless shell into `chrome/`, the full Chrome for Testing build into
/// `chrome-full/`. The two installs never overwrite each other.
pub async fn run(force: bool, variant: ChromeVariant) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let dir = managed_chrome_dir(variant);
    if !force {
        if let Some(bin) = find_managed_binary(variant) {
            crate::write_stdout(format_args!(
                "managed Chrome already installed at {}",
                bin.display()
            ))?;
            crate::write_stdout(format_args!(
                "(run 'flashbrowse setup --force' to reinstall)"
            ))?;
            flashbrowse_core::observability::record_op(
                "setup", "cached", started, None, true, None,
            );
            return Ok(());
        }
    }

    let client = reqwest::Client::builder()
        .user_agent("flashbrowse-setup/0.1")
        .build()?;
    crate::write_stderr(format_args!(
        "resolving Chrome-for-Testing stable ({} ...)...",
        platform_key()
    ));
    let (url, version) = resolve_download(&client, variant).await?;
    crate::write_stderr(format_args!(
        "chrome ({}) {version} <- {url}",
        variant.as_str()
    ));

    // Download zip streaming to a unique temp file (symlink-safe: O_EXCL
    // semantics via create_new, and a per-pid name so concurrent runs
    // cannot clobber each other).
    let tmp_zip = std::env::temp_dir().join(format!(
        "flashbrowse-chrome-{}-{}.zip",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let cleanup = || {
        let _ = std::fs::remove_file(&tmp_zip);
    };
    let download = async {
        let resp = client.get(&url).send().await?.error_for_status()?;
        let total = resp.content_length().unwrap_or(0);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_zip)?;
        let mut downloaded: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            use std::io::Write;
            file.write_all(&chunk)?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if total > 0 {
                crate::write_stderr_raw(format_args!(
                    "\r  downloaded {:.1} / {:.1} MB",
                    downloaded as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ));
            }
        }
        crate::write_stderr(format_args!(""));
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if let Err(e) = download {
        cleanup();
        return Err(e);
    }

    // Extract (same-dir temp then rename for atomicity).
    std::fs::create_dir_all(&dir)?;
    let extract_tmp = dir.join(".extract-tmp");
    let _ = std::fs::remove_dir_all(&extract_tmp);
    std::fs::create_dir_all(&extract_tmp)?;
    let file = std::fs::File::open(&tmp_zip)?;
    let mut zip = zip::ZipArchive::new(file)?;
    zip.extract(&extract_tmp)?;
    // Flatten a single top-level dir if present (chrome-linux64/ → .).
    //
    // An app bundle is never flattened: the macOS build of Chrome for
    // Testing is a "Google Chrome for Testing.app" directory whose contents
    // are the bundle, and moving them up would break the binary inside it.
    let mut staged: Vec<PathBuf> = vec![];
    for entry in std::fs::read_dir(&extract_tmp)? {
        let entry = entry?;
        staged.push(entry.path());
    }
    if let [single] = staged.as_slice() {
        let is_bundle = single
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".app"));
        if single.is_dir() && !is_bundle {
            for entry in std::fs::read_dir(single)? {
                let entry = entry?;
                let dst = extract_tmp.join(entry.file_name());
                std::fs::rename(entry.path(), &dst)?;
            }
            let _ = std::fs::remove_dir(single);
        }
    }
    // Move staged contents into final dir (replace previous install).
    for entry in std::fs::read_dir(&extract_tmp)? {
        let entry = entry?;
        let dst = dir.join(entry.file_name());
        if dst.exists() {
            let _ = std::fs::remove_dir_all(&dst);
            let _ = std::fs::remove_file(&dst);
        }
        std::fs::rename(entry.path(), &dst)?;
    }
    std::fs::remove_dir(&extract_tmp)?;
    let _ = std::fs::remove_file(&tmp_zip);

    let bin = find_managed_binary(variant).ok_or_else(|| {
        anyhow::anyhow!(
            "download finished but binary not found under {}",
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
    }
    // Record version.
    std::fs::write(dir.join("VERSION"), &version)?;
    // Verify it runs.
    let out = std::process::Command::new(&bin).arg("--version").output();
    match out {
        Ok(o) if o.status.success() => {
            crate::write_stdout(format_args!(
                "OK managed Chrome {} at {}",
                String::from_utf8_lossy(&o.stdout).trim(),
                bin.display()
            ))?;
        }
        _ => crate::write_stdout(format_args!(
            "installed at {} (verify manually)",
            bin.display()
        ))?,
    }
    if variant == ChromeVariant::Full {
        crate::write_stdout(format_args!(
            "this build separates a cross-site frame into its own process"
        ))?;
        crate::write_stdout(format_args!(
            "run it with: FLASHBROWSE_CHROME_VARIANT=full flashbrowse open https://example.com"
        ))?;
    }
    crate::write_stdout(format_args!("try: flashbrowse open https://example.com"))?;
    flashbrowse_core::observability::record_op(
        "setup",
        &format!("{}:{version}", variant.as_str()),
        started,
        None,
        true,
        None,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A pinned version is resolved out of the `versions` array, which only the
    /// full version list carries.
    /// The full variant must take the full build, never the headless shell:
    /// the shell cannot separate a cross-site frame.
    #[test]
    fn the_full_variant_downloads_the_full_build() {
        let downloads = json!({
            "chrome-headless-shell": [
                {"platform": "linux64", "url": "https://example.invalid/shell"}
            ],
            "chrome": [
                {"platform": "linux64", "url": "https://example.invalid/full"}
            ]
        });
        assert_eq!(
            pick_download(&downloads, "linux64", ChromeVariant::Full).as_deref(),
            Some("https://example.invalid/full")
        );
    }

    /// The shell variant takes the small headless shell when it is there.
    #[test]
    fn the_shell_variant_prefers_the_headless_shell() {
        let downloads = json!({
            "chrome-headless-shell": [
                {"platform": "linux64", "url": "https://example.invalid/shell"}
            ],
            "chrome": [
                {"platform": "linux64", "url": "https://example.invalid/full"}
            ]
        });
        assert_eq!(
            pick_download(&downloads, "linux64", ChromeVariant::Shell).as_deref(),
            Some("https://example.invalid/shell")
        );
    }

    /// A platform with no download must not fall back to another platform.
    #[test]
    fn a_missing_platform_download_is_not_substituted() {
        let downloads = json!({
            "chrome": [
                {"platform": "mac-arm64", "url": "https://example.invalid/mac"}
            ]
        });
        assert_eq!(
            pick_download(&downloads, "linux64", ChromeVariant::Full),
            None
        );
    }

    /// The full variant must not quietly take the headless shell.
    #[test]
    fn the_full_variant_refuses_the_headless_shell() {
        let downloads = json!({
            "chrome-headless-shell": [
                {"platform": "linux64", "url": "https://example.invalid/shell"}
            ]
        });
        assert_eq!(
            pick_download(&downloads, "linux64", ChromeVariant::Full),
            None
        );
    }

    #[test]
    fn pinned_version_is_resolved_from_the_versions_array() {
        let meta = json!({
            "timestamp": "2026-12-04T00:00:00.000Z",
            "versions": [
                {
                    "version": "131.0.6778.85",
                    "downloads": {"chrome": [{"platform": "linux64", "url": "https://example.invalid/old"}]}
                },
                {
                    "version": "158.0.8127.107",
                    "downloads": {"chrome": [{"platform": "mac-arm64", "url": "https://example.invalid/new"}]}
                }
            ]
        });
        let (version, downloads) =
            pinned_download(&meta, "158.0.8127.107").expect("the pinned version is listed");
        assert_eq!(version, "158.0.8127.107");
        let url = downloads["chrome"][0]["url"]
            .as_str()
            .expect("a download url");
        assert_eq!(url, "https://example.invalid/new");
    }

    /// The channel document Google serves publishes `channels` only, so a pin
    /// resolved against it has to fail loudly instead of silently.
    #[test]
    fn pinned_version_reports_metadata_without_a_versions_array() {
        let meta = json!({
            "timestamp": "2026-12-04T00:00:00.000Z",
            "channels": {"Stable": {"version": "158.0.8127.107"}}
        });
        let error = pinned_download(&meta, "158.0.8127.107").expect_err("no versions array");
        assert!(
            error.to_string().contains("no versions[]"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn pinned_version_reports_an_unknown_version() {
        let meta = json!({"versions": [{"version": "1.2.3.4", "downloads": {}}]});
        let error = pinned_download(&meta, "158.0.8127.107").expect_err("unknown version");
        assert!(
            error.to_string().contains("not in CFT metadata"),
            "unexpected error: {error}"
        );
    }
}
