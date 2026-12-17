//! The compact grammar decodes back to the nodes the text grammar prints.
//!
//! `docs/format-v2.md` promises that the two grammars carry the same nodes in
//! the same order, and `docs/architecture.md` says a test decodes the compact
//! lines back to the same nodes. The decoders here are written for this test
//! rather than read from the renderer, so a renderer change that makes one
//! grammar drop or invent a node fails here instead of agreeing with itself.
//!
//! The node set that matters most is the one that used to differ: a labelled
//! container (`section`, `nav`, `ul`) prints a bare line in the text grammar
//! and printed nothing in compact, which left its children indented under a
//! parent that was not in the output.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use flashbrowse_core::tree::snapshot::{SnapshotOptions, TreeFormat};
use flashbrowse_core::tree::{compress, parse_compact_header, SemanticNode};
use flashbrowse_core::{BrowserSession, SessionConfig};

/// One rendered node, as a reader of the output can recover it.
#[derive(Debug, PartialEq, Eq, Clone)]
struct Decoded {
    depth: usize,
    role: String,
    id: Option<u32>,
    name: String,
}

fn role_from_code(code: &str) -> String {
    let code = code.trim_start_matches('?');
    if let Some(level) = code.strip_prefix('h') {
        if level.chars().all(|c| c.is_ascii_digit()) && !level.is_empty() {
            return "heading".to_string();
        }
    }
    // The role table of `docs/format-v2.md`, written out here so the test
    // decodes the way a reader of the document would.
    let role = match code {
        "t" => "text",
        "a" => "link",
        "b" => "button",
        "tx" => "textbox",
        "sb" => "searchbox",
        "cb" => "combobox",
        "ck" => "checkbox",
        "rd" => "radio",
        "sw" => "switch",
        "i" => "image",
        "li" => "listitem",
        "ul" => "list",
        "r" => "row",
        "c" => "cell",
        "ch" => "columnheader",
        "rh" => "rowheader",
        "tb" => "table",
        "nv" => "navigation",
        "bn" => "banner",
        "mn" => "main",
        "ci" => "contentinfo",
        "cp" => "complementary",
        "fm" => "form",
        "rg" => "region",
        "dg" => "dialog",
        "p" => "paragraph",
        "tl" => "toolbar",
        "tab" => "tab",
        "mi" => "menuitem",
        "mc" => "menuitemcheckbox",
        "mr" => "menuitemradio",
        "op" => "option",
        "sl" => "slider",
        "sp" => "spinbutton",
        "pb" => "progressbar",
        "hr" => "separator",
        "g" => "group",
        "gg" => "generic",
        "cl" => "clickable",
        "dr" => "draggable",
        "tm" => "term",
        "df" => "definition",
        "vd" => "video",
        "fr" => "iframe",
        "fi" => "fileinput",
        "dt" => "disclosuretriangle",
        "sh" => "sectionheader",
        "u" => "url",
        other => other,
    };
    role.to_string()
}

/// Trim a trailing extras group (` (selected, disabled)`) off a line's name.
fn without_extras(text: &str) -> &str {
    match text.rfind(" (") {
        Some(at) if text.ends_with(')') => text.get(..at).unwrap_or(text),
        _ => text,
    }
}

/// Decode the text grammar: `Title:`/`URL:`/`---`, then
/// `[id] Role: "name"`, `Heading N: name`, `Role: name`.
fn decode_text(rendered: &str) -> Vec<Decoded> {
    let mut out = Vec::new();
    for line in rendered.lines() {
        if line.starts_with("Title: ") || line.starts_with("URL: ") || line == "---" {
            continue;
        }
        if line.starts_with("... ") {
            continue;
        }
        let depth = line.len().saturating_sub(line.trim_start().len()) / 2;
        let body = line.trim_start();
        let node = if let Some(rest) = body.strip_prefix('[') {
            let (id, rest) = rest.split_once(']').expect("an action id and a bracket");
            let (role, name) = rest.trim_start().split_once(": ").expect("role: name");
            Decoded {
                depth,
                role: role.trim().to_ascii_lowercase(),
                id: Some(id.parse().expect("a decimal action id")),
                name: without_extras(name.trim()).trim_matches('"').to_string(),
            }
        } else if let Some((role, name)) = body.split_once(": ") {
            let role_word = role.trim();
            let role_lower = role_word.to_ascii_lowercase();
            let role = if role_lower.starts_with("heading ") {
                "heading"
            } else {
                role_lower.as_str()
            };
            Decoded {
                depth,
                role: role.to_string(),
                id: None,
                name: without_extras(name.trim()).to_string(),
            }
        } else {
            Decoded {
                depth,
                role: body.trim().to_ascii_lowercase(),
                id: None,
                name: String::new(),
            }
        };
        out.push(node);
    }
    out
}

/// Decode the compact grammar: `# fb2 | url | title`, then
/// `<code> [#id] [name]`.
fn decode_compact(rendered: &str) -> Vec<Decoded> {
    let mut out = Vec::new();
    let mut lines = rendered.lines();
    let header = lines.next().expect("a header line");
    assert!(
        parse_compact_header(header).is_some(),
        "the compact header must decode: {header:?}"
    );
    for line in lines {
        if line.starts_with("... ") || line.trim().is_empty() {
            continue;
        }
        let depth = line.len().saturating_sub(line.trim_start().len());
        let body = line.trim_start();
        let (code, rest) = body.split_once(' ').unwrap_or((body, ""));
        let (id, rest) = match rest.strip_prefix('#') {
            Some(rest) => {
                let (digits, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                (Some(digits.parse().expect("a decimal action id")), rest)
            }
            None => (None, rest),
        };
        out.push(Decoded {
            depth,
            role: role_from_code(code),
            id,
            name: without_extras(rest.trim()).to_string(),
        });
    }
    out
}

fn sn(id: Option<u32>, role: &str, name: &str, depth: usize) -> SemanticNode {
    SemanticNode {
        action_id: id,
        inline_refs: Vec::new(),
        role: role.to_string(),
        name: name.to_string(),
        extras: Vec::new(),
        level: if role == "heading" { Some(1) } else { None },
        node_id: format!("n{depth}-{role}"),
        depth,
    }
}

fn render_both(nodes: &[SemanticNode], title: &str, url: &str) -> (String, String) {
    let text = flashbrowse_core::tree::render_nested_with_options(
        title,
        url,
        nodes,
        &SnapshotOptions::default(),
        None,
    )
    .text;
    let compact = flashbrowse_core::tree::render_nested_with_options(
        title,
        url,
        nodes,
        &SnapshotOptions {
            format: TreeFormat::Compact,
            ..Default::default()
        },
        None,
    )
    .text;
    (text, compact)
}

/// The case the review found: a labelled container and a labelled list print
/// a line in the text grammar and used to print nothing in compact, so the
/// two grammars disagreed about the node set.
#[test]
fn a_labelled_container_decodes_the_same_way_in_both_grammars() {
    let nodes = vec![
        sn(Some(1), "link", "Skip to content", 0),
        sn(None, "region", "Alpha section", 0),
        sn(None, "text", "inside A", 1),
        sn(None, "navigation", "Site nav", 0),
        sn(Some(2), "link", "d link", 1),
        sn(None, "list", "Fruit list", 0),
        sn(None, "listitem", "apple", 1),
        sn(None, "listitem", "pear", 1),
        sn(None, "dialog", "Sign in dialog", 0),
        sn(Some(3), "button", "Close", 1),
        sn(None, "heading", "Top", 0),
        sn(None, "text", "Body copy", 0),
        sn(None, "generic", "", 0),
    ];
    let (text, compact) = render_both(&nodes, "Containers", "https://x.test/c");
    let from_text = decode_text(&text);
    let from_compact = decode_compact(&compact);
    assert_eq!(
        from_text, from_compact,
        "the two grammars must decode to the same nodes\n\ntext:\n{text}\n\ncompact:\n{compact}"
    );
    assert!(
        from_compact
            .iter()
            .any(|node| node.role == "region" && node.name == "Alpha section"),
        "a labelled region must keep a line and its label:\n{compact}"
    );
    assert!(
        from_compact
            .iter()
            .any(|node| node.role == "list" && node.name == "Fruit list"),
        "a labelled list must keep a line and its label:\n{compact}"
    );
}

/// A live page, both grammars, decoded: the same nodes and the same depths.
#[tokio::test]
async fn both_grammars_decode_to_the_same_nodes_on_fixture_pages() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (port, _server) = spawn_static_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let mut failures = Vec::new();
    for file in ["index.html", "forms.html", "table.html", "a11y.html"] {
        let url = format!("http://127.0.0.1:{port}/{file}");
        session
            .open(&url)
            .await
            .unwrap_or_else(|e| panic!("open {file}: {e}"));
        let raw = session.raw_ax_nodes().await.expect("raw tree");
        let (nodes, _map) = compress(&raw);
        let (text, compact) = render_both(&nodes, "T", &url);
        let from_text = decode_text(&text);
        let from_compact = decode_compact(&compact);
        if from_text != from_compact {
            let first = from_text
                .iter()
                .zip(from_compact.iter())
                .position(|(a, b)| a != b);
            failures.push(format!(
                "{file}: node sets differ (text {} nodes, compact {} nodes, first difference at {first:?})",
                from_text.len(),
                from_compact.len()
            ));
        }
    }
    session.shutdown().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The header is one line with two fields, and a title with its own `|` still
/// gives both of them back.
#[test]
fn a_pipe_in_the_title_does_not_swallow_the_url() {
    let nodes = vec![sn(Some(1), "link", "Next", 0)];
    let (_text, compact) = render_both(&nodes, "Docs | Acme | Home", "https://acme.test/a|b");
    let header = compact.lines().next().expect("a header line");
    let (url, title) =
        parse_compact_header(header).unwrap_or_else(|| panic!("header must decode: {header:?}"));
    assert_eq!(url, "https://acme.test/a|b", "{header}");
    assert_eq!(title, "Docs | Acme | Home", "{header}");
    // A backslash is escaped too, so an escape never reads as a separator.
    // The rendered line for a URL that contains a backslash: both the
    // backslash and the pipe are escaped, and the decoder gives both back.
    let (url, title) = parse_compact_header(r"# fb2 | https://x.test/a\\b | Back\\slash \| here")
        .expect("escaped header");
    assert_eq!(url, "https://x.test/a\\b");
    assert_eq!(title, "Back\\slash | here");
}

fn spawn_static_server() -> (u16, Arc<std::thread::JoinHandle<()>>) {
    use std::net::Shutdown;
    use std::time::Duration;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = String::new();
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    if reader.read_line(&mut request).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let name = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/');
                let name = if name.is_empty() { "index.html" } else { name };
                let body = std::fs::read(dir.join(name)).unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.shutdown(Shutdown::Both);
            });
        }
    });
    (port, Arc::new(handle))
}

/// A helper the other assertions in this file rely on: the decoder sees the
/// same number of nodes the tree carries.
#[test]
fn the_decoder_counts_every_action_id_once() {
    let nodes = vec![
        sn(Some(1), "link", "One", 0),
        sn(None, "region", "R", 0),
        sn(Some(2), "button", "Two", 1),
    ];
    let (text, compact) = render_both(&nodes, "T", "u");
    let mut ids: HashMap<u32, usize> = HashMap::new();
    for node in decode_compact(&compact) {
        if let Some(id) = node.id {
            *ids.entry(id).or_default() += 1;
        }
    }
    assert_eq!(ids.get(&1), Some(&1), "{compact}");
    assert_eq!(ids.get(&2), Some(&1), "{compact}");
    assert_eq!(decode_text(&text).len(), 3, "{text}");
}
