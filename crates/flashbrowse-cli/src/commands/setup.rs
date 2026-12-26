//! `flashbrowse setup` - download the browsers flashbrowse drives.
//!
//! `--browser` selects what is installed. Without it the command installs
//! managed Chrome and nothing else, exactly as it always has.
//!
//! - `chrome` (the default) downloads Chrome for Testing. Two builds are on
//!   offer, in separate directories: `--chrome shell` (the default) downloads
//!   the small headless shell into `~/.cache/flashbrowse/chrome/`
//!   (Linux/macOS) or `%LOCALAPPDATA%\flashbrowse\chrome\` (Windows), and
//!   `--chrome full` downloads the full Chrome for Testing build into
//!   `~/.cache/flashbrowse/chrome-full/`. Only that build separates a
//!   cross-site frame into its own process, so it is the one that can read a
//!   cross-site iframe.
//! - `firefox` downloads the Linux Firefox build from Mozilla's release
//!   archive, checks it against that release's `SHA256SUMS`, and installs it
//!   into `~/.cache/flashbrowse/firefox/`, where Firefox discovery finds it.
//!   macOS and Windows are refused: Mozilla's own installer is the supported
//!   way to install Firefox there.
//! - `blood` downloads Blood Browser from its own release assets, checks it
//!   against that release's `SHA256SUMS`, and installs it into
//!   `~/.cache/flashbrowse/blood/`. Blood Browser speaks CDP, so flashbrowse
//!   attaches to it with `--cdp-url`.
//! - `ladybird` downloads the pinned Ladybird AppImage named by Ladybird's own
//!   release manifest, checks it against the digest that manifest publishes,
//!   and extracts it into `~/.cache/flashbrowse/ladybird/squashfs-root/`.
//!
//! `--browser` may be given more than once and accepts a comma-separated list.
//! Every named browser is installed, in the order it was named, and the first
//! failure stops the run. An asset whose SHA-256 is not the one the release
//! publishes is never installed.
//!
//! `find_chrome()` and `find_firefox()` then fall back to these directories,
//! so no separate browser install is needed.
//!
//! This downloads browser binaries; it installs no system packages and does
//! not manage the browsers' shared libraries. On a minimal Linux image the
//! browser's system library set has to be present first; see the Linux package
//! guidance in the README and your distribution's package documentation.
//!
//! Pin the CFT version with env `FLASHBROWSE_CHROME_VERSION` (e.g. `131.0.6778.85`)
//! and the Firefox version with env `FLASHBROWSE_FIREFOX_VERSION` (e.g. `162.0.2`).

use std::path::{Path, PathBuf};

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

/// Mozilla's release archive, which publishes every build and the
/// `SHA256SUMS` of each release.
const FIREFOX_ARCHIVE_URL: &str = "https://archive.mozilla.org/pub/firefox/releases";

/// Mozilla's product details document, which names the current release.
const FIREFOX_VERSIONS_URL: &str = "https://product-details.mozilla.org/1.0/firefox_versions.json";

/// The release page that redirects to Blood Browser's latest release.
const BLOOD_LATEST_URL: &str = "https://github.com/context-dot-dev/blood-browser/releases/latest";

/// The download base of one Blood Browser release; the tag is appended.
const BLOOD_DOWNLOAD_BASE: &str =
    "https://github.com/context-dot-dev/blood-browser/releases/download";

/// Ladybird's own release manifest, which names every download of every
/// release with its size and SHA-256.
const LADYBIRD_MANIFEST_URL: &str = "https://download.ladybird.org/releases.json";

/// The Ladybird release this build installs.
const LADYBIRD_VERSION: &str = "2026.52.0";

/// The system libraries the Ladybird AppImage does not bundle, with the
/// Debian and Ubuntu package that provides each one.
const LADYBIRD_SYSTEM_LIBS: &[(&str, &str)] =
    &[("libOpenGL.so.0", "libopengl0"), ("libEGL.so.1", "libegl1")];

/// A browser `flashbrowse setup` can install.
///
/// A new browser is one variant here plus one installer arm in [`run`]; the
/// asset table, the checksum check and the install directory are the only
/// things an arm has to bring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Chrome,
    Firefox,
    Blood,
    Ladybird,
}

impl Browser {
    /// Parse one `--browser` value.
    pub fn parse(value: &str) -> Option<Browser> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chrome" => Some(Browser::Chrome),
            "firefox" => Some(Browser::Firefox),
            "blood" => Some(Browser::Blood),
            "ladybird" => Some(Browser::Ladybird),
            _ => None,
        }
    }
}

/// The browsers `--browser` selected, in the order they were named.
///
/// Values may repeat and may be comma-separated, and a browser named twice is
/// installed once. No value at all means Chrome, which is what `flashbrowse
/// setup` has always installed.
pub fn parse_browsers(values: &[String]) -> anyhow::Result<Vec<Browser>> {
    let mut selected: Vec<Browser> = Vec::new();
    for raw in values {
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some(browser) = Browser::parse(part) else {
                anyhow::bail!(
                    "unknown browser '{part}'; --browser accepts chrome, firefox, blood or \
                     ladybird (repeat the flag or separate names with commas)"
                );
            };
            if !selected.contains(&browser) {
                selected.push(browser);
            }
        }
    }
    if selected.is_empty() {
        selected.push(Browser::Chrome);
    }
    Ok(selected)
}

/// The cache dir of one managed build.
pub fn managed_chrome_dir(variant: ChromeVariant) -> PathBuf {
    flashbrowse_cdp::managed_chrome_root(variant)
}

/// Locate an already-installed managed binary, if any.
pub fn find_managed_binary(variant: ChromeVariant) -> Option<PathBuf> {
    flashbrowse_cdp::find_managed_binary(variant)
}

/// The directory a managed Firefox install lives in.
fn managed_firefox_dir() -> PathBuf {
    flashbrowse_bidi::managed_firefox_root()
}

/// The directory a managed Blood Browser install lives in.
fn managed_blood_dir() -> PathBuf {
    flashbrowse_core::paths::cache_dir().join("blood")
}

/// The directory a managed Ladybird install lives in.
fn managed_ladybird_dir() -> PathBuf {
    flashbrowse_core::paths::cache_dir().join("ladybird")
}

/// The driver of a managed Ladybird install, which is the path the engine
/// resolves.
fn managed_ladybird_driver() -> PathBuf {
    managed_ladybird_dir()
        .join("squashfs-root")
        .join("usr")
        .join("bin")
        .join("ladybird-driver")
}

/// The managed Firefox executable, if it is installed.
fn find_managed_firefox() -> Option<PathBuf> {
    let root = managed_firefox_dir();
    [
        root.join("firefox"),
        root.join("firefox.exe"),
        root.join("Firefox.app")
            .join("Contents")
            .join("MacOS")
            .join("firefox"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// The managed Blood Browser executable, if it is installed.
fn find_managed_blood() -> Option<PathBuf> {
    let bin = managed_blood_dir().join("blood-browser");
    bin.is_file().then_some(bin)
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

/// Fetch one text document (a `SHA256SUMS`, a release page).
async fn fetch_text(client: &reqwest::Client, url: &str) -> anyhow::Result<String> {
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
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

/// The lowercase hex form of a SHA-256 digest.
fn hex_digest(digest: ring::digest::Digest) -> String {
    let mut out = String::with_capacity(digest.as_ref().len().saturating_mul(2));
    for byte in digest.as_ref() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The digest a `SHA256SUMS` document publishes for `name`.
///
/// One line per asset, `<hex>  <name>`, with the `*` some `sha256sum` builds
/// put before a binary name and the `./` some archives prefix a path with.
/// Everything after the digest is the name, because a name can contain spaces
/// (the macOS Firefox disk image does). A name that is not listed returns
/// `None`, which is how the caller tells "this release does not cover the
/// asset" from "the asset is wrong".
fn digest_for(sums: &str, name: &str) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(2, char::is_whitespace);
        let Some(digest) = fields.next() else {
            continue;
        };
        let Some(listed) = fields.next() else {
            continue;
        };
        let listed = listed.trim();
        let listed = listed.strip_prefix('*').unwrap_or(listed);
        let listed = listed.trim_start_matches("./");
        if listed == name && digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// Refuse an asset whose bytes are not the ones the release publishes.
///
/// Nothing is unpacked, moved into place or run before this check passes, so a
/// substituted or truncated download never reaches the install directory.
fn verify_digest(expected: &str, actual: &str, name: &str) -> anyhow::Result<()> {
    if expected != actual {
        anyhow::bail!(
            "SHA-256 mismatch for {name}: expected {expected}, got {actual}; nothing was installed"
        );
    }
    Ok(())
}

/// A unique temp path for one download.
///
/// The per-pid and per-nanosecond name keeps two concurrent runs from
/// clobbering each other's file.
fn temp_path(label: &str, suffix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "flashbrowse-{label}-{}-{}.{suffix}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

/// Download `url` into a fresh temp file and return its path and SHA-256.
///
/// The digest is computed while the bytes stream in, so the file never has to
/// be held in memory and the caller can check it before touching anything. A
/// download that fails part way leaves no partial file behind.
async fn download_to_temp(
    client: &reqwest::Client,
    url: &str,
    label: &str,
    suffix: &str,
) -> anyhow::Result<(PathBuf, String)> {
    let tmp = temp_path(label, suffix);
    // Created before the request, so the file is this run's own and a failure
    // below may remove it.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let streamed = async {
        let resp = client.get(url).send().await?.error_for_status()?;
        let total = resp.content_length().unwrap_or(0);
        let mut downloaded: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            use std::io::Write;
            file.write_all(&chunk)?;
            context.update(&chunk);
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
    match streamed {
        Ok(()) => Ok((tmp, hex_digest(context.finish()))),
        Err(error) => {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            Err(error)
        }
    }
}

/// Move a staged extraction into its install directory.
///
/// A single top-level directory is flattened, because both Chrome for Testing
/// and the Firefox archive wrap everything in one. Its contents are moved
/// straight into `dir`, never through the staging directory, because a wrapped
/// archive can hold an entry with the same name as its own wrapper (the
/// Firefox archive has `firefox/firefox`). An app bundle is never flattened:
/// the macOS build of Chrome for Testing is a "Google Chrome for Testing.app"
/// directory whose contents are the bundle, and moving them up would break the
/// binary inside it.
fn publish_staged(staged_dir: &Path, dir: &Path) -> anyhow::Result<()> {
    let mut staged: Vec<PathBuf> = vec![];
    for entry in std::fs::read_dir(staged_dir)? {
        let entry = entry?;
        staged.push(entry.path());
    }
    let source = match staged.as_slice() {
        [single] if single.is_dir() && !is_app_bundle(single) => single.clone(),
        _ => staged_dir.to_path_buf(),
    };
    let mut entries: Vec<PathBuf> = vec![];
    for entry in std::fs::read_dir(&source)? {
        let entry = entry?;
        entries.push(entry.path());
    }
    // Move staged contents into final dir (replace previous install).
    for entry in entries {
        let Some(name) = entry.file_name() else {
            continue;
        };
        let dst = dir.join(name);
        if dst.exists() {
            let _ = std::fs::remove_dir_all(&dst);
            let _ = std::fs::remove_file(&dst);
        }
        std::fs::rename(&entry, &dst)?;
    }
    if source != staged_dir {
        std::fs::remove_dir(&source)?;
    }
    std::fs::remove_dir(staged_dir)?;
    Ok(())
}

/// Whether a staged entry is a macOS application bundle.
fn is_app_bundle(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".app"))
}

/// A staging directory inside `dir`, emptied first.
fn staging_dir(dir: &Path) -> anyhow::Result<PathBuf> {
    let staged = dir.join(".extract-tmp");
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged)?;
    Ok(staged)
}

/// Print what a freshly installed browser reports for `--version`.
fn report_version(bin: &Path, label: &str) -> anyhow::Result<()> {
    let out = std::process::Command::new(bin).arg("--version").output();
    match out {
        Ok(o) if o.status.success() => crate::write_stdout(format_args!(
            "OK {label} {} at {}",
            String::from_utf8_lossy(&o.stdout).trim(),
            bin.display()
        ))?,
        _ => crate::write_stdout(format_args!(
            "installed at {} (verify manually)",
            bin.display()
        ))?,
    }
    Ok(())
}

/// `flashbrowse setup [--force] [--chrome shell|full] [--browser ...]` -
/// download the browsers flashbrowse drives.
///
/// The variant decides which Chrome build is downloaded and where it lands:
/// the headless shell into `chrome/`, the full Chrome for Testing build into
/// `chrome-full/`. The two installs never overwrite each other.
pub async fn run(force: bool, variant: ChromeVariant, requested: &[String]) -> anyhow::Result<()> {
    for browser in parse_browsers(requested)? {
        match browser {
            Browser::Chrome => install_chrome(force, variant).await?,
            Browser::Firefox => install_firefox(force).await?,
            Browser::Blood => install_blood(force).await?,
            Browser::Ladybird => install_ladybird(force).await?,
        }
    }
    Ok(())
}

/// Download Chrome for Testing into its managed directory.
async fn install_chrome(force: bool, variant: ChromeVariant) -> anyhow::Result<()> {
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
        "resolving Chrome-for-Testing stable ({})...",
        platform_key()
    ));
    let (url, version) = resolve_download(&client, variant).await?;
    crate::write_stderr(format_args!(
        "chrome ({}) {version} <- {url}",
        variant.as_str()
    ));

    // Download zip streaming to a unique temp file (symlink-safe: O_EXCL
    // semantics via create_new, and a per-pid name so concurrent runs
    // cannot clobber each other). Chrome for Testing publishes no checksum
    // file, so its bytes are not verified here, exactly as before.
    let (tmp_zip, _digest) = download_to_temp(&client, &url, "chrome", "zip").await?;

    // Extract (same-dir temp then rename for atomicity).
    std::fs::create_dir_all(&dir)?;
    let installed = (|| -> anyhow::Result<()> {
        let extract_tmp = staging_dir(&dir)?;
        let file = std::fs::File::open(&tmp_zip)?;
        let mut zip = zip::ZipArchive::new(file)?;
        zip.extract(&extract_tmp)?;
        publish_staged(&extract_tmp, &dir)
    })();
    let _ = std::fs::remove_file(&tmp_zip);
    installed?;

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
    report_version(&bin, "managed Chrome")?;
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

/// One Firefox asset: its path inside the release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FirefoxAsset {
    path: String,
}

/// The Firefox asset of one platform, or why there is none.
///
/// The path is the one the release's `SHA256SUMS` lists, so the digest lookup
/// and the download name the same file. Only the Linux `.tar.xz` is installed:
/// on macOS and Windows Mozilla's own installer is the supported way to get
/// Firefox, so those platforms are refused instead of shipping an extraction
/// path that was never run.
fn firefox_asset(os: &str, arch: &str, version: &str) -> Result<FirefoxAsset, String> {
    match os {
        "linux" if arch == "x86_64" => Ok(FirefoxAsset {
            path: format!("linux-x86_64/en-US/firefox-{version}.tar.xz"),
        }),
        "linux" if arch == "aarch64" => Ok(FirefoxAsset {
            path: format!("linux-aarch64/en-US/firefox-{version}.tar.xz"),
        }),
        "macos" | "windows" => Err(format!(
            "flashbrowse setup does not install Firefox on {os}: Mozilla's own installer is \
             the supported way to install it there. Install Firefox from \
             https://www.mozilla.org/firefox/new/ and select it with --firefox-path or \
             FIREFOX_PATH."
        )),
        _ => Err(format!(
            "unsupported platform for managed Firefox ({os}/{arch}). \
             Install Firefox manually and pass --firefox-path."
        )),
    }
}

/// The current Firefox release named by Mozilla's product details document.
fn latest_firefox_version(meta: &Value) -> Option<String> {
    meta.get("LATEST_FIREFOX_VERSION")
        .and_then(|v| v.as_str())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The Firefox version to install: the pin, or the current release.
async fn firefox_version(client: &reqwest::Client) -> anyhow::Result<String> {
    if let Some(pinned) = std::env::var("FLASHBROWSE_FIREFOX_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(pinned);
    }
    let meta = fetch_metadata(client, FIREFOX_VERSIONS_URL).await?;
    latest_firefox_version(&meta)
        .ok_or_else(|| anyhow::anyhow!("no LATEST_FIREFOX_VERSION in {FIREFOX_VERSIONS_URL}"))
}

/// Unpack a `.tar.xz` into `staged`.
///
/// The archive is decompressed to a sibling temp file first: the tar reader
/// wants a seekable stream it can walk entry by entry, and the decoder writes
/// forward only.
fn extract_tar_xz(archive: &Path, staged: &Path) -> anyhow::Result<()> {
    let tmp_tar = staged.with_extension("tar");
    {
        let mut input = std::io::BufReader::new(std::fs::File::open(archive)?);
        let mut output = std::fs::File::create(&tmp_tar)?;
        lzma_rs::xz_decompress(&mut input, &mut output).map_err(|error| {
            anyhow::anyhow!("could not decompress {}: {error}", archive.display())
        })?;
    }
    let mut tar = tar::Archive::new(std::fs::File::open(&tmp_tar)?);
    tar.unpack(staged)?;
    let _ = std::fs::remove_file(&tmp_tar);
    Ok(())
}

/// Download a Firefox build from Mozilla's release archive into the managed
/// directory, after checking it against that release's `SHA256SUMS`.
async fn install_firefox(force: bool) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let dir = managed_firefox_dir();
    if !force {
        if let Some(bin) = find_managed_firefox() {
            crate::write_stdout(format_args!(
                "managed Firefox already installed at {}",
                bin.display()
            ))?;
            crate::write_stdout(format_args!(
                "(run 'flashbrowse setup --force' to reinstall)"
            ))?;
            flashbrowse_core::observability::record_op(
                "setup",
                "firefox:cached",
                started,
                None,
                true,
                None,
            );
            return Ok(());
        }
    }

    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let client = reqwest::Client::builder()
        .user_agent("flashbrowse-setup/0.1")
        .build()?;
    crate::write_stderr(format_args!("resolving the current Firefox release..."));
    let version = firefox_version(&client).await?;
    let asset = firefox_asset(os, arch, &version).map_err(|message| anyhow::anyhow!(message))?;
    let base = format!("{FIREFOX_ARCHIVE_URL}/{version}/");
    let url = format!("{base}{}", asset.path);
    crate::write_stderr(format_args!("firefox {version} <- {url}"));

    let sums = fetch_text(&client, &format!("{base}SHA256SUMS")).await?;
    let Some(expected) = digest_for(&sums, &asset.path) else {
        anyhow::bail!(
            "SHA256SUMS of Firefox {version} has no entry for {}; \
             refusing to install an archive it does not cover",
            asset.path
        );
    };
    let (tmp, actual) = download_to_temp(&client, &url, "firefox", "tar.xz").await?;
    if let Err(error) = verify_digest(&expected, &actual, &asset.path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }

    std::fs::create_dir_all(&dir)?;
    let installed = (|| -> anyhow::Result<()> {
        let staged = staging_dir(&dir)?;
        extract_tar_xz(&tmp, &staged)?;
        publish_staged(&staged, &dir)
    })();
    let _ = std::fs::remove_file(&tmp);
    if let Err(error) = installed {
        // A half-extracted tree is never left where discovery would find it.
        let _ = std::fs::remove_dir_all(dir.join(".extract-tmp"));
        let _ = std::fs::remove_file(dir.join(".extract.tar"));
        return Err(error);
    }

    let bin = find_managed_firefox().ok_or_else(|| {
        anyhow::anyhow!(
            "download finished but no Firefox executable was found under {}",
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(dir.join("VERSION"), &version)?;
    report_version(&bin, "managed Firefox")?;
    crate::write_stdout(format_args!(
        "run it with: flashbrowse open --engine firefox https://example.com"
    ))?;
    crate::write_stdout(format_args!(
        "a system Firefox on PATH still wins; select this one with --firefox-path {} or FIREFOX_PATH={}",
        bin.display(),
        bin.display()
    ))?;
    flashbrowse_core::observability::record_op(
        "setup",
        &format!("firefox:{version}"),
        started,
        None,
        true,
        None,
    );
    Ok(())
}

/// The Blood Browser asset of one platform, with its platform limits.
///
/// Linux x86_64 needs AVX2 and glibc 2.28 or newer, Linux arm64 and macOS on
/// Apple silicon are the other two published builds; everything else has no
/// build at all.
fn blood_asset(
    os: &str,
    arch: &str,
    avx2: bool,
    glibc: Option<(u32, u32)>,
) -> Result<&'static str, String> {
    let asset = match (os, arch) {
        ("linux", "x86_64") => "blood-browser-linux-x64.gz",
        ("linux", "aarch64") => "blood-browser-linux-arm64.gz",
        ("macos", "aarch64") => "blood-browser-macos-arm64.gz",
        ("macos", "x86_64") => {
            return Err(
                "Blood Browser publishes no macOS x86_64 build: macOS is Apple silicon only."
                    .to_string(),
            )
        }
        ("windows", _) => {
            return Err("Blood Browser publishes no Windows build.".to_string());
        }
        _ => {
            return Err(format!(
                "unsupported platform for Blood Browser ({os}/{arch}): \
                 the published builds are Linux x86_64, Linux arm64 and macOS on Apple silicon."
            ))
        }
    };
    if os == "linux" && arch == "x86_64" {
        if !avx2 {
            return Err(
                "Blood Browser on Linux x86_64 needs AVX2, which this CPU does not report."
                    .to_string(),
            );
        }
        if let Some((major, minor)) = glibc {
            if (major, minor) < (2, 28) {
                return Err(format!(
                    "Blood Browser on Linux x86_64 needs glibc 2.28 or newer; \
                     this host reports glibc {major}.{minor}."
                ));
            }
        }
    }
    Ok(asset)
}

/// Whether this CPU reports AVX2.
fn host_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    let detected = std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let detected = false;
    detected
}

/// The host's glibc version, when `getconf` can report it.
fn host_glibc_version() -> Option<(u32, u32)> {
    let out = std::process::Command::new("getconf")
        .arg("GNU_LIBC_VERSION")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_glibc_version(&String::from_utf8_lossy(&out.stdout))
}

/// Parse the `glibc 2.39` line `getconf GNU_LIBC_VERSION` prints.
fn parse_glibc_version(text: &str) -> Option<(u32, u32)> {
    let token = text.split_whitespace().last()?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The tag of Blood Browser's latest release.
///
/// The release page redirects to `/releases/tag/<tag>`; the asset and the
/// `SHA256SUMS` are then both built from that one tag, so the digest always
/// belongs to the build that is downloaded.
async fn blood_release_tag(client: &reqwest::Client) -> anyhow::Result<String> {
    let resp = client
        .get(BLOOD_LATEST_URL)
        .send()
        .await?
        .error_for_status()?;
    let tag = resp
        .url()
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or_default()
        .to_string();
    if tag.is_empty() || tag == "latest" {
        anyhow::bail!("could not resolve the latest Blood Browser release from {BLOOD_LATEST_URL}");
    }
    Ok(tag)
}

/// Download Blood Browser from its own release assets into the managed
/// directory, after checking it against that release's `SHA256SUMS`.
async fn install_blood(force: bool) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let dir = managed_blood_dir();
    if !force {
        if let Some(bin) = find_managed_blood() {
            crate::write_stdout(format_args!(
                "managed Blood Browser already installed at {}",
                bin.display()
            ))?;
            crate::write_stdout(format_args!(
                "(run 'flashbrowse setup --force' to reinstall)"
            ))?;
            flashbrowse_core::observability::record_op(
                "setup",
                "blood:cached",
                started,
                None,
                true,
                None,
            );
            return Ok(());
        }
    }

    let asset = blood_asset(
        std::env::consts::OS,
        std::env::consts::ARCH,
        host_avx2(),
        host_glibc_version(),
    )
    .map_err(|message| anyhow::anyhow!(message))?;

    let client = reqwest::Client::builder()
        .user_agent("flashbrowse-setup/0.1")
        .build()?;
    let tag = blood_release_tag(&client).await?;
    let sums = fetch_text(&client, &format!("{BLOOD_DOWNLOAD_BASE}/{tag}/SHA256SUMS")).await?;
    let Some(expected) = digest_for(&sums, asset) else {
        anyhow::bail!(
            "SHA256SUMS of Blood Browser {tag} has no entry for {asset}; \
             refusing to install an archive it does not cover"
        );
    };
    let url = format!("{BLOOD_DOWNLOAD_BASE}/{tag}/{asset}");
    crate::write_stderr(format_args!("blood-browser {tag} <- {url}"));
    let (tmp, actual) = download_to_temp(&client, &url, "blood", "gz").await?;
    if let Err(error) = verify_digest(&expected, &actual, asset) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }

    std::fs::create_dir_all(&dir)?;
    let bin = dir.join("blood-browser");
    let staged = dir.join(".blood-browser.tmp");
    let unpacked = (|| -> anyhow::Result<()> {
        let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&tmp)?);
        let mut output = std::fs::File::create(&staged)?;
        std::io::copy(&mut decoder, &mut output)?;
        Ok(())
    })();
    if let Err(error) = unpacked {
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    let _ = std::fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    }
    if bin.exists() {
        let _ = std::fs::remove_file(&bin);
    }
    std::fs::rename(&staged, &bin)?;
    std::fs::write(dir.join("VERSION"), &tag)?;
    report_version(&bin, "managed Blood Browser")?;
    crate::write_stdout(format_args!(
        "Blood Browser speaks CDP, so flashbrowse attaches to it instead of launching it:"
    ))?;
    crate::write_stdout(format_args!("  {} serve --cdp --port 9222", bin.display()))?;
    crate::write_stdout(format_args!(
        "  flashbrowse open --cdp-url http://127.0.0.1:9222 https://example.com"
    ))?;
    crate::write_stdout(format_args!(
        "only 'open' and 'mcp' accept --cdp-url; Blood Browser is pre-alpha and is not in CI"
    ))?;
    flashbrowse_core::observability::record_op(
        "setup",
        &format!("blood:{tag}"),
        started,
        None,
        true,
        None,
    );
    Ok(())
}

/// One Ladybird download named by the release manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LadybirdAsset {
    name: String,
    url: String,
    sha256: String,
}

/// The Linux x86_64 AppImage of one manifest release.
///
/// The manifest lists several Linux x86_64 downloads (an AppImage, a `.deb`,
/// an `.rpm`, a pacman package), so the AppImage is selected by name as well
/// as by platform and architecture. An entry without a digest is refused: an
/// asset this build cannot verify is never installed.
fn ladybird_asset(manifest: &Value, version: &str) -> anyhow::Result<LadybirdAsset> {
    let releases = manifest
        .get("releases")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("no releases[] in {LADYBIRD_MANIFEST_URL}"))?;
    let release = releases
        .iter()
        .find(|r| r.get("version").and_then(|v| v.as_str()) == Some(version))
        .ok_or_else(|| anyhow::anyhow!("the Ladybird manifest has no release {version}"))?;
    let downloads = release
        .get("downloads")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("Ladybird {version} has no downloads[]"))?;
    let entry = downloads
        .iter()
        .find(|d| {
            d.get("platform").and_then(|v| v.as_str()) == Some("Linux")
                && d.get("architecture").and_then(|v| v.as_str()) == Some("x86_64")
                && d.get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|name| name.ends_with(".AppImage"))
        })
        .ok_or_else(|| anyhow::anyhow!("Ladybird {version} publishes no Linux x86_64 AppImage"))?;
    let name = entry
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let url = entry
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("the Ladybird manifest entry {name} has no url"))?
        .to_string();
    let sha256 = entry
        .get("sha256")
        .and_then(|v| v.as_str())
        .filter(|digest| digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the Ladybird manifest entry {name} publishes no usable sha256; \
                 refusing to install an asset this build cannot verify"
            )
        })?
        .to_ascii_lowercase();
    Ok(LadybirdAsset { name, url, sha256 })
}

/// Whether this platform is one the pinned Ladybird AppImage runs on.
fn ladybird_platform(os: &str, arch: &str) -> Result<(), String> {
    if os == "linux" && arch == "x86_64" {
        return Ok(());
    }
    Err(format!(
        "unsupported platform for managed Ladybird ({os}/{arch}): this build installs the \
         Linux x86_64 AppImage of Ladybird {LADYBIRD_VERSION} only. Install Ladybird from \
         https://download.ladybird.org/releases.json and point flashbrowse at it."
    ))
}

/// The packages of the libraries the AppImage does not bundle that `ldconfig
/// -p` does not list.
fn missing_ladybird_libs(ldconfig_output: &str) -> Vec<&'static str> {
    LADYBIRD_SYSTEM_LIBS
        .iter()
        .filter(|(library, _package)| !ldconfig_output.contains(library))
        .map(|(_library, package)| *package)
        .collect()
}

/// What `ldconfig -p` lists on this host, when it can be read.
fn host_ldconfig_output() -> Option<String> {
    let out = std::process::Command::new("ldconfig")
        .arg("-p")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Download the pinned Ladybird AppImage, check it against the digest its
/// manifest entry publishes, and extract it under the managed root.
///
/// The AppImage is extracted with `--appimage-extract` rather than mounted, so
/// no FUSE is needed, and the extracted tree keeps the name the engine
/// resolves: `ladybird/squashfs-root/usr/bin/ladybird-driver`.
async fn install_ladybird(force: bool) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let dir = managed_ladybird_dir();
    let driver = managed_ladybird_driver();
    if !force && driver.is_file() {
        crate::write_stdout(format_args!(
            "managed Ladybird already installed at {}",
            driver.display()
        ))?;
        crate::write_stdout(format_args!(
            "(run 'flashbrowse setup --force' to reinstall)"
        ))?;
        flashbrowse_core::observability::record_op(
            "setup",
            "ladybird:cached",
            started,
            None,
            true,
            None,
        );
        return Ok(());
    }

    ladybird_platform(std::env::consts::OS, std::env::consts::ARCH)
        .map_err(|message| anyhow::anyhow!(message))?;
    match host_ldconfig_output() {
        Some(output) => {
            let missing = missing_ladybird_libs(&output);
            if !missing.is_empty() {
                crate::write_stdout(format_args!(
                    "warning: this host is missing the system libraries the Ladybird AppImage \
                     does not bundle; install them before running it: {}",
                    missing.join(", ")
                ))?;
            }
        }
        None => crate::write_stdout(format_args!(
            "warning: could not read 'ldconfig -p', so the system libraries the Ladybird \
             AppImage does not bundle were not checked ({} on Debian and Ubuntu)",
            LADYBIRD_SYSTEM_LIBS
                .iter()
                .map(|(_library, package)| *package)
                .collect::<Vec<&str>>()
                .join(", ")
        ))?,
    }

    let client = reqwest::Client::builder()
        .user_agent("flashbrowse-setup/0.1")
        .build()?;
    let manifest = fetch_metadata(&client, LADYBIRD_MANIFEST_URL).await?;
    let asset = ladybird_asset(&manifest, LADYBIRD_VERSION)?;
    crate::write_stderr(format_args!("ladybird {LADYBIRD_VERSION} <- {}", asset.url));
    let (tmp, actual) = download_to_temp(&client, &asset.url, "ladybird", "AppImage").await?;
    if let Err(error) = verify_digest(&asset.sha256, &actual, &asset.name) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }

    std::fs::create_dir_all(&dir)?;
    let root = dir.join("squashfs-root");
    let _ = std::fs::remove_dir_all(&root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    let extracted = std::process::Command::new(&tmp)
        .arg("--appimage-extract")
        .current_dir(&dir)
        .output();
    let _ = std::fs::remove_file(&tmp);
    let extracted = extracted?;
    if !extracted.status.success() {
        let _ = std::fs::remove_dir_all(&root);
        anyhow::bail!(
            "could not extract {}: {}",
            asset.name,
            String::from_utf8_lossy(&extracted.stderr).trim()
        );
    }
    if !driver.is_file() {
        let _ = std::fs::remove_dir_all(&root);
        anyhow::bail!(
            "extraction finished but {} is missing; nothing was installed",
            driver.display()
        );
    }
    std::fs::write(dir.join("VERSION"), LADYBIRD_VERSION)?;
    crate::write_stdout(format_args!(
        "OK managed Ladybird {LADYBIRD_VERSION} at {}",
        driver.display()
    ))?;
    crate::write_stdout(format_args!(
        "run it with: flashbrowse open <url> --engine ladybird"
    ))?;
    flashbrowse_core::observability::record_op(
        "setup",
        &format!("ladybird:{LADYBIRD_VERSION}"),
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

    /// Without `--browser` the command installs Chrome and nothing else, which
    /// is what `flashbrowse setup` has always done.
    #[test]
    fn no_browser_flag_installs_chrome_only() {
        assert_eq!(
            parse_browsers(&[]).expect("no values"),
            vec![Browser::Chrome]
        );
        assert_eq!(
            parse_browsers(&[String::new()]).expect("an empty value"),
            vec![Browser::Chrome]
        );
    }

    /// The flag may be repeated, comma-separated, or both, and the order the
    /// browsers were named in is the order they are installed in.
    #[test]
    fn browsers_are_parsed_from_repeats_and_commas() {
        let values = vec![
            "firefox".to_string(),
            "blood,chrome".to_string(),
            "firefox".to_string(),
        ];
        assert_eq!(
            parse_browsers(&values).expect("known browsers"),
            vec![Browser::Firefox, Browser::Blood, Browser::Chrome]
        );
        assert_eq!(
            parse_browsers(&[" Chrome , FIREFOX ".to_string()]).expect("case and spaces"),
            vec![Browser::Chrome, Browser::Firefox]
        );
    }

    /// An unknown name is refused instead of being ignored.
    #[test]
    fn an_unknown_browser_is_refused() {
        let error = parse_browsers(&["chrome,safari".to_string()]).expect_err("unknown browser");
        assert!(
            error.to_string().contains("unknown browser 'safari'"),
            "unexpected error: {error}"
        );
    }

    /// The manifest lists several Linux x86_64 downloads, so the AppImage is
    /// the one that has to come out of it.
    #[test]
    fn the_ladybird_appimage_is_selected_from_the_manifest() {
        let manifest = json!({
            "format": 1,
            "releases": [
                {
                    "version": "2026.51.2",
                    "downloads": [
                        {
                            "platform": "Linux",
                            "architecture": "x86_64",
                            "name": "ladybird-2026.51.2-Linux-x86_64.AppImage",
                            "url": "https://download.ladybird.org/linux/2026.51.2/ladybird-2026.51.2-Linux-x86_64.AppImage",
                            "size": 124000000,
                            "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
                        }
                    ]
                },
                {
                    "version": "2026.52.0",
                    "downloads": [
                        {
                            "platform": "Linux",
                            "architecture": "aarch64",
                            "name": "ladybird-2026.52.0-Linux-aarch64.AppImage",
                            "url": "https://download.ladybird.org/linux/2026.52.0/ladybird-2026.52.0-Linux-aarch64.AppImage",
                            "size": 118802952,
                            "sha256": "951775962c91b4e84531d36389efe204eca9e8a0fa43eef53340e8f47af49054"
                        },
                        {
                            "platform": "Linux",
                            "architecture": "x86_64",
                            "name": "ladybird_2026.52.0-1~ubuntu24.04_amd64.deb",
                            "url": "https://apt.ladybird.org/pool/main/l/ladybird/ladybird_2026.52.0-1~ubuntu24.04_amd64.deb",
                            "size": 82176780,
                            "sha256": "e1c109e171b4823e6c3787ed115e298590d44a332598a8ac2ab6bfda1a68c242a"
                        },
                        {
                            "platform": "Linux",
                            "architecture": "x86_64",
                            "name": "ladybird-2026.52.0-Linux-x86_64.AppImage",
                            "url": "https://download.ladybird.org/linux/2026.52.0/ladybird-2026.52.0-Linux-x86_64.AppImage",
                            "size": 125057528,
                            "sha256": "c0ed8535a8fac64326ac41741c7bc0f848fcc9c21369a5936ffe643452912ce8"
                        }
                    ]
                }
            ]
        });
        let asset = ladybird_asset(&manifest, "2026.52.0").expect("the pinned release");
        assert_eq!(asset.name, "ladybird-2026.52.0-Linux-x86_64.AppImage");
        assert_eq!(
            asset.url,
            "https://download.ladybird.org/linux/2026.52.0/ladybird-2026.52.0-Linux-x86_64.AppImage"
        );
        assert_eq!(
            asset.sha256,
            "c0ed8535a8fac64326ac41741c7bc0f848fcc9c21369a5936ffe643452912ce8"
        );
    }

    /// A release that is not in the manifest, and a release without the
    /// AppImage this build installs, are both refused.
    #[test]
    fn a_ladybird_manifest_without_the_asset_is_refused() {
        let manifest = json!({
            "format": 1,
            "releases": [
                {
                    "version": "2026.52.0",
                    "downloads": [
                        {
                            "platform": "Linux",
                            "architecture": "x86_64",
                            "name": "ladybird_2026.52.0-1~ubuntu24.04_amd64.deb",
                            "url": "https://apt.ladybird.org/pool/main/l/ladybird/ladybird_2026.52.0-1~ubuntu24.04_amd64.deb",
                            "sha256": "e1c109e171b4823e6c3787ed115e298590d44a332598a8ac2ab6bfda1a68c242a"
                        }
                    ]
                }
            ]
        });
        let missing_release = ladybird_asset(&manifest, "2026.53.0").expect_err("no such release");
        assert!(
            missing_release.to_string().contains("no release 2026.53.0"),
            "unexpected error: {missing_release}"
        );
        let no_appimage = ladybird_asset(&manifest, "2026.52.0").expect_err("no AppImage");
        assert!(
            no_appimage.to_string().contains("no Linux x86_64 AppImage"),
            "unexpected error: {no_appimage}"
        );
    }

    /// An entry that publishes no usable digest is never installed.
    #[test]
    fn a_ladybird_entry_without_a_digest_is_refused() {
        let manifest = json!({
            "format": 1,
            "releases": [
                {
                    "version": "2026.52.0",
                    "downloads": [
                        {
                            "platform": "Linux",
                            "architecture": "x86_64",
                            "name": "ladybird-2026.52.0-Linux-x86_64.AppImage",
                            "url": "https://download.ladybird.org/linux/2026.52.0/ladybird-2026.52.0-Linux-x86_64.AppImage"
                        }
                    ]
                }
            ]
        });
        let error = ladybird_asset(&manifest, "2026.52.0").expect_err("no digest");
        assert!(
            error.to_string().contains("no usable sha256"),
            "unexpected error: {error}"
        );
    }

    /// Only the Linux x86_64 AppImage is installed by this build.
    #[test]
    fn ladybird_refuses_every_other_platform() {
        assert!(ladybird_platform("linux", "x86_64").is_ok());
        for (os, arch) in [
            ("linux", "aarch64"),
            ("macos", "arm64"),
            ("macos", "x86_64"),
            ("windows", "x86_64"),
        ] {
            let error = ladybird_platform(os, arch).expect_err("unsupported platform");
            assert!(
                error.contains("unsupported platform for managed Ladybird"),
                "unexpected error: {error}"
            );
        }
    }

    /// A Ladybird download whose bytes are not the manifest's is refused, and
    /// nothing is installed.
    #[test]
    fn a_ladybird_checksum_mismatch_refuses_to_install() {
        let expected = "c0ed8535a8fac64326ac41741c7bc0f848fcc9c21369a5936ffe643452912ce8";
        let actual = "951775962c91b4e84531d36389efe204eca9e8a0fa43eef53340e8f47af49054";
        let error = verify_digest(expected, actual, "ladybird-2026.52.0-Linux-x86_64.AppImage")
            .expect_err("a mismatch is refused");
        let message = error.to_string();
        assert!(message.contains("SHA-256 mismatch"), "{message}");
        assert!(message.contains("nothing was installed"), "{message}");
    }

    /// The libraries the AppImage does not bundle are named by the package
    /// that provides them, never installed.
    #[test]
    fn the_missing_ladybird_system_libraries_are_named() {
        let both = "libOpenGL.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libOpenGL.so.0\n\
                    libEGL.so.1 (libc6,x86-64) => /lib/x86_64-linux-gnu/libEGL.so.1\n";
        assert!(missing_ladybird_libs(both).is_empty());
        let one = "libOpenGL.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libOpenGL.so.0\n";
        assert_eq!(missing_ladybird_libs(one), vec!["libegl1"]);
        let none = "libc.so.6 (libc6,x86-64) => /lib/x86_64-linux-gnu/libc.so.6\n";
        assert_eq!(missing_ladybird_libs(none), vec!["libopengl0", "libegl1"]);
    }

    /// Each supported platform gets the asset its release directory publishes.
    #[test]
    fn firefox_assets_are_selected_per_platform() {
        assert_eq!(
            firefox_asset("linux", "x86_64", "162.0.2").expect("linux x86_64"),
            FirefoxAsset {
                path: "linux-x86_64/en-US/firefox-162.0.2.tar.xz".to_string(),
            }
        );
        assert_eq!(
            firefox_asset("linux", "aarch64", "162.0.2").expect("linux aarch64"),
            FirefoxAsset {
                path: "linux-aarch64/en-US/firefox-162.0.2.tar.xz".to_string(),
            }
        );
    }

    /// macOS and Windows get Firefox from Mozilla's own installer, so the
    /// refusal names the installer and the flag that selects it.
    #[test]
    fn firefox_on_macos_and_windows_names_the_installer() {
        for (os, arch) in [("macos", "aarch64"), ("windows", "x86_64")] {
            let error = firefox_asset(os, arch, "162.0.2").expect_err("not installed by setup");
            assert!(
                error.contains("does not install Firefox on"),
                "unexpected error: {error}"
            );
            assert!(
                error.contains("https://www.mozilla.org/firefox/new/"),
                "unexpected error: {error}"
            );
            assert!(
                error.contains("--firefox-path"),
                "unexpected error: {error}"
            );
        }
    }

    /// The version comes from the field Mozilla publishes, and a document
    /// without it is an error rather than a silent default.
    #[test]
    fn the_current_firefox_version_is_read_from_product_details() {
        let meta = json!({"LATEST_FIREFOX_VERSION": "162.0.2", "FIREFOX_ESR": "153.9.0esr"});
        assert_eq!(latest_firefox_version(&meta).as_deref(), Some("162.0.2"));
        assert_eq!(
            latest_firefox_version(&json!({"LATEST_FIREFOX_VERSION": ""})),
            None
        );
        assert_eq!(latest_firefox_version(&json!({})), None);
    }

    /// Blood Browser publishes three builds, and the platform limits of the
    /// Linux x86_64 one are checked before anything is downloaded.
    #[test]
    fn blood_assets_are_selected_per_platform() {
        assert_eq!(
            blood_asset("linux", "x86_64", true, Some((2, 39))).expect("linux x86_64"),
            "blood-browser-linux-x64.gz"
        );
        assert_eq!(
            blood_asset("linux", "aarch64", false, None).expect("linux aarch64"),
            "blood-browser-linux-arm64.gz"
        );
        assert_eq!(
            blood_asset("macos", "aarch64", false, None).expect("macos arm64"),
            "blood-browser-macos-arm64.gz"
        );
    }

    #[test]
    fn blood_refuses_a_platform_it_does_not_publish() {
        let mac_intel = blood_asset("macos", "x86_64", true, None).expect_err("no intel build");
        assert!(mac_intel.contains("Apple silicon"), "{mac_intel}");
        let windows = blood_asset("windows", "x86_64", true, None).expect_err("no windows build");
        assert!(windows.contains("no Windows build"), "{windows}");
        let other = blood_asset("freebsd", "x86_64", true, None).expect_err("unsupported");
        assert!(other.contains("unsupported platform"), "{other}");
    }

    #[test]
    fn blood_refuses_a_cpu_and_a_glibc_it_cannot_run_on() {
        let no_avx2 = blood_asset("linux", "x86_64", false, Some((2, 39))).expect_err("no avx2");
        assert!(no_avx2.contains("AVX2"), "{no_avx2}");
        let old_glibc =
            blood_asset("linux", "x86_64", true, Some((2, 27))).expect_err("glibc too old");
        assert!(old_glibc.contains("glibc 2.28"), "{old_glibc}");
        // An unreadable glibc version does not block the install; the binary is
        // run afterwards to check it.
        assert!(blood_asset("linux", "x86_64", true, None).is_ok());
    }

    #[test]
    fn a_glibc_version_line_is_parsed() {
        assert_eq!(parse_glibc_version("glibc 2.39\n"), Some((2, 39)));
        assert_eq!(parse_glibc_version("glibc 2.28"), Some((2, 28)));
        assert_eq!(parse_glibc_version(""), None);
        assert_eq!(parse_glibc_version("glibc"), None);
    }

    /// A digest is looked up by the whole name, including a name with a space
    /// in it and the `*` and `./` prefixes some checksum tools write.
    #[test]
    fn a_digest_is_found_by_asset_name() {
        let sums = "\
3d49013a713e8b3d17782bfc691fc1990f8a29b95c6548b6916b9c7a15106a31  linux-x86_64/en-US/firefox-162.0.2.tar.xz
ee89a010cdb8febbc9883fa48b690f5c301971a0ea40050920242a50bacb62e6  mac/en-US/Firefox 162.0.2.dmg
0456b8a9be60a4f03fc6be2628e568885d238a7a9d7c631fa8f5a024e8e0bf03 *./blood-browser-linux-x64.gz
";
        assert_eq!(
            digest_for(sums, "linux-x86_64/en-US/firefox-162.0.2.tar.xz").as_deref(),
            Some("3d49013a713e8b3d17782bfc691fc1990f8a29b95c6548b6916b9c7a15106a31")
        );
        assert_eq!(
            digest_for(sums, "mac/en-US/Firefox 162.0.2.dmg").as_deref(),
            Some("ee89a010cdb8febbc9883fa48b690f5c301971a0ea40050920242a50bacb62e6")
        );
        assert_eq!(
            digest_for(sums, "blood-browser-linux-x64.gz").as_deref(),
            Some("0456b8a9be60a4f03fc6be2628e568885d238a7a9d7c631fa8f5a024e8e0bf03")
        );
        assert_eq!(digest_for(sums, "blood-browser-linux-arm64.gz"), None);
    }

    /// A digest that is not the published one refuses the install, and says
    /// that nothing was installed.
    #[test]
    fn a_checksum_mismatch_refuses_to_install() {
        let expected = "0456b8a9be60a4f03fc6be2628e568885d238a7a9d7c631fa8f5a024e8e0bf03";
        let actual = "68735ad734c40b1f287fbab69e0e225f20948fc62ed1cedff243294e7f8d53a8";
        let error = verify_digest(expected, actual, "blood-browser-linux-x64.gz")
            .expect_err("a mismatch is refused");
        let message = error.to_string();
        assert!(message.contains("SHA-256 mismatch"), "{message}");
        assert!(message.contains("nothing was installed"), "{message}");
        assert!(
            verify_digest(expected, expected, "blood-browser-linux-x64.gz").is_ok(),
            "the published digest is accepted"
        );
    }
}
