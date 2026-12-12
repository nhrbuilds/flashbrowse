//! The arguments of one tool call, readable only by a key the tool declares.
//!
//! `validate_tool_arguments` checks the keys a tool's `inputSchema` declares
//! and nothing else. A key a handler read without declaring it was invisible
//! to a caller and could never be refused, which is how `http_auth` shipped.
//! Every read goes through [`Args`], and its fields are private to this
//! module, so a handler cannot reach the raw JSON: a read of an undeclared
//! key panics in a debug build and fails the call with an internal error
//! naming the key in a release build.

use crate::protocol::McpError;
use serde_json::{Map, Value};

/// Keys whose value is never echoed in an error message.
///
/// A wrong type is reported with its JSON shape alone for these, so a
/// password typed into the wrong field cannot end up in a transcript.
const WITHHELD_KEYS: &[&str] = &["password", "username", "http_auth", "value", "headers"];

/// The longest rendering of a value an error message carries.
const MAX_ECHO_CHARS: usize = 60;

/// The arguments of one call, or one object nested in them.
#[derive(Clone, Debug)]
pub(in crate::tools) struct Args<'a> {
    tool: &'a str,
    path: String,
    value: &'a Value,
    schema: &'a Value,
}

impl<'a> Args<'a> {
    /// The top-level arguments of a call to `tool`, read against its schema.
    pub(in crate::tools) fn of(tool: &'a str, value: &'a Value) -> Self {
        Self {
            tool,
            path: String::new(),
            value,
            schema: super::tool_schema(tool),
        }
    }

    /// The name of a key as a caller wrote it, with the objects around it.
    pub(in crate::tools) fn name(&self, key: &str) -> String {
        format!("{}{key}", self.path)
    }

    /// The schema of a key, which must be declared.
    fn declared(&self, key: &str) -> Result<&'a Value, McpError> {
        if let Some(schema) = self.schema.get("properties").and_then(|p| p.get(key)) {
            return Ok(schema);
        }
        let message = format!(
            "{} reads argument '{}', which its inputSchema does not declare",
            self.tool,
            self.name(key)
        );
        debug_assert!(false, "{message}");
        Err(McpError::Internal(message))
    }

    /// The raw value of a declared key, `null` included.
    pub(in crate::tools) fn get(&self, key: &str) -> Result<Option<&'a Value>, McpError> {
        self.declared(key)?;
        Ok(self.value.get(key))
    }

    /// Whether a declared key carries a value other than `null`.
    pub(in crate::tools) fn has(&self, key: &str) -> Result<bool, McpError> {
        Ok(self.get(key)?.is_some_and(|value| !value.is_null()))
    }

    /// The keys the caller sent, declared or not.
    pub(in crate::tools) fn sent_keys(&self) -> impl Iterator<Item = &'a String> {
        self.value.as_object().into_iter().flat_map(Map::keys)
    }

    /// An invalid-params error for a value of the wrong type, naming the key
    /// and what was sent.
    pub(in crate::tools) fn wrong_type(&self, key: &str, expected: &str, got: &Value) -> McpError {
        McpError::InvalidParams(format!(
            "'{}' must be {expected}, got {}",
            self.name(key),
            describe_value(key, got)
        ))
    }

    /// The object a declared key holds, read against its own schema.
    ///
    /// Absent means "leave this alone". A `null` is refused: the caller named
    /// the key, so a null is a mistake worth naming instead of a no-op.
    pub(in crate::tools) fn object(&self, key: &str) -> Result<Option<Args<'a>>, McpError> {
        let schema = self.declared(key)?;
        match self.value.get(key) {
            None => Ok(None),
            Some(Value::Null) => Err(McpError::InvalidParams(format!(
                "'{}' must be an object; omit the key instead of passing null",
                self.name(key)
            ))),
            Some(value @ Value::Object(_)) => Ok(Some(Args {
                tool: self.tool,
                path: format!("{}.", self.name(key)),
                value,
                schema,
            })),
            Some(other) => Err(self.wrong_type(key, "an object", other)),
        }
    }

    /// The objects of a declared array, each read against the item schema.
    pub(in crate::tools) fn items(&self, key: &str) -> Result<Option<Vec<Args<'a>>>, McpError> {
        let schema = self.declared(key)?;
        let item_schema = schema.get("items").unwrap_or(&Value::Null);
        let values = match self.value.get(key) {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Array(values)) => values,
            Some(other) => return Err(self.wrong_type(key, "an array", other)),
        };
        let mut items = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            let name = format!("{}[{index}]", self.name(key));
            if !value.is_object() {
                return Err(McpError::InvalidParams(format!(
                    "'{name}' must be an object, got {}",
                    describe_value(key, value)
                )));
            }
            items.push(Args {
                tool: self.tool,
                path: format!("{name}."),
                value,
                schema: item_schema,
            });
        }
        Ok(Some(items))
    }

    /// The strings of a declared array of strings.
    pub(in crate::tools) fn strings(&self, key: &str) -> Result<Option<Vec<String>>, McpError> {
        let values = match self.get(key)? {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Array(values)) => values,
            Some(other) => return Err(self.wrong_type(key, "an array of strings", other)),
        };
        values
            .iter()
            .enumerate()
            .map(|(index, value)| match value {
                Value::String(text) => Ok(text.clone()),
                other => Err(McpError::InvalidParams(format!(
                    "'{}[{index}]' must be a string, got {}",
                    self.name(key),
                    describe_value(key, other)
                ))),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// The free-form object a declared key holds, such as a header map.
    pub(in crate::tools) fn map(
        &self,
        key: &str,
    ) -> Result<Option<&'a Map<String, Value>>, McpError> {
        match self.get(key)? {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(map)) => Ok(Some(map)),
            Some(other) => Err(self.wrong_type(key, "an object", other)),
        }
    }
}

/// What a caller sent, for an error message.
///
/// The JSON shape always, and the value itself unless the key can carry a
/// secret. A long value is cut, so an error never carries a whole document.
pub(in crate::tools) fn describe_value(key: &str, value: &Value) -> String {
    let kind = match value {
        Value::Null => return "null".to_string(),
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    };
    let leaf = key.rsplit(['.', '[']).next().unwrap_or(key);
    if WITHHELD_KEYS.contains(&leaf) {
        return format!("{kind} (value withheld)");
    }
    let rendered = value.to_string();
    if rendered.chars().count() > MAX_ECHO_CHARS {
        let cut: String = rendered.chars().take(MAX_ECHO_CHARS).collect();
        format!("{kind} {cut}...")
    } else {
        format!("{kind} {rendered}")
    }
}
