//! The values an emulation request may carry, and the in-page overrides
//! that go with them.
//!
//! Two things live here so the surfaces cannot drift apart:
//!
//! * the validators for a timezone and a locale. The MCP layer refuses a
//!   value it cannot make sense of, and the core path refuses the same
//!   values. A value that only one of the two refuses is a value a caller
//!   gets a different answer for depending on where they called it.
//! * the scripts that override what the page reports. An override the page
//!   can see has to be reversible: a reset that only clears the browser
//!   side leaves the page telling the wrong story until the next
//!   navigation.

/// The zone names that are a single word.
///
/// Most IANA zones are an area and a location, but a few are one word:
/// UTC, GMT and the North American EST, MST and HST among them. They are
/// real zones that a caller may legitimately ask for, so they are accepted
/// by name.
const SINGLE_WORD_ZONES: &[&str] = &[
    "CET",
    "CST6CDT",
    "EET",
    "EST",
    "EST5EDT",
    "GMT",
    "Greenwich",
    "HST",
    "MET",
    "MST",
    "MST7MDT",
    "PST8PDT",
    "UCT",
    "UTC",
    "Universal",
    "W-SU",
    "WET",
    "Zulu",
];

/// Whether a string has the shape of a timezone the browser can use.
///
/// A zone is either one of the single word zone names or an area and a
/// location, where the area is a capitalised word and the location may
/// carry further slashes. The shape rules out the obvious mistakes
/// without needing the zone database in the binary.
pub fn is_timezone_id(value: &str) -> bool {
    if SINGLE_WORD_ZONES.contains(&value) {
        return true;
    }
    let mut parts = value.split('/');
    let Some(area) = parts.next() else {
        return false;
    };
    let area_ok = !area.is_empty()
        && area.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && area.chars().all(|c| c.is_ascii_alphabetic());
    if !area_ok {
        return false;
    }
    let mut any = false;
    for part in parts {
        if part.is_empty()
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '+')
        {
            return false;
        }
        any = true;
    }
    any
}

/// Whether a string has the shape of a BCP 47 language tag.
///
/// The tag is a language, optionally a script, optionally a region and
/// optionally a variant. The common forms are enough to catch a value that
/// was never a locale.
pub fn is_locale_tag(value: &str) -> bool {
    let mut parts = value.split('-');
    let Some(language) = parts.next() else {
        return false;
    };
    if language.len() < 2
        || language.len() > 8
        || !language.chars().all(|c| c.is_ascii_alphabetic())
    {
        return false;
    }
    for part in parts {
        if part.is_empty() || part.len() > 8 {
            return false;
        }
        let all_alpha = part.chars().all(|c| c.is_ascii_alphabetic());
        let all_digit = part.chars().all(|c| c.is_ascii_digit());
        let script = part.len() == 4 && all_alpha;
        let region = (part.len() == 2 && all_alpha) || (part.len() == 3 && all_digit);
        if !script && !region && !all_digit {
            return false;
        }
    }
    true
}

/// The helper the override scripts install in the page.
///
/// It records what the page had before the override, so a reset can put it
/// back. The original is recorded as a property descriptor when the page
/// had an own property, and as the absence of one when it did not: an
/// override that defines an own property on the navigator has to remove it
/// again, because what the page reports afterwards depends on what the
/// browser itself thinks, not on what the page said before.
const STASH_HELPER: &str = "window.__flashbrowseStashOriginal = function (name) { const stash = window.__flashbrowseEmulation = window.__flashbrowseEmulation || {}; if (name in stash) return; stash[name] = Object.getOwnPropertyDescriptor(navigator, name) || null; };";

/// The script that tells a page which locale it is in.
///
/// The browser override changes the locale of Intl, but the page keeps
/// reporting the locale of the host, so a script that reads
/// navigator.language sees the host locale and not the one the caller
/// asked for. The page is told which locale it is in, so the emulation is
/// visible to the page.
///
/// The values the page reported before the override are kept, so a reset
/// can give the page its own values back.
pub fn locale_override_script(locale: &str) -> String {
    let tag = serde_json::to_string(locale).unwrap_or_else(|_| "\"en-US\"".to_string());
    let base = locale
        .split(['-', '_'])
        .next()
        .unwrap_or(locale)
        .to_string();
    let base = serde_json::to_string(&base).unwrap_or_else(|_| "\"en\"".to_string());
    format!(
        "(() => {{ {STASH_HELPER} try {{ window.__flashbrowseStashOriginal('language'); window.__flashbrowseStashOriginal('languages'); Object.defineProperty(navigator, 'language', {{ configurable: true, get: () => {tag} }}); Object.defineProperty(navigator, 'languages', {{ configurable: true, get: () => [{tag}, {base}] }}); }} catch (_) {{}} }})()"
    )
}
/// The script that tells a page how many touch points it has.
///
/// Chrome does not report the number of touch points in every build, so
/// the page is told which number the caller asked for. The value the page
/// reported before the override is kept, so a reset can give it back.
pub fn touch_points_script(points: u32) -> String {
    format!(
        "(() => {{ {STASH_HELPER} try {{ window.__flashbrowseStashOriginal('maxTouchPoints'); Object.defineProperty(navigator, 'maxTouchPoints', {{ configurable: true, get: () => {points} }}); }} catch (_) {{}} }})()"
    )
}
/// The script that gives the page its own values back.
///
/// A reset that only clears the browser side leaves the page reporting the
/// emulated values until the next navigation, which is a page that lies
/// about its own environment after the caller asked for the real one.
pub fn restore_overrides_script() -> String {
    "(() => { try { const stash = window.__flashbrowseEmulation; if (!stash) return; for (const name of Object.keys(stash)) { const descriptor = stash[name]; if (descriptor) { Object.defineProperty(navigator, name, descriptor); } else { delete navigator[name]; } } delete window.__flashbrowseEmulation; } catch (_) {} })()".to_string()
}
#[cfg(test)]
mod tests {
    use super::{is_locale_tag, is_timezone_id};

    #[test]
    fn the_single_word_zones_are_accepted() {
        for zone in ["UTC", "GMT", "EST", "MST", "HST", "Zulu"] {
            assert!(is_timezone_id(zone), "{zone} must be accepted");
        }
    }

    #[test]
    fn the_area_and_location_zones_are_accepted() {
        for zone in ["Asia/Tokyo", "America/New_York", "Europe/Berlin", "Etc/UTC"] {
            assert!(is_timezone_id(zone), "{zone} must be accepted");
        }
    }

    #[test]
    fn a_value_that_is_not_a_zone_is_refused() {
        for zone in ["banana", "Asia/Tokyo!", "asia/tokyo", "Asia//Tokyo", ""] {
            assert!(!is_timezone_id(zone), "{zone} must be refused");
        }
    }

    #[test]
    fn a_zone_with_the_right_shape_but_no_zone_behind_it_passes_the_shape_check() {
        // The shape check does not carry the zone database, so a name that
        // looks like a zone but names none is only caught by the browser,
        // which refuses it. That refusal is an error, never a page in the
        // wrong zone.
        assert!(is_timezone_id("Not/A/Zone"));
    }

    #[test]
    fn the_locale_tags_are_accepted() {
        for tag in ["en", "en-US", "de-CH", "zh-Hans-CN"] {
            assert!(is_locale_tag(tag), "{tag} must be accepted");
        }
    }

    #[test]
    fn a_value_that_is_not_a_locale_is_refused() {
        for tag in ["", "e", "en-", "en--US", "123456789"] {
            assert!(!is_locale_tag(tag), "{tag} must be refused");
        }
    }
}
