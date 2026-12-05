//! Key name -> CDP key event mapping.
//!
//! `Input.dispatchKeyEvent` wants the key *value* in `key` and the DOM
//! `KeyboardEvent.code` in `code` (e.g. "a" -> "KeyA"). Sending the key
//! name in `code` breaks layout-dependent keys.

/// A resolved key: value, DOM code and (optional) virtual key code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySpec {
    /// `KeyboardEvent.key`
    pub key: String,
    /// `KeyboardEvent.code`
    pub code: String,
    /// `windowsVirtualKeyCode` (Windows/Linux)
    pub vk: Option<i64>,
}

/// Resolve a user-facing key name ("Enter", "a", "ArrowDown", ...).
pub fn resolve(key: &str) -> Option<KeySpec> {
    let k = key.trim();
    if k.is_empty() {
        return None;
    }
    let spec = match k {
        "Enter" | "Return" => KeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            vk: Some(13),
        },
        "Tab" => KeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            vk: Some(9),
        },
        "Escape" | "Esc" => KeySpec {
            key: "Escape".into(),
            code: "Escape".into(),
            vk: Some(27),
        },
        "Backspace" => KeySpec {
            key: "Backspace".into(),
            code: "Backspace".into(),
            vk: Some(8),
        },
        "Delete" | "Del" => KeySpec {
            key: "Delete".into(),
            code: "Delete".into(),
            vk: Some(46),
        },
        "Space" | " " => KeySpec {
            key: " ".into(),
            code: "Space".into(),
            vk: Some(32),
        },
        "ArrowUp" | "Up" => KeySpec {
            key: "ArrowUp".into(),
            code: "ArrowUp".into(),
            vk: Some(38),
        },
        "ArrowDown" | "Down" => KeySpec {
            key: "ArrowDown".into(),
            code: "ArrowDown".into(),
            vk: Some(40),
        },
        "ArrowLeft" | "Left" => KeySpec {
            key: "ArrowLeft".into(),
            code: "ArrowLeft".into(),
            vk: Some(37),
        },
        "ArrowRight" | "Right" => KeySpec {
            key: "ArrowRight".into(),
            code: "ArrowRight".into(),
            vk: Some(39),
        },
        "PageUp" => KeySpec {
            key: "PageUp".into(),
            code: "PageUp".into(),
            vk: Some(33),
        },
        "PageDown" => KeySpec {
            key: "PageDown".into(),
            code: "PageDown".into(),
            vk: Some(34),
        },
        "Home" => KeySpec {
            key: "Home".into(),
            code: "Home".into(),
            vk: Some(36),
        },
        "End" => KeySpec {
            key: "End".into(),
            code: "End".into(),
            vk: Some(35),
        },
        "Shift" => KeySpec {
            key: "Shift".into(),
            code: "ShiftLeft".into(),
            vk: Some(16),
        },
        "Control" | "Ctrl" => KeySpec {
            key: "Control".into(),
            code: "ControlLeft".into(),
            vk: Some(17),
        },
        "Alt" => KeySpec {
            key: "Alt".into(),
            code: "AltLeft".into(),
            vk: Some(18),
        },
        "Meta" | "Command" | "Cmd" => KeySpec {
            key: "Meta".into(),
            code: "MetaLeft".into(),
            vk: Some(91),
        },
        _ => {
            // Single printable character -> letter/digit layout codes.
            let mut chars = k.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            if c.is_ascii_alphabetic() {
                let upper = c.to_ascii_uppercase();
                KeySpec {
                    key: c.to_string(),
                    code: format!("Key{upper}"),
                    vk: Some(upper as i64),
                }
            } else if c.is_ascii_digit() {
                KeySpec {
                    key: c.to_string(),
                    code: format!("Digit{c}"),
                    vk: Some(c as i64),
                }
            } else {
                return None;
            }
        }
    };
    Some(spec)
}

/// A resolved key chord (optional modifiers + primary key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChord {
    /// CDP modifier bitmask: Alt=1, Control=2, Meta=4, Shift=8.
    pub modifiers: i64,
    /// Modifier key specs to press before and release after the primary key.
    pub modifier_specs: Vec<KeySpec>,
    /// Primary key spec.
    pub key: KeySpec,
}

/// Modifier aliases accepted in a chord: `(alias, canonical name, CDP bit)`.
///
/// The Firefox path forwards the user's own spelling to WebDriver BiDi
/// (`BidiSession::press_key` validates with [`resolve_chord`] and then sends the
/// raw string), so every alias here must also have an arm in
/// `flashbrowse_bidi::protocol::input::webdriver_key_value`. The
/// `every_accepted_key_name_maps_to_a_webdriver_value` test walks this list, so
/// an alias cannot be added without a WebDriver value to go with it.
pub const MODIFIER_ALIASES: &[(&str, &str, i64)] = &[
    ("alt", "Alt", 1),
    ("option", "Alt", 1),
    ("control", "Control", 2),
    ("ctrl", "Control", 2),
    ("meta", "Meta", 4),
    ("command", "Meta", 4),
    ("cmd", "Meta", 4),
    ("shift", "Shift", 8),
];

/// Look up a chord modifier by any accepted spelling (case-insensitive).
fn modifier_alias(part: &str) -> Option<(&'static str, i64)> {
    for (alias, canonical, bit) in MODIFIER_ALIASES {
        if part.eq_ignore_ascii_case(alias) {
            return Some((canonical, *bit));
        }
    }
    None
}

/// Text a key inserts through `Input.dispatchKeyEvent`, or `None` for keys
/// that only trigger a default action. Enter carries `"\r"` so the browser
/// runs implicit form submission; Ctrl/Alt/Meta chords never type.
pub fn typed_text(chord: &KeyChord) -> Option<String> {
    // Alt, Control and Meta turn the key into a shortcut, so it types
    // nothing.
    if chord.modifiers & (1 | 2 | 4) != 0 {
        return None;
    }
    if chord.key.key == "Enter" {
        return Some("\r".to_string());
    }
    let mut chars = chord.key.key.chars();
    chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let text = chord.key.key.clone();
    if chord.modifiers & 8 == 0 {
        return Some(text);
    }
    // With Shift held the key produces the shifted character, and Chrome
    // does not generate that character on its own, so the text has to carry
    // it. Only a letter is shifted safely: a shifted digit needs a key map.
    let mut letters = text.chars();
    let letter = letters.next()?;
    if !letter.is_ascii_alphabetic() {
        return None;
    }
    Some(letter.to_ascii_uppercase().to_string())
}

/// Resolve a single key or `+`-delimited key chord (e.g. `"Control+K"`, `"Shift+Tab"`, `"Meta+Enter"`).
pub fn resolve_chord(input: &str) -> Option<KeyChord> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('+') {
        let key = resolve(trimmed)?;
        return Some(KeyChord {
            modifiers: 0,
            modifier_specs: Vec::new(),
            key,
        });
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let (&primary_raw, chord_modifiers) = parts.split_last()?;
    let mut modifiers = 0i64;
    let mut modifier_specs = Vec::with_capacity(chord_modifiers.len());
    for &part in chord_modifiers {
        let (canonical, bit) = modifier_alias(part)?;
        if modifiers & bit == 0 {
            modifiers |= bit;
            modifier_specs.push(resolve(canonical)?);
        }
    }
    let key = resolve(primary_raw)?;
    Some(KeyChord {
        modifiers,
        modifier_specs,
        key,
    })
}

#[cfg(test)]
mod tests {
    use super::{resolve, resolve_chord, typed_text};

    #[test]
    fn named_keys() {
        let e = resolve("Enter").unwrap();
        assert_eq!(e.key, "Enter");
        assert_eq!(e.code, "Enter");
        assert_eq!(e.vk, Some(13));
    }

    #[test]
    fn letters_use_dom_code() {
        let a = resolve("a").unwrap();
        assert_eq!(a.code, "KeyA");
        assert_eq!(a.key, "a");
        assert_eq!(a.vk, Some(65));
        let z = resolve("Z").unwrap();
        assert_eq!(z.code, "KeyZ");
        assert_eq!(z.key, "Z");
    }

    #[test]
    fn digits_use_digit_code() {
        let d = resolve("7").unwrap();
        assert_eq!(d.code, "Digit7");
        assert_eq!(d.vk, Some(55));
    }

    #[test]
    fn rejects_empty_and_multi_char() {
        assert!(resolve("").is_none());
        assert!(resolve("   ").is_none());
        assert!(resolve("Ctrl+C").is_none());
    }

    #[test]
    fn typed_text_only_for_printable_keys() {
        let chord = |s: &str| resolve_chord(s).unwrap();
        assert_eq!(typed_text(&chord("a")).as_deref(), Some("a"));
        assert_eq!(typed_text(&chord("A")).as_deref(), Some("A"));
        assert_eq!(typed_text(&chord("7")).as_deref(), Some("7"));
        assert_eq!(typed_text(&chord("Space")).as_deref(), Some(" "));
        assert_eq!(typed_text(&chord("Enter")).as_deref(), Some("\r"));
        assert_eq!(typed_text(&chord("Tab")), None);
        assert_eq!(typed_text(&chord("Control+a")), None);
        assert_eq!(typed_text(&chord("Alt+a")), None);
        assert_eq!(typed_text(&chord("Meta+a")), None);
    }

    #[test]
    fn typed_text_carries_the_shifted_character() {
        let chord = |s: &str| resolve_chord(s).unwrap();
        assert_eq!(typed_text(&chord("Shift+a")).as_deref(), Some("A"));
        assert_eq!(typed_text(&chord("Shift+z")).as_deref(), Some("Z"));
        assert_eq!(typed_text(&chord("Shift+A")).as_deref(), Some("A"));
        // A shifted digit needs a key map, so no text is sent for it.
        assert_eq!(typed_text(&chord("Shift+1")), None);
        assert_eq!(typed_text(&chord("Shift+Tab")), None);
    }

    #[test]
    fn parses_modifier_chords() {
        let c = resolve_chord("Control+k").unwrap();
        assert_eq!(c.modifiers, 2);
        assert_eq!(c.modifier_specs.len(), 1);
        assert_eq!(c.key.code, "KeyK");

        let combo = resolve_chord("Control+Shift+Z").unwrap();
        assert_eq!(combo.modifiers, 2 | 8);
        assert_eq!(combo.modifier_specs.len(), 2);
        assert_eq!(combo.key.code, "KeyZ");

        let tab = resolve_chord("Shift+Tab").unwrap();
        assert_eq!(tab.modifiers, 8);
        assert_eq!(tab.key.code, "Tab");

        let single = resolve_chord("Enter").unwrap();
        assert_eq!(single.modifiers, 0);
        assert!(single.modifier_specs.is_empty());

        assert!(resolve_chord("Bogus+K").is_none());
        assert!(resolve_chord("Control+").is_none());
    }

    /// Every name [`resolve_chord`] accepts must also map to the exact WebDriver
    /// key value BiDi `input.performActions` expects, otherwise the Firefox
    /// path sends an invalid value where the Chrome path sends a real key
    /// press. A regression here is silent on Chrome and an error on Firefox, so
    /// it gets its own guard.
    #[test]
    fn every_accepted_key_name_maps_to_a_webdriver_value() {
        // Names from the `resolve` table, with the WebDriver value each one must
        // produce: a printable character, or one of the U+E000..U+E0FF specials.
        for (name, expected) in [
            ("Enter", "\u{E007}"),
            ("Return", "\u{E006}"),
            ("Tab", "\u{E004}"),
            ("Escape", "\u{E00C}"),
            ("Esc", "\u{E00C}"),
            ("Backspace", "\u{E003}"),
            ("Delete", "\u{E017}"),
            ("Del", "\u{E017}"),
            ("Space", " "),
            (" ", " "),
            ("ArrowUp", "\u{E013}"),
            ("Up", "\u{E013}"),
            ("ArrowDown", "\u{E015}"),
            ("Down", "\u{E015}"),
            ("ArrowLeft", "\u{E012}"),
            ("Left", "\u{E012}"),
            ("ArrowRight", "\u{E014}"),
            ("Right", "\u{E014}"),
            ("PageUp", "\u{E00E}"),
            ("PageDown", "\u{E00F}"),
            ("Home", "\u{E011}"),
            ("End", "\u{E010}"),
            ("Shift", "\u{E008}"),
            ("Control", "\u{E009}"),
            ("Ctrl", "\u{E009}"),
            ("Alt", "\u{E00A}"),
            ("Option", "\u{E00A}"),
            ("Meta", "\u{E03D}"),
            ("Command", "\u{E03D}"),
            ("Cmd", "\u{E03D}"),
            ("a", "a"),
            ("Z", "Z"),
            ("7", "7"),
        ] {
            assert_eq!(
                flashbrowse_bidi::protocol::input::webdriver_key_value(name),
                expected,
                "key name {name:?} must map to the WebDriver key value {expected:?}"
            );
        }

        // Every modifier alias the chord parser accepts must be accepted by it
        // and must map to the same WebDriver value as its canonical name, so a
        // new alias cannot ship without a BiDi value.
        for (alias, canonical, _) in super::MODIFIER_ALIASES {
            assert!(
                resolve_chord(&format!("{alias}+a")).is_some(),
                "resolve_chord must accept the modifier alias {alias:?}"
            );
            assert_eq!(
                flashbrowse_bidi::protocol::input::webdriver_key_value(alias),
                flashbrowse_bidi::protocol::input::webdriver_key_value(canonical),
                "modifier alias {alias:?} must map to the same WebDriver value as {canonical:?}"
            );
        }
    }
}
