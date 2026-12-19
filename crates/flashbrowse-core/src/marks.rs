//! Set-of-marks compositing.
//!
//! A marked screenshot draws one numbered tag per action ID onto the captured
//! PNG so a vision model can act by number instead of by coordinates. The
//! labels are composited **after** capture: nothing is ever injected into the
//! page, so a marked capture cannot perturb layout, the accessibility tree, a
//! later screenshot, or a navigation that happens mid-capture.
//!
//! The caller supplies boxes in **document CSS pixels** plus a
//! [`MarkTransform`] describing where the captured image starts in that space
//! and how many output pixels one CSS pixel occupies. That keeps the geometry
//! in one place: the same mapping covers viewport captures (origin at the
//! visual viewport offset), full-page captures (origin at the document
//! origin), and element clips (origin at the clip box).

use serde::Serialize;

use flashbrowse_cdp::protocol::fetch;

/// One mark: an action ID and the box it labels.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MarkBox {
    /// Action ID from the current action map. This is the number drawn on the
    /// image and the number `act` accepts.
    pub action_id: u32,
    /// Normalized role, for the text companion block.
    pub role: String,
    /// Accessible name, for the text companion block.
    pub name: String,
    /// Left edge in document CSS pixels.
    pub x: f64,
    /// Top edge in document CSS pixels.
    pub y: f64,
    /// Width in document CSS pixels.
    pub width: f64,
    /// Height in document CSS pixels.
    pub height: f64,
}

/// Where the captured image starts in document CSS pixels, and the pixel scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkTransform {
    /// Document CSS x of the image's left edge.
    pub origin_x: f64,
    /// Document CSS y of the image's top edge.
    pub origin_y: f64,
    /// Output pixels per CSS pixel (clip scale multiplied by device pixel ratio).
    pub scale: f64,
}

impl MarkTransform {
    /// Map a document-space box to a pixel rectangle `(x, y, width, height)`.
    ///
    /// Returns `None` when the box has no area or the scale is unusable, so a
    /// degenerate box can never produce a label at a bogus position.
    pub(crate) fn to_pixels(self, mark: &MarkBox) -> Option<(f64, f64, f64, f64)> {
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return None;
        }
        if !mark.width.is_finite() || !mark.height.is_finite() {
            return None;
        }
        if mark.width <= 0.0 || mark.height <= 0.0 {
            return None;
        }
        let x = (mark.x - self.origin_x) * self.scale;
        let y = (mark.y - self.origin_y) * self.scale;
        let width = mark.width * self.scale;
        let height = mark.height * self.scale;
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return None;
        }
        Some((x, y, width, height))
    }
}

/// A composited screenshot and the marks drawn on it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MarkedScreenshot {
    /// Base64 PNG with the labels drawn on it.
    pub png_base64: String,
    /// Marks that were drawn, in ascending action-ID order. A mark is listed
    /// only when its number was actually drawn on the image.
    pub marks: Vec<MarkBox>,
    /// Action IDs of the session that this capture does not mark, whatever
    /// the reason: past [`MAX_MARK_BOXES`], without a measurable box, or
    /// outside the captured region.
    ///
    /// Every actionable ID of the session is on exactly one side of this
    /// pair, so `marks.len() + omitted` is the size of the action map the
    /// capture was taken from.
    pub omitted: usize,
}

/// Count the action IDs of one capture that are not marked on it.
///
/// The session knows `known` actionable IDs and the compositor drew `drawn`
/// marks. The difference is the whole of what the picture leaves unmarked,
/// which is not the same as the IDs past [`MAX_MARK_BOXES`]: an ID whose box
/// could not be measured and an ID whose box lies outside the captured
/// region were drawn no tag either, and counting only the cap overflow
/// dropped them from the report. A page of 600 buttons captured with 417 of
/// them on screen then reported 100 omitted instead of 183, and nothing
/// anywhere said where the other 83 went.
pub fn omitted_ids(known: usize, drawn: usize) -> usize {
    known.saturating_sub(drawn)
}

/// Largest picture a capture may produce, in pixels.
///
/// Decoding allocates four bytes per pixel on top of the frame itself, so an
/// unbounded full-page capture at a high device pixel ratio could ask for
/// hundreds of megabytes. Above this the caller gets an error naming the size
/// and is told to capture a viewport or an element clip instead.
///
/// This is the single limit for a capture: the capture path refuses a
/// viewport that would exceed it, and the compositor refuses a picture that
/// does.
pub const MAX_CAPTURE_PIXELS: u64 = 64_000_000;

/// Most action IDs offered to the compositor.
///
/// Every box costs one geometry round trip, so an unbounded page would spend
/// the whole outer tool deadline walking the action map. IDs are visited in
/// ascending order, and every ID that ends up without a tag is counted by
/// [`omitted_ids`], so a partial capture says how much of the page it left
/// out instead of looking complete.
pub const MAX_MARK_BOXES: usize = 500;

/// Most marks written into the text companion.
const MAX_LISTED_MARKS: usize = 200;

/// Longest accessible name written into the text companion.
const MAX_LISTED_NAME_CHARS: usize = 120;

/// Outline and tag colors. Magenta is used because it is the one hue that is
/// almost never a page's own UI color, and white-on-black digits stay legible
/// over both light and dark pages.
const OUTLINE: [u8; 4] = [255, 0, 255, 255];
const TAG_BACKGROUND: [u8; 4] = [0, 0, 0, 255];
const TAG_DIGIT: [u8; 4] = [255, 255, 255, 255];

/// 5x7 digit glyphs, one byte per row, bit 4 (`0b1_0000`) is the leftmost pixel.
const DIGITS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ],
    [
        0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ],
];

const GLYPH_WIDTH: u32 = 5;
const GLYPH_HEIGHT: u32 = 7;
const GLYPH_ADVANCE: u32 = 6;

/// Decode a base64 PNG, draw every mark that intersects the image, and return
/// the re-encoded PNG together with the marks that were actually drawn.
///
/// Marks fully outside the image are dropped rather than clamped, because a
/// label at the edge of the picture for an element the model cannot see would
/// invite an action on something invisible. A mark whose number could not be
/// drawn is dropped from the listing too, so the text block never claims a
/// number that is not on the image.
pub fn composite(
    png_base64: &str,
    marks: &[MarkBox],
    transform: MarkTransform,
) -> Result<MarkedScreenshot, String> {
    let bytes = fetch::decode_base64(png_base64)?;
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header: {e}"))?;
    // Decide what to draw from the header alone, so a capture with nothing to
    // mark is returned byte for byte instead of being decoded and re-encoded.
    let (width, height) = {
        let header = reader.info();
        (header.width, header.height)
    };
    if width == 0 || height == 0 {
        return Err("captured PNG has no pixels".to_string());
    }
    check_pixel_budget(width, height)?;
    let mut visible: Vec<(MarkBox, f64, f64, f64, f64)> = Vec::new();
    for mark in marks {
        let Some((x, y, w, h)) = transform.to_pixels(mark) else {
            continue;
        };
        if !intersects_image(x, y, w, h, width, height) {
            continue;
        }
        visible.push((mark.clone(), x, y, w, h));
    }
    if visible.is_empty() {
        return Ok(MarkedScreenshot {
            png_base64: png_base64.to_string(),
            marks: Vec::new(),
            omitted: 0,
        });
    }
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|e| format!("PNG frame: {e}"))?;
    let frame = buffer
        .get(..info.buffer_size())
        .ok_or_else(|| "PNG frame shorter than its reported size".to_string())?;
    let mut rgba = to_rgba8(frame, info.color_type, info.bit_depth, width, height)?;
    let mut drawn: Vec<MarkBox> = Vec::new();
    for (mark, x, y, w, h) in visible {
        if draw_mark(
            &mut rgba,
            width,
            height,
            x,
            y,
            w,
            h,
            mark.action_id,
            transform.scale,
        ) {
            drawn.push(mark);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header write: {e}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| format!("PNG data write: {e}"))?;
    }
    Ok(MarkedScreenshot {
        png_base64: fetch::encode_base64(&out),
        marks: drawn,
        omitted: 0,
    })
}

/// The text companion for a marked screenshot: one line per drawn mark.
///
/// Bounded on purpose. An unbounded listing would append hundreds of kilobytes
/// to a capture that already carries a large base64 image, and a single very
/// long accessible name would do the same on its own.
pub fn describe(marks: &[MarkBox]) -> String {
    let mut out = String::new();
    for (index, mark) in marks.iter().enumerate() {
        if index >= MAX_LISTED_MARKS {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let name = listing_name(&mark.name);
        if name.is_empty() {
            out.push_str(&format!("[{}] {}", mark.action_id, mark.role));
        } else {
            out.push_str(&format!("[{}] {}: \"{}\"", mark.action_id, mark.role, name));
        }
    }
    if marks.len() > MAX_LISTED_MARKS {
        out.push_str(&format!(
            "\n... and {} more marked action IDs",
            marks.len().saturating_sub(MAX_LISTED_MARKS)
        ));
    }
    out
}

/// One accessible name as it appears in the listing: whitespace collapsed so a
/// name can never break the one-line-per-mark contract, quotes swapped so the
/// `role: "name"` shape stays parseable, and length capped.
fn listing_name(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(collapsed.len().min(MAX_LISTED_NAME_CHARS));
    let mut written = 0usize;
    for ch in collapsed.chars() {
        if written >= MAX_LISTED_NAME_CHARS {
            break;
        }
        out.push(if ch == '"' { '\'' } else { ch });
        written = written.saturating_add(1);
    }
    out
}

fn to_rgba8(
    frame: &[u8],
    color_type: png::ColorType,
    bit_depth: png::BitDepth,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    if bit_depth != png::BitDepth::Eight {
        return Err(format!("unsupported PNG bit depth {bit_depth:?}"));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "PNG dimensions overflow".to_string())?;
    let channels = match color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::Rgb => 3usize,
        png::ColorType::GrayscaleAlpha => 2usize,
        png::ColorType::Grayscale => 1usize,
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };
    let expected = pixels
        .checked_mul(channels)
        .ok_or_else(|| "PNG byte length overflow".to_string())?;
    if frame.len() < expected {
        return Err("PNG frame shorter than its dimensions require".to_string());
    }
    if channels == 4 {
        return Ok(frame
            .get(..expected)
            .map(<[u8]>::to_vec)
            .unwrap_or_default());
    }
    let mut out = Vec::with_capacity(pixels.saturating_mul(4));
    for index in 0..pixels {
        let base = index.saturating_mul(channels);
        let sample = |offset: usize| frame.get(base.saturating_add(offset)).copied().unwrap_or(0);
        let (r, g, b, a) = match channels {
            3 => (sample(0), sample(1), sample(2), 255),
            2 => (sample(0), sample(0), sample(0), sample(1)),
            _ => (sample(0), sample(0), sample(0), 255),
        };
        out.extend_from_slice(&[r, g, b, a]);
    }
    Ok(out)
}

fn intersects_image(x: f64, y: f64, w: f64, h: f64, width: u32, height: u32) -> bool {
    let image_width = f64::from(width);
    let image_height = f64::from(height);
    x < image_width && y < image_height && x + w > 0.0 && y + h > 0.0
}

/// Refuse a picture too large to composite.
///
/// Kept separate from [`composite`] so the budget can be checked, and tested,
/// without allocating the hundreds of megabytes the check exists to prevent.
fn check_pixel_budget(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(format!(
            "captured PNG is {width}x{height} ({pixels} pixels), above the {MAX_CAPTURE_PIXELS} pixel limit for marking; capture a viewport or an element clip instead"
        ));
    }
    Ok(())
}

/// Draw one mark and report whether its number reached the image.
///
/// The outline is drawn either way; the return value is about the number, and
/// it is what decides whether the mark is listed.
#[expect(
    clippy::too_many_arguments,
    reason = "one call site; the geometry and the label are separate concerns"
)]
fn draw_mark(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    action_id: u32,
    scale: f64,
) -> bool {
    let thickness = outline_thickness(scale);
    let left = clamp_to_u32(x.floor(), width);
    let top = clamp_to_u32(y.floor(), height);
    let right = clamp_to_u32((x + w).ceil(), width);
    let bottom = clamp_to_u32((y + h).ceil(), height);
    draw_outline(rgba, width, height, left, top, right, bottom, thickness);
    // The tag sits just above the element when there is room for it there,
    // so the number never covers the first characters of the text it marks.
    // With no room above it goes just below the element, which keeps it off
    // the text as well. Only an element that touches both edges falls back to
    // the inside placement.
    let (tag_width, tag_height) = tag_size(
        u32::try_from(action_id.to_string().len()).unwrap_or(0),
        glyph_scale(scale),
    );
    let above = top >= tag_height;
    let below = !above && bottom.saturating_add(tag_height) <= height;
    let tag_top = if above {
        top.saturating_sub(tag_height)
    } else if below {
        bottom
    } else {
        top
    };
    let tag_left = left.min(width.saturating_sub(tag_width));
    draw_tag_at(rgba, width, height, tag_left, tag_top, action_id, scale)
}

fn outline_thickness(scale: f64) -> u32 {
    if !scale.is_finite() || scale < 1.0 {
        return 1;
    }
    let rounded = scale.round();
    if rounded > 4.0 {
        4
    } else {
        rounded as u32
    }
}

fn clamp_to_u32(value: f64, limit: u32) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let limit_f = f64::from(limit);
    if value >= limit_f {
        return limit;
    }
    value as u32
}

#[expect(
    clippy::too_many_arguments,
    reason = "rectangle drawing needs both corners plus the buffer geometry"
)]
fn draw_outline(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    thickness: u32,
) {
    if right <= left || bottom <= top {
        return;
    }
    let inner_left = left.saturating_add(thickness).min(right);
    let inner_top = top.saturating_add(thickness).min(bottom);
    let inner_right = right.saturating_sub(thickness).max(inner_left);
    let inner_bottom = bottom.saturating_sub(thickness).max(inner_top);
    // Four edge strips, not a scan of the whole box: the border pixels are
    // the same set, and a large mark no longer costs one test per interior
    // pixel.
    for y in top..inner_top {
        for x in left..right {
            put_pixel(rgba, width, height, x, y, OUTLINE);
        }
    }
    for y in inner_bottom..bottom {
        for x in left..right {
            put_pixel(rgba, width, height, x, y, OUTLINE);
        }
    }
    for y in inner_top..inner_bottom {
        for x in left..inner_left {
            put_pixel(rgba, width, height, x, y, OUTLINE);
        }
        for x in inner_right..right {
            put_pixel(rgba, width, height, x, y, OUTLINE);
        }
    }
}

/// Draw the numbered tag and report whether it fit.
///
/// The glyphs shrink until the tag fits the picture, because an element clip
/// makes the image exactly as large as the element: a short link at device
/// pixel ratio 1 is only a dozen pixels tall, which is smaller than a
/// full-size tag. Shrinking keeps the number readable where dropping the mark
/// would lose it, and a picture too small even for the smallest tag reports
/// `false` so the caller does not list a number that is not there.
/// Draw the numbered tag at the given position and report whether it fit.
///
/// The glyphs shrink until the tag fits the picture, because an element clip
/// makes the image exactly as large as the element: a short link at device
/// pixel ratio 1 is only a dozen pixels tall, which is smaller than a
/// full-size tag. Shrinking keeps the number readable where dropping the mark
/// would lose it, and a picture too small even for the smallest tag reports
/// `false` so the caller does not list a number that is not there.
fn draw_tag_at(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    left: u32,
    top: u32,
    action_id: u32,
    scale: f64,
) -> bool {
    let label = action_id.to_string();
    let digits = u32::try_from(label.len()).unwrap_or(0);
    if digits == 0 {
        return false;
    }
    let mut pixel_scale = glyph_scale(scale);
    let (tag_width, tag_height) = loop {
        let size = tag_size(digits, pixel_scale);
        if size.0 < width && size.1 < height {
            break size;
        }
        if pixel_scale <= 1 {
            return false;
        }
        pixel_scale = pixel_scale.saturating_sub(1);
    };
    let padding = pixel_scale;
    // Keep the whole tag inside the picture so a partially drawn number can
    // never be misread as a different ID.
    let tag_left = left.min(width.saturating_sub(tag_width));
    let tag_top = top.min(height.saturating_sub(tag_height));
    for y in tag_top..tag_top.saturating_add(tag_height) {
        for x in tag_left..tag_left.saturating_add(tag_width) {
            put_pixel(rgba, width, height, x, y, TAG_BACKGROUND);
        }
    }
    let mut pen_x = tag_left.saturating_add(padding);
    let pen_y = tag_top.saturating_add(padding);
    for ch in label.chars() {
        let Some(glyph) = glyph_for(ch) else {
            pen_x = pen_x.saturating_add(GLYPH_ADVANCE.saturating_mul(pixel_scale));
            continue;
        };
        for (row_index, row) in glyph.iter().enumerate() {
            for column in 0..GLYPH_WIDTH {
                let bit = GLYPH_WIDTH.saturating_sub(1).saturating_sub(column);
                if row & (1u8 << bit) == 0 {
                    continue;
                }
                let origin_x = pen_x.saturating_add(column.saturating_mul(pixel_scale));
                let origin_y = pen_y.saturating_add((row_index as u32).saturating_mul(pixel_scale));
                for dy in 0..pixel_scale {
                    for dx in 0..pixel_scale {
                        put_pixel(
                            rgba,
                            width,
                            height,
                            origin_x.saturating_add(dx),
                            origin_y.saturating_add(dy),
                            TAG_DIGIT,
                        );
                    }
                }
            }
        }
        pen_x = pen_x.saturating_add(GLYPH_ADVANCE.saturating_mul(pixel_scale));
    }
    true
}

/// Tag size in pixels for a label of `digits` characters at `pixel_scale`.
fn tag_size(digits: u32, pixel_scale: u32) -> (u32, u32) {
    let padding = pixel_scale;
    let width = digits
        .saturating_mul(GLYPH_ADVANCE)
        .saturating_sub(1)
        .saturating_mul(pixel_scale)
        .saturating_add(padding.saturating_mul(2));
    let height = GLYPH_HEIGHT
        .saturating_mul(pixel_scale)
        .saturating_add(padding.saturating_mul(2));
    (width, height)
}

fn glyph_scale(scale: f64) -> u32 {
    if !scale.is_finite() || scale < 1.0 {
        return 2;
    }
    let rounded = scale.round();
    if rounded > 6.0 {
        6
    } else if rounded < 2.0 {
        2
    } else {
        rounded as u32
    }
}

fn glyph_for(ch: char) -> Option<&'static [u8; 7]> {
    let digit = ch.to_digit(10)?;
    DIGITS.get(digit as usize)
}

fn put_pixel(rgba: &mut [u8], width: u32, height: u32, x: u32, y: u32, color: [u8; 4]) {
    if x >= width || y >= height {
        return;
    }
    let row = (y as usize).checked_mul(width as usize);
    let index = row
        .and_then(|value| value.checked_add(x as usize))
        .and_then(|value| value.checked_mul(4));
    let Some(index) = index else {
        return;
    };
    let Some(end) = index.checked_add(4) else {
        return;
    };
    if let Some(pixel) = rgba.get_mut(index..end) {
        pixel.copy_from_slice(&color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_png(width: u32, height: u32) -> String {
        let rgba = vec![255u8; (width as usize) * (height as usize) * 4];
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header");
            writer.write_image_data(&rgba).expect("data");
        }
        fetch::encode_base64(&out)
    }

    fn decode(b64: &str) -> (u32, u32, Vec<u8>) {
        let bytes = fetch::decode_base64(b64).expect("base64");
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().expect("info");
        let mut buffer = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buffer).expect("frame");
        (
            info.width,
            info.height,
            buffer[..info.buffer_size()].to_vec(),
        )
    }

    fn mark(id: u32, x: f64, y: f64, w: f64, h: f64) -> MarkBox {
        MarkBox {
            action_id: id,
            role: "button".to_string(),
            name: format!("Button {id}"),
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn transform_maps_document_space_to_pixels() {
        let transform = MarkTransform {
            origin_x: 10.0,
            origin_y: 20.0,
            scale: 2.0,
        };
        let (x, y, w, h) = transform
            .to_pixels(&mark(1, 30.0, 60.0, 40.0, 10.0))
            .expect("pixels");
        assert_eq!((x, y, w, h), (40.0, 80.0, 80.0, 20.0));
    }

    #[test]
    fn degenerate_boxes_are_dropped() {
        let transform = MarkTransform {
            origin_x: 0.0,
            origin_y: 0.0,
            scale: 1.0,
        };
        assert!(transform.to_pixels(&mark(1, 0.0, 0.0, 0.0, 10.0)).is_none());
        assert!(transform
            .to_pixels(&mark(1, 0.0, 0.0, 10.0, -1.0))
            .is_none());
        let bad_scale = MarkTransform {
            origin_x: 0.0,
            origin_y: 0.0,
            scale: 0.0,
        };
        assert!(bad_scale
            .to_pixels(&mark(1, 0.0, 0.0, 10.0, 10.0))
            .is_none());
    }

    /// Every action ID of the session is either drawn or counted, whatever
    /// kept it off the picture.
    ///
    /// The counts are the shape of the 600-button page the marked-capture
    /// test uses, captured so that only the part of it on screen is drawn:
    /// 500 IDs are offered to the compositor, 417 of them have their box
    /// inside the picture, and the other 83 are below the fold. Counting the
    /// IDs past the cap reported 100 omitted, and the 83 the picture does
    /// not show were in neither list.
    #[test]
    fn every_action_id_is_drawn_or_counted() {
        let known = 600;
        let drawn = 417;
        let omitted = omitted_ids(known, drawn);
        assert_eq!(omitted, 183, "the unmarked IDs are all of the shortfall");
        assert_ne!(
            omitted,
            known - MAX_MARK_BOXES,
            "reporting only the cap overflow loses the IDs the picture does not show"
        );
        assert_eq!(drawn + omitted, known, "nothing may fall between the two");
    }

    #[test]
    fn an_empty_capture_omits_every_known_id() {
        assert_eq!(omitted_ids(600, 0), 600);
        assert_eq!(omitted_ids(0, 0), 0);
        // A pair that cannot happen must not wrap to a huge omission.
        assert_eq!(omitted_ids(3, 9), 0);
    }

    #[test]
    fn marks_outside_the_image_are_not_drawn() {
        let png = blank_png(100, 50);
        let out = composite(
            &png,
            &[mark(1, 500.0, 500.0, 10.0, 10.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        assert_eq!(
            out.png_base64, png,
            "an off-image mark must leave the capture untouched"
        );
        assert!(out.marks.is_empty(), "no mark may be reported as drawn");
    }

    #[test]
    fn a_mark_paints_its_outline_and_tag() {
        let png = blank_png(200, 100);
        let out = composite(
            &png,
            &[mark(7, 20.0, 30.0, 60.0, 20.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        let (width, height, rgba) = decode(&out.png_base64);
        assert_eq!((width, height), (200, 100));
        let at = |x: u32, y: u32| {
            let base = ((y * width) + x) as usize * 4;
            [rgba[base], rgba[base + 1], rgba[base + 2], rgba[base + 3]]
        };
        // The tag is drawn just above the box, so it never covers the text
        // it marks. The outline is asserted on the corners it does not
        // cover.
        assert_eq!(at(79, 30), OUTLINE, "top-right corner of the outline");
        assert_eq!(at(20, 49), OUTLINE, "bottom-left corner of the outline");
        assert_eq!(at(79, 49), OUTLINE, "bottom-right corner of the outline");
        assert_eq!(
            at(60, 40),
            [255, 255, 255, 255],
            "interior stays page white"
        );
        assert_eq!(
            at(21, 30 - 1),
            TAG_BACKGROUND,
            "the tag sits just above the element"
        );
        assert_eq!(out.marks.len(), 1);
        assert_eq!(out.marks[0].action_id, 7);
    }

    #[test]
    fn scale_multiplies_the_painted_region() {
        let png = blank_png(400, 200);
        let out = composite(
            &png,
            &[mark(3, 10.0, 10.0, 20.0, 10.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 2.0,
            },
        )
        .expect("composite");
        let (width, _, rgba) = decode(&out.png_base64);
        let at = |x: u32, y: u32| {
            let base = ((y * width) + x) as usize * 4;
            [rgba[base], rgba[base + 1], rgba[base + 2], rgba[base + 3]]
        };
        assert_eq!(at(59, 20), OUTLINE, "top-right corner at 30css * 2");
        assert_eq!(at(20, 39), OUTLINE, "bottom-left corner at 20css * 2");
        assert_eq!(at(59, 39), OUTLINE, "bottom-right corner at 30css * 2");
        assert_eq!(
            at(0, 0),
            [255, 255, 255, 255],
            "outside the box is untouched"
        );
    }

    #[test]
    fn origin_offset_moves_the_marks() {
        let png = blank_png(200, 100);
        let out = composite(
            &png,
            &[mark(1, 120.0, 60.0, 20.0, 10.0)],
            MarkTransform {
                origin_x: 100.0,
                origin_y: 50.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        let (width, _, rgba) = decode(&out.png_base64);
        let at = |x: u32, y: u32| {
            let base = ((y * width) + x) as usize * 4;
            [rgba[base], rgba[base + 1], rgba[base + 2], rgba[base + 3]]
        };
        // The tag is taller than this 10px box and there is no room above it,
        // so it is drawn just below the box and the box itself stays clear.
        assert_eq!(
            at(39, 10),
            OUTLINE,
            "top-right corner after the origin shift"
        );
        assert_eq!(at(39, 19), OUTLINE, "right edge after the origin shift");
        assert_eq!(
            at(21, 11),
            [255, 255, 255, 255],
            "the box interior stays clear"
        );
        assert_eq!(
            at(21, 21),
            TAG_BACKGROUND,
            "the tag sits just below the box"
        );
        assert_eq!(at(0, 0), [255, 255, 255, 255]);
    }

    /// An element at the top of the picture has no room above it. The tag
    /// then goes below the element, so the number never covers the text it
    /// marks. Measured on a real capture before this change: 26 pixels of a
    /// button label were covered by the tag.
    #[test]
    fn a_tag_without_room_above_goes_below_the_element() {
        let png = blank_png(200, 100);
        let out = composite(
            &png,
            &[mark(7, 20.0, 4.0, 60.0, 20.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        let (width, _, rgba) = decode(&out.png_base64);
        let at = |x: u32, y: u32| {
            let base = ((y * width) + x) as usize * 4;
            [rgba[base], rgba[base + 1], rgba[base + 2], rgba[base + 3]]
        };
        assert_eq!(
            at(21, 6),
            [255, 255, 255, 255],
            "the element interior stays page white"
        );
        assert_eq!(
            at(21, 25),
            TAG_BACKGROUND,
            "the tag sits just below the element"
        );
    }

    #[test]
    fn describe_lists_every_mark() {
        let text = describe(&[mark(1, 0.0, 0.0, 1.0, 1.0), mark(2, 0.0, 0.0, 1.0, 1.0)]);
        assert_eq!(text, "[1] button: \"Button 1\"\n[2] button: \"Button 2\"");
        let unnamed = MarkBox {
            name: "   ".to_string(),
            ..mark(9, 0.0, 0.0, 1.0, 1.0)
        };
        assert_eq!(describe(&[unnamed]), "[9] button");
    }

    #[test]
    fn a_short_element_clip_shrinks_the_tag_instead_of_dropping_the_mark() {
        // An element clip makes the image exactly as tall as the element, and a
        // short link is shorter than a full-size tag.
        let png = blank_png(40, 12);
        let out = composite(
            &png,
            &[mark(1, 0.0, 0.0, 40.0, 12.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        assert_eq!(
            out.marks.len(),
            1,
            "a mark that fits at a smaller size must still be listed"
        );
        let (width, _, rgba) = decode(&out.png_base64);
        let at = |x: u32, y: u32| {
            let base = ((y * width) + x) as usize * 4;
            [rgba[base], rgba[base + 1], rgba[base + 2], rgba[base + 3]]
        };
        assert_eq!(at(0, 0), TAG_BACKGROUND, "the shrunken tag was drawn");
    }

    #[test]
    fn a_mark_whose_number_cannot_be_drawn_is_not_listed() {
        // Too small for even the smallest tag: the number is not on the image,
        // so the listing must not claim it is.
        let png = blank_png(6, 6);
        let out = composite(
            &png,
            &[mark(1, 0.0, 0.0, 6.0, 6.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        )
        .expect("composite");
        assert!(
            out.marks.is_empty(),
            "a mark with no drawn number must not be listed: {:?}",
            out.marks
        );
        assert!(
            describe(&out.marks).is_empty(),
            "the text companion must not mention an undrawn number"
        );
    }

    #[test]
    fn an_oversized_capture_is_refused_without_allocating() {
        assert!(
            check_pixel_budget(7999, 8000).is_ok(),
            "63,992,000 pixels is under the budget"
        );
        let error = check_pixel_budget(8000, 8001)
            .expect_err("64,008,000 pixels is over the 64,000,000 budget");
        assert!(
            error.contains("64008000 pixels") && error.contains("element clip"),
            "the error must name the size and the way out: {error}"
        );
        assert!(
            check_pixel_budget(u32::MAX, u32::MAX).is_err(),
            "an absurd size must be refused, not overflow into a small number"
        );
    }

    #[test]
    fn describe_is_bounded_and_keeps_one_line_per_mark() {
        let marks: Vec<MarkBox> = (0..250).map(|i| mark(i, 0.0, 0.0, 1.0, 1.0)).collect();
        let text = describe(&marks);
        assert_eq!(
            text.lines().count(),
            MAX_LISTED_MARKS + 1,
            "the listing is capped and says how many were left out"
        );
        assert!(
            text.ends_with("... and 50 more marked action IDs"),
            "the truncation is reported: {text}"
        );
        let awkward = MarkBox {
            name: "line one\nline two \"quoted\"".to_string(),
            ..mark(4, 0.0, 0.0, 1.0, 1.0)
        };
        let one = describe(&[awkward]);
        assert_eq!(
            one.lines().count(),
            1,
            "a name with a newline must not break the one-line-per-mark shape"
        );
        assert_eq!(one, "[4] button: \"line one line two 'quoted'\"");
    }

    #[test]
    fn an_unsupported_png_is_an_error_not_a_silent_pass_through() {
        let result = composite(
            "not-base64-png",
            &[mark(1, 0.0, 0.0, 10.0, 10.0)],
            MarkTransform {
                origin_x: 0.0,
                origin_y: 0.0,
                scale: 1.0,
            },
        );
        assert!(result.is_err());
    }
}
