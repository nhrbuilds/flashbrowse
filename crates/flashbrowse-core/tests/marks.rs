//! Set-of-marks screenshot tests.
//!
//! These assert the geometry that the compositing depends on:
//!   * `DOM.getBoxModel` quads are viewport relative while a
//!     `Page.captureScreenshot` clip is document relative, so a capture on a
//!     scrolled page has to add the visual viewport offset;
//!   * output pixels are CSS pixels times the device pixel ratio;
//!   * labels are composited after capture, so the tree and the page are
//!     untouched.

use std::path::PathBuf;

use flashbrowse_core::{
    BrowserSession, EmulationOptions, ScreenshotOptions, SessionConfig, ViewportOptions,
};

const OUTLINE: [u8; 4] = [255, 0, 255, 255];
const TAG_BACKGROUND: [u8; 4] = [0, 0, 0, 255];
const RED: [u8; 4] = [255, 0, 0, 255];

/// Document-space box of the deep button in `fixtures/marks.html`.
const DEEP_BUTTON: (f64, f64, f64, f64) = (100.0, 2000.0, 120.0, 40.0);
/// Document-space box of the top link in `fixtures/marks.html`.
const TOP_LINK: (f64, f64, f64, f64) = (20.0, 20.0, 100.0, 30.0);

/// The fixture pages are local files, so the session needs the explicit
/// local-file opt-in.
fn local_fixture_config() -> SessionConfig {
    SessionConfig {
        allow_file: true,
        ..Default::default()
    }
}

fn fixture_url() -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join("marks.html").display())
}

/// Decode a capture into RGBA8.
///
/// Chrome returns RGB for an opaque page and RGBA otherwise, so the decoder
/// normalizes both into one layout for the pixel assertions.
fn decode(png_base64: &str) -> (u32, u32, Vec<u8>) {
    let bytes = flashbrowse_cdp::protocol::fetch::decode_base64(png_base64).expect("base64");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    let frame = &buffer[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => frame.to_vec(),
        png::ColorType::Rgb => frame
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2], 255])
            .collect(),
        other => panic!("unexpected capture color type {other:?}"),
    };
    (info.width, info.height, rgba)
}

fn pixel(frame: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let base = ((y * width) + x) as usize * 4;
    [
        frame[base],
        frame[base + 1],
        frame[base + 2],
        frame[base + 3],
    ]
}

/// Whether the capture contains a red-dominant pixel.
///
/// The comparison runs in u16: the green and blue channels of a white label
/// are 255, and `255 + 10` overflows a u8.
fn has_red_dominant_pixel(frame: &[u8]) -> bool {
    frame.as_chunks::<4>().0.iter().any(|px| {
        let (r, g, b) = (u16::from(px[0]), u16::from(px[1]), u16::from(px[2]));
        r > g + 10 && r > b + 10
    })
}

fn count_color(frame: &[u8], color: [u8; 4]) -> usize {
    frame
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px == color)
        .count()
}

/// The red dominance check must not overflow on a white label.
#[test]
fn red_dominance_handles_a_white_pixel() {
    let white = [255u8, 255, 255, 255];
    let red = [255u8, 0, 0, 255];
    assert!(!has_red_dominant_pixel(&white));
    assert!(has_red_dominant_pixel(&red));
}

/// The action ID of the first numbered line whose role matches.
fn action_id_for(tree: &str, role: &str) -> u32 {
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((id, tail)) = rest.split_once(']') else {
            continue;
        };
        if tail.trim_start().starts_with(role) {
            return id.parse().expect("numeric action id");
        }
    }
    panic!("no [{role}] line in the tree:\n{tree}");
}

async fn open_fixture() -> BrowserSession {
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    session.open(&fixture_url()).await.expect("open");
    session
}

fn unmarked() -> ScreenshotOptions {
    ScreenshotOptions {
        prepare_lazy_content: false,
        ..ScreenshotOptions::default()
    }
}

fn marked() -> ScreenshotOptions {
    ScreenshotOptions {
        marks: true,
        prepare_lazy_content: false,
        ..ScreenshotOptions::default()
    }
}

async fn scroll_y(session: &BrowserSession) -> f64 {
    session
        .evaluate("window.scrollY")
        .await
        .expect("scrollY")
        .as_f64()
        .expect("numeric scrollY")
}

async fn viewport(session: &BrowserSession) -> (f64, f64) {
    let value = session
        .evaluate("({ w: window.innerWidth, h: window.innerHeight })")
        .await
        .expect("viewport");
    (
        value.get("w").and_then(|v| v.as_f64()).expect("width"),
        value.get("h").and_then(|v| v.as_f64()).expect("height"),
    )
}

/// The plain capture path must stay unmarked.
#[tokio::test]
async fn plain_screenshot_has_no_marks() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    let png = session.screenshot(unmarked()).await.expect("screenshot");
    let (_, _, frame) = decode(&png);
    assert_eq!(
        count_color(&frame, OUTLINE),
        0,
        "an unmarked capture must not contain mark outlines"
    );
    // The fixture renders its own black text, so the tag color alone cannot
    // prove absence; the marked capture below proves the outline is what a
    // mark adds.
    let marked = session.screenshot_marked(marked()).await.expect("marked");
    let (_, _, marked_frame) = decode(&marked.png_base64);
    assert!(
        count_color(&marked_frame, OUTLINE) > 0,
        "a marked capture must contain mark outlines"
    );
    assert!(
        count_color(&marked_frame, TAG_BACKGROUND) > count_color(&frame, TAG_BACKGROUND),
        "a marked capture must add tag pixels"
    );
    session.shutdown().await;
}

/// Compositing happens after capture, so nothing about the page may change.
#[tokio::test]
async fn marked_capture_leaves_the_tree_and_the_page_untouched() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    let before = session.last_tree().to_string();
    let scroll_before = scroll_y(&session).await;
    let first = session.screenshot_marked(marked()).await.expect("marked");
    assert!(
        !first.marks.is_empty(),
        "the fixture has actionable elements"
    );
    assert_eq!(
        session.last_tree(),
        before,
        "a marked capture must not change the action tree"
    );
    assert_eq!(
        scroll_y(&session).await,
        scroll_before,
        "a marked capture must not scroll the page"
    );
    // A second capture must be identical: no label may survive into it.
    let again = session
        .screenshot_marked(marked())
        .await
        .expect("marked again");
    assert_eq!(
        again.png_base64, first.png_base64,
        "marks must not leak into a later capture"
    );
    session.shutdown().await;
}

/// A viewport capture maps document boxes through the visual viewport offset.
#[tokio::test]
async fn marks_land_on_a_scrolled_element() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    session
        .evaluate("window.scrollTo(0, 1900)")
        .await
        .expect("scroll");
    let tree = session.last_tree().to_string();
    let deep_id = action_id_for(&tree, "Button");
    let link_id = action_id_for(&tree, "Link");

    let first = session.screenshot_marked(marked()).await.expect("marked");
    let (width, height, frame) = decode(&first.png_base64);
    let (viewport_w, viewport_h) = viewport(&session).await;
    assert_eq!(f64::from(width), viewport_w, "viewport capture width");
    assert_eq!(f64::from(height), viewport_h, "viewport capture height");

    let page_y = scroll_y(&session).await;
    let deep = first
        .marks
        .iter()
        .find(|m| m.action_id == deep_id)
        .expect("the deep button must be marked");
    assert_eq!(
        (deep.x, deep.y, deep.width, deep.height),
        DEEP_BUTTON,
        "marks are reported in document CSS pixels"
    );
    // Pixel position = document box minus the viewport offset.
    let px = (deep.x - 0.0) as u32;
    let py = (deep.y - page_y) as u32;
    let right = px + (deep.width as u32) - 1;
    let bottom = py + (deep.height as u32) - 1;
    assert_eq!(
        pixel(&frame, width, right, py),
        OUTLINE,
        "the outline must sit on the element's top-right corner"
    );
    assert_eq!(
        pixel(&frame, width, right, bottom),
        OUTLINE,
        "the outline must sit on the element's bottom-right corner"
    );
    // The tag sits just above the element, so the number never covers the
    // first characters of the text it marks.
    let tag_bottom = py.saturating_sub(1);
    assert_eq!(
        pixel(&frame, width, px + 1, tag_bottom),
        TAG_BACKGROUND,
        "the tag must sit just above the element"
    );

    // The link is above the viewport after scrolling, so it must be dropped.
    assert!(
        !first.marks.iter().any(|m| m.action_id == link_id),
        "an element outside the capture must not be marked"
    );
    session.shutdown().await;
}

/// A full-page capture starts at the document origin.
#[tokio::test]
async fn full_page_marks_are_document_anchored() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    session
        .evaluate("window.scrollTo(0, 1000)")
        .await
        .expect("scroll");
    let tree = session.last_tree().to_string();
    let deep_id = action_id_for(&tree, "Button");

    let full = session
        .screenshot_marked(ScreenshotOptions {
            full_page: true,
            ..marked()
        })
        .await
        .expect("marked full page");
    let (width, height, frame) = decode(&full.png_base64);
    let (viewport_w, _) = viewport(&session).await;
    assert!(
        f64::from(height) > viewport_w,
        "a full-page capture must be taller than the viewport"
    );
    let deep = full
        .marks
        .iter()
        .find(|m| m.action_id == deep_id)
        .expect("the deep button must be marked");
    let px = deep.x as u32;
    let py = deep.y as u32;
    assert_eq!(
        pixel(&frame, width, px + (deep.width as u32) - 1, py),
        OUTLINE,
        "the mark must sit at document coordinates, not viewport coordinates"
    );
    session.shutdown().await;
}

/// Output pixels are CSS pixels times the device pixel ratio.
#[tokio::test]
async fn marks_scale_with_the_device_pixel_ratio() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    session
        .emulate(EmulationOptions {
            viewport: Some(ViewportOptions {
                width: 800,
                height: 600,
                device_scale_factor: 2.0,
                mobile: false,
            }),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate");
    session
        .evaluate("window.scrollTo(0, 1900)")
        .await
        .expect("scroll");
    let tree = session.last_tree().to_string();
    let deep_id = action_id_for(&tree, "Button");

    let first = session.screenshot_marked(marked()).await.expect("marked");
    let (width, _, frame) = decode(&first.png_base64);
    let (viewport_w, _) = viewport(&session).await;
    assert_eq!(
        f64::from(width),
        viewport_w * 2.0,
        "a DPR 2 capture must be twice as wide as the CSS viewport"
    );
    let page_y = scroll_y(&session).await;
    let deep = first
        .marks
        .iter()
        .find(|m| m.action_id == deep_id)
        .expect("the deep button must be marked");
    let px = (deep.x * 2.0) as u32;
    let py = ((deep.y - page_y) * 2.0) as u32;
    let right = px + (deep.width * 2.0) as u32 - 1;
    assert_eq!(
        pixel(&frame, width, right, py),
        OUTLINE,
        "the outline must be scaled by the device pixel ratio"
    );
    session.shutdown().await;
}

/// Regression: an element clip on a scrolled page must capture the element.
///
/// `DOM.getBoxModel` reports viewport-relative quads while a
/// `Page.captureScreenshot` clip is document-relative. Without the viewport
/// offset the capture lands on whatever happens to be at the same document
/// coordinates, which on this fixture is the grey spacer.
#[tokio::test]
async fn clipped_capture_of_a_scrolled_element_shows_the_element() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    session
        .evaluate("window.scrollTo(0, 1000)")
        .await
        .expect("scroll");
    let tree = session.last_tree().to_string();
    let deep_id = action_id_for(&tree, "Button");

    let clipped = session
        .screenshot(ScreenshotOptions {
            action_id: Some(deep_id),
            ..unmarked()
        })
        .await
        .expect("clipped screenshot");
    let (width, height, frame) = decode(&clipped);
    assert_eq!(
        (f64::from(width), f64::from(height)),
        (DEEP_BUTTON.2, DEEP_BUTTON.3),
        "the clip must match the element box"
    );
    // The corner of the button is background, so it is the pure red of the
    // fixture.
    assert_eq!(
        pixel(&frame, width, 4, 4),
        RED,
        "the clip must show the red button background"
    );
    // The label sits in the middle of the button, so the exact centre pixel
    // is white text on some platforms and the background on others. What
    // matters is that the clip shows the button and not the grey spacer at
    // the same viewport offset, so look for a red-dominant pixel anywhere in
    // the clip.
    assert!(
        has_red_dominant_pixel(&frame),
        "the clip must show the red button, not the grey spacer at the same viewport offset"
    );
    session.shutdown().await;
}

/// A clip plus marks must draw only the marks that intersect the clip.
#[tokio::test]
async fn clipped_marks_are_relative_to_the_clip() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let session = open_fixture().await;
    let tree = session.last_tree().to_string();
    let link_id = action_id_for(&tree, "Link");

    let clipped = session
        .screenshot_marked(ScreenshotOptions {
            action_id: Some(link_id),
            ..marked()
        })
        .await
        .expect("marked clip");
    let (width, height, frame) = decode(&clipped.png_base64);
    assert_eq!(
        (f64::from(width), f64::from(height)),
        (TOP_LINK.2, TOP_LINK.3),
        "the clip must match the link box"
    );
    let drawn: Vec<u32> = clipped.marks.iter().map(|m| m.action_id).collect();
    assert_eq!(drawn, vec![link_id], "only the clipped element is marked");
    assert_eq!(
        pixel(&frame, width, width - 1, 0),
        OUTLINE,
        "the clipped element's outline must be inside the clip"
    );
    session.shutdown().await;
}

/// A page with more actionable elements than the compositor will collect must
/// say how many it left out, rather than looking complete.
#[tokio::test]
async fn a_page_with_too_many_actions_reports_what_it_omitted() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    // 600 buttons is above the 500-box cap, and the ids are assigned in
    // ascending order so the cap keeps the first 500.
    let mut html = String::from("<html><body>");
    for index in 0..600 {
        html.push_str(&format!("<button>Button {index}</button>"));
    }
    html.push_str("</body></html>");
    session
        .open(&format!("data:text/html,{}", html.replace('#', "%23")))
        .await
        .expect("open the crowded page");

    let marked = session
        .screenshot_marked(marked())
        .await
        .expect("marked capture");

    // The page itself, and what the session made of it. When the two disagree
    // the shortfall is in the tree, not in the marks, and the failure says so
    // instead of only naming a total.
    let buttons = session
        .evaluate("document.querySelectorAll('button').length")
        .await
        .expect("button count")
        .as_u64()
        .unwrap_or(0);
    let actionable = session.action_map().len();

    assert!(
        marked.marks.len() <= flashbrowse_core::marks::MAX_MARK_BOXES,
        "the compositor must not collect more than the cap: {}",
        marked.marks.len()
    );
    assert!(
        marked.omitted > 0,
        "a page above the cap must report the ids it left out"
    );
    assert_eq!(
        marked.omitted + marked.marks.len(),
        actionable,
        "the marks plus the omitted count must account for every action id: \
         the session holds {actionable} ids for a page of {buttons} buttons, and the capture drew {}",
        marked.marks.len()
    );
    assert_eq!(
        actionable, 600,
        "a page of {buttons} buttons must register one action id per button"
    );
    assert_eq!(
        marked.omitted + marked.marks.len(),
        600,
        "the reported marks plus the omitted count must account for every button"
    );
    session.shutdown().await;
}
