//! Tool replies: plain text plus an `isError` flag, and the unknown-parameter note.

use std::collections::HashMap;

use rmcp::handler::server::tool::IntoCallToolResult;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};
use serde::Deserialize;
use serde_json::Value;

/// A text reply. Text starting with `error:` is flagged `isError` so clients and
/// models can tell failures from successes without parsing the text.
pub struct Reply {
    text: String,
    is_error: bool,
}

impl Reply {
    /// Append the `ignored:` line for step-level unknown fields (1-based step numbers).
    pub fn with_step_note(mut self, note: Option<String>) -> Self {
        if let Some(n) = note {
            self.text.push('\n');
            self.text.push_str(&n);
        }
        self
    }

    /// Append one `ignored: a, b` line for parameters the tool does not have.
    pub fn with_ignored(mut self, extra: &Extra) -> Self {
        if let Some(note) = extra.note() {
            self.text.push('\n');
            self.text.push_str(&note);
        }
        self
    }
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        let is_error = text.starts_with("error:");
        Reply { text, is_error }
    }
}

impl IntoCallToolResult for Reply {
    fn into_call_tool_result(self) -> Result<CallToolResponse, rmcp::ErrorData> {
        let blocks = vec![ContentBlock::text(self.text)];
        let res = if self.is_error { CallToolResult::error(blocks) } else { CallToolResult::success(blocks) };
        Ok(res.into())
    }
}

/// Captures parameters a tool does not declare. Hidden from the schema so
/// `tools/list` does not grow; surfaced as an `ignored:` line in the reply.
#[derive(Deserialize, Default)]
#[serde(transparent)]
pub struct Extra(HashMap<String, Value>);

impl Extra {
    /// `ignored in steps: 2:bogus, 3:foo` for the steps that carry unknown fields.
    pub fn steps_note<'a>(items: impl Iterator<Item = &'a Extra>) -> Option<String> {
        let mut parts = Vec::new();
        for (i, e) in items.enumerate() {
            let mut keys: Vec<&str> = e.0.keys().map(String::as_str).collect();
            keys.sort_unstable();
            parts.extend(keys.into_iter().map(|k| format!("{}:{k}", i + 1)));
        }
        (!parts.is_empty()).then(|| format!("ignored in steps: {}", parts.join(", ")))
    }

    pub fn note(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let mut keys: Vec<&str> = self.0.keys().map(String::as_str).collect();
        keys.sort_unstable();
        Some(format!("ignored: {}", keys.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_prefix_sets_flag() {
        assert!(Reply::from("error: boom".to_string()).is_error);
        assert!(!Reply::from("ok".to_string()).is_error);
    }

    #[test]
    fn extra_note_lists_sorted_keys() {
        let e: Extra = serde_json::from_str(r#"{"zeta":1,"alpha":2}"#).unwrap();
        assert_eq!(e.note().as_deref(), Some("ignored: alpha, zeta"));
        assert!(Extra::default().note().is_none());
    }

    #[test]
    fn steps_note_numbers_steps_from_one() {
        let a: Extra = serde_json::from_str("{}").unwrap();
        let b: Extra = serde_json::from_str(r#"{"bogus":1}"#).unwrap();
        assert_eq!(Extra::steps_note([&a, &b].into_iter()).as_deref(), Some("ignored in steps: 2:bogus"));
        assert!(Extra::steps_note([&a].into_iter()).is_none());
    }

    #[test]
    fn with_ignored_appends_line() {
        let e: Extra = serde_json::from_str(r#"{"bogus":1}"#).unwrap();
        let r = Reply::from("hi".to_string()).with_ignored(&e);
        assert_eq!(r.text, "hi\nignored: bogus");
    }
}
