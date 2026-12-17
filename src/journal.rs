use anyhow::bail;
use serde_json::Value;

/// A journal field of an incident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalKind {
    /// Internal note, only visible to agents.
    WorkNote,
    /// Additional comment, sent to the customer.
    Comment,
}

impl JournalKind {
    pub fn field(self) -> &'static str {
        match self {
            JournalKind::WorkNote => "work_notes",
            JournalKind::Comment => "comments",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            JournalKind::WorkNote => "Work note (internal)",
            JournalKind::Comment => "Additional comment (visible to the customer)",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalEntry {
    pub kind: JournalKind,
    pub text: String,
}

impl JournalEntry {
    /// Trims the text and rejects empty entries, which ServiceNow would silently ignore.
    pub fn new(kind: JournalKind, text: &str) -> anyhow::Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            bail!("the {} must not be empty", kind.label().to_lowercase());
        }
        Ok(Self {
            kind,
            text: text.to_owned(),
        })
    }

    pub fn body(&self) -> Value {
        serde_json::json!({ self.kind.field(): self.text })
    }
}

/// Indents text as a quoted block for previews.
pub fn quote(text: &str) -> String {
    text.lines()
        .map(|line| format!("    │ {line}").trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_minimal_body_per_kind() {
        let note = JournalEntry::new(JournalKind::WorkNote, "  checked logs \n").unwrap();
        let comment = JournalEntry::new(JournalKind::Comment, "Hello").unwrap();

        assert_eq!(
            note.body(),
            serde_json::json!({"work_notes": "checked logs"})
        );
        assert_eq!(comment.body(), serde_json::json!({"comments": "Hello"}));
        assert!(JournalEntry::new(JournalKind::Comment, " \n ").is_err());
    }

    #[test]
    fn quotes_every_line() {
        assert_eq!(quote("a\n\nb"), "    │ a\n    │\n    │ b");
    }
}
