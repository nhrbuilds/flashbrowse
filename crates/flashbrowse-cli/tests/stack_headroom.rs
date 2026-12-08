//! The command line must parse on a stack the size of a Windows main thread.
//!
//! Clap builds the whole command tree on the stack. The tree did not fit in
//! the 1 MiB a Windows main thread has, and the overflow happened while the
//! command line was parsed, before the command ran at all. The command runs
//! on a thread with room for the tree now, and this test runs it with a
//! reduced stack limit, so the overflow cannot come back.

// The test needs a shell that can lower the stack limit, so it is Unix
// only. The whole file is behind the gate, so nothing is left over on the
// platforms that do not have it.
#[cfg(unix)]
mod unix {
    use std::process::Command;

    /// The command runs with a stack far below what the command tree needs
    /// on the main thread.
    #[test]
    fn the_command_line_parses_with_a_small_stack() {
        let bin = env!("CARGO_BIN_EXE_flashbrowse");
        // `ulimit -s` takes kilobytes. The limit is below what the command
        // tree needs on the main thread and above what it needs on the worker
        // thread. `stats` launches no browser, so the child inherits the
        // limit without a browser trying to run under it.
        let script = format!("ulimit -s 256; exec \"{bin}\" stats --limit 1");
        let out = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .output()
            .expect("run flashbrowse stats");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the command failed with a small stack:\n{stderr}"
        );
        assert!(
            !stderr.contains("overflowed its stack"),
            "the command overflowed its stack:\n{stderr}"
        );
    }
}
