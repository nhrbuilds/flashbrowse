//! `select(action_id, text)` for native `<select>` and framework comboboxes.
//!
//! A native `<select>` is driven without opening its popup: the option is
//! matched in JavaScript and the value is set directly, because an open native
//! dropdown swallows later input and leaves the tree reporting `expanded`.
//!
//! A framework combobox (`role="combobox"`, `aria-haspopup="listbox"`, or a
//! wrapper around such a control) has no value to set, so it is driven the way
//! a person would: a real click opens the popup, the option list is read from
//! the popup this combobox owns, and the matching option gets a real click.
//! When the popup only appears after typing (React Select, MUI Autocomplete),
//! the wanted text is typed into the control first, without clicking again,
//! because a second click on a toggle-style combobox closes the popup.
//!
//! Matching follows the reference implementations: zero-width characters are
//! stripped, whitespace is trimmed and collapsed, and the option label is
//! compared case-sensitively, with the option `value` as an exact fallback.
//! `input` is dispatched before `change`, and both are `composed` so a listener
//! outside a shadow root still sees them.
//!
//! A miss is an error, not a silent success: the selection is left untouched
//! and the caller is told what was available. A click that did not take effect
//! is an error too, and every failure dismisses the popup and refreshes the
//! action map so the ids the caller holds still describe the page.

use super::select_scripts::{
    CLASSIFY_JS, DESCRIBE_JS, FIND_OPTIONS_JS, FOCUS_INPUT_JS, NATIVE_SELECT_JS,
    SELECT_INPUT_TEXT_JS, VERIFY_JS,
};
use super::*;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct NativeOutcome {
    status: String,
    #[serde(default)]
    values: Vec<String>,
    #[serde(default)]
    available: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OptionRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    label: String,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionScan {
    #[serde(default)]
    count: usize,
    #[serde(default)]
    r#match: Option<OptionRect>,
    #[serde(default)]
    available: Vec<String>,
    #[serde(default)]
    has_input: bool,
    #[serde(default)]
    offset_applied: bool,
}

#[derive(Debug, Deserialize)]
struct ComboboxState {
    #[serde(default)]
    expanded: Option<String>,
    #[serde(default)]
    value: String,
}

/// How long to wait for a framework popup to render its options.
const OPTION_WAIT_MS: u64 = 2_000;
/// How many times to type into a filtering combobox before giving up.
const TYPEAHEAD_ROUNDS: usize = 2;

impl CdpSession {
    /// `select(action_id, text)`: choose an option by visible text or value.
    ///
    /// Native `<select>` elements are driven without opening the popup;
    /// framework comboboxes are opened, searched, and clicked with real input.
    /// Either way the caller gets an error when nothing matched, and the
    /// selection is left untouched in that case.
    pub async fn select(&mut self, action_id: u32, text: &str) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        let object_id = self.resolve_object(action_id, &dom_sid, backend).await?;
        let kind = self
            .call_on_element(&dom_sid, &object_id, CLASSIFY_JS, Vec::new())
            .await?;
        let outcome = match kind.as_str() {
            "native" => {
                self.select_native(action_id, &dom_sid, &object_id, text)
                    .await
            }
            "combobox" => {
                self.select_from_combobox(action_id, backend, &dom_sid, owner, out_of_process, text)
                    .await
            }
            _ => Err(CoreError::NotACombobox {
                action_id,
                found: self.describe_element(&dom_sid, &object_id).await,
            }),
        };
        if let Err(error) = outcome {
            // A failed attempt may have opened a popup or typed into the
            // control, so the ids the caller holds no longer describe the page.
            self.abandon_select().await;
            return Err(error);
        }
        self.post_action_settle(Duration::from_millis(200)).await?;
        // A `change` handler can navigate, so the tree must not keep the old
        // title and URL.
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// Dismiss whatever the failed attempt left open and refresh the ids.
    ///
    /// Best effort by design: the original error is what the caller needs, so
    /// a failure here is logged rather than replacing it. Escape only closes a
    /// popup whose page handles Escape, which every real framework combobox
    /// does; the guarantee that always holds is the rebuild below, which leaves
    /// the action map describing the page as it actually is.
    async fn abandon_select(&mut self) {
        let down = escape_event();
        let mut up = down.clone();
        up.type_ = "keyUp".to_string();
        for event in [down, up] {
            if let Err(error) =
                input::dispatch_key_event(&self.client, &self.session_id, &event).await
            {
                tracing::debug!(target: "flashbrowse_core::session", %error, "could not dismiss the popup after a failed select");
                break;
            }
        }
        if let Err(error) = self.rebuild_tree().await {
            tracing::warn!(target: "flashbrowse_core::session", %error, "could not rebuild the tree after a failed select");
            self.invalidate_tree();
        }
    }

    async fn resolve_object(
        &self,
        action_id: u32,
        dom_sid: &str,
        backend: i64,
    ) -> Result<String, CoreError> {
        let resolved = dom::resolve_node(&self.client, dom_sid, backend).await?;
        resolved
            .object
            .object_id
            .ok_or(CoreError::NoBackendId(action_id))
    }

    async fn select_native(
        &self,
        action_id: u32,
        dom_sid: &str,
        object_id: &str,
        text: &str,
    ) -> Result<(), CoreError> {
        let raw = self
            .call_on_element(
                dom_sid,
                object_id,
                NATIVE_SELECT_JS,
                vec![Value::String(text.to_string())],
            )
            .await?;
        let outcome: NativeOutcome = serde_json::from_str(&raw).map_err(|error| {
            CoreError::SelectFailed(format!("could not read the select outcome: {error}"))
        })?;
        match outcome.status.as_str() {
            "ok" => {
                tracing::debug!(target: "flashbrowse_core::session", action_id, ?outcome.values, "select applied");
                Ok(())
            }
            "no-match" => Err(CoreError::SelectNoMatch {
                action_id,
                wanted: text.to_string(),
                available: outcome.available.join(", "),
            }),
            other => Err(CoreError::SelectFailed(format!(
                "unexpected select outcome '{other}'"
            ))),
        }
    }

    async fn select_from_combobox(
        &self,
        action_id: u32,
        backend: i64,
        dom_sid: &str,
        owner: Option<i64>,
        out_of_process: bool,
        text: &str,
    ) -> Result<(), CoreError> {
        // Open the popup with a real click: framework comboboxes listen for
        // pointer events, and a synthetic `click` is not always enough.
        self.click_at_backend(dom_sid, owner, out_of_process, backend)
            .await?;
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(Duration::from_millis(OPTION_WAIT_MS))
                .unwrap_or(now)
        };
        let mut typed_rounds = 0usize;
        // The first scan is the only one that describes what the popup offered
        // before any typing narrowed it, so it is what a no-match reports.
        let mut first_available: Option<Vec<String>> = None;
        loop {
            let object_id = self.resolve_object(action_id, dom_sid, backend).await?;
            let scan = self.scan_options(dom_sid, &object_id, text, true).await?;
            if first_available.is_none() {
                first_available = Some(scan.available.clone());
            }
            if let Some(hit) = scan.r#match {
                let before = self.combobox_state(dom_sid, &object_id).await;
                self.click_option(owner, &hit, scan.offset_applied).await?;
                return self
                    .confirm_selection(dom_sid, &object_id, text, before)
                    .await;
            }
            if scan.has_input && typed_rounds < TYPEAHEAD_ROUNDS {
                // Either the popup only renders after typing (React Select, MUI
                // Autocomplete) or the wanted option is filtered out. Type the
                // wanted text and look again, without clicking: the popup is
                // already open and a second click would close it.
                typed_rounds = typed_rounds.saturating_add(1);
                self.type_into_combobox(dom_sid, &object_id, text).await?;
                continue;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::SelectNoMatch {
                    action_id,
                    wanted: text.to_string(),
                    available: first_available.unwrap_or_default().join(", "),
                });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Poll the popup until it renders options, then return what it holds.
    ///
    /// `apply_frame_offset` asks the script to walk its own frame chain, which
    /// Chrome needs because `Input.dispatchMouseEvent` coordinates are in the
    /// top frame's viewport.
    async fn scan_options(
        &self,
        dom_sid: &str,
        object_id: &str,
        text: &str,
        apply_frame_offset: bool,
    ) -> Result<OptionScan, CoreError> {
        let raw = self
            .call_on_element(
                dom_sid,
                object_id,
                FIND_OPTIONS_JS,
                vec![
                    Value::String(text.to_string()),
                    Value::Bool(apply_frame_offset),
                ],
            )
            .await?;
        let scan: OptionScan = serde_json::from_str(&raw).map_err(|error| {
            CoreError::SelectFailed(format!("could not read the option list: {error}"))
        })?;
        tracing::debug!(target: "flashbrowse_core::session", options = scan.count, "scanned a combobox popup");
        Ok(scan)
    }

    /// The combobox state used to tell a real selection from a missed click.
    async fn combobox_state(&self, dom_sid: &str, object_id: &str) -> Option<ComboboxState> {
        let raw = self
            .call_on_element(dom_sid, object_id, VERIFY_JS, Vec::new())
            .await
            .ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Real mouse click on an option rectangle.
    ///
    /// `offset_applied` says the page script already walked its own frame
    /// chain, which it can only do for a same-origin frame. A cross-origin
    /// frame cannot be walked from inside, so the owner frame offset is added
    /// here. Adding both would double-count.
    ///
    /// This rectangle always comes from in-page `getBoundingClientRect`, so it
    /// is frame-local whether the frame is in-process or not, and the offset is
    /// needed either way.
    async fn click_option(
        &self,
        owner: Option<i64>,
        hit: &OptionRect,
        offset_applied: bool,
    ) -> Result<(), CoreError> {
        let (ox, oy) = if offset_applied {
            (0.0, 0.0)
        } else {
            self.frame_offset(owner).await
        };
        let x = hit.x + (hit.width / 2.0) + ox;
        let y = hit.y + (hit.height / 2.0) + oy;
        tracing::debug!(target: "flashbrowse_core::session", label = %hit.label, value = %hit.value, x, y, "clicking a combobox option");
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            input::dispatch_mouse_event(
                &self.client,
                &self.session_id,
                &input::DispatchMouseEventParams {
                    type_: ty.to_string(),
                    x,
                    y,
                    button: Some("left".to_string()),
                    buttons: None,
                    click_count: Some(1),
                    delta_x: None,
                    delta_y: None,
                    modifiers: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Prove the click took effect instead of reporting a silent success.
    ///
    /// A popup that closed, or a value that changed, is proof. When neither
    /// happened the option is looked up again: a selection that removed it from
    /// the popup worked, and one that left it there did not.
    async fn confirm_selection(
        &self,
        dom_sid: &str,
        object_id: &str,
        text: &str,
        before: Option<ComboboxState>,
    ) -> Result<(), CoreError> {
        let Some(after) = self.combobox_state(dom_sid, object_id).await else {
            return Err(CoreError::SelectFailed(
                "could not read the combobox state after clicking the option".to_string(),
            ));
        };
        let closed = after.expanded.as_deref() != Some("true");
        let changed = before.as_ref().is_some_and(|b| b.value != after.value);
        tracing::debug!(target: "flashbrowse_core::session", expanded = ?after.expanded, value = %after.value, "combobox state after selecting an option");
        if closed || changed {
            return Ok(());
        }
        let rescan = self.scan_options(dom_sid, object_id, text, true).await?;
        if rescan.r#match.is_none() {
            return Ok(());
        }
        Err(CoreError::SelectFailed(format!(
            "the option click did not take effect: the popup is still open, the combobox value is still {:?}, and the option is still listed",
            after.value
        )))
    }

    /// Focus the editable control and type, without clicking.
    async fn type_into_combobox(
        &self,
        dom_sid: &str,
        object_id: &str,
        text: &str,
    ) -> Result<(), CoreError> {
        let focused = self
            .call_on_element(dom_sid, object_id, FOCUS_INPUT_JS, Vec::new())
            .await?;
        if focused != "ok" {
            return Err(CoreError::SelectFailed(
                "the combobox has no editable input to type into".to_string(),
            ));
        }
        // The text that follows replaces the selection. The selection is
        // made on the input itself, because the keyboard shortcut that
        // selects all is the platform's own and Chrome does not recognise
        // it on every platform. The shortcut is the fallback.
        let selected = self
            .call_on_element(dom_sid, object_id, SELECT_INPUT_TEXT_JS, Vec::new())
            .await
            .unwrap_or_default();
        if selected != "ok" {
            for ev in crate::actions::fill::select_all_events()
                .into_iter()
                .chain(crate::actions::fill::backspace_events())
            {
                input::dispatch_key_event(&self.client, &self.session_id, &ev).await?;
            }
        }
        input::insert_text(&self.client, &self.session_id, text).await?;
        Ok(())
    }

    /// Run a function against a resolved element and return its JSON string.
    async fn call_on_element(
        &self,
        dom_sid: &str,
        object_id: &str,
        function_declaration: &str,
        args: Vec<Value>,
    ) -> Result<String, CoreError> {
        let resp =
            runtime::call_function_on(&self.client, dom_sid, object_id, function_declaration, args)
                .await?;
        if let Some(details) = resp.exception_details {
            return Err(CoreError::SelectFailed(format!(
                "page script failed: {}",
                exception_text(&details)
            )));
        }
        resp.result
            .value
            .as_ref()
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                CoreError::SelectFailed("page script returned no string result".to_string())
            })
    }

    /// A short description of what the target actually is, for the error.
    async fn describe_element(&self, dom_sid: &str, object_id: &str) -> String {
        self.call_on_element(dom_sid, object_id, DESCRIBE_JS, Vec::new())
            .await
            .unwrap_or_else(|_| "unknown".to_string())
    }
}

/// The readable part of a CDP `exceptionDetails` blob.
pub(super) fn exception_text(details: &Value) -> String {
    for key in ["exception", "text"] {
        if let Some(value) = details.get(key) {
            if let Some(text) = value.as_str() {
                if !text.is_empty() {
                    return text.to_string();
                }
            }
            if let Some(description) = value.get("description").and_then(Value::as_str) {
                if !description.is_empty() {
                    return description.to_string();
                }
            }
        }
    }
    details.to_string()
}
