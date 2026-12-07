//! The `--no-sandbox` flag reaches the built binary and the doctor.
//!
//! The sandbox is what keeps the renderer of a page away from the rest of
//! the system, so turning it off is a deliberate move. It has to be a
//! deliberate move on every command, and the doctor has to name it when a
//! browser refuses to start because of it.

use std::process::Command;

/// A browser that cannot start because of the sandbox.
///
/// The script says what Chrome says in that case and fails, so the doctor
/// has a real error to read.
#[cfg(unix)]
fn write_failing_browser(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("chrome-headless-shell");
    std::fs::write(&path, "#!/bin/sh\necho 'No usable sandbox!' >&2\nexit 1\n")
        .expect("write the failing browser");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

#[test]
fn the_binary_accepts_the_global_flag() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    // `stats` reads the metrics trail and launches no browser, so it runs
    // everywhere. It proves the binary itself accepts the global flag, and
    // that the flag is not rejected on a subcommand that takes no browser.
    let mut cmd = Command::new(bin);
    cmd.args(["--no-sandbox", "stats", "--limit", "1"]);
    let out = cmd.output().expect("run flashbrowse stats");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("unexpected argument"),
        "the binary rejected the global flag:\n{stderr}"
    );
    assert!(out.status.success(), "the command failed:\n{stderr}");
}

#[test]
fn the_binary_accepts_the_flag_after_the_subcommand() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.args(["stats", "--no-sandbox", "--limit", "1"]);
    let out = cmd.output().expect("run flashbrowse stats");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("unexpected argument"),
        "the binary rejected the global flag after the subcommand:\n{stderr}"
    );
}

/// The doctor has to name the sandbox as the cause, and print the remedy.
#[cfg(unix)]
#[test]
fn the_doctor_names_the_sandbox_and_the_remedy() {
    let dir =
        std::env::temp_dir().join(format!("flashbrowse-doctor-sandbox-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let browser = write_failing_browser(&dir);
    let bin = env!("CARGO_BIN_EXE_flashbrowse");

    let mut cmd = Command::new(bin);
    cmd.args(["doctor", "--json", "--chrome-path"]);
    cmd.arg(&browser);
    let out = cmd.output().expect("run flashbrowse doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        stdout.contains("sandbox"),
        "the doctor did not name the sandbox:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "the doctor did not print the flag as the remedy:\n{stdout}"
    );
    assert!(
        stdout.contains("FLASHBROWSE_NO_SANDBOX=1"),
        "the doctor did not print the environment variable as the remedy:\n{stdout}"
    );
}
