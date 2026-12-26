//! MCP tool definitions and execution.

mod actions;
mod args;
mod cookies;
mod files;
mod navigation;
mod session;
mod targeting;
mod verify;

#[cfg(test)]
pub(crate) use session::{
    capture_restore_failure_message, capture_restore_timeout,
    set_capture_restore_timeout_ms_for_tests,
};

#[cfg(test)]
use files::{is_windows_reserved_stem, resolve_upload_files, storage_state_path};
#[cfg(test)]
use navigation::resolve_mcp_url;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;

use crate::protocol::{McpError, ToolResult};
use args::Args;
use flashbrowse_core::actions::{MouseAction, MouseButton, MouseCommand, ScrollDirection};
use flashbrowse_core::{
    is_locale_tag, is_timezone_id, normalize_url, ColorScheme, CookieInfo, CookieSpec,
    EmulationOptions, EngineSession, EngineSessionConfig, ForcedColors, GeolocationOptions,
    PdfExportOptions, ReducedMotion, ResourcePolicy, RouteRule, ScreenshotOptions, SearchOptions,
    SessionConfig, SnapshotMeta, SnapshotOptions, StorageArea, Target, TouchEmulation, TreeFormat,
    ValueExpect, VerifyCheck, ViewportOptions, WaitCondition, SCREENSHOT_PREPARE_MS_DEFAULT,
    SCREENSHOT_PREPARE_MS_MAX,
};
use serde_json::Value;
use tokio::sync::Mutex;

/// Multi-context session manager sharing one Chromium process across isolated contexts.
pub struct SessionManager {
    active: String,
    sessions: HashMap<String, EngineSession>,
}

/// Shared session manager across all `tools/call` invocations.
pub type SessionHandle = Arc<Mutex<SessionManager>>;

/// The tree grammar a call gets when it does not name one.
///
/// A grammar is not a property of the browser, so it is not part of
/// `SessionConfig`: it is how this server writes a tree for its caller. The
/// CLI sets it once, from `--tree-format` or `FLASHBROWSE_TREE_FORMAT`, before
/// the server starts, and a `tree_format` on one call still wins over it.
static DEFAULT_TREE_FORMAT: OnceLock<TreeFormat> = OnceLock::new();

/// Set the grammar that a call omitting `tree_format` gets.
///
/// Called once at server start. A second call is ignored rather than
/// changing the answer under a caller that is already running.
pub fn set_default_tree_format(format: TreeFormat) {
    let _ = DEFAULT_TREE_FORMAT.set(format);
}

/// The grammar a call that omits `tree_format` gets on this server.
fn default_tree_format() -> TreeFormat {
    DEFAULT_TREE_FORMAT.get().copied().unwrap_or_default()
}

/// The snapshot options of a call that asks for nothing.
fn default_snapshot_options() -> SnapshotOptions {
    SnapshotOptions {
        format: default_tree_format(),
        ..Default::default()
    }
}

/// Parameter schema for tools that need no arguments except an explicit
/// `{}` object is still valid per MCP's `inputSchema` requirement.
fn empty_schema() -> Value {
    serde_json::json!({"type": "object", "additionalProperties": false, "properties": {}})
}

/// Tool definitions exposed via `tools/list`.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        serde_json::json!({
            "name": "browser_open",
            "description": "Navigates to a URL, applies stealth and network filtering, and returns the token-compressed, numbered semantic action tree. Use browser_screenshot on this same session for visuals (no second browser tool).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "url": {"type": "string", "description": "Target URL. The scheme may be omitted: https is assumed, and local hosts (localhost, 127.0.0.1, LAN addresses) use http. Allowed schemes: http, https, data, about:blank. A file:// URL is refused unless the server was started with --allow-file"},
                    "text_only": {"type": "boolean", "description": "Legacy: selects text-only resource policy", "default": false},
                    "resource_policy": {"type": "string", "enum": ["agent-default", "text-only", "full-render"], "description": "Network load policy (tree size unchanged); full-render loads images/fonts for faithful screenshots"},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."},
                    "filename": {"type": "string", "description": "Write the tree to this name under the configured file root instead of returning it, and answer with one summary line (where it went, bytes, lines, action ids), the same as --out on the CLI. A name with a path separator is refused."},
                    "http_auth": {
                        "type": "object",
                        "additionalProperties": false,
                        "description": "Credentials for an HTTP basic auth challenge on this navigation. Chrome only; never logged or written to the metrics trail.",
                        "properties": {
                            "username": {"type": "string"},
                            "password": {"type": "string"}
                        },
                        "required": ["username", "password"]
                    }
                },
                "required": ["url"]
            }
        }),
        serde_json::json!({
            "name": "browser_act",
            "description": "Executes an interaction (click, tap, double_click, right_click, drag_and_drop, fill, hover, press_key, scroll, select) against a numbered action element ID. tap sends a real touch event at the element center, for a page that listens for touch instead of click.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Element ID number from the action tree (optional for press_key and viewport scroll)"},
                    "target_action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Destination element ID for drag_and_drop"},
                    "action": {"type": "string", "enum": ["click", "tap", "double_click", "right_click", "drag_and_drop", "fill", "hover", "press_key", "scroll", "select"], "description": "Interaction to perform"},
                    "value": {"type": "string", "description": "Text payload for 'fill', key or chord (e.g. Control+K) for 'press_key', direction for 'scroll', or option label for 'select'"},
                    "amount": {"type": "number", "description": "Pixel distance for 'scroll' (default 300)"},
                    "dialog_action": {"type": "string", "enum": ["accept", "dismiss"], "description": "Optional disposition for a native JavaScript dialog opened by this action"},
                    "prompt_text": {"type": "string", "description": "Text supplied only when dialog_action is accept and a prompt opens"},
                    "selector": {"type": "string", "description": "CSS selector of the element to act on, instead of action_id."},
                    "role": {"type": "string", "description": "Role of the element to act on, instead of action_id."},
                    "name": {"type": "string", "description": "Accessible name of the element, together with role."},
                    "exact": {"type": "boolean", "default": true, "description": "Match the name exactly. When false the name is a case-insensitive substring."},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "browser_mouse",
            "description": "Drives the mouse at viewport coordinates, for the things no action ID can reach: canvas, maps, custom drag handles, and anything a screenshot shows but the accessibility tree does not. Coordinates are CSS pixels in the visible viewport, with the origin at its top left, the same space getBoundingClientRect reports. A screenshot PNG is rendered at the device pixel ratio, so divide image pixels by that ratio before using them. Use browser_act for anything the action tree already exposes.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["click", "double_click", "right_click", "move", "down", "up", "drag", "wheel", "tap"], "description": "click presses and releases at (x, y); double_click does it twice; right_click uses the secondary button; move only moves the pointer; down presses and holds; up releases a held button; drag presses at (x, y), moves to (to_x, to_y) and releases there; wheel turns the wheel at (x, y); tap sends a touch start and touch end at (x, y)."},
                    "x": {"type": "number", "description": "X coordinate in viewport CSS pixels."},
                    "y": {"type": "number", "description": "Y coordinate in viewport CSS pixels."},
                    "to_x": {"type": "number", "description": "X coordinate of the drag destination. Required for drag."},
                    "to_y": {"type": "number", "description": "Y coordinate of the drag destination. Required for drag."},
                    "delta_x": {"type": "number", "description": "Horizontal wheel delta in pixels. Negative scrolls left. Optional, defaults to 0."},
                    "delta_y": {"type": "number", "description": "Vertical wheel delta in pixels. Negative scrolls up. Optional, defaults to 0."},
                    "button": {"type": "string", "enum": ["left", "middle", "right"], "description": "Which button to press for click, down and up. Defaults to left."},
                    "dialog_action": {"type": "string", "enum": ["accept", "dismiss"], "description": "How to handle the next JavaScript dialog the click raises. Defaults to the session policy."},
                    "prompt_text": {"type": "string", "description": "Text to type into a prompt. Only valid with dialog_action=accept."},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["action", "x", "y"]
            }
        }),
        serde_json::json!({
            "name": "browser_snapshot",
            "description": "Reads the current page again and returns its tree, without acting on it. This is the tool to reach for after a page changed on its own, and the place to pass tree_format, target (one subtree, addressed by an action id from the current tree), max_depth or geometry. A default call returns exactly the tree browser_open returns.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."},
                    "filename": {"type": "string", "description": "Write the tree to this name under the configured file root instead of returning it, and answer with one summary line (where it went, bytes, lines, action ids). A name with a path separator is refused."}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_extract_markdown",
            "description": "Extracts the visible text of the current page as clean Markdown, with headings, lists, code blocks and links. Every visible word is kept, including navigation and other boilerplate. The result ends with a line reporting how much of the page text the Markdown carries, and with a note when the page has collapsed sections: text behind a collapsed section is not rendered, so it is not in the tree either, and a click on that control reveals it.",
            "inputSchema": empty_schema()
        }),
        serde_json::json!({
            "name": "browser_evaluate",
            "description": "Evaluate a JavaScript expression in the live page and return the JSON-serialized result. A promise the expression returns is awaited, so the resolved value is returned instead of a pending promise; a rejected promise is an error that carries the rejection. Used for task success checks and diagnostics.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "expression": {"type": "string", "description": "JS expression evaluated in the page (returnByValue, a returned promise is awaited)"}
                },
                "required": ["expression"]
            }
        }),
        serde_json::json!({
            "name": "browser_screenshot",
            "description": "Captures a viewport, full-page, or element-clipped PNG of the current session (after browser_open/browser_act). Waits for images/network to settle. Use this tool instead of a separate browser MCP.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "full_page": {"type": "boolean", "default": false},
                    "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Optional action_id to clip the PNG to that element's bounding box"},
                    "prepare_lazy_content": {"type": "boolean", "description": "Scroll the page to surface lazy-loaded images", "default": true},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 60000, "description": "Readiness polling budget after resource and lazy-content preparation, at most 60000 ms; a value below 500 is raised to 500. Preparation time is additional.", "default": 8000},
                    "marks": {"type": "boolean", "default": false, "description": "Draw a numbered tag on every action ID visible in the capture, and return a text list of the marks. The numbers are the same action IDs browser_act accepts, so a vision model can act by number. Labels are composited after capture and never touch the page."}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_tabs",
            "description": "Lists, selects, or closes pages in the current browser session.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "select", "close"]},
                    "target_id": {"type": "string", "description": "Page target ID returned by list"},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "browser_storage_state",
            "description": "Imports or exports browser cookies and per-origin localStorage to a named JSON file confined to the configured storage-state root.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["import", "export"]},
                    "name": {"type": "string", "description": "Simple file name without a path or extension"}
                },
                "required": ["action", "name"]
            }
        }),
        serde_json::json!({
            "name": "browser_upload",
            "description": "Uploads one or more files to a file input. Paths are resolved inside the configured MCP file root.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Action ID of an input[type=file]"},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "File names or relative paths under the configured MCP file root"},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["action_id", "files"]
            }
        }),
        serde_json::json!({
            "name": "browser_downloads",
            "description": "Lists download progress or waits for one download to complete or fail. Downloads are saved under the configured MCP file root's downloads directory.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "wait"], "default": "list"},
                    "guid": {"type": "string", "description": "Download identifier returned by the list action"},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 20000, "default": 10000, "description": "Maximum wait in ms, at most 20000; a value below 100 is raised to 100"}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_fill_form",
            "description": "Fills multiple form fields sequentially from the current action tree and returns the refreshed final tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "fields": {
                        "type": "array",
                        "description": "Ordered list of {action_id, value} entries to fill",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Element ID from the current action tree"},
                                "selector": {"type": "string", "description": "CSS selector of the field, instead of action_id."},
                                "role": {"type": "string", "description": "Role of the field, instead of action_id."},
                                "name": {"type": "string", "description": "Accessible name of the field, together with role."},
                                "exact": {"type": "boolean", "default": true, "description": "Match the name exactly. When false the name is a case-insensitive substring."},
                                "value": {"type": "string", "description": "Text value to enter"}
                            },
                            "required": ["value"]
                        }
                    },
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["fields"]
            }
        }),
        serde_json::json!({
            "name": "browser_navigate",
            "description": "Navigates session history back or forward, or reloads the current page, returning the refreshed semantic tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["back", "forward", "reload"]},
                    "ignore_cache": {"type": "boolean", "default": false, "description": "Hard reload bypassing cache (only for action=reload)"},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "browser_wait_for",
            "description": "Waits for text, a CSS selector (including open shadow roots), a URL substring, or network idle, then returns the refreshed semantic tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "text": {"type": "string", "description": "Wait until this visible text appears"},
                    "selector": {"type": "string", "description": "Wait until this CSS selector matches"},
                    "url": {"type": "string", "description": "Wait until location.href contains this substring"},
                    "network_idle_ms": {"type": "integer", "minimum": 0, "maximum": 90000, "description": "Wait until network has been idle for this many ms; at most 90000, which composes with the 120 s outer tools/call budget"},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 30000, "default": 10000, "description": "Max wait duration in ms, at most 30000; a value below 100 is raised to 100"},
                    "geometry": {"type": "boolean", "default": false, "description": "Append a bounding box to every actionable line, in viewport CSS pixels, the same space browser_mouse uses."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Drop nodes deeper than this level from the tree. The result states how many nodes were omitted."},
                    "tree_format": {"type": "string", "enum": ["text", "compact"], "default": "text", "description": "Text grammar. `compact` writes role codes, the same decimal action ids and a one-space indent: the same nodes in fewer tokens."},
                    "target": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Render only this action id and its descendants, with one line per ancestor above it. The result states how many lines fell outside the scope."},
                    "outline": {"type": "boolean", "default": false, "description": "Render structural sections and headings with exact line, text, action and token accounting instead of the full tree."},
                    "auto_outline_tokens": {"type": "integer", "minimum": 0, "maximum": 9007199254740991u64, "description": "Return the full tree within this token budget, otherwise the largest payload of it that fits: the compact grammar first, then the tree without optional annotations, then a page of whole subtrees with a cursor, then the outline. The report names the rung in `truncated_by`."},
                    "section": {"type": "string", "pattern": "^s[1-9][0-9]*$", "description": "Render only the structural section with this outline handle, such as s2."},

                    "page": {"type": "integer", "minimum": 1, "maximum": 9007199254740991u64, "description": "Start at this line of the untruncated tree. It is the `next_page` cursor a paged report returned, and it reads the next page of the same tree."}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_locator",
            "description": "Returns a locator for an element of the current tree, for example a CSS selector or a role and name pair. The locator is verified against the page: it is only reported as unique when it matches exactly that element. Use it to build a stable target for a later call.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Element ID from the current action tree"},
                    "require_unique": {"type": "boolean", "default": false, "description": "Fail instead of returning a locator that does not identify exactly one element."}
                },
                "required": ["action_id"]
            }
        }),
        serde_json::json!({
            "name": "browser_find",
            "description": "Searches the current tree for text or a regular expression, optionally filtered by role, and returns the matching lines with their action ids. Use it to find an element without reading the whole tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": {"type": "string", "description": "The text or the regular expression to look for."},
                    "regex": {"type": "boolean", "default": false, "description": "Treat the query as a regular expression."},
                    "role": {"type": "string", "description": "Only match nodes with this role, for example button."},
                    "limit": {"type": "integer", "minimum": 0, "maximum": 200, "default": 20, "description": "The most hits to return. 0 returns no hits. The result always states the total number of matches."}
                },
                "required": ["query"]
            }
        }),
        serde_json::json!({
            "name": "browser_verify",
            "description": "Checks what the page currently shows, without changing it. The page is read again for every call, so a tree from an earlier moment cannot make a check pass. Returns one verdict per check and no tree: use this to confirm an outcome in one small call.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "checks": {
                        "type": "array",
                        "description": "The checks to run. Every check needs a 'kind'. A 'visible' or 'value' check needs a target: an action_id, a selector, or a role with a name. A 'text_visible' check needs 'text'.",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "kind": {"type": "string", "enum": ["visible", "text_visible", "value"], "description": "visible: is the element rendered? text_visible: does the visible text match? value: does the element hold the expected value? An element that is not a form control has no value, so a value check on it fails."},
                                "action_id": {"type": "integer", "minimum": 0, "maximum": 4294967295u64, "description": "Element ID from the current action tree"},
                                "selector": {"type": "string", "description": "CSS selector of the element, instead of action_id."},
                                "role": {"type": "string", "description": "Role of the element, instead of action_id."},
                                "name": {"type": "string", "description": "Accessible name of the element, together with role."},
                                "exact": {"type": "boolean", "default": true, "description": "Match the name exactly. When false the name is a case-insensitive substring."},
                                "text": {"type": "string", "description": "The text to look for, for a text_visible check."},
                                "equals": {"type": "string", "description": "The value the element must hold exactly, for a value check."},
                                "contains": {"type": "string", "description": "Text the value of the element must contain, for a value check."},
                                "non_empty": {"type": "boolean", "default": false, "description": "The value of the element must not be empty, for a value check."},
                                "regex": {"type": ["boolean", "string"], "description": "For a text_visible check: true when 'text' is a regular expression, matched against the whole visible text, so ^ and $ anchor the text and not one line of it. For a value check: the regular expression the value must match."}
                            },
                            "required": ["kind"]
                        }
                    }
                },
                "required": ["checks"]
            }
        }),
        serde_json::json!({
            "name": "browser_cookies",
            "description": "Lists, reads, writes, deletes and clears the cookies of the browser context. The scope is the browser context of the session, so a clear removes every cookie of that context, not only the ones of the current page. Returns the cookies as data and no tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "get", "set", "delete", "clear"], "description": "What to do with the cookies."},
                    "name": {"type": "string", "description": "The name of the cookie, for get, set and delete."},
                    "value": {"type": "string", "description": "The value of the cookie, for set."},
                    "domain": {"type": "string", "description": "The domain of the cookie. Defaults to the host of the current page."},
                    "path": {"type": "string", "description": "The path of the cookie. Defaults to /."},
                    "secure": {"type": "boolean", "description": "Whether the cookie is restricted to a secure scheme."},
                    "http_only": {"type": "boolean", "description": "Whether the cookie is hidden from scripts."},
                    "same_site": {"type": "string", "enum": ["strict", "lax", "none"], "description": "The same-site policy of the cookie."},
                    "expires": {"type": "number", "description": "The expiry of the cookie as a Unix timestamp in seconds."},
                    "url": {"type": "string", "description": "The URL the cookie belongs to."}
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "browser_web_storage",
            "description": "Lists, reads, writes, deletes and clears the localStorage or sessionStorage of the current origin. The scope is the origin of the current document, and sessionStorage is per tab. Returns the entries as data and no tree.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "area": {"type": "string", "enum": ["local", "session"], "description": "Which storage area to act on."},
                    "action": {"type": "string", "enum": ["list", "get", "set", "delete", "clear"], "description": "What to do with the storage area."},
                    "key": {"type": "string", "description": "The key of the entry, for get, set and delete."},
                    "value": {"type": "string", "description": "The value of the entry, for set."}
                },
                "required": ["area", "action"]
            }
        }),
        serde_json::json!({
            "name": "browser_console",
            "description": "Lists or clears captured browser console messages and uncaught JavaScript exceptions.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "clear"], "default": "list"},
                    "level": {"type": "string", "enum": ["log", "warning", "error", "info", "debug", "exception"], "description": "Optional filter on the entry level. A misspelling used to answer an empty list, which reads as 'no console errors'; it is now refused with the list of levels."}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_network",
            "description": "Lists captured network requests, reads a response body by request_id, clears logs, or sets extra HTTP headers. Every listed entry carries body_available, which tells whether its response body can still be fetched. A request id that is unknown, or that carries no fetchable body, is an error that names the id.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "body", "clear", "set_headers"], "default": "list"},
                    "failed_only": {"type": "boolean", "default": false, "description": "Only return failed or >=400 responses (for action=list)"},
                    "request_id": {"type": "string", "description": "Request ID from list (for action=body)"},
                    "headers": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Key-value map of extra HTTP headers (for action=set_headers). A header the browser owns (Host, Content-Length, Connection, Transfer-Encoding, Upgrade) is refused."}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_route",
            "description": "Adds, lists, or clears lazy Fetch request interception rules to mock responses or abort matching URLs.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["add", "list", "clear"], "default": "list"},
                    "url_pattern": {"type": "string", "description": "Substring or wildcard (*) URL pattern (required for action=add)"},
                    "status": {"type": "integer", "minimum": 100, "maximum": 599, "default": 200, "description": "HTTP status code for mocked response"},
                    "content_type": {"type": "string", "default": "application/json", "description": "Content-Type header for mocked response"},
                    "body": {"type": "string", "default": "", "description": "Response body text"},
                    "abort": {"type": "boolean", "default": false, "description": "If true, abort matching requests instead of fulfilling"}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_contexts",
            "description": "Lists, creates, selects, or closes isolated incognito-like browser contexts sharing one Chrome process.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "select", "close"], "default": "list"},
                    "name": {"type": "string", "description": "Context name (required for create, select, close; cannot close 'default')"}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_emulate",
            "description": "Configures viewport/mobile emulation, timezone, locale, geolocation, and browser permissions on the active session.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "viewport": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "width": {"type": "integer", "minimum": 1, "maximum": 16384},
                            "height": {"type": "integer", "minimum": 1, "maximum": 16384},
                            "device_scale_factor": {"type": "number", "exclusiveMinimum": 0, "maximum": 10, "default": 1.0},
                            "mobile": {"type": "boolean", "default": false}
                        },
                        "required": ["width", "height"]
                    },
                    "timezone": {"type": "string", "description": "IANA timezone ID (e.g. Asia/Tokyo)"},
                    "locale": {"type": "string", "description": "BCP-47 locale (e.g. ja-JP)"},
                    "geolocation": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "latitude": {"type": "number", "minimum": -90, "maximum": 90},
                            "longitude": {"type": "number", "minimum": -180, "maximum": 180},
                            "accuracy": {"type": "number", "minimum": 0, "default": 10.0}
                        },
                        "required": ["latitude", "longitude"]
                    },
                    "permissions": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "origin": {"type": "string"},
                            "grants": {"type": "array", "items": {"type": "string", "enum": KNOWN_PERMISSIONS}}
                        },
                        "required": ["grants"]
                    },
                    "color_scheme": {"type": "string", "enum": ["light", "dark", "no-preference"], "description": "The color scheme the page sees."},
                    "reduced_motion": {"type": "string", "enum": ["reduce", "no-preference"], "description": "The reduced motion preference the page sees."},
                    "forced_colors": {"type": "string", "enum": ["active", "none"], "description": "The forced colors preference the page sees."},
                    "offline": {"type": "boolean", "default": false, "description": "Make the session fail every network request."},
                    "touch": {"type": "boolean", "default": false, "description": "Tell the page it runs on a touch device."},
                    "max_touch_points": {"type": "integer", "minimum": 1, "maximum": 10, "default": 1, "description": "The number of touch points the page reports. Needs 'touch' in the same call."},
                    "reset": {"type": "boolean", "default": false, "description": "Clear device metrics, geolocation, permission, media, offline and touch overrides"}
                }
            }
        }),
        serde_json::json!({
            "name": "browser_pdf",
            "description": "Exports the current page to a PDF file confined under the configured MCP file root's pdfs directory and returns {path, bytes}. Temporarily lifts font/image blocks, retries blocked resources, and performs a bounded best-effort readiness wait before printing. Preparation work can add time beyond timeout_ms.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "name": {"type": "string", "description": "Simple file name without path or extension"},
                    "landscape": {"type": "boolean", "default": false},
                    "print_background": {"type": "boolean", "default": true},
                    "scale": {"type": "number", "minimum": 0.1, "maximum": 2.0, "default": 1.0},
                    "paper_width": {"type": "number", "exclusiveMinimum": 0, "description": "Fallback paper width in inches (default 8.5); an applicable CSS @page size takes precedence when prefer_css_page_size is true"},
                    "paper_height": {"type": "number", "exclusiveMinimum": 0, "description": "Fallback paper height in inches (default 11); an applicable CSS @page size takes precedence when prefer_css_page_size is true"},
                    "margin_top": {"type": "number", "minimum": 0, "description": "Top margin in inches (default ~0.39)"},
                    "margin_right": {"type": "number", "minimum": 0, "description": "Right margin in inches (default ~0.39)"},
                    "margin_bottom": {"type": "number", "minimum": 0, "description": "Bottom margin in inches (default ~0.39)"},
                    "margin_left": {"type": "number", "minimum": 0, "description": "Left margin in inches (default ~0.39)"},
                    "prefer_css_page_size": {"type": "boolean", "default": false, "description": "Prefer a size declared by the page's CSS @page rule; paper_width/paper_height are used when no CSS page size is declared"},
                    "prepare_lazy_content": {"type": "boolean", "default": true, "description": "Scroll the page to surface lazy-loaded images before export"},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 60000, "description": "Readiness polling budget after resource and lazy-content preparation, at most 60000 ms; a value below 500 is raised to 500. Preparation time is additional.", "default": 8000}
                },
                "required": ["name"]
            }
        }),
    ]
}

/// The cached `tools/list` payload.
///
/// The definitions are constants of the build, so the payload is built once
/// and served for every connection instead of rebuilding 25 definition
/// objects per call.
pub fn tool_list_payload() -> Value {
    static PAYLOAD: OnceLock<Value> = OnceLock::new();
    PAYLOAD
        .get_or_init(|| serde_json::json!({"tools": tool_definitions()}))
        .clone()
}

/// The `inputSchema` of a tool, or an empty object schema for a name no tool
/// carries.
fn tool_schema(name: &str) -> &'static Value {
    static DEFINITIONS: OnceLock<Vec<Value>> = OnceLock::new();
    static EMPTY: OnceLock<Value> = OnceLock::new();
    DEFINITIONS
        .get_or_init(tool_definitions)
        .iter()
        .find(|definition| definition.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|definition| definition.get("inputSchema"))
        .unwrap_or_else(|| EMPTY.get_or_init(empty_schema))
}

fn validate_tool_arguments(name: &str, arguments: &Value) -> Result<(), McpError> {
    let schema = tool_schema(name);
    validate_value(schema, arguments, "")?;
    refuse_unknown_keys(name, schema, arguments)
}

/// Refuse a key the tool's `inputSchema` does not declare.
///
/// A key no tool reads has no meaning, and accepting it silently is how a
/// caller's typo (`"targt": 1`) ran a whole-page call that looked scoped. Only
/// a tool that declares `additionalProperties: false` is closed; a tool that
/// leaves it out keeps accepting extra keys.
fn refuse_unknown_keys(name: &str, schema: &Value, arguments: &Value) -> Result<(), McpError> {
    if schema.get("additionalProperties") != Some(&Value::Bool(false)) {
        return Ok(());
    }
    let (Some(object), Some(properties)) = (
        arguments.as_object(),
        schema.get("properties").and_then(Value::as_object),
    ) else {
        return Ok(());
    };
    for key in object.keys() {
        if properties.contains_key(key) {
            continue;
        }
        let known = properties
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(McpError::InvalidParams(format!(
            "unknown key '{key}': {name} takes {known}"
        )));
    }
    Ok(())
}

/// The JSON Schema type names a schema allows; empty when it names none.
fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn matches_type(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        _ => true,
    }
}

/// "a boolean", "an integer", "a boolean or a string".
fn type_phrase(kinds: &[&str]) -> String {
    kinds
        .iter()
        .map(|kind| match *kind {
            "object" | "array" | "integer" => format!("an {kind}"),
            other => format!("a {other}"),
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

/// A number as a caller would write it: `599`, not `599.0`.
fn number_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

/// The range a schema allows, in words, for an out-of-range message.
fn range_phrase(schema: &Value) -> String {
    let bound = |key: &str| schema.get(key).and_then(Value::as_f64).map(number_text);
    let low = bound("minimum")
        .map(|n| format!("at least {n}"))
        .or_else(|| bound("exclusiveMinimum").map(|n| format!("greater than {n}")));
    let high = bound("maximum")
        .map(|n| format!("at most {n}"))
        .or_else(|| bound("exclusiveMaximum").map(|n| format!("less than {n}")));
    match (low, high) {
        (Some(low), Some(high)) => format!("{low} and {high}"),
        (Some(bound), None) | (None, Some(bound)) => bound,
        (None, None) => "in range".to_string(),
    }
}

/// Check a value against the subset of JSON Schema the tool definitions use:
/// `type` (one name or a list), `minimum`, `maximum`, `exclusiveMinimum`,
/// `exclusiveMaximum`, `enum`, `required`, `properties`,
/// `additionalProperties` and `items`. Every refusal names the key and what
/// the caller sent. An object schema given for `additionalProperties` is
/// applied to the keys it lists; a tool-level `additionalProperties: false`
/// is enforced by [`refuse_unknown_keys`], which can name the tool.
fn validate_value(schema: &Value, value: &Value, path: &str) -> Result<(), McpError> {
    let shown = if path.is_empty() { "arguments" } else { path };
    let kinds = schema_types(schema);
    if !kinds.is_empty() && !kinds.iter().any(|kind| matches_type(kind, value)) {
        return Err(McpError::InvalidParams(format!(
            "'{shown}' must be {}, got {}",
            type_phrase(&kinds),
            args::describe_value(path, value)
        )));
    }
    if let Some(number) = value.as_f64() {
        let limit = |key: &str| schema.get(key).and_then(Value::as_f64);
        let outside = limit("minimum").is_some_and(|min| number < min)
            || limit("maximum").is_some_and(|max| number > max)
            || limit("exclusiveMinimum").is_some_and(|min| number <= min)
            || limit("exclusiveMaximum").is_some_and(|max| number >= max);
        if outside {
            return Err(McpError::InvalidParams(format!(
                "'{shown}' must be {}, got {value}",
                range_phrase(schema)
            )));
        }
    }
    if let Some(choices) = schema.get("enum").and_then(Value::as_array) {
        let policy_alias = path == "resource_policy"
            && value
                .as_str()
                .is_some_and(|policy| policy.parse::<ResourcePolicy>().is_ok());
        if !choices.contains(value) && !policy_alias {
            let names = choices
                .iter()
                .map(|choice| {
                    choice
                        .as_str()
                        .map_or_else(|| choice.to_string(), str::to_string)
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(McpError::InvalidParams(format!(
                "'{shown}' must be one of {names}, got {}",
                args::describe_value(path, value)
            )));
        }
    }
    let child = |key: &str| {
        if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        }
    };
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(key) {
                    return Err(McpError::InvalidParams(format!(
                        "missing required '{}'",
                        child(key)
                    )));
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        // A closed object is closed at every depth. The top-level check runs
        // after this one and keeps its message; this is what refuses a key
        // inside `fields[0]`, which used to be accepted and ignored.
        if !path.is_empty()
            && schema.get("additionalProperties") == Some(&Value::Bool(false))
            && properties.is_some()
        {
            let known = properties.map(|properties| {
                properties
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            for key in object.keys() {
                if properties.is_some_and(|properties| properties.contains_key(key)) {
                    continue;
                }
                return Err(McpError::InvalidParams(format!(
                    "unknown key '{key}' in '{}': it takes {}",
                    shown,
                    known.unwrap_or_default()
                )));
            }
        }
        let additional = schema.get("additionalProperties").filter(|v| v.is_object());
        for (key, value) in object {
            if let Some(property) = properties.and_then(|properties| properties.get(key)) {
                let required = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(key)));
                if value.is_null() && !required {
                    continue;
                }
                validate_value(property, value, &child(key))?;
            } else if let Some(property) = additional {
                validate_value(property, value, &child(key))?;
            }
        }
    }
    if let (Some(items), Some(values)) = (schema.get("items"), value.as_array()) {
        for (index, value) in values.iter().enumerate() {
            validate_value(items, value, &format!("{shown}[{index}]"))?;
        }
    }
    Ok(())
}

/// An optional boolean, refused when the value is any other JSON type.
///
/// Absent and `null` both mean "the caller did not ask". A wrong type is an
/// error that names the key and the value, so a caller that wrote
/// `"geometry": "true"` is told rather than silently given the default.
fn arg_opt_bool(args: &Args, key: &str) -> Result<Option<bool>, McpError> {
    match args.get(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(other) => Err(args.wrong_type(key, "a boolean", other)),
    }
}

/// A boolean that defaults to `false` when the caller omits it.
///
/// Only "absent" gets the default. A value of the wrong type is refused.
fn arg_bool(args: &Args, key: &str) -> Result<bool, McpError> {
    arg_bool_or(args, key, false)
}

/// A boolean with a default other than `false`, refused when it has the
/// wrong type.
fn arg_bool_or(args: &Args, key: &str, default: bool) -> Result<bool, McpError> {
    Ok(arg_opt_bool(args, key)?.unwrap_or(default))
}

/// A required string, refused when the value is any other JSON type.
fn arg_string(args: &Args, key: &str) -> Result<String, McpError> {
    match args.get(key)? {
        None | Some(Value::Null) => Err(McpError::InvalidParams(format!(
            "missing required '{}'",
            args.name(key)
        ))),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(other) => Err(args.wrong_type(key, "a string", other)),
    }
}

/// An optional string, refused when the value is any other JSON type.
///
/// Absent and `null` both mean "not given". A number, array or object is an
/// error rather than a silent `None`: a caller that sent `{"name": 5}` asked
/// for something, and dropping it silently is how a wrong value goes unseen.
fn arg_opt_string(args: &Args, key: &str) -> Result<Option<String>, McpError> {
    match args.get(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(other) => Err(args.wrong_type(key, "a string", other)),
    }
}

/// An optional non-negative integer, refused when it has the wrong type.
fn arg_opt_u64(args: &Args, key: &str) -> Result<Option<u64>, McpError> {
    match args.get(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_u64()
            .map(Some)
            .ok_or_else(|| args.wrong_type(key, "a non-negative integer", raw)),
    }
}

/// An optional finite number, refused when it has the wrong type.
fn arg_opt_number(args: &Args, key: &str) -> Result<Option<f64>, McpError> {
    match args.get(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => match raw.as_f64() {
            Some(number) if number.is_finite() => Ok(Some(number)),
            _ => Err(args.wrong_type(key, "a finite number", raw)),
        },
    }
}

/// A required finite number.
fn arg_number(args: &Args, key: &str) -> Result<f64, McpError> {
    arg_opt_number(args, key)?
        .ok_or_else(|| McpError::InvalidParams(format!("missing required '{}'", args.name(key))))
}

/// Parse an optional string arg and check that it is a usable timezone.
///
/// An invalid timezone is refused here, with a message that names the
/// value. Chrome answers an unknown timezone with an error of its own, and
/// that error does not say what the caller got wrong.
fn arg_timezone(args: &Args, key: &str) -> Result<Option<String>, McpError> {
    let Some(value) = arg_opt_string(args, key)? else {
        return Ok(None);
    };
    if !is_timezone_id(&value) {
        return Err(McpError::InvalidParams(format!(
            "'{key}' must be an IANA timezone ID such as Asia/Tokyo, got '{value}'"
        )));
    }
    Ok(Some(value))
}

/// Parse an optional string arg and check that it is a usable locale.
///
/// A locale is a language tag such as en, en-US or de-CH. Chrome accepts a
/// malformed one silently, so the check belongs here.
fn arg_locale(args: &Args, key: &str) -> Result<Option<String>, McpError> {
    let Some(value) = arg_opt_string(args, key)? else {
        return Ok(None);
    };
    if !is_locale_tag(&value) {
        return Err(McpError::InvalidParams(format!(
            "'{key}' must be a locale tag such as en-US, got '{value}'"
        )));
    }
    Ok(Some(value))
}

/// The permission names the browser understands.
///
/// An unknown name is refused here: Chrome ignores a permission it does not
/// know, so the caller would believe a grant it never got.
const KNOWN_PERMISSIONS: &[&str] = &[
    "accessibilityEvents",
    "audioCapture",
    "backgroundSync",
    "backgroundFetch",
    "camera",
    "clipboardReadWrite",
    "clipboardSanitizedWrite",
    "displayCapture",
    "durableStorage",
    "geolocation",
    "idleDetection",
    "localFonts",
    "midi",
    "midiSysex",
    "nfc",
    "notifications",
    "paymentHandler",
    "periodicBackgroundSync",
    "pointerLock",
    "protectedMediaIdentifier",
    "sensors",
    "storageAccess",
    "top-level-storage-access",
    "videoCapture",
    "window-management",
];

/// Whether a permission name is one the browser knows.
fn is_known_permission(name: &str) -> bool {
    KNOWN_PERMISSIONS.contains(&name)
}

/// Parse required integer arg (`action_id`), rejecting overflow.
fn arg_u32(args: &Args, key: &str) -> Result<u32, McpError> {
    arg_opt_u32(args, key)?
        .ok_or_else(|| McpError::InvalidParams(format!("missing required '{}'", args.name(key))))
}

/// Parse the snapshot options from the call arguments.
///
/// Both are off by default, so a call that asks for neither gets the tree
/// exactly as it was, byte for byte. A `tree_format` the renderer does not
/// know is refused here, never silently replaced by the default grammar.
fn arg_snapshot_options(arguments: &Args) -> Result<SnapshotOptions, McpError> {
    let target = arg_opt_u32(arguments, "target")?;
    let section = arg_section(arguments)?;
    if target.is_some() && section.is_some() {
        return Err(McpError::InvalidParams(
            "'target' and 'section' are mutually exclusive".to_string(),
        ));
    }
    // `outline` asks for a structural skeleton and `page` reads a page of the
    // tree; a call that asks for both is answered by neither, so it is
    // refused rather than silently resolved in favour of one.
    if arg_bool(arguments, "outline")?
        && arg_opt_u64(arguments, "page")?.is_some_and(|page| page > 0)
    {
        return Err(McpError::InvalidParams(
            "'outline' and 'page' are mutually exclusive: an outline has no pages".to_string(),
        ));
    }
    let auto_outline_tokens = arg_opt_u64(arguments, "auto_outline_tokens")?
        .map(|value| {
            usize::try_from(value).map_err(|_| {
                McpError::InvalidParams("'auto_outline_tokens' is out of range".to_string())
            })
        })
        .transpose()?;
    // A cursor of zero names no line, and `page=0` would silently mean the
    // first page; nothing is read, so it is the same as omitting the argument.
    let page = arg_opt_u64(arguments, "page")?
        .map(|value| {
            usize::try_from(value)
                .map_err(|_| McpError::InvalidParams("'page' is out of range".to_string()))
        })
        .transpose()?
        .filter(|page| *page > 0);
    Ok(SnapshotOptions {
        geometry: arg_bool(arguments, "geometry")?,
        max_depth: arg_opt_u32(arguments, "max_depth")?,
        format: resolve_format(arg_tree_format(arguments)?, default_tree_format()),
        target,
        outline: arg_bool(arguments, "outline")?,
        auto_outline_tokens,
        section,
        page,
    })
}

/// The grammar one call uses: what it asked for, else the server default.
fn resolve_format(explicit: Option<TreeFormat>, server_default: TreeFormat) -> TreeFormat {
    explicit.unwrap_or(server_default)
}

/// Refuse a `target` scope the current tree does not have, before the tool
/// runs anything.
///
/// Action ids are positional and most of these tools change the page, so a
/// scope checked after the side effect would either lose the scope or report a
/// failure for work that did happen: an agent reads that error as "the action
/// did not happen" and does it again, and a form submits twice. `None` means
/// the scope names an element of the current tree.
fn refuse_unknown_scope(
    session: &EngineSession,
    options: SnapshotOptions,
    allow_dead_tree_section: bool,
) -> Option<ToolResult> {
    if let Some(scope) = options.target {
        if session.action_map().contains_key(&scope) {
            return None;
        }
        return Some(ToolResult::error(format!(
            "target [{scope}] is not an action id in the current tree. Nothing was done. \
             Re-read the tree with browser_snapshot and use an id from it."
        )));
    }
    if let Some(section) = options.section {
        // A handle names a region of the tree the caller is looking at. A
        // fresh session has no tree yet, so there is nothing to check it
        // against: `browser_open` renders the page it loaded and reports an
        // unknown handle there, which is what the CLI does with the same
        // flag. Every other tool runs against a tree, and there a handle that
        // is not in it is refused before anything moves.
        if session.action_map().is_empty()
            && session.last_nodes().is_empty()
            && !allow_dead_tree_section
        {
            return Some(ToolResult::error(
                "there is no page tree in this session. Nothing was done. \
                 Open a page with browser_open first, then use a section handle from that tree."
                    .to_string(),
            ));
        }
        if session.last_nodes().is_empty() || session.section_exists(section) {
            return None;
        }
        return Some(ToolResult::error(format!(
            "section s{section} is not in the current tree. Nothing was done. \
             Re-read the outline with browser_snapshot and use a handle from it."
        )));
    }
    None
}

/// Parse an optional non-negative integer that fits in a `u32`.
///
/// A value the renderer cannot represent is an error, never a silent drop: an
/// out-of-range `target` that quietly became "no target" would answer a scoped
/// request with the whole page, and an out-of-range `max_depth` would remove a
/// limit the caller asked for.
fn arg_opt_u32(args: &Args, key: &str) -> Result<Option<u32>, McpError> {
    let Some(n) = arg_opt_u64(args, key)? else {
        return Ok(None);
    };
    u32::try_from(n).map(Some).map_err(|_| {
        McpError::InvalidParams(format!(
            "'{}' is out of range (u32 max), got {n}",
            args.name(key)
        ))
    })
}

fn arg_section(arguments: &Args) -> Result<Option<u32>, McpError> {
    let Some(value) = arg_opt_string(arguments, "section")? else {
        return Ok(None);
    };
    flashbrowse_core::parse_section_handle(&value)
        .map(Some)
        .ok_or_else(|| {
            McpError::InvalidParams(format!("invalid section '{value}' (expected s1, s2, ...)"))
        })
}

/// Parse `tree_format`, failing loudly on a spelling the renderer does not
/// know. A typo would otherwise silently return the default grammar.
fn arg_tree_format(arguments: &Args) -> Result<Option<TreeFormat>, McpError> {
    let Some(text) = arg_opt_string(arguments, "tree_format")? else {
        return Ok(None);
    };
    TreeFormat::parse(&text).map(Some).ok_or_else(|| {
        McpError::InvalidParams(format!(
            "unknown tree_format '{text}' (expected text|compact)"
        ))
    })
}

/// The structured snapshot report, one JSON object.
fn snapshot_report(meta: SnapshotMeta) -> String {
    let report = serde_json::json!({
        "truncated": meta.truncated,
        "omitted_nodes": meta.omitted_nodes,
        "omitted_text_nodes": meta.omitted_text_nodes,
        "geometry_nodes": meta.geometry_nodes,
        "geometry_missing": meta.geometry_missing,
        "omitted_outside_scope": meta.omitted_outside_scope,
        "target_missing": meta.target_missing,
        "total_nodes": meta.total_nodes,
        "total_chars": meta.total_chars,
        "estimated_tokens": meta.estimated_tokens,
        "omitted_actionable_nodes": meta.omitted_actionable_nodes,
        "outline": meta.outline,
        "truncated_by": meta.truncated_by.map(|rung| rung.as_str()),
        "next_page": meta.next_page,
        "omitted_optional": meta.omitted_optional,
    });
    serde_json::to_string(&report).unwrap_or_default()
}

/// Wrap a tree with the structured snapshot report.
///
/// The report is only added when an option was requested, so a default call
/// returns the tree unchanged.
pub(super) fn tree_result(
    tree: String,
    meta: SnapshotMeta,
    options: SnapshotOptions,
) -> ToolResult {
    if options == default_snapshot_options() {
        return ToolResult::text(tree);
    }
    let mut text = tree;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&snapshot_report(meta));
    text.push('\n');
    ToolResult::text(text)
}

/// The target of an action: an action id, a CSS selector, or a role and a
/// name.
///
/// The three are mutually exclusive. A call that names none of them has no
/// target, which only the actions that do not need an element allow.
fn arg_target(arguments: &Args, action_id: Option<u32>) -> Result<Option<Target>, McpError> {
    let selector = arg_opt_string(arguments, "selector")?;
    let role = arg_opt_string(arguments, "role")?;
    let name = arg_opt_string(arguments, "name")?;
    let has_role_target = role.is_some() || name.is_some();
    let given = [action_id.is_some(), selector.is_some(), has_role_target]
        .into_iter()
        .filter(|present| *present)
        .count();
    if given > 1 {
        return Err(McpError::InvalidParams(
            "action_id, selector, and role with name are mutually exclusive".to_string(),
        ));
    }
    if let Some(selector) = selector {
        if selector.trim().is_empty() {
            return Err(McpError::InvalidParams(
                "selector must not be empty".to_string(),
            ));
        }
        return Ok(Some(Target::Selector(selector)));
    }
    if has_role_target {
        let Some(role) = role else {
            return Err(McpError::InvalidParams("role requires name".to_string()));
        };
        let Some(name) = name else {
            return Err(McpError::InvalidParams("name requires role".to_string()));
        };
        let exact = arg_bool_or(arguments, "exact", true)?;
        return Ok(Some(Target::RoleName { role, name, exact }));
    }
    Ok(action_id.map(Target::ActionId))
}

/// Resolve the resource policy for a `browser_open` call.
///
/// An unparseable `resource_policy` is an error, not a silent fallback: the
/// agent asked for a specific network policy and would otherwise get a
/// different one with no indication.
fn arg_resource_policy(
    arguments: &Args,
    default_config: &EngineSessionConfig,
) -> Result<ResourcePolicy, McpError> {
    if let Some(s) = arg_opt_string(arguments, "resource_policy")? {
        return s.parse::<ResourcePolicy>().map_err(McpError::InvalidParams);
    }
    if arg_bool(arguments, "text_only")? {
        return Ok(ResourcePolicy::TextOnly);
    }
    Ok(default_config.resource_policy)
}

async fn ensure_session<'a>(
    handle: &'a SessionHandle,
    default_config: &EngineSessionConfig,
    want_policy: ResourcePolicy,
) -> Result<tokio::sync::MutexGuard<'a, SessionManager>, McpError> {
    let mut guard = handle.lock().await;
    if guard
        .as_ref()
        .is_some_and(|session| !session.is_connected())
    {
        // Detach every stale browser client before a replacement session is
        // launched; dropping a session without an explicit shutdown left the
        // old CDP socket tied up on some hosts.
        guard.shutdown_all().await;
    }
    if let Some(session) = guard.as_mut() {
        session
            .set_resource_policy(want_policy)
            .await
            .map_err(McpError::from)?;
    } else if guard.active == "default" {
        let mut cfg = default_config.clone();
        cfg.resource_policy = want_policy;
        let fresh = EngineSession::launch(cfg).await.map_err(McpError::from)?;
        guard.sessions.insert("default".to_string(), fresh);
    } else {
        return Err(McpError::Internal(format!(
            "active browser context '{}' is not initialized",
            guard.active
        )));
    }
    Ok(guard)
}

fn require_session(guard: &mut SessionManager) -> Result<&mut EngineSession, McpError> {
    guard.session_mut_for(None)
}

/// Execute one `tools/call`. Returns a `ToolResult` (success or `isError`).
///
/// Every call is timed and appended to the metrics trail so operators can
/// see latency, token cost, and error rate per tool.
pub async fn call_tool(
    name: &str,
    arguments: &Value,
    handle: &SessionHandle,
    default_config: &SessionConfig,
) -> Result<ToolResult, McpError> {
    call_tool_engine(
        name,
        arguments,
        handle,
        &EngineSessionConfig::from(default_config.clone()),
    )
    .await
}

/// Execute one tool call with engine-specific launch and attachment settings.
pub async fn call_tool_engine(
    name: &str,
    arguments: &Value,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    flashbrowse_core::async_runtime::run(call_tool_inner(name, arguments, handle, default_config))
        .await
        .map_err(|error| McpError::Internal(error.to_string()))?
}

async fn call_tool_inner(
    name: &str,
    raw_arguments: &Value,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    validate_tool_arguments(name, raw_arguments)?;
    {
        let mut sessions = handle.lock().await;
        sessions
            .wait_for_capture_restoration()
            .await
            .map_err(McpError::Internal)?;
    }
    let started = std::time::Instant::now();
    let args = Args::of(name, raw_arguments);
    let arguments = &args;
    let result = match name {
        "browser_open" => navigation::call_open(arguments, handle, default_config).await,
        "browser_act" => actions::call_act(arguments, handle, default_config).await,
        "browser_mouse" => actions::call_mouse(arguments, handle, default_config).await,
        "browser_snapshot" => actions::call_snapshot(arguments, handle, default_config).await,
        "browser_extract_markdown" => actions::call_markdown(handle).await,
        "browser_evaluate" => actions::call_evaluate(arguments, handle).await,
        "browser_screenshot" => actions::call_screenshot(arguments, handle).await,
        "browser_tabs" => navigation::call_tabs(arguments, handle, default_config).await,
        "browser_storage_state" => {
            files::call_storage_state(arguments, handle, default_config).await
        }
        "browser_upload" => files::call_upload(arguments, handle, default_config).await,
        "browser_downloads" => files::call_downloads(arguments, handle).await,
        "browser_fill_form" => actions::call_fill_form(arguments, handle).await,
        "browser_navigate" => navigation::call_navigate(arguments, handle).await,
        "browser_wait_for" => navigation::call_wait_for(arguments, handle).await,
        "browser_locator" => targeting::call_locator(arguments, handle).await,
        "browser_find" => targeting::call_find(arguments, handle).await,
        "browser_verify" => verify::call_verify(arguments, handle).await,
        "browser_cookies" => cookies::call_cookies(arguments, handle).await,
        "browser_web_storage" => cookies::call_web_storage(arguments, handle).await,
        "browser_console" => navigation::call_console(arguments, handle).await,
        "browser_network" => navigation::call_network(arguments, handle).await,
        "browser_route" => navigation::call_route(arguments, handle).await,
        "browser_contexts" => navigation::call_contexts(arguments, handle, default_config).await,
        "browser_emulate" => navigation::call_emulate(arguments, handle).await,
        "browser_pdf" => files::call_pdf(arguments, handle, default_config).await,
        // Test-only: a call that never answers, so the outer `tools/call`
        // deadline can be exercised end to end without a browser.
        #[cfg(test)]
        "__hang__" => {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(ToolResult::text("unreachable".to_string()))
        }
        other => Err(McpError::InvalidParams(format!("unknown tool '{other}'"))),
    };
    // `open` is the only tool that owns a settle; read it back from the
    // session (the handler has released the lock by now).
    let settle = if name == "browser_open" {
        let guard = handle.lock().await;
        guard.as_ref().and_then(|s| s.last_settle().cloned())
    } else {
        None
    };
    record_tool_metric(name, raw_arguments, &result, started, settle);
    result
}

/// Payload size (chars) and actionable-element count of a tool result.
fn payload_of(name: &str, result: &Result<ToolResult, McpError>) -> (usize, usize) {
    let Ok(tr) = result else {
        return (0, 0);
    };
    // A marked screenshot carries a text block whose lines are `[12] button:
    // "..."`. Those look exactly like action-tree lines to `count_actions`, so
    // counting them would record a mark listing as a tree.
    let counts_actions = name != "browser_screenshot";
    let mut chars = 0usize;
    let mut actions = 0usize;
    for item in &tr.content {
        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
            chars = chars.saturating_add(text.len());
            if counts_actions {
                actions =
                    actions.saturating_add(flashbrowse_core::observability::count_actions(text));
            }
        }
    }
    (chars, actions)
}

/// Append one MCP tool call to the metrics trail.
fn record_tool_metric(
    name: &str,
    arguments: &Value,
    result: &Result<ToolResult, McpError>,
    started: std::time::Instant,
    settle: Option<flashbrowse_core::observability::SettleBreakdown>,
) {
    use flashbrowse_core::observability;

    let target = arguments
        .get("url")
        .and_then(|u| u.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            arguments
                .get("action")
                .and_then(|a| a.as_str())
                .map(|a| format!("mcp:{a}"))
                .unwrap_or_else(|| format!("mcp:{name}"))
        });
    let (chars, actions) = payload_of(name, result);
    let (ok, error) = match result {
        Ok(tr) => (tr.is_error != Some(true), None),
        Err(e) => (false, Some(e.to_string())),
    };
    let r = observability::record_op_with_settle(
        &format!("mcp:{name}"),
        &target,
        started,
        Some((chars, actions)),
        ok,
        error,
        settle,
    );
    tracing::debug!(
        tool = name,
        ms = r.ms,
        tokens = r.tokens,
        actions = r.actions,
        ok = r.ok,
        "mcp tool call"
    );
}

#[cfg(test)]
#[path = "tools/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tools/argument_tests.rs"]
mod argument_tests;
