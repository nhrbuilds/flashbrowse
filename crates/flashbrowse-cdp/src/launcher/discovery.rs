use super::*;

/// Which managed Chromium build a lookup is about.
///
/// The two builds are not interchangeable: `chrome-headless-shell` has no
/// renderer process separation, so a cross-site frame stays in the parent
/// process and cannot be addressed on its own. The full Chrome for Testing
/// build separates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChromeVariant {
    /// The small headless shell (no renderer process separation).
    Shell,
    /// The full Chrome for Testing build (renderer process separation).
    Full,
}

impl ChromeVariant {
    /// Parse a variant name: `shell` or `full`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "shell" | "headless-shell" | "chrome-headless-shell" => Some(Self::Shell),
            "full" | "chrome" => Some(Self::Full),
            _ => None,
        }
    }

    /// The variant named by `FLASHBROWSE_CHROME_VARIANT`, if any.
    ///
    /// An empty value means "no preference". An unknown name is reported as
    /// `None` here and rejected by the caller, so a typo never silently
    /// changes the browser that is launched.
    pub fn from_env() -> Option<Self> {
        let value = std::env::var("FLASHBROWSE_CHROME_VARIANT").ok()?;
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return None;
        }
        Self::parse(trimmed)
    }

    /// The name used on the command line and in messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Full => "full",
        }
    }
}

/// Resolve a Chromium binary using the locked priority order.
///
/// With no variant the order is unchanged: an explicit path, then
/// `CHROME_PATH`, then `CHROME_BINARY`, then the system browsers, then the
/// managed installs.
pub fn find_chrome(explicit: Option<&PathBuf>) -> Result<PathBuf, CdpError> {
    find_chrome_for(explicit, None)
}

/// Resolve a Chromium binary, preferring one build.
///
/// An explicit path or `CHROME_PATH` always wins, because the user named
/// that binary.
///
/// - `Full` prefers the managed full Chrome and then a system Chrome. It
///   never falls back to the headless shell: that build cannot separate a
///   cross-site frame, so handing it back would promise something the
///   browser cannot do. When no full build exists the lookup fails.
/// - `Shell` prefers the managed headless shell and then any other Chrome.
pub fn find_chrome_for(
    explicit: Option<&PathBuf>,
    variant: Option<ChromeVariant>,
) -> Result<PathBuf, CdpError> {
    let mut searched: Vec<String> = Vec::new();

    if let Some(p) = explicit {
        searched.push(format!("explicit: {}", p.display()));
        if p.is_file() {
            return Ok(p.clone());
        }
        return Err(CdpError::NoChromeBinary { searched });
    }

    for env_key in ["CHROME_PATH", "CHROME_BINARY"] {
        if let Ok(p) = env::var(env_key) {
            searched.push(format!("${env_key}: {p}"));
            let pb = PathBuf::from(&p);
            if pb.is_file() {
                return Ok(pb);
            }
        }
    }

    match variant {
        Some(ChromeVariant::Full) => {
            for cand in managed_chrome_paths(ChromeVariant::Full) {
                searched.push(format!("managed full: {}", cand.display()));
                if cand.is_file() {
                    return Ok(cand);
                }
            }
            for cand in system_chrome_paths() {
                searched.push(format!("PATH: {}", cand.display()));
                if cand.is_file() {
                    return Ok(cand);
                }
            }
            return Err(CdpError::NoChromeBinary { searched });
        }
        Some(ChromeVariant::Shell) => {
            for cand in managed_chrome_paths(ChromeVariant::Shell) {
                searched.push(format!("managed shell: {}", cand.display()));
                if cand.is_file() {
                    return Ok(cand);
                }
            }
        }
        None => {}
    }

    let prefer_managed = std::env::var("FLASHBROWSE_PREFER_MANAGED")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    if prefer_managed {
        for cand in managed_chrome_paths(ChromeVariant::Shell) {
            searched.push(format!("managed: {}", cand.display()));
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }

    for cand in system_chrome_paths() {
        searched.push(format!("PATH: {}", cand.display()));
        if cand.is_file() {
            return Ok(cand);
        }
    }

    #[cfg(target_os = "macos")]
    for cand in macos_chrome_paths() {
        searched.push(cand.display().to_string());
        if cand.is_file() {
            return Ok(cand);
        }
    }

    // Managed download (`flashbrowse setup`) - searched before hardcoded
    // system paths so a first-run install just works.
    for cand in managed_chrome_paths(ChromeVariant::Shell) {
        searched.push(format!("managed: {}", cand.display()));
        if cand.is_file() {
            return Ok(cand);
        }
    }
    for cand in managed_chrome_paths(ChromeVariant::Full) {
        searched.push(format!("managed full: {}", cand.display()));
        if cand.is_file() {
            return Ok(cand);
        }
    }

    #[cfg(target_os = "windows")]
    for cand in windows_chrome_paths() {
        searched.push(cand.display().to_string());
        if cand.is_file() {
            return Ok(cand);
        }
    }

    Err(CdpError::NoChromeBinary { searched })
}

/// The system browsers, in the order they are tried.
fn system_chrome_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in [
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
    ] {
        if let Ok(p) = which::which(name) {
            out.push(p);
        }
    }
    out
}

/// The macOS application bundles.
#[cfg(target_os = "macos")]
fn macos_chrome_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
    ]
}

/// Managed Chrome paths (installed by `flashbrowse setup`).
///
/// The shell build lives in `chrome`, the full build in `chrome-full`, so
/// the two installs never overwrite each other.
pub(crate) fn managed_chrome_paths(variant: ChromeVariant) -> Vec<PathBuf> {
    let root = managed_chrome_root(variant);
    let names: &[&str] = match variant {
        ChromeVariant::Shell => &[
            "chrome-headless-shell",
            "chrome-headless-shell.exe",
            "chrome",
            "chrome.exe",
        ],
        ChromeVariant::Full => &[
            "chrome",
            "chrome.exe",
            "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        ],
    };
    let mut out = Vec::new();
    for name in names {
        out.push(root.join(name));
    }
    if let Ok(rd) = std::fs::read_dir(&root) {
        for entry in rd.flatten() {
            for name in names {
                out.push(entry.path().join(name));
            }
        }
    }
    out
}

/// The managed binary of one variant, if it is installed.
pub fn find_managed_binary(variant: ChromeVariant) -> Option<PathBuf> {
    managed_chrome_paths(variant)
        .into_iter()
        .find(|path| path.is_file())
}

/// The root directory of one managed variant.
pub fn managed_chrome_root(variant: ChromeVariant) -> PathBuf {
    let base = managed_chrome_base();
    match variant {
        ChromeVariant::Shell => base.join("chrome"),
        ChromeVariant::Full => base.join("chrome-full"),
    }
}

/// The directory that holds every managed build.
pub(crate) fn managed_chrome_base() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("flashbrowse");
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

#[cfg(target_os = "windows")]
fn windows_chrome_paths() -> Vec<PathBuf> {
    let mut out = vec![
        PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ];
    if let Ok(local) = env::var("LOCALAPPDATA") {
        out.push(PathBuf::from(local).join(r"Google\Chrome\Application\chrome.exe"));
    }
    if let Ok(program_files) = env::var("ProgramFiles") {
        out.push(PathBuf::from(program_files).join(r"Google\Chrome\Application\chrome.exe"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variant_name_is_parsed() {
        assert_eq!(ChromeVariant::parse("full"), Some(ChromeVariant::Full));
        assert_eq!(ChromeVariant::parse("FULL"), Some(ChromeVariant::Full));
        assert_eq!(ChromeVariant::parse(" shell "), Some(ChromeVariant::Shell));
        assert_eq!(
            ChromeVariant::parse("headless-shell"),
            Some(ChromeVariant::Shell)
        );
        assert_eq!(ChromeVariant::parse("edge"), None);
    }

    #[test]
    fn the_two_managed_builds_live_in_separate_roots() {
        let shell = managed_chrome_root(ChromeVariant::Shell);
        let full = managed_chrome_root(ChromeVariant::Full);
        assert_ne!(shell, full);
        assert!(shell.ends_with("chrome"), "{}", shell.display());
        assert!(full.ends_with("chrome-full"), "{}", full.display());
    }

    /// Each variant only ever names its own root, so installing one build
    /// never hides the other.
    #[test]
    fn the_two_managed_roots_never_overlap() {
        let shell_root = managed_chrome_root(ChromeVariant::Shell);
        let full_root = managed_chrome_root(ChromeVariant::Full);
        for path in managed_chrome_paths(ChromeVariant::Full) {
            assert!(
                path.starts_with(&full_root),
                "the full variant must only name the full root: {}",
                path.display()
            );
        }
        for path in managed_chrome_paths(ChromeVariant::Shell) {
            assert!(
                path.starts_with(&shell_root),
                "the shell variant must only name the shell root: {}",
                path.display()
            );
        }
    }

    /// An explicit path wins over every variant.
    #[test]
    fn an_explicit_path_wins_over_the_variant() {
        let dir =
            std::env::temp_dir().join(format!("flashbrowse-variant-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let fake = dir.join("chrome");
        std::fs::write(&fake, b"").expect("write fake binary");
        let found =
            find_chrome_for(Some(&fake), Some(ChromeVariant::Shell)).expect("explicit path");
        assert_eq!(found, fake);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
