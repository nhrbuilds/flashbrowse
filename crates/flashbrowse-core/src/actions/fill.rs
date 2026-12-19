//! Fill / select-all key events.
//!
//! CDP modifier bitfield: `Alt=1, Ctrl=2, Meta/Command=4, Shift=8`.
//! macOS uses Cmd (Meta), Linux/Windows use Ctrl.

use flashbrowse_cdp::protocol::input::DispatchKeyEventParams;

/// Select-all modifier: Cmd on macOS, Ctrl elsewhere.
#[cfg(target_os = "macos")]
pub(crate) const MODIFIER_CTRL: i64 = 4;
#[cfg(not(target_os = "macos"))]
pub(crate) const MODIFIER_CTRL: i64 = 2;

/// The native virtual key code of the `a` key on macOS.
///
/// Chrome matches a browser shortcut on macOS against the native key code
/// of the event, so a `Cmd+A` without it is not the select-all shortcut.
#[cfg(target_os = "macos")]
const NATIVE_A: Option<i64> = Some(0x61);
/// Elsewhere the Windows virtual key code is the one that counts.
#[cfg(not(target_os = "macos"))]
const NATIVE_A: Option<i64> = None;

/// `Cmd`/`Ctrl` + `A` key-down event (clear-before-type).
pub(crate) fn select_all_event() -> DispatchKeyEventParams {
    DispatchKeyEventParams {
        type_: "keyDown".to_string(),
        key: "a".to_string(),
        code: Some("KeyA".to_string()),
        modifiers: Some(MODIFIER_CTRL),
        windows_virtual_key_code: Some(65),
        native_virtual_key_code: NATIVE_A,
        text: None,
    }
}

/// The key events that select the text of a field.
///
/// The chord is the platform's own: `Cmd+A` on macOS and `Ctrl+A`
/// elsewhere. Chrome on macOS wants the Meta key pressed as its own event
/// before the `A`, so the sequence is longer there. Without the whole
/// sequence the field is not cleared, the text lands next to what was
/// already there, and the value ends up wrong.
#[cfg(target_os = "macos")]
pub(crate) fn select_all_events() -> Vec<DispatchKeyEventParams> {
    let select = select_all_event();
    let mut up = select.clone();
    up.type_ = "keyUp".to_string();
    vec![
        DispatchKeyEventParams {
            type_: "rawKeyDown".to_string(),
            key: "Meta".to_string(),
            code: Some("MetaLeft".to_string()),
            modifiers: Some(0),
            windows_virtual_key_code: Some(91),
            native_virtual_key_code: Some(0x37),
            text: None,
        },
        select,
        up,
        DispatchKeyEventParams {
            type_: "keyUp".to_string(),
            key: "Meta".to_string(),
            code: Some("MetaLeft".to_string()),
            modifiers: Some(0),
            windows_virtual_key_code: Some(91),
            native_virtual_key_code: Some(0x37),
            text: None,
        },
    ]
}

/// The key events that select the text of a field.
#[cfg(not(target_os = "macos"))]
pub(crate) fn select_all_events() -> Vec<DispatchKeyEventParams> {
    let select = select_all_event();
    let mut up = select.clone();
    up.type_ = "keyUp".to_string();
    vec![select, up]
}

/// `Backspace` key-down event (fires after select-all).
pub(crate) fn backspace_event() -> DispatchKeyEventParams {
    DispatchKeyEventParams {
        type_: "keyDown".to_string(),
        key: "Backspace".to_string(),
        code: Some("Backspace".to_string()),
        modifiers: None,
        windows_virtual_key_code: Some(8),
        native_virtual_key_code: None,
        text: None,
    }
}

/// The key events that delete the selected text.
pub(crate) fn backspace_events() -> Vec<DispatchKeyEventParams> {
    let down = backspace_event();
    let mut up = down.clone();
    up.type_ = "keyUp".to_string();
    vec![down, up]
}

/// `Escape` key-down event, used to dismiss a popup a failed attempt left open.
pub(crate) fn escape_event() -> DispatchKeyEventParams {
    DispatchKeyEventParams {
        type_: "keyDown".to_string(),
        key: "Escape".to_string(),
        code: Some("Escape".to_string()),
        modifiers: None,
        windows_virtual_key_code: Some(27),
        native_virtual_key_code: None,
        text: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        backspace_event, escape_event, select_all_event, select_all_events, MODIFIER_CTRL,
    };

    #[test]
    fn select_all_has_correct_modifier() {
        let ev = select_all_event();
        assert_eq!(ev.key, "a");
        assert_eq!(ev.code.as_deref(), Some("KeyA"));
        assert_eq!(ev.modifiers, Some(MODIFIER_CTRL));
        // 2 = Ctrl (Linux/Windows), 4 = Meta/Cmd (macOS). Never Shift (8).
        assert!(ev.modifiers == Some(2) || ev.modifiers == Some(4));
        assert_ne!(ev.modifiers, Some(8));
    }

    #[test]
    fn the_select_all_sequence_ends_with_the_key_up() {
        let events = select_all_events();
        let last = events.last().expect("the sequence is not empty");
        assert_eq!(last.type_, "keyUp");
        assert_eq!(last.key, events[0].key);
    }

    #[test]
    fn the_select_all_sequence_carries_the_native_code_on_macos() {
        // Chrome matches a browser shortcut on macOS against the native key
        // code, so the `A` of the chord has to carry it there.
        #[cfg(target_os = "macos")]
        {
            let select = select_all_events()
                .into_iter()
                .find(|event| event.key == "a")
                .expect("the chord carries the a key");
            assert_eq!(select.native_virtual_key_code, Some(0x61));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(select_all_event().native_virtual_key_code, None);
        }
    }

    #[test]
    fn backspace_vk() {
        let ev = backspace_event();
        assert_eq!(ev.windows_virtual_key_code, Some(8));
    }

    #[test]
    fn escape_vk() {
        let ev = escape_event();
        assert_eq!(ev.windows_virtual_key_code, Some(27));
        assert_eq!(ev.modifiers, None);
    }
}
