use std::collections::HashMap;

use anyhow::bail;
use serde_json::Value;

use crate::activity::{ActivityEntry, ActivityKind};
use crate::description::description_markdown;
use crate::ticket::{Reference, Ticket, TicketKind};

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

/// Ticket context for the editor: metadata, description, and the conversation newest first.
pub fn editor_context(
    kind: TicketKind,
    ticket: &Ticket,
    entries: &[ActivityEntry],
) -> Vec<(&'static str, String)> {
    let reference = |reference: &Option<Reference>, missing: &str| {
        reference
            .as_ref()
            .map_or_else(|| missing.to_owned(), |r| r.display_value.clone())
    };
    let mut context = vec![
        ("state", ticket.state.clone()),
        ("priority", ticket.priority.clone()),
    ];
    if kind.has_caller() {
        context.push(("caller", reference(&ticket.caller_id, "-")));
    }
    context.extend([
        ("assigned_to", reference(&ticket.assigned_to, "Unassigned")),
        (
            "assignment_group",
            reference(&ticket.assignment_group, "Unassigned"),
        ),
    ]);
    if let Some(description) = description_markdown(
        ticket.description_html(kind),
        ticket.description_plain(kind),
        &HashMap::new(),
    ) {
        context.push(("description", description));
    }
    let timeline: Vec<String> = entries
        .iter()
        .rev()
        .filter_map(|entry| {
            let (label, text) = match &entry.kind {
                ActivityKind::WorkNote { text } => ("Work note", text),
                ActivityKind::Comment { text } => ("Comment", text),
                _ => return None,
            };
            let mut block = format!("{} · {} · {label}", entry.created_on, entry.author);
            for line in text.trim().lines() {
                block.push('\n');
                if !line.trim().is_empty() {
                    block.push_str("  ");
                    block.push_str(line);
                }
            }
            Some(block)
        })
        .collect();
    if !timeline.is_empty() {
        context.push(("timeline", timeline.join("\n\n")));
    }
    context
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
