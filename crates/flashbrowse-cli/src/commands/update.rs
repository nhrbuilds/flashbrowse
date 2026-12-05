//! `flashbrowse update` - check for and install a newer release (update channel aware).
//!
//! Channels (env `FLASHBROWSE_UPDATE_CHANNEL`, default `stable`):
//!   * `stable`  - latest `v*` release
//!   * `beta`    - latest `v*-beta*` release
//!   * `nightly` - latest `v*-nightly*` release
//!   * `off`     - never check
//!
//! Without `--check`, downloads the matching platform archive from GitHub
//! Releases and replaces the running executable in place. With `--check`,
//! prints whether a newer version is available without modifying anything.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;

use anyhow::Context;
use serde_json::Value;

/// Update channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
    Nightly,
    Off,
}

impl Channel {
    /// Parse a channel name.
    pub fn parse(s: &str) -> Channel {
        match s.trim().to_ascii_lowercase().as_str() {
            "beta" | "preview" => Channel::Beta,
            "nightly" | "dev" => Channel::Nightly,
            "off" | "none" | "disabled" => Channel::Off,
            _ => Channel::Stable,
        }
    }

    /// Read the channel from the environment (default `stable`).
    pub fn from_env() -> Channel {
        Channel::parse(
            &std::env::var("FLASHBROWSE_UPDATE_CHANNEL").unwrap_or_else(|_| "stable".into()),
        )
    }

    /// Does a release tag match this channel?
    pub fn matches(&self, tag: &str) -> bool {
        match self {
            Channel::Stable => {
                !tag.contains("beta") && !tag.contains("nightly") && !tag.contains("rc")
            }
            Channel::Beta => tag.contains("beta") || tag.contains("rc"),
            Channel::Nightly => tag.contains("nightly"),
            Channel::Off => false,
        }
    }

    /// Name of the channel.
    pub fn name(&self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
            Channel::Nightly => "nightly",
            Channel::Off => "off",
        }
    }
}

/// Attached release asset.
#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    /// Asset filename, e.g. `flashbrowse-linux-x86_64.tar.gz`.
    pub name: String,
    /// Direct download URL.
    pub download_url: String,
}

/// Latest release info.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    /// Release tag, e.g. `v1.2.3`.
    pub tag: String,
    /// Release URL.
    pub url: String,
    /// Attached release assets.
    pub assets: Vec<ReleaseAsset>,
}

fn build_http_client() -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().user_agent("flashbrowse-update/1.0");
    // A token is optional. Without one the GitHub API allows 60 requests an
    // hour per IP, which is enough to hit the limit on a shared or CI
    // network; with one the limit is far higher.
    if let Some(token) = github_token() {
        let mut headers = reqwest::header::HeaderMap::new();
        let value = format!("Bearer {token}")
            .parse::<reqwest::header::HeaderValue>()
            .map_err(|_| "GITHUB_TOKEN is not a valid header value".to_string())?;
        headers.insert(reqwest::header::AUTHORIZATION, value);
        builder = builder.default_headers(headers);
    }
    builder.build().map_err(|e| e.to_string())
}

/// The GitHub token to authenticate with, if the environment has one.
fn github_token() -> Option<String> {
    for name in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// The message for a GitHub API rate limit refusal.
///
/// The API answer says what happened; this adds what the reader can do about
/// it, because a bare "403 Forbidden" sends people looking for a bug.
fn rate_limit_message(reset_epoch: Option<u64>, body: &str) -> String {
    let mut message = String::from(
        "the GitHub API refused the request: the rate limit for unauthenticated requests (60 per hour per IP) is used up",
    );
    if body.contains("rate limit") {
        message = String::from("the GitHub API refused the request: the rate limit is used up");
    }
    if let Some(reset) = reset_epoch {
        message.push_str(&format!(
            "; the limit resets at {} UTC",
            format_utc_hms(reset)
        ));
    }
    message.push_str(
        ". Set GITHUB_TOKEN to a GitHub token to raise the limit, or install the release by hand from https://github.com/nhrbuilds/flashbrowse/releases/latest",
    );
    message
}

/// Format a Unix timestamp as HH:MM:SS UTC.
///
/// The date is not needed: the reset time is only useful within the hour it
/// happens in, and the tool carries no date library.
fn format_utc_hms(epoch_secs: u64) -> String {
    let secs_of_day = epoch_secs % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Fetch the latest release matching `channel` from the GitHub API.
pub async fn latest_release(channel: Channel) -> Result<ReleaseInfo, String> {
    if channel == Channel::Off {
        return Err("update channel is 'off'".to_string());
    }
    match latest_release_via_api(channel).await {
        Ok(info) => Ok(info),
        Err(api_error) => {
            if channel != Channel::Stable {
                return Err(api_error);
            }
            // The API is the only way to list the pre-releases of a
            // channel, but the latest stable release is reachable without
            // it: the releases page redirects to the tag it shows. So a
            // machine that ran into the anonymous rate limit can still
            // update itself.
            match latest_release_via_redirect().await {
                Ok(info) => Ok(info),
                Err(_) => Err(api_error),
            }
        }
    }
}

/// Fetch the latest release matching `channel` from the GitHub API.
async fn latest_release_via_api(channel: Channel) -> Result<ReleaseInfo, String> {
    let client = build_http_client()?;
    let url = "https://api.github.com/repos/nhrbuilds/flashbrowse/releases";
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        let reset = resp
            .headers()
            .get("x-ratelimit-reset")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let body = resp.text().await.unwrap_or_default();
        return Err(rate_limit_message(reset, &body));
    }
    if !status.is_success() {
        return Err(format!("the GitHub API answered {status} for {url}"));
    }
    let list: Vec<Value> = resp.json().await.map_err(|e| e.to_string())?;
    for rel in list {
        let Some(tag) = rel.get("tag_name").and_then(|t| t.as_str()) else {
            continue;
        };
        if rel.get("draft").and_then(|d| d.as_bool()).unwrap_or(false) {
            continue;
        }
        let prerelease = rel
            .get("prerelease")
            .and_then(|p| p.as_bool())
            .unwrap_or(false);
        if !release_matches_channel(tag, prerelease, channel) {
            continue;
        }
        let html = rel
            .get("html_url")
            .and_then(|u| u.as_str())
            .unwrap_or("https://github.com/nhrbuilds/flashbrowse/releases")
            .to_string();
        let assets = rel
            .get("assets")
            .and_then(|a| a.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let name = item.get("name")?.as_str()?.to_string();
                        let download_url = item.get("browser_download_url")?.as_str()?.to_string();
                        Some(ReleaseAsset { name, download_url })
                    })
                    .collect()
            })
            .unwrap_or_default();
        return Ok(ReleaseInfo {
            tag: tag.to_string(),
            url: html,
            assets,
        });
    }
    Err(format!("no {} release found", channel.name()))
}

/// Resolve the latest stable release without the GitHub API.
///
/// The releases page answers with a redirect to the tag of the newest
/// stable release, so one HTTP request is enough. The asset URL follows the
/// same shape for every release, so the archive for this platform is known
/// without listing the assets.
async fn latest_release_via_redirect() -> Result<ReleaseInfo, String> {
    let client = build_http_client()?;
    let resp = client
        .get("https://github.com/nhrbuilds/flashbrowse/releases/latest")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("the releases page answered {}", resp.status()));
    }
    let final_url = resp.url().to_string();
    let tag = final_url.rsplit('/').next().unwrap_or_default().to_string();
    if !tag.starts_with('v') {
        return Err(format!("could not read a release tag from {final_url}"));
    }
    let (asset, _binary) = platform_asset(std::env::consts::OS, std::env::consts::ARCH)?;
    let download_url =
        format!("https://github.com/nhrbuilds/flashbrowse/releases/download/{tag}/{asset}");
    Ok(ReleaseInfo {
        tag: tag.clone(),
        url: format!("https://github.com/nhrbuilds/flashbrowse/releases/tag/{tag}"),
        assets: vec![ReleaseAsset {
            name: asset.to_string(),
            download_url,
        }],
    })
}

/// Does a published release belong to the channel?
///
/// A release that GitHub marks as a pre-release never belongs to the stable
/// channel, whatever its tag says: a tag like `v1.8.0-alpha` carries no
/// channel word, and the release workflow marks every hyphenated tag as a
/// pre-release. The stable channel must not install one.
fn release_matches_channel(tag: &str, prerelease: bool, channel: Channel) -> bool {
    if channel == Channel::Stable && prerelease {
        return false;
    }
    channel.matches(tag)
}

/// Compare semver-ish tags. Returns `true` when `candidate` is newer.
///
/// The numeric core is compared first. At equal cores a version with a
/// pre-release ranks below the same core without one, and pre-release
/// identifiers are compared per semver.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    use std::cmp::Ordering;

    fn split(s: &str) -> (Vec<u64>, Option<Vec<&str>>) {
        let s = s.trim().trim_start_matches('v');
        let s = s.split('+').next().unwrap_or(s);
        match s.split_once('-') {
            Some((core, pre)) => (nums(core), Some(pre.split('.').collect())),
            None => (nums(s), None),
        }
    }

    fn nums(core: &str) -> Vec<u64> {
        core.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }

    fn cmp_ident(x: &str, y: &str) -> Ordering {
        match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        }
    }

    let (a_core, a_pre) = split(candidate);
    let (b_core, b_pre) = split(current);
    for i in 0..a_core.len().max(b_core.len()) {
        let x = a_core.get(i).copied().unwrap_or(0);
        let y = b_core.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    match (a_pre, b_pre) {
        (None, Some(_)) => true,
        (Some(a), Some(b)) => {
            for (x, y) in a.iter().zip(b.iter()) {
                match cmp_ident(x, y) {
                    Ordering::Equal => {}
                    ord => return ord == Ordering::Greater,
                }
            }
            a.len() > b.len()
        }
        _ => false,
    }
}

/// Return `(archive_name, binary_name)` for the target OS and architecture.
pub fn platform_asset(os: &str, arch: &str) -> Result<(&'static str, &'static str), String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok(("flashbrowse-linux-x86_64.tar.gz", "flashbrowse")),
        ("linux", "aarch64") => Ok(("flashbrowse-linux-aarch64.tar.gz", "flashbrowse")),
        ("macos", "aarch64") => Ok(("flashbrowse-macos-aarch64.tar.gz", "flashbrowse")),
        ("macos", "x86_64") => Ok(("flashbrowse-macos-x86_64.tar.gz", "flashbrowse")),
        ("windows", "x86_64") => Ok(("flashbrowse-windows-x86_64.zip", "flashbrowse.exe")),
        _ => Err(format!(
            "unsupported platform {os}/{arch}; build from source with: cargo install --git https://github.com/nhrbuilds/flashbrowse flashbrowse-cli"
        )),
    }
}

/// Extract `binary_name` from a `.tar.gz` archive buffer.
pub fn extract_from_tar_gz(archive_bytes: &[u8], binary_name: &str) -> anyhow::Result<Vec<u8>> {
    let decoder = flate2::read::GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(decoder);
    let expected = OsStr::new(binary_name);
    for entry in archive.entries().context("failed to read tar entries")? {
        let mut entry = entry.context("invalid tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("invalid tar entry path")?;
        if path.file_name() == Some(expected) {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .context("failed to read binary from tar archive")?;
            return Ok(buf);
        }
    }
    anyhow::bail!("binary '{binary_name}' not found in tar.gz archive")
}

/// Extract `binary_name` from a `.zip` archive buffer.
pub fn extract_from_zip(archive_bytes: &[u8], binary_name: &str) -> anyhow::Result<Vec<u8>> {
    let reader = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(reader).context("failed to open zip archive")?;
    let expected = OsStr::new(binary_name);
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).context("invalid zip entry")?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().context("invalid zip entry name")?;
        if Path::new(name.as_ref()).file_name() == Some(expected) {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)
                .context("failed to read binary from zip archive")?;
            return Ok(buf);
        }
    }
    anyhow::bail!("binary '{binary_name}' not found in zip archive")
}

fn extract_binary(
    archive_name: &str,
    archive_bytes: &[u8],
    binary_name: &str,
) -> anyhow::Result<Vec<u8>> {
    if archive_name.ends_with(".tar.gz") {
        extract_from_tar_gz(archive_bytes, binary_name)
    } else if archive_name.ends_with(".zip") {
        extract_from_zip(archive_bytes, binary_name)
    } else {
        anyhow::bail!("unsupported archive format: {archive_name}")
    }
}

/// Atomically replace `target` on disk with `new_bytes`.
pub fn replace_binary_at(target: &Path, new_bytes: &[u8]) -> anyhow::Result<()> {
    let parent = target
        .parent()
        .context("executable path has no parent directory")?;
    let tmp_path = parent.join(format!(".flashbrowse-update-{}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(new_bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::bail!(
                "permission denied writing to {}; re-run with elevated privileges (e.g. sudo)",
                parent.display()
            );
        }
        return Err(e).with_context(|| format!("failed to write {}", tmp_path.display()));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
        {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e).context("failed to mark updated binary executable");
        }
        if let Err(e) = std::fs::rename(&tmp_path, target) {
            let _ = std::fs::remove_file(&tmp_path);
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                anyhow::bail!(
                    "permission denied replacing {}; re-run with elevated privileges (e.g. sudo)",
                    target.display()
                );
            }
            return Err(e).with_context(|| format!("failed to replace {}", target.display()));
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("xattr")
                .args(["-dr", "com.apple.quarantine"])
                .arg(target)
                .status();
        }
    }

    #[cfg(windows)]
    {
        let old_path = target.with_extension("old.exe");
        let _ = std::fs::remove_file(&old_path);
        if let Err(e) = std::fs::rename(target, &old_path) {
            let _ = std::fs::remove_file(&tmp_path);
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                anyhow::bail!(
                    "permission denied replacing {}; re-run from an elevated terminal",
                    target.display()
                );
            }
            return Err(e).with_context(|| format!("failed to stage {}", target.display()));
        }
        if let Err(e) = std::fs::rename(&tmp_path, target) {
            let _ = std::fs::rename(&old_path, target);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e).with_context(|| format!("failed to install {}", target.display()));
        }
        let _ = std::fs::remove_file(&old_path);
    }

    Ok(())
}

async fn install_update(info: &ReleaseInfo, current: &str) -> anyhow::Result<()> {
    let (archive_name, binary_name) = platform_asset(std::env::consts::OS, std::env::consts::ARCH)
        .map_err(|e| anyhow::anyhow!(e))?;
    let asset = info
        .assets
        .iter()
        .find(|a| a.name == archive_name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "release {} does not include {} yet (CI may still be building)",
                info.tag,
                archive_name
            )
        })?;

    crate::write_stdout(format_args!(
        "updating flashbrowse {current} -> {} ...",
        info.tag
    ))?;
    let client = build_http_client().map_err(|e| anyhow::anyhow!(e))?;
    let resp = client
        .get(&asset.download_url)
        .send()
        .await
        .context("failed to download release archive")?
        .error_for_status()
        .context("release archive download returned an error")?;
    let archive_bytes = resp
        .bytes()
        .await
        .context("failed to read release archive")?;

    let binary_bytes = extract_binary(archive_name, &archive_bytes, binary_name)?;
    let exe_path = std::env::current_exe().context("failed to locate current executable")?;
    replace_binary_at(&exe_path, &binary_bytes)?;
    crate::write_stdout(format_args!(
        "updated {} to {}",
        exe_path.display(),
        info.tag
    ))?;
    Ok(())
}

/// `flashbrowse update [--check]`.
pub async fn run(check_only: bool) -> anyhow::Result<()> {
    let channel = Channel::from_env();
    let current = env!("CARGO_PKG_VERSION");
    if channel == Channel::Off {
        crate::write_stdout(format_args!(
            "update channel is 'off' (FLASHBROWSE_UPDATE_CHANNEL=off)"
        ))?;
        return Ok(());
    }
    match latest_release(channel).await {
        Ok(info) => {
            if is_newer(&info.tag, current) {
                if check_only {
                    crate::write_stdout(format_args!(
                        "update available: {current} -> {}",
                        info.tag
                    ))?;
                    crate::write_stdout(format_args!("  {}", info.url))?;
                } else {
                    install_update(&info, current).await?;
                }
            } else {
                crate::write_stdout(format_args!(
                    "flashbrowse {current} is up to date (channel: {})",
                    channel.name()
                ))?;
            }
        }
        Err(e) => {
            if check_only {
                // Never fail a check command when offline or rate-limited.
                crate::write_stderr(format_args!("update check skipped: {e}"));
            } else {
                anyhow::bail!("update failed: {e}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{
        extract_from_tar_gz, extract_from_zip, is_newer, platform_asset, replace_binary_at, Channel,
    };

    #[test]
    fn the_rate_limit_message_names_the_reset_and_the_way_out() {
        let message = super::rate_limit_message(Some(1_796_474_066), "API rate limit exceeded");
        assert!(message.contains("rate limit"), "{message}");
        assert!(message.contains("GITHUB_TOKEN"), "{message}");
        assert!(message.contains("12:34:26 UTC"), "{message}");
    }

    #[test]
    fn the_utc_clock_formats_the_reset_time() {
        assert_eq!(super::format_utc_hms(1_796_474_066), "12:34:26");
        assert_eq!(super::format_utc_hms(0), "00:00:00");
    }

    #[test]
    fn channel_matching() {
        let stable = Channel::Stable;
        assert!(stable.matches("v1.2.3"));
        assert!(!stable.matches("v1.2.3-beta.1"));
        assert!(!stable.matches("v1.2.3-nightly"));
        assert!(Channel::Beta.matches("v1.2.3-beta.1"));
        assert!(Channel::Nightly.matches("v1.2.3-nightly"));
        assert!(!Channel::Off.matches("v1.2.3"));
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(is_newer("v2.0.0", "v1.9.9"));
        assert!(!is_newer("v1.0.0", "v1.0.0"));
        assert!(!is_newer("v0.9.0", "v1.0.0"));
    }

    #[test]
    fn platform_asset_maps_supported_targets() {
        assert_eq!(
            platform_asset("linux", "x86_64").unwrap(),
            ("flashbrowse-linux-x86_64.tar.gz", "flashbrowse")
        );
        assert_eq!(
            platform_asset("macos", "aarch64").unwrap(),
            ("flashbrowse-macos-aarch64.tar.gz", "flashbrowse")
        );
        assert_eq!(
            platform_asset("windows", "x86_64").unwrap(),
            ("flashbrowse-windows-x86_64.zip", "flashbrowse.exe")
        );
        assert!(platform_asset("freebsd", "x86_64").is_err());
    }

    #[test]
    fn extracts_binary_from_tar_gz() {
        let payload = b"#!/bin/sh\necho ok\n";
        let gz_buf = Vec::new();
        let encoder = flate2::write::GzEncoder::new(gz_buf, flate2::Compression::default());
        let mut tar = tar::Builder::new(encoder);

        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "flashbrowse", &payload[..])
            .unwrap();
        let encoder = tar.into_inner().unwrap();
        let bytes = encoder.finish().unwrap();

        let extracted = extract_from_tar_gz(&bytes, "flashbrowse").unwrap();
        assert_eq!(extracted, payload);
    }

    #[test]
    fn extracts_binary_from_zip() {
        let payload = b"MZ-dummy-exe";
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            zw.start_file("flashbrowse.exe", options).unwrap();
            zw.write_all(payload).unwrap();
            zw.finish().unwrap();
        }
        let bytes = buf.into_inner();

        let extracted = extract_from_zip(&bytes, "flashbrowse.exe").unwrap();
        assert_eq!(extracted, payload);
    }

    #[test]
    fn replace_binary_swaps_contents_atomically() {
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("flashbrowse");
        std::fs::write(&target, b"old-binary").unwrap();

        replace_binary_at(&target, b"new-binary").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_stable_channel_never_takes_a_prerelease() {
        use super::release_matches_channel;
        // A hyphenated tag is published as a pre-release, so the stable
        // channel must skip it even though the tag has no channel word.
        assert!(!release_matches_channel(
            "v1.8.0-alpha.1",
            true,
            Channel::Stable
        ));
        assert!(!release_matches_channel(
            "v1.8.0-alpha.1",
            true,
            Channel::Beta
        ));
        assert!(!release_matches_channel(
            "v1.8.0-alpha.1",
            true,
            Channel::Nightly
        ));
        // A pre-release that names a channel belongs to that channel.
        assert!(release_matches_channel(
            "v1.8.0-beta.1",
            true,
            Channel::Beta
        ));
        // A release that is not marked as a pre-release follows the tag.
        assert!(release_matches_channel("v1.7.1", false, Channel::Stable));
        assert!(release_matches_channel(
            "v1.8.0-beta.1",
            false,
            Channel::Beta
        ));
        assert!(!release_matches_channel(
            "v1.8.0-beta.1",
            false,
            Channel::Stable
        ));
        assert!(release_matches_channel(
            "v1.8.0-nightly.1",
            false,
            Channel::Nightly
        ));
    }

    #[test]
    fn prerelease_ordering() {
        assert!(is_newer("1.0.3", "1.0.2"));
        assert!(!is_newer("v1.0.2", "1.0.2"));
        assert!(!is_newer("1.0.2", "v1.0.2"));
        assert!(is_newer("1.0.2", "1.0.2-rc.1"));
        assert!(!is_newer("v1.0.2-rc.1", "1.0.2"));
        assert!(is_newer("1.0.2-rc.2", "1.0.2-rc.1"));
        assert!(!is_newer("1.0.2-rc.1", "1.0.2-rc.2"));
        assert!(is_newer("1.1.0-beta.1", "1.0.2"));
        assert!(is_newer("1.0.2-rc.10", "1.0.2-rc.9"));
        assert!(is_newer("1.0.2-rc.1.1", "1.0.2-rc.1"));
        assert!(is_newer("1.0.2-rc", "1.0.2-beta"));
    }
}
