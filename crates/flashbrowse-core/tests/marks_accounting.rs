//! Marked-capture accounting, without a browser.
//!
//! A marked capture has to account for every actionable element of the page:
//! each one is either drawn on the picture or counted in `omitted`. This file
//! pins the two halves of that promise where a Chrome build cannot hide them:
//!
//! * the id collection, driven by the accessibility trees Chromium's own
//!   `Accessibility.getFullAXTree` produces for a page of buttons, and
//! * the omission accounting, which has to cover every id the picture does
//!   not carry, not only the ids past `MAX_MARK_BOXES`.

use flashbrowse_cdp::protocol::accessibility::{AXNode, AXValue};
use flashbrowse_core::marks::{omitted_ids, MarkBox, MarkTransform, MAX_MARK_BOXES};
use flashbrowse_core::tree::compress;

const BUTTONS: u32 = 600;

fn axval(s: &str) -> AXValue {
    AXValue {
        type_: Some("ComputedString".to_string()),
        value: Some(serde_json::Value::String(s.to_string())),
    }
}

fn roleval(s: &str) -> AXValue {
    AXValue {
        type_: Some("RoleValue".to_string()),
        value: Some(serde_json::Value::String(s.to_string())),
    }
}

fn node(id: &str, role: &str, name: &str, backend: Option<i64>, kids: &[&str]) -> AXNode {
    AXNode {
        node_id: id.to_string(),
        ignored: false,
        role: Some(roleval(role)),
        name: Some(axval(name)),
        value: None,
        backend_node_id: backend,
        child_ids: kids.iter().map(|id| (*id).to_string()).collect(),
        ignored_reasons: None,
        properties: None,
    }
}

fn ignored(id: &str, role: &str, kids: &[&str]) -> AXNode {
    let mut n = node(id, role, "", None, kids);
    n.ignored = true;
    n
}

/// The root, with `kids` as its children.
fn root_with(kids: &[String]) -> AXNode {
    let refs: Vec<&str> = kids.iter().map(String::as_str).collect();
    node("root", "RootWebArea", "crowded", Some(1), &refs)
}

/// A tree shaped the way Chromium describes `<button>Button N</button>`.
///
/// The four shapes below are the ones the two Chrome builds differ in: a bare
/// button node, a button with an ignored `StaticText` child, the same with an
/// `InlineTextBox` under the text, and a button that carries no name of its
/// own so the name comes from the child. Every one of them has to produce one
/// actionable id per button, because the marks layer counts what the tree
/// gives it.
fn crowded_page(shape: &str) -> Vec<AXNode> {
    let mut nodes = Vec::new();
    let mut kids = Vec::new();
    for index in 0..BUTTONS {
        let button = format!("b{index}");
        let text = format!("t{index}");
        let inline = format!("x{index}");
        kids.push(button.clone());
        match shape {
            "bare" => nodes.push(node(
                &button,
                "button",
                &format!("Button {index}"),
                Some(100 + i64::from(index)),
                &[],
            )),
            "static_text" => {
                nodes.push(node(
                    &button,
                    "button",
                    &format!("Button {index}"),
                    Some(100 + i64::from(index)),
                    &[text.as_str()],
                ));
                nodes.push(ignored(&text, "StaticText", &[]));
            }
            "inline_box" => {
                nodes.push(node(
                    &button,
                    "button",
                    &format!("Button {index}"),
                    Some(100 + i64::from(index)),
                    &[text.as_str()],
                ));
                nodes.push(ignored(&text, "StaticText", &[inline.as_str()]));
                nodes.push(ignored(&inline, "InlineTextBox", &[]));
            }
            "named_by_child" => {
                nodes.push(node(
                    &button,
                    "button",
                    "",
                    Some(100 + i64::from(index)),
                    &[text.as_str()],
                ));
                nodes.push(node(
                    &text,
                    "StaticText",
                    &format!("Button {index}"),
                    None,
                    &[],
                ));
            }
            other => panic!("unknown shape {other}"),
        }
    }
    let mut all = vec![root_with(&kids)];
    all.extend(nodes);
    all
}

/// The id collection keeps one actionable id per button, whatever nodes the
/// build puts around them.
#[test]
fn every_button_of_a_crowded_page_becomes_an_action_id() {
    for shape in ["bare", "static_text", "inline_box", "named_by_child"] {
        let (_, map) = compress(&crowded_page(shape));
        assert_eq!(
            map.len(),
            BUTTONS as usize,
            "{shape}: a page of {BUTTONS} buttons must register {BUTTONS} action ids"
        );
    }
}

/// The accounting covers the ids the picture does not carry.
///
/// `drawn` is how many marks the compositor actually put on the picture: ids
/// past `MAX_MARK_BOXES` are never offered to it, an id whose box cannot be
/// measured is offered and dropped, and a box outside the captured region is
/// dropped too. All three are omissions of the capture.
#[test]
fn a_partial_capture_accounts_for_every_action_id() {
    let (_, map) = compress(&crowded_page("static_text"));
    let known = map.len();
    assert_eq!(known, BUTTONS as usize);

    for drawn in [MAX_MARK_BOXES, 417, 1, 0] {
        let omitted = omitted_ids(known, drawn);
        assert_eq!(
            drawn + omitted,
            known,
            "{drawn} drawn marks must leave the rest of {known} ids accounted for"
        );
    }
}

/// Regression: the report used to count only the ids past the cap.
///
/// On the 600-button page captured with 417 ids on screen, that reported 100
/// omitted while the picture carried 417 marks, so 83 buttons were in neither
/// list and the capture looked complete.
#[test]
fn the_omission_count_is_not_only_the_cap_overflow() {
    let known = BUTTONS as usize;
    let drawn = 417;
    let omitted = omitted_ids(known, drawn);
    assert_eq!(omitted, 183);
    assert_ne!(
        omitted,
        known - MAX_MARK_BOXES,
        "the cap overflow is 100, and the other 83 ids are omitted as well"
    );
}

/// An id the compositor draws no tag for is an omission, not a mark.
///
/// The compositor drops a box outside the picture and a degenerate box; both
/// have to reach `omitted`. This is the same arithmetic the session applies,
/// checked against the compositor itself so the two cannot drift apart.
#[test]
fn a_box_outside_the_picture_is_an_omission() {
    let png = blank_png(100, 50);
    let marks = [
        MarkBox {
            action_id: 1,
            role: "button".to_string(),
            name: "on screen".to_string(),
            x: 1.0,
            y: 1.0,
            width: 10.0,
            height: 10.0,
        },
        MarkBox {
            action_id: 2,
            role: "button".to_string(),
            name: "below the fold".to_string(),
            x: 1.0,
            y: 500.0,
            width: 10.0,
            height: 10.0,
        },
        MarkBox {
            action_id: 3,
            role: "button".to_string(),
            name: "collapsed".to_string(),
            x: 4.0,
            y: 4.0,
            width: 0.0,
            height: 10.0,
        },
    ];
    let marked = flashbrowse_core::marks::composite(
        &png,
        &marks,
        MarkTransform {
            origin_x: 0.0,
            origin_y: 0.0,
            scale: 1.0,
        },
    )
    .expect("composite");
    assert_eq!(
        marked.marks.len(),
        1,
        "only the box inside the picture is drawn"
    );
    let known = 3;
    assert_eq!(
        marked.marks.len() + omitted_ids(known, marked.marks.len()),
        known,
        "the two boxes the picture does not carry are omitted, not lost"
    );
}

/// A small RGBA PNG, encoded, for the compositor.
fn blank_png(width: u32, height: u32) -> String {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let pixels = vec![255u8; (width as usize) * (height as usize) * 4];
        writer.write_image_data(&pixels).expect("png data");
    }
    flashbrowse_cdp::protocol::fetch::encode_base64(&out)
}
