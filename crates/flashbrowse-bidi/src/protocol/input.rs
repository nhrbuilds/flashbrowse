//! WebDriver BiDi `input` domain (`performActions`, `releaseActions`, `setFiles`).

use serde_json::{json, Value};

use crate::error::BidiError;
use crate::transport::BidiClient;

pub(crate) async fn perform_actions(
    client: &BidiClient,
    context: &str,
    actions: Vec<Value>,
) -> Result<(), BidiError> {
    let _: Value = client
        .send(
            "input.performActions",
            json!({
                "context": context,
                "actions": actions,
            }),
        )
        .await?;
    Ok(())
}

pub(crate) async fn release_actions(client: &BidiClient, context: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("input.releaseActions", json!({ "context": context }))
        .await?;
    Ok(())
}

pub async fn set_files(
    client: &BidiClient,
    context: &str,
    shared_id: &str,
    files: &[String],
) -> Result<(), BidiError> {
    let _: Value = client
        .send(
            "input.setFiles",
            json!({
                "context": context,
                "element": { "sharedId": shared_id },
                "files": files,
            }),
        )
        .await?;
    Ok(())
}

/// Map key name (e.g. `"Enter"`, `"Tab"`, `"Control"`, `"Escape"`, `"F5"`)
/// to its WebDriver Unicode PUA or literal character value.
pub fn webdriver_key_value(key: &str) -> String {
    match key.trim().to_ascii_lowercase().as_str() {
        "cancel" => "\u{E001}".to_string(),
        "help" => "\u{E002}".to_string(),
        "backspace" => "\u{E003}".to_string(),
        "tab" => "\u{E004}".to_string(),
        "clear" => "\u{E005}".to_string(),
        "return" => "\u{E006}".to_string(),
        "enter" => "\u{E007}".to_string(),
        "shift" | "shiftleft" => "\u{E008}".to_string(),
        "control" | "ctrl" | "controlleft" => "\u{E009}".to_string(),
        "alt" | "altleft" | "option" => "\u{E00A}".to_string(),
        "pause" => "\u{E00B}".to_string(),
        "escape" | "esc" => "\u{E00C}".to_string(),
        "space" | " " => " ".to_string(),
        "pageup" => "\u{E00E}".to_string(),
        "pagedown" => "\u{E00F}".to_string(),
        "end" => "\u{E010}".to_string(),
        "home" => "\u{E011}".to_string(),
        "arrowleft" | "left" => "\u{E012}".to_string(),
        "arrowup" | "up" => "\u{E013}".to_string(),
        "arrowright" | "right" => "\u{E014}".to_string(),
        "arrowdown" | "down" => "\u{E015}".to_string(),
        "insert" => "\u{E016}".to_string(),
        "delete" | "del" => "\u{E017}".to_string(),
        "f1" => "\u{E031}".to_string(),
        "f2" => "\u{E032}".to_string(),
        "f3" => "\u{E033}".to_string(),
        "f4" => "\u{E034}".to_string(),
        "f5" => "\u{E035}".to_string(),
        "f6" => "\u{E036}".to_string(),
        "f7" => "\u{E037}".to_string(),
        "f8" => "\u{E038}".to_string(),
        "f9" => "\u{E039}".to_string(),
        "f10" => "\u{E03A}".to_string(),
        "f11" => "\u{E03B}".to_string(),
        "f12" => "\u{E03C}".to_string(),
        "meta" | "metaleft" | "command" | "cmd" | "super" => "\u{E03D}".to_string(),
        _ => {
            if let Some(ch) = key.chars().next() {
                if key.chars().count() == 1 {
                    return ch.to_string();
                }
            }
            key.to_string()
        }
    }
}

/// Build BiDi key action steps (`keyDown` / `keyUp`) for a key or chord (e.g. `"Control+A"`).
pub(crate) fn key_chord_actions(key_or_chord: &str) -> Vec<Value> {
    let parts: Vec<&str> = key_or_chord.split('+').map(str::trim).collect();
    let mapped: Vec<String> = parts
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| webdriver_key_value(p))
        .collect();
    if mapped.is_empty() {
        return Vec::new();
    }
    let mut seq = Vec::new();
    for val in &mapped {
        seq.push(json!({ "type": "keyDown", "value": val }));
    }
    for val in mapped.iter().rev() {
        seq.push(json!({ "type": "keyUp", "value": val }));
    }
    vec![json!({
        "type": "key",
        "id": "keyboard",
        "actions": seq,
    })]
}

pub async fn click_at(
    client: &BidiClient,
    context: &str,
    x: i64,
    y: i64,
    button: u32,
    clicks: u32,
) -> Result<(), BidiError> {
    let mut ptr_actions = vec![json!({
        "type": "pointerMove",
        "x": x,
        "y": y,
        "origin": "viewport",
    })];
    for _ in 0..clicks.max(1) {
        ptr_actions.push(json!({ "type": "pointerDown", "button": button }));
        ptr_actions.push(json!({ "type": "pointerUp", "button": button }));
    }
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": ptr_actions,
        })],
    )
    .await
}

/// Press a mouse button at a viewport point and keep it held.
///
/// The press is a `pointerMove` followed by a `pointerDown`, so the button
/// lands exactly where the pointer is.
pub async fn pointer_down(
    client: &BidiClient,
    context: &str,
    x: i64,
    y: i64,
    button: u32,
) -> Result<(), BidiError> {
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "x": x, "y": y, "origin": "viewport" },
                { "type": "pointerDown", "button": button },
            ],
        })],
    )
    .await
}

/// Release a held mouse button at a viewport point.
///
/// The pointer is moved to the point first so the release happens where the
/// caller asked, not where the pointer was left by an earlier action.
pub async fn pointer_up(
    client: &BidiClient,
    context: &str,
    x: i64,
    y: i64,
    button: u32,
) -> Result<(), BidiError> {
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "x": x, "y": y, "origin": "viewport" },
                { "type": "pointerUp", "button": button },
            ],
        })],
    )
    .await
}

pub async fn move_to(client: &BidiClient, context: &str, x: i64, y: i64) -> Result<(), BidiError> {
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "x": x, "y": y, "origin": "viewport" }
            ],
        })],
    )
    .await
}

/// The pointer actions of one tap: a touch pointer that moves to the point,
/// presses and releases.
///
/// WebDriver gives a touch pointer a single button, `0`, so the press and the
/// release carry button 0.
pub(crate) fn touch_tap_actions(x: i64, y: i64) -> Vec<Value> {
    vec![json!({
        "type": "pointer",
        "id": "touch",
        "parameters": { "pointerType": "touch" },
        "actions": [
            { "type": "pointerMove", "x": x, "y": y, "origin": "viewport" },
            { "type": "pointerDown", "button": 0 },
            { "type": "pointerUp", "button": 0 },
        ],
    })]
}

/// One tap: a touch that starts at a point and ends there.
pub async fn touch_tap(
    client: &BidiClient,
    context: &str,
    x: i64,
    y: i64,
) -> Result<(), BidiError> {
    perform_actions(client, context, touch_tap_actions(x, y)).await
}

pub async fn drag_and_drop_points(
    client: &BidiClient,
    context: &str,
    from_x: i64,
    from_y: i64,
    to_x: i64,
    to_y: i64,
) -> Result<(), BidiError> {
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "x": from_x, "y": from_y, "origin": "viewport" },
                { "type": "pointerDown", "button": 0 },
                { "type": "pause", "duration": 30 },
                { "type": "pointerMove", "x": to_x, "y": to_y, "origin": "viewport", "duration": 100 },
                { "type": "pause", "duration": 30 },
                { "type": "pointerUp", "button": 0 },
            ],
        })],
    )
    .await
}

pub async fn wheel_scroll(
    client: &BidiClient,
    context: &str,
    x: i64,
    y: i64,
    delta_x: i64,
    delta_y: i64,
) -> Result<(), BidiError> {
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "wheel",
            "id": "wheel",
            "actions": [
                {
                    "type": "scroll",
                    "x": x,
                    "y": y,
                    "deltaX": delta_x,
                    "deltaY": delta_y,
                    "origin": "viewport",
                }
            ],
        })],
    )
    .await
}

pub async fn press_key(
    client: &BidiClient,
    context: &str,
    key_or_chord: &str,
) -> Result<(), BidiError> {
    let actions = key_chord_actions(key_or_chord);
    if actions.is_empty() {
        return Ok(());
    }
    perform_actions(client, context, actions).await
}

/// Type printable text via WebDriver BiDi key actions (`keyDown`/`keyUp` per char).
pub async fn type_text(client: &BidiClient, context: &str, text: &str) -> Result<(), BidiError> {
    let mut seq = Vec::new();
    for ch in text.chars() {
        let s = ch.to_string();
        seq.push(json!({ "type": "keyDown", "value": s }));
        seq.push(json!({ "type": "keyUp", "value": s }));
    }
    if seq.is_empty() {
        return Ok(());
    }
    perform_actions(
        client,
        context,
        vec![json!({
            "type": "key",
            "id": "keyboard",
            "actions": seq,
        })],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{key_chord_actions, touch_tap_actions, webdriver_key_value};

    #[test]
    fn maps_keys_and_chords() {
        assert_eq!(webdriver_key_value("Enter"), "\u{E007}");
        assert_eq!(webdriver_key_value("Control"), "\u{E009}");
        let chord = key_chord_actions("Control+a");
        let actions = chord[0]["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 4);
        assert_eq!(actions[0]["type"], "keyDown");
        assert_eq!(actions[0]["value"], "\u{E009}");
        assert_eq!(actions[1]["value"], "a");
        assert_eq!(actions[2]["type"], "keyUp");
        assert_eq!(actions[2]["value"], "a");
        assert_eq!(actions[3]["value"], "\u{E009}");
    }

    #[test]
    fn a_tap_uses_a_touch_pointer() {
        let actions = touch_tap_actions(12, 34);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["parameters"]["pointerType"], "touch");
        let steps = actions[0]["actions"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["type"], "pointerMove");
        assert_eq!(steps[0]["x"], 12);
        assert_eq!(steps[0]["y"], 34);
        assert_eq!(steps[0]["origin"], "viewport");
        assert_eq!(steps[1]["type"], "pointerDown");
        assert_eq!(steps[1]["button"], 0);
        assert_eq!(steps[2]["type"], "pointerUp");
        assert_eq!(steps[2]["button"], 0);
    }
}
