//! The dialog shim of an engine that can neither report nor answer a prompt.
//!
//! Ladybird opens a JavaScript prompt and then answers no command about it:
//! it emits no `browsingContext.userPromptOpened` event and does not implement
//! `browsingContext.handleUserPrompt`, so an open alert blocks the navigation,
//! the input dispatch and every later command of the session. Gating cannot
//! happen before the fact, because the page decides when the prompt opens.
//!
//! The shim is a preload script that replaces `alert`, `confirm` and `prompt`,
//! answers them from the session policy (or from the decision a caller armed
//! for the next dialog) and records every call. Nothing ever opens, so nothing
//! can wedge the session. The deviation from a real prompt is stated in
//! `docs/ladybird.md`: the page's own dialog functions are replaced, and a
//! dialog raised inside a frame is answered in that frame but not reported.

use super::*;
use crate::capabilities::DialogSupport;

/// The page-side record of the dialogs the shim answered.
const STORE: &str = "window.__flashbrowseDialogs";
/// The page-side decision for the next dialog, set by `arm_dialog_override`.
const NEXT_DIALOG: &str = "window.__flashbrowseNextDialog";

/// Reads the recorded dialogs and empties the store.
///
/// The store is emptied in place: the shim keeps a reference to the array it
/// created, so replacing the global would leave later dialogs recorded in an
/// array nothing reads.
const READ_EXPRESSION: &str = "(() => { const d = window.__flashbrowseDialogs; if (!d || !d.length) { return ''; } const text = JSON.stringify(d); d.length = 0; return text; })()";

/// One dialog the shim answered.
#[derive(Debug, serde::Deserialize)]
struct RecordedDialog {
    #[serde(rename = "type")]
    dialog_type: String,
    message: String,
    #[serde(default)]
    accepted: bool,
}

/// The shim body: the policy is baked in, because a preload script runs in
/// every document of the session and cannot be told a new policy later.
fn shim_body(policy: DialogPolicy) -> String {
    let (alert, confirm, prompt) = match policy {
        // Alerts are accepted; confirms and prompts are dismissed, so a page
        // that asks before doing something destructive does not do it.
        DialogPolicy::SafeDefault => (true, false, false),
        DialogPolicy::AcceptAll => (true, true, true),
        DialogPolicy::DismissAll => (false, false, false),
    };
    format!(
        r#"if (!{STORE}) {{
  {STORE} = [];
  const policy = {{ alert: {alert}, confirm: {confirm}, prompt: {prompt} }};
  const record = (type, message, defaultValue, returned, accepted) => {{
    const store = {STORE};
    if (!Array.isArray(store)) {{ return; }}
    store.push({{
      type: type,
      message: message == null ? '' : String(message),
      defaultValue: defaultValue == null ? null : String(defaultValue),
      returned: returned === undefined ? null : returned,
      accepted: accepted
    }});
    if (store.length > 200) {{ store.shift(); }}
  }};
  const decide = (type) => {{
    const next = {NEXT_DIALOG};
    if (next) {{
      {NEXT_DIALOG} = null;
      return {{ accepted: Boolean(next.accept), text: next.promptText == null ? null : String(next.promptText) }};
    }}
    return {{ accepted: Boolean(policy[type]), text: null }};
  }};
  window.alert = function (message) {{
    const decision = decide('alert');
    record('alert', message, null, null, decision.accepted);
  }};
  window.confirm = function (message) {{
    const decision = decide('confirm');
    record('confirm', message, null, decision.accepted, decision.accepted);
    return decision.accepted;
  }};
  window.prompt = function (message, defaultValue) {{
    const decision = decide('prompt');
    const fallback = defaultValue == null ? '' : String(defaultValue);
    const value = decision.accepted ? (decision.text == null ? fallback : decision.text) : null;
    record('prompt', message, defaultValue, value, decision.accepted);
    return value;
  }};
}}"#
    )
}

/// Install the shim for every document of a session.
///
/// A free function rather than a method: it runs while the session is still
/// being built, before the session value exists.
pub(super) async fn install_dialog_shim(
    client: &Arc<BidiClient>,
    context_id: &str,
    policy: DialogPolicy,
) -> Result<(), CoreError> {
    let body = shim_body(policy);
    let preload = format!("() => {{ {body} }}");
    script::add_preload_script_with_timeout(client, &preload, None, STARTUP_TIMEOUT).await?;
    // The document that was already loaded when this session attached keeps
    // its own functions until its next navigation, so the shim is installed in
    // it as well. A failure here is not fatal: the next navigation installs it
    // again.
    let current = format!("(() => {{ {body} }})()");
    if let Err(error) = script::evaluate(client, context_id, &current, false).await {
        tracing::debug!(%error, "could not install the dialog shim in the current document");
    }
    Ok(())
}

impl BidiSession {
    /// Push the decision a caller armed for the next dialog into the page.
    ///
    /// Called before a gesture that can raise a dialog, because the page has
    /// to know the decision when the prompt opens, not afterwards.
    pub(in crate::session) async fn arm_dialog_override(&self) {
        if self.capabilities.dialogs() != DialogSupport::PreloadShim {
            return;
        }
        let decision = self
            .dialog_state
            .lock()
            .ok()
            .and_then(|state| state.override_decision.clone());
        let Some((accept, prompt_text)) = decision else {
            return;
        };
        let text = match prompt_text {
            Some(text) => serde_json::to_string(&text).unwrap_or_else(|_| "null".to_string()),
            None => "null".to_string(),
        };
        let expression =
            format!("{NEXT_DIALOG} = {{ accept: {accept}, promptText: {text} }}; true");
        if let Err(error) =
            script::evaluate(&self.client, &self.context_id, &expression, false).await
        {
            tracing::warn!(%error, "could not arm the dialog decision in the page");
        }
    }

    /// Read the dialogs the shim answered and record the last one.
    ///
    /// The recording is what `take_dialog_info` reports, so a caller sees the
    /// dialog it just handled the way it sees a native one.
    pub(in crate::session) async fn collect_dialogs(&self) {
        if self.capabilities.dialogs() != DialogSupport::PreloadShim {
            return;
        }
        let Ok(result) =
            script::evaluate(&self.client, &self.context_id, READ_EXPRESSION, false).await
        else {
            return;
        };
        let Some(text) = result.value.as_str() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let Ok(recorded) = serde_json::from_str::<Vec<RecordedDialog>>(text) else {
            return;
        };
        let Some(last) = recorded.last() else {
            return;
        };
        tracing::info!(
            target: "flashbrowse_core::session",
            count = recorded.len(),
            dialog_type = %last.dialog_type,
            "JavaScript dialogs were answered by the shim"
        );
        if let Ok(mut state) = self.dialog_state.lock() {
            state.last_dialog = Some(DialogInfo {
                dialog_type: last.dialog_type.clone(),
                message: last.message.clone(),
                accepted: last.accepted,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::shim_body;
    use crate::session::DialogPolicy;

    #[test]
    fn the_policy_of_the_shim_matches_the_session_policy() {
        let safe = shim_body(DialogPolicy::SafeDefault);
        assert!(
            safe.contains("alert: true, confirm: false, prompt: false"),
            "{safe}"
        );
        let accept = shim_body(DialogPolicy::AcceptAll);
        assert!(
            accept.contains("alert: true, confirm: true, prompt: true"),
            "{accept}"
        );
        let dismiss = shim_body(DialogPolicy::DismissAll);
        assert!(
            dismiss.contains("alert: false, confirm: false, prompt: false"),
            "{dismiss}"
        );
    }

    #[test]
    fn the_shim_is_installed_once_per_document() {
        let body = shim_body(DialogPolicy::SafeDefault);
        assert!(
            body.starts_with("if (!window.__flashbrowseDialogs)"),
            "{body}"
        );
    }
}
