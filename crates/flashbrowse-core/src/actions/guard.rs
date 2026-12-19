//! Pre-checks that refuse an action which cannot possibly have worked.
//!
//! An action that cannot take effect must be an explicit error, never a
//! success. A silent success here is the worst failure mode an agent can
//! meet: the tool says the field was filled while the page still shows the
//! old value.
//!
//! The check reads the element's real state from the page, so it sees what
//! the browser enforces, not what the accessibility tree claims:
//!
//! * the HTML `disabled` attribute, including the inherited state of a
//!   control inside a `fieldset[disabled]` (a control in the first legend
//!   of that fieldset stays enabled);
//! * the HTML `readonly` attribute;
//! * the input type, for the types that cannot hold free text;
//! * an explicit `role="spinbutton"` on a control that is not a number
//!   input.
//!
//! `aria-disabled="true"` is deliberately NOT a refusal. It is a hint the
//! page may or may not honour, and a page that handles the event still gets
//! it. The HTML `disabled` attribute is different: the control genuinely
//! does not receive the event, so the action cannot work.
//!
//! The post-check compares the value before and after the fill. It only
//! refuses when the value did not change AND the requested value was not
//! already there, so filling a field with the value it already holds stays
//! a success.

use serde::Deserialize;

/// The state of an element, read from the page.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ElementState {
    /// The element tag, lowercased.
    #[serde(default)]
    pub tag: String,
    /// The `type` attribute of an `<input>`, lowercased.
    #[serde(default, rename = "inputType")]
    pub input_type: String,
    /// The element is disabled: the HTML attribute, or inherited from a
    /// disabled fieldset.
    #[serde(default)]
    pub disabled: bool,
    /// The element is disabled because it sits inside a disabled fieldset.
    #[serde(default)]
    pub in_disabled_fieldset: bool,
    /// The element carries the HTML `readonly` attribute.
    #[serde(default)]
    pub readonly: bool,
    /// The element carries `aria-disabled="true"`. Never a refusal.
    #[serde(default)]
    #[allow(dead_code)] // deserialized from the injected probe
    pub aria_disabled: bool,
    /// The explicit `role` attribute.
    #[serde(default)]
    pub role: String,
    /// The type of the control that owns the element, when that is an
    /// `<input>`. A date input keeps its parts in a shadow root, so its
    /// spinbuttons inherit what the date input accepts.
    #[serde(default, rename = "controlType")]
    pub control_type: String,
    /// The element is a text field: it holds a typed value.
    #[serde(default)]
    pub text_field: bool,
    /// The current value, when the element has one.
    #[serde(default)]
    pub value: Option<String>,
    /// The element does not take pointer events at all.
    ///
    /// A click on an element with pointer-events none goes to the element
    /// underneath it, so the click cannot have the effect the caller asked
    /// for.
    #[serde(default)]
    pub pointer_events_none: bool,
    /// The element is not rendered at all.
    ///
    /// A hidden or transparent element has no box to click.
    #[serde(default)]
    pub not_rendered: bool,
    /// The element has no size.
    ///
    /// A zero-size element has no box to click.
    #[serde(default)]
    pub zero_size: bool,
    /// The element sits outside the viewport.
    #[serde(default)]
    pub off_screen: bool,
    /// Another element is on top of the element at its own center.
    #[serde(default)]
    pub covered: bool,
    /// The element is inside an inert subtree.
    ///
    /// An inert element does not receive events at all.
    #[serde(default)]
    pub inert: bool,
}

/// The input types that cannot hold a typed text value.
///
/// A range input takes a number inside a bounded range, the date and time
/// inputs take their own formats and a file input takes a file. Free text
/// never fits into any of them, so a fill with text cannot work. A colour
/// input is not here: it takes a hex value, and the fill sets that value
/// directly instead of typing it.
pub(crate) const NON_TEXT_INPUT_TYPES: [&str; 7] = [
    "range",
    "date",
    "datetime-local",
    "time",
    "month",
    "week",
    "file",
];

/// The script that reads an element's state.
///
/// It works with both calling conventions: Chrome binds the element to
/// `this` and passes the remaining arguments positionally, WebDriver BiDi
/// passes the element as the first argument. The `value` it returns is the
/// element's current value, or `null` when the element has none.
/// The script that selects the text of a field.
///
/// The keyboard shortcut that selects all is the platform's own, and Chrome
/// only recognises it on some platforms: on macOS the field keeps what it
/// held and the text that follows lands next to it. The selection is made
/// on the element itself, so the text that follows replaces it everywhere.
pub(crate) const SELECT_TEXT_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  if (!el || !el.tagName) return 'none';
  try { el.focus(); } catch (_) { return 'none'; }
  if (typeof el.select === 'function') {
    try { el.select(); return 'ok'; } catch (_) { return 'none'; }
  }
  if (typeof el.setSelectionRange === 'function') {
    try {
      el.setSelectionRange(0, (el.value || '').length);
      return 'ok';
    } catch (_) { return 'none'; }
  }
  return 'none';
}"#;

/// The script that reads the state of the element an action points at.
pub(crate) const ELEMENT_STATE_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  if (!el || !el.tagName) return JSON.stringify({ ok: false });
  const tag = el.tagName.toLowerCase();
  const rawType = el.getAttribute ? el.getAttribute('type') : null;
  const type = tag === 'input' ? String(rawType || 'text').toLowerCase() : '';
  const formControl = ['input', 'button', 'select', 'textarea', 'option', 'optgroup', 'fieldset'].indexOf(tag) >= 0;
  // The control that owns the element. A date input keeps its parts in a
  // shadow root, so the spinbutton a tree shows belongs to the date input
  // and inherits what that input accepts.
  let controlType = '';
  let owner = el;
  while (owner) {
    const ownerTag = owner.tagName ? owner.tagName.toLowerCase() : '';
    if (ownerTag === 'input') {
      controlType = String(owner.getAttribute('type') || 'text').toLowerCase();
      break;
    }
    const root = owner.getRootNode ? owner.getRootNode() : null;
    owner = root && root.host ? root.host : null;
  }
  let disabled = false;
  try { disabled = !!(el.matches && el.matches(':disabled')); } catch (e) {}
  let inDisabledFieldset = false;
  if (formControl) {
    const fs = el.closest ? el.closest('fieldset[disabled]') : null;
    if (fs) {
      const legends = fs.querySelectorAll(':scope > legend');
      const first = legends.length ? legends[0] : null;
      const inFirstLegend = !!(first && (first === el || first.contains(el)));
      if (!inFirstLegend) {
        inDisabledFieldset = true;
        disabled = true;
      }
    }
  }
  const readonly = el.readOnly === true;
  const ariaDisabled = !!(el.getAttribute && el.getAttribute('aria-disabled') === 'true');
  const role = (el.getAttribute && el.getAttribute('role')) || '';
  const textField = tag === 'textarea'
    || !!el.isContentEditable
    || (tag === 'input' && ['text', 'search', 'url', 'tel', 'email', 'password', 'number'].indexOf(type) >= 0);
  let value = null;
  if (typeof el.value === 'string') value = el.value;
  else if (el.isContentEditable) value = String(el.textContent || '');
  // The geometry the browser enforces, read from the page: an element that
  // cannot receive the click cannot take effect.
  let pointerEventsNone = false;
  let notRendered = false;
  let zeroSize = false;
  let offScreen = false;
  let covered = false;
  let inert = false;
  try {
    const cs = getComputedStyle(el);
    pointerEventsNone = cs.pointerEvents === 'none';
    // `opacity: 0` is not in here: it keeps the box and the hit testing, and
    // a zero-opacity input is how a custom checkbox or radio is built. The
    // browser still delivers clicks to it, so refusing it refused a valid
    // control. `elementFromPoint` below is the authoritative answer.
    notRendered = cs.display === 'none' || cs.visibility === 'hidden';
    const rect = el.getBoundingClientRect();
    zeroSize = rect.width <= 0 || rect.height <= 0;
    offScreen = rect.bottom <= 0 || rect.right <= 0 || rect.top >= window.innerHeight || rect.left >= window.innerWidth;
    inert = !!el.closest('[inert]');
    // What sits on top of the element at its own center. The element
    // itself, and its own descendants, do not count as covering it.
    //
    // A shadow root knows its own contents, so it is asked first: the
    // document cannot see inside a shadow tree and reports the host
    // instead of the element, which would look like something on top of
    // it.
    if (!pointerEventsNone && !notRendered && !zeroSize && !offScreen && !inert) {
      const cx = rect.left + rect.width / 2;
      const cy = rect.top + rect.height / 2;
      const root = el.getRootNode ? el.getRootNode() : null;
      const probe = root && typeof root.elementFromPoint === 'function' ? root : document;
      const top = probe.elementFromPoint(cx, cy);
      covered = !!top && top !== el && !el.contains(top);
    }
  } catch (_) {}
  return JSON.stringify({
    ok: true,
    tag: tag,
    inputType: type,
    disabled: disabled,
    inDisabledFieldset: inDisabledFieldset,
    readonly: readonly,
    ariaDisabled: ariaDisabled,
    role: role,
    controlType: controlType,
    textField: textField,
    value: value,
    pointerEventsNone: pointerEventsNone,
    notRendered: notRendered,
    zeroSize: zeroSize,
    offScreen: offScreen,
    covered: covered,
    inert: inert
  });
}"#;

/// Why a fill cannot work, in words the caller can act on.
pub(crate) fn fill_refusal(state: &ElementState) -> Option<String> {
    if state.disabled {
        return Some(if state.in_disabled_fieldset {
            "the element is inside a disabled fieldset".to_string()
        } else {
            "the element has the HTML disabled attribute".to_string()
        });
    }
    if state.readonly {
        return Some("the element has the HTML readonly attribute".to_string());
    }
    // The control that owns the element decides what it accepts. A date
    // input keeps its spinbuttons in a shadow root, and those spinbuttons
    // inherit what the date input accepts.
    let control_type = if state.control_type.is_empty() {
        state.input_type.as_str()
    } else {
        state.control_type.as_str()
    };
    if NON_TEXT_INPUT_TYPES.contains(&control_type) {
        return Some(format!(
            "an input[type={}] cannot hold a typed text value",
            control_type
        ));
    }
    if state.role == "spinbutton" && !(state.tag == "input" && state.input_type == "number") {
        return Some("a spinbutton control cannot hold a typed text value".to_string());
    }
    None
}

/// The value a colour input accepts, or `None` when the text is not one.
///
/// A colour input takes `#rgb` or `#rrggbb`. The browser stores the long form
/// in lower case, so the short form is expanded here and the answer is what
/// the page reads back.
pub(crate) fn color_value(text: &str) -> Option<String> {
    let hex = text.trim().strip_prefix('#')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let long = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 => hex.to_string(),
        _ => return None,
    };
    Some(format!("#{}", long.to_ascii_lowercase()))
}

/// Why a click cannot work, in words the caller can act on.
///
/// A readonly control still takes a click, so it is not a refusal here.
pub(crate) fn click_refusal(state: &ElementState) -> Option<String> {
    if state.disabled {
        return Some(if state.in_disabled_fieldset {
            "the element is inside a disabled fieldset".to_string()
        } else {
            "the element has the HTML disabled attribute".to_string()
        });
    }
    // The state the browser enforces, and that no scroll can change. A click
    // on an element that cannot receive it cannot take effect, so it is
    // refused instead of reported as a success.
    if state.pointer_events_none {
        return Some("the element does not take pointer events".to_string());
    }
    if state.inert {
        return Some("the element is inside an inert subtree".to_string());
    }
    if state.not_rendered {
        return Some("the element is not rendered".to_string());
    }
    if state.zero_size {
        return Some("the element has no size".to_string());
    }
    None
}

/// Why a click cannot work, judged after the element was scrolled into view.
///
/// An element outside the viewport is scrolled into view before the click,
/// so it is only off the screen when the scroll did not bring it there. An
/// element with another element on top of it stays covered wherever it is,
/// so that one is judged where it is.
pub(crate) fn click_geometry_refusal(state: &ElementState) -> Option<String> {
    if state.off_screen {
        return Some("the element is outside the viewport".to_string());
    }
    if state.covered {
        return Some("another element is on top of it".to_string());
    }
    None
}

/// Why a fill did not take effect, judged from the value before and after.
///
/// `before` and `after` are `None` when the element has no readable
/// value, and then there is nothing to compare and nothing to refuse. A
/// field that already holds the wanted value is a no-op, and a no-op is a
/// success.
pub(crate) fn fill_post_refusal(
    before: Option<&str>,
    after: Option<&str>,
    wanted: &str,
) -> Option<String> {
    let (Some(before), Some(after)) = (before, after) else {
        return None;
    };
    if after != before {
        return None;
    }
    if before == wanted {
        // The field already held the wanted value: a no-op is a success.
        return None;
    }
    Some("the value did not change".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(input_type: &str) -> ElementState {
        ElementState {
            tag: "input".to_string(),
            input_type: input_type.to_string(),
            text_field: true,
            ..ElementState::default()
        }
    }

    #[test]
    fn a_disabled_element_is_refused() {
        let mut s = state("text");
        s.disabled = true;
        let reason = fill_refusal(&s).expect("a disabled element must be refused");
        assert!(reason.contains("disabled attribute"), "{reason}");
        assert!(
            click_refusal(&s).is_some(),
            "a disabled element refuses a click"
        );
    }

    #[test]
    fn a_control_in_a_disabled_fieldset_is_refused() {
        let mut s = state("text");
        s.disabled = true;
        s.in_disabled_fieldset = true;
        let reason = fill_refusal(&s).expect("a fieldset disabled element must be refused");
        assert!(reason.contains("fieldset"), "{reason}");
    }

    #[test]
    fn a_readonly_element_is_refused_for_fill_but_not_for_click() {
        let mut s = state("text");
        s.readonly = true;
        assert!(
            fill_refusal(&s).is_some(),
            "a readonly element must be refused"
        );
        assert!(
            click_refusal(&s).is_none(),
            "a readonly element still takes a click"
        );
    }

    #[test]
    fn aria_disabled_is_never_a_refusal() {
        let mut s = state("text");
        s.aria_disabled = true;
        assert!(
            fill_refusal(&s).is_none(),
            "aria-disabled must not refuse a fill"
        );
        assert!(
            click_refusal(&s).is_none(),
            "aria-disabled must not refuse a click"
        );
    }

    #[test]
    fn the_non_text_input_types_are_refused() {
        for input_type in NON_TEXT_INPUT_TYPES {
            let s = state(input_type);
            let reason = fill_refusal(&s).unwrap_or_else(|| panic!("{input_type} must be refused"));
            assert!(reason.contains(input_type), "{reason}");
        }
    }

    #[test]
    fn a_spinbutton_that_is_not_a_number_input_is_refused() {
        let s = ElementState {
            tag: "div".to_string(),
            role: "spinbutton".to_string(),
            ..ElementState::default()
        };
        assert!(fill_refusal(&s).is_some(), "a spinbutton must be refused");
        let number = ElementState {
            tag: "input".to_string(),
            input_type: "number".to_string(),
            role: "spinbutton".to_string(),
            ..ElementState::default()
        };
        assert!(
            fill_refusal(&number).is_none(),
            "a number input takes a number"
        );
    }

    #[test]
    fn a_plain_text_input_is_never_refused() {
        assert!(fill_refusal(&state("text")).is_none());
        assert!(fill_refusal(&state("email")).is_none());
        assert!(fill_refusal(&state("search")).is_none());
    }

    #[test]
    fn a_legitimate_no_op_fill_is_not_a_refusal() {
        assert!(fill_post_refusal(Some("abc"), Some("abc"), "abc").is_none());
        assert!(fill_post_refusal(Some("abc"), Some("xyz"), "xyz").is_none());
    }

    #[test]
    fn an_unchanged_value_that_was_not_the_wanted_one_is_refused() {
        let reason = fill_post_refusal(Some("old"), Some("old"), "new").expect("must be refused");
        assert!(reason.contains("did not change"), "{reason}");
        assert!(fill_post_refusal(None, None, "new").is_none());
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::{click_refusal, ElementState};

    fn state() -> ElementState {
        ElementState {
            tag: "button".to_string(),
            ..ElementState::default()
        }
    }

    #[test]
    fn a_normal_element_is_never_refused() {
        assert!(click_refusal(&state()).is_none());
    }

    #[test]
    fn an_element_without_pointer_events_is_refused() {
        let mut s = state();
        s.pointer_events_none = true;
        let reason = click_refusal(&s).expect("must be refused");
        assert!(reason.contains("pointer events"), "{reason}");
    }

    #[test]
    fn an_inert_element_is_refused() {
        let mut s = state();
        s.inert = true;
        let reason = click_refusal(&s).expect("must be refused");
        assert!(reason.contains("inert"), "{reason}");
    }

    #[test]
    fn an_element_that_is_not_rendered_is_refused() {
        let mut s = state();
        s.not_rendered = true;
        let reason = click_refusal(&s).expect("must be refused");
        assert!(reason.contains("not rendered"), "{reason}");
    }

    #[test]
    fn a_zero_size_element_is_refused() {
        let mut s = state();
        s.zero_size = true;
        let reason = click_refusal(&s).expect("must be refused");
        assert!(reason.contains("no size"), "{reason}");
    }

    #[test]
    fn an_off_screen_element_is_refused_after_the_scroll() {
        // The element is scrolled into view before the click, so the
        // position is judged after the scroll and not before it.
        let mut s = state();
        s.off_screen = true;
        assert!(
            click_refusal(&s).is_none(),
            "the position is judged after the scroll"
        );
        let reason = super::click_geometry_refusal(&s).expect("must be refused");
        assert!(reason.contains("outside the viewport"), "{reason}");
    }

    #[test]
    fn a_covered_element_is_refused() {
        let mut s = state();
        s.covered = true;
        let reason = super::click_geometry_refusal(&s).expect("must be refused");
        assert!(reason.contains("on top"), "{reason}");
    }

    #[test]
    fn a_readonly_element_still_takes_a_click() {
        let mut s = state();
        s.readonly = true;
        assert!(click_refusal(&s).is_none());
    }

    #[test]
    fn an_aria_disabled_element_still_takes_a_click() {
        let mut s = state();
        s.aria_disabled = true;
        assert!(click_refusal(&s).is_none());
    }
}
