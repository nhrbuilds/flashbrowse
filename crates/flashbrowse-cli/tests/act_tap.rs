//! End-to-end `flashbrowse act --action tap` through the CLI.
//!
//! The MCP path is covered in `flashbrowse-mcp/tests/emulation.rs` and the
//! session method in `flashbrowse-core`. This closes the CLI entry point,
//! `commands/act.rs`, which parses the action name and delegates to the
//! session. The page is the witness: the fixture only says a touch arrived
//! after the page received `touchstart` and `touchend`, so a tap that was
//! dispatched but never delivered cannot pass this test.

use std::process::Command;

struct SessionGuard {
    bin: &'static str,
    id: String,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = Command::new(self.bin)
            .args(["close", "--session-id", &self.id])
            .output();
    }
}

fn button_id(tree: &str) -> Option<u32> {
    tree.lines().find_map(|line| {
        let line = line.trim_start();
        if !line.contains("Button") {
            return None;
        }
        let start = line.find('[')? + 1;
        let end = line[start..].find(']')? + start;
        line[start..end].parse().ok()
    })
}

const TAP_HTML: &str = "<html><body><button id='b'>Tap me</button><p id='log'>no touch yet</p>\
<script>\
const log = document.getElementById('log');\
window.addEventListener('touchstart', () => { log.textContent = 'touchstart seen'; }, true);\
window.addEventListener('touchend', () => { log.textContent = 'touchstart and touchend seen'; }, true);\
</script></body></html>";

#[test]
fn act_tap_delivers_a_touch_through_the_cli() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let session_id = format!("test-tap-{}", std::process::id());
    let _guard = SessionGuard {
        bin,
        id: session_id.clone(),
    };

    let url = format!("data:text/html,{TAP_HTML}");
    let open = Command::new(bin)
        .args(["open", &url, "--session-id", &session_id])
        .output()
        .expect("run flashbrowse open");
    assert!(
        open.status.success(),
        "open failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&open.stdout),
        String::from_utf8_lossy(&open.stderr)
    );
    let open_out = String::from_utf8_lossy(&open.stdout);
    // Precondition: the page has not seen a touch yet.
    assert!(
        open_out.contains("no touch yet"),
        "the page must start without a touch for this test to mean anything:\n{open_out}"
    );
    let id = button_id(&open_out)
        .unwrap_or_else(|| panic!("no numbered Button in the open tree:\n{open_out}"));

    let act = Command::new(bin)
        .args([
            "act",
            &id.to_string(),
            "--session-id",
            &session_id,
            "--action",
            "tap",
        ])
        .output()
        .expect("run flashbrowse act");
    assert!(
        act.status.success(),
        "act tap failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&act.stdout),
        String::from_utf8_lossy(&act.stderr)
    );
    let act_out = String::from_utf8_lossy(&act.stdout);
    assert!(
        act_out.contains("touchstart and touchend seen"),
        "the page must have received the touch:\n{act_out}"
    );
}
