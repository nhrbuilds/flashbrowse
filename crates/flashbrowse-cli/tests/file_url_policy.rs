//! The local-file policy on the CLI: closed by default, one explicit opt-in.
//!
//! A `file://` URL reads the machine the browser runs on, so the CLI refuses
//! it unless the caller asks for it explicitly. The refusal happens before
//! the browser starts, so it costs nothing and names the opt-in.

use std::process::Command;

/// A local HTML file to open.
///
/// The directory name carries the test name, because the tests run in
/// parallel in one process and two of them must not share a fixture.
fn write_fixture(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("flashbrowse-file-policy-{name}"));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("index.html");
    std::fs::write(
        &path,
        "<html><body><h1>Local file policy</h1></body></html>",
    )
    .expect("write");
    path
}

fn file_url(path: &std::path::Path) -> String {
    format!("file://{}", path.display())
}

/// The refusal needs no browser: it happens before the browser launches, so
/// it runs everywhere.
#[test]
fn the_cli_refuses_a_local_file_by_default() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.args(["open", "file:///etc/passwd"]);
    let out = cmd.output().expect("run flashbrowse open");
    assert!(
        !out.status.success(),
        "a local file must be refused by default"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--allow-file"), "{stderr}");
    assert!(stderr.contains("FLASHBROWSE_ALLOW_FILE"), "{stderr}");
}

/// The flag wins over the environment variable, in both directions.
#[test]
fn the_flag_beats_the_environment_variable() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.env("FLASHBROWSE_ALLOW_FILE", "1");
    cmd.args(["--allow-file=false", "open", "file:///etc/passwd"]);
    let out = cmd.output().expect("run flashbrowse open");
    assert!(
        !out.status.success(),
        "--allow-file=false must keep local files closed"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--allow-file"), "{stderr}");
}

/// The value has to be attached to the flag. A separate word is a
/// positional argument, so the command fails loudly instead of opening a
/// local file by accident.
#[test]
fn a_separate_value_is_not_a_value() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.args(["--allow-file", "false", "stats", "--limit", "1"]);
    let out = cmd.output().expect("run flashbrowse stats");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a separate value must not be read as the flag value:\n{stderr}"
    );
    assert!(
        stderr.contains("unexpected") || stderr.contains("unrecognized subcommand"),
        "the command must reject the separate word:\n{stderr}"
    );
}

/// The environment variable is the opt-in for a caller that cannot pass a
/// flag.
#[test]
fn the_environment_variable_opens_a_local_file() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let path = write_fixture("env");
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.env("FLASHBROWSE_ALLOW_FILE", "1");
    cmd.args(["open", &file_url(&path)]);
    let out = cmd.output().expect("run flashbrowse open");
    let _ = std::fs::remove_dir_all(path.parent().unwrap_or(&path));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the opt-in must open the file:\n{stderr}"
    );
    assert!(stdout.contains("Local file policy"), "{stdout}");
}

/// The flag is the opt-in for a caller that can pass one.
#[test]
fn the_flag_opens_a_local_file() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let path = write_fixture("flag");
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let mut cmd = Command::new(bin);
    cmd.args(["--allow-file", "open", &file_url(&path)]);
    let out = cmd.output().expect("run flashbrowse open");
    let _ = std::fs::remove_dir_all(path.parent().unwrap_or(&path));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the opt-in must open the file:\n{stderr}"
    );
    assert!(stdout.contains("Local file policy"), "{stdout}");
}
