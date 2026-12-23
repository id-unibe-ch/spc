use std::collections::HashMap;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::description::description_markdown;
use crate::images::{ImageLocation, ImageRef, description_markers};
use crate::markdown::{Document, Entry, Tone, escape_plain};
use crate::ticket::nullable_string;

const FIELD_CHANGES_ELEMENT: &str = "$$field_changes$$";
const WORK_NOTES_LABEL: &str = "Work notes";
const COMMENTS_LABEL: &str = "Additional comments";
/// Longest field change value shown in the timeline.
const MAX_CHANGE_VALUE: usize = 300;

/// One entry of the incident timeline (oldest first).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ActivityEntry {
    /// Timestamp as displayed by the portal (user's timezone and format).
    pub created_on: String,
    pub author: String,
    #[serde(flatten)]
    pub kind: ActivityKind,
    /// Raw `sys_created_on` (UTC, sortable); empty for journal fallback entries.
    #[serde(skip)]
    pub sort_key: String,
    /// Journal HTML the text was converted from; re-rendered with image markers.
    #[serde(skip)]
    pub html: Option<String>,
    /// The portal cut the journal value short.
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl ActivityEntry {
    fn new(created_on: String, author: String, kind: ActivityKind) -> Self {
        Self {
            created_on,
            author,
            kind,
            sort_key: String::new(),
            html: None,
            truncated: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActivityKind {
    /// Internal note, only visible to technicians.
    WorkNote {
        text: String,
    },
    /// Customer-visible comment.
    Comment {
        text: String,
    },
    FieldChanges {
        changes: Vec<FieldChange>,
    },
    Attachment {
        file_name: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        sys_id: String,
    },
    /// A notification sent or a mail received for the record (`sys_email`).
    Email {
        direction: EmailDirection,
        subject: String,
        recipients: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        copied: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailDirection {
    Sent,
    Received,
    /// Waiting in the outbox.
    Queued,
    Failed,
}

impl EmailDirection {
    /// Maps `sys_email.type`; ignored and draft mails are not shown.
    fn from_type(value: &str) -> Option<Self> {
        match value {
            "sent" => Some(Self::Sent),
            "received" => Some(Self::Received),
            "send-ready" => Some(Self::Queued),
            "send-failed" => Some(Self::Failed),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Sent => "Email sent",
            Self::Received => "Email received",
            Self::Queued => "Email queued",
            Self::Failed => "Email failed",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub old_value: String,
    pub new_value: String,
}

/// Which timeline entries `show` and the TUI detail present.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ActivityView {
    /// Comments, work notes, and attachments.
    #[default]
    Conversation,
    /// Everything, including field changes and emails.
    Full,
}

impl ActivityView {
    pub fn includes(self, kind: &ActivityKind) -> bool {
        match self {
            Self::Full => true,
            Self::Conversation => matches!(
                kind,
                ActivityKind::WorkNote { .. }
                    | ActivityKind::Comment { .. }
                    | ActivityKind::Attachment { .. }
            ),
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Conversation => Self::Full,
            Self::Full => Self::Conversation,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Conversation => "Conversation",
            Self::Full => "Activity",
        }
    }
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(default, deserialize_with = "nullable_string")]
    element: String,
    #[serde(default, deserialize_with = "nullable_string")]
    sys_created_on: String,
    #[serde(default, deserialize_with = "nullable_string")]
    sys_created_on_adjusted: String,
    #[serde(default, deserialize_with = "nullable_string")]
    name: String,
    #[serde(default, deserialize_with = "nullable_string")]
    login_name: String,
    #[serde(default, deserialize_with = "nullable_string")]
    value: String,
    #[serde(default)]
    contains_code: Value,
    #[serde(default)]
    is_truncated: Value,
    #[serde(default)]
    change_entries: Vec<RawChange>,
    #[serde(default)]
    attachment: Option<RawAttachment>,
}

#[derive(Deserialize)]
struct RawChange {
    #[serde(default, deserialize_with = "nullable_string")]
    field_label: String,
    #[serde(default, deserialize_with = "nullable_string")]
    element: String,
    #[serde(default, deserialize_with = "nullable_string")]
    old_value: String,
    #[serde(default, deserialize_with = "nullable_string")]
    value: String,
    #[serde(default = "default_true")]
    show_in_ui: bool,
}

#[derive(Deserialize)]
struct RawAttachment {
    #[serde(default, deserialize_with = "nullable_string")]
    file_name: String,
    #[serde(default, deserialize_with = "nullable_string")]
    sys_id: String,
}

fn default_true() -> bool {
    true
}

fn flag(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::String(flag) => flag.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Extracts the activity stream of `sys_id` from a Service Portal page response.
/// Returns `None` if the page contains no matching stream (e.g. other portal layout).
pub fn parse_portal_stream(
    body: &[u8],
    sys_id: &str,
) -> anyhow::Result<Option<Vec<ActivityEntry>>> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed page")?;
    let Some(entries) = find_stream_entries(&page, sys_id) else {
        return Ok(None);
    };
    let mut entries: Vec<ActivityEntry> = entries
        .iter()
        .filter_map(|entry| serde_json::from_value::<RawEntry>(entry.clone()).ok())
        .filter_map(convert)
        .collect();
    // Stable sort keeps the portal's order (note before its changes) for equal timestamps.
    entries.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    Ok(Some(entries))
}

fn find_stream_entries<'a>(value: &'a Value, sys_id: &str) -> Option<&'a Vec<Value>> {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(stream)) = map.get("stream")
                && stream.get("sys_id").and_then(Value::as_str) == Some(sys_id)
                && let Some(Value::Array(entries)) = stream.get("entries")
            {
                return Some(entries);
            }
            map.values()
                .find_map(|value| find_stream_entries(value, sys_id))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_stream_entries(value, sys_id)),
        _ => None,
    }
}

fn convert(raw: RawEntry) -> Option<ActivityEntry> {
    let author = if raw.name.is_empty() {
        raw.login_name
    } else {
        raw.name
    };
    let created_on = if raw.sys_created_on_adjusted.is_empty() {
        raw.sys_created_on.clone()
    } else {
        raw.sys_created_on_adjusted
    };
    let mut html = None;
    let kind = match raw.element.as_str() {
        "work_notes" | "comments" => {
            let journal = journal_text(&raw.value, flag(&raw.contains_code))?;
            html = journal.html;
            if raw.element == "work_notes" {
                ActivityKind::WorkNote { text: journal.text }
            } else {
                ActivityKind::Comment { text: journal.text }
            }
        }
        FIELD_CHANGES_ELEMENT => {
            let changes: Vec<FieldChange> = raw
                .change_entries
                .into_iter()
                .filter(|change| change.show_in_ui)
                .map(|change| FieldChange {
                    field: if change.field_label.is_empty() {
                        change.element
                    } else {
                        change.field_label
                    },
                    old_value: change.old_value,
                    new_value: change.value,
                })
                .collect();
            if changes.is_empty() {
                return None;
            }
            ActivityKind::FieldChanges { changes }
        }
        "attachment" => {
            let attachment = raw.attachment?;
            ActivityKind::Attachment {
                file_name: attachment.file_name,
                sys_id: attachment.sys_id,
            }
        }
        _ => return None,
    };
    Some(ActivityEntry {
        sort_key: raw.sys_created_on,
        html,
        truncated: flag(&raw.is_truncated),
        ..ActivityEntry::new(created_on, author, kind)
    })
}

struct JournalText {
    text: String,
    html: Option<String>,
}

/// Journal values flagged as code (or wrapped in `[code]`) contain HTML.
fn journal_text(value: &str, contains_code: bool) -> Option<JournalText> {
    let value = value.trim();
    let unwrapped = value
        .strip_prefix("[code]")
        .and_then(|value| value.strip_suffix("[/code]"));
    let (html, plain) = match unwrapped {
        Some(html) => (html, ""),
        None if contains_code => (value, value),
        None => {
            return (!value.is_empty()).then(|| JournalText {
                text: value.to_owned(),
                html: None,
            });
        }
    };
    let text = description_markdown(html, plain, &HashMap::new())?;
    Some(JournalText {
        text,
        html: Some(html.to_owned()),
    })
}

/// Parses the `comments_and_work_notes` journal text; used when the portal stream is unavailable.
/// Entries look like `<timestamp> - <author> (Work notes|Additional comments)\n<body>`.
pub fn parse_journal(text: &str) -> Vec<ActivityEntry> {
    let mut entries = Vec::new();
    let mut current: Option<(String, String, bool, Vec<&str>)> = None;
    let mut flush = |current: Option<(String, String, bool, Vec<&str>)>| {
        if let Some((created_on, author, work_note, body)) = current
            && let Some(journal) = journal_text(&body.join("\n"), false)
        {
            let kind = if work_note {
                ActivityKind::WorkNote { text: journal.text }
            } else {
                ActivityKind::Comment { text: journal.text }
            };
            entries.push(ActivityEntry {
                html: journal.html,
                ..ActivityEntry::new(created_on, author, kind)
            });
        }
    };
    for line in text.lines() {
        if let Some(header) = journal_header(line) {
            flush(current.take());
            current = Some((header.0, header.1, header.2, Vec::new()));
        } else if let Some((_, _, _, body)) = current.as_mut() {
            body.push(line);
        }
    }
    flush(current);
    // The journal text is newest first.
    entries.reverse();
    entries
}

fn journal_header(line: &str) -> Option<(String, String, bool)> {
    let (rest, work_note) = if let Some(rest) = line.strip_suffix(&format!(" ({WORK_NOTES_LABEL})"))
    {
        (rest, true)
    } else {
        (line.strip_suffix(&format!(" ({COMMENTS_LABEL})"))?, false)
    };
    let (created_on, author) = rest.split_once(" - ")?;
    if !created_on.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some((
        created_on.trim().to_owned(),
        author.trim().to_owned(),
        work_note,
    ))
}

/// Replaces journal entries the portal truncated with the full text of the journal field.
pub fn complete_truncated(entries: &mut [ActivityEntry], journal: &str) {
    if !entries.iter().any(|entry| entry.truncated) {
        return;
    }
    let full = parse_journal(journal);
    for entry in entries.iter_mut().filter(|entry| entry.truncated) {
        let same_kind = |other: &ActivityEntry| {
            matches!(
                (&entry.kind, &other.kind),
                (ActivityKind::WorkNote { .. }, ActivityKind::WorkNote { .. })
                    | (ActivityKind::Comment { .. }, ActivityKind::Comment { .. })
            )
        };
        if let Some(complete) = full
            .iter()
            .find(|other| other.created_on == entry.created_on && same_kind(other))
        {
            entry.kind = complete.kind.clone();
            entry.html = complete.html.clone();
            entry.truncated = false;
        }
    }
}

#[derive(Deserialize)]
struct RawEmail {
    #[serde(default, deserialize_with = "display_pair")]
    r#type: (String, String),
    #[serde(default, deserialize_with = "display_pair")]
    subject: (String, String),
    #[serde(default, deserialize_with = "display_pair")]
    recipients: (String, String),
    #[serde(default, deserialize_with = "display_pair")]
    copied: (String, String),
    #[serde(default, deserialize_with = "display_pair")]
    sys_created_on: (String, String),
}

/// `(value, display_value)` of a `sysparm_display_value=all` field; plain strings fill both.
fn display_pair<'de, D>(deserializer: D) -> Result<(String, String), D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or_default().to_owned();
    Ok(match &value {
        Value::Object(map) => (text(map.get("value")), text(map.get("display_value"))),
        Value::String(text) => (text.clone(), text.clone()),
        _ => Default::default(),
    })
}

/// Parses `sys_email` rows (`sysparm_display_value=all`) into timeline entries.
pub fn parse_emails(body: &[u8]) -> anyhow::Result<Vec<ActivityEntry>> {
    #[derive(Deserialize)]
    struct Envelope {
        result: Vec<Value>,
    }
    let envelope: Envelope =
        serde_json::from_slice(body).context("service portal returned a malformed email list")?;
    Ok(envelope
        .result
        .into_iter()
        .filter_map(|row| serde_json::from_value::<RawEmail>(row).ok())
        .filter_map(|email| {
            let direction = EmailDirection::from_type(&email.r#type.0)?;
            let (sort_key, display) = email.sys_created_on;
            let created_on = if display.is_empty() {
                sort_key.clone()
            } else {
                display
            };
            let kind = ActivityKind::Email {
                direction,
                subject: email.subject.1,
                recipients: email.recipients.1,
                copied: email.copied.1,
            };
            Some(ActivityEntry {
                sort_key,
                ..ActivityEntry::new(created_on, String::new(), kind)
            })
        })
        .collect())
}

/// Merges emails into the timeline by creation time. Without sortable timestamps (journal
/// fallback) the emails are appended.
pub fn merge_emails(entries: &mut Vec<ActivityEntry>, emails: Vec<ActivityEntry>) {
    let sortable = entries.iter().all(|entry| !entry.sort_key.is_empty());
    entries.extend(emails);
    if sortable {
        entries.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    }
}

/// The timeline section (`## Conversation` or `## Activity`); image attachments and inline
/// journal images get the markers of the image list.
pub fn activity_document(
    entries: &[ActivityEntry],
    view: ActivityView,
    images: &[ImageRef],
) -> Document {
    let mut document = Document::default();
    document.markdown(format!("## {}\n", view.title()));
    let markers = description_markers(images);
    let mut shown = 0;
    for entry in entries.iter().filter(|entry| view.includes(&entry.kind)) {
        shown += 1;
        let (label, tone) = match &entry.kind {
            ActivityKind::WorkNote { .. } => ("Work note", Tone::WorkNote),
            ActivityKind::Comment { .. } => ("Comment", Tone::Comment),
            ActivityKind::FieldChanges { .. } => ("Changes", Tone::Muted),
            ActivityKind::Attachment { .. } => ("Attachment", Tone::Muted),
            ActivityKind::Email { direction, .. } => (direction.label(), Tone::Email),
        };
        let author = if entry.author.is_empty() {
            "System".to_owned()
        } else {
            entry.author.clone()
        };
        document.entry(Entry {
            time: entry.created_on.clone(),
            author,
            label: label.to_owned(),
            tone,
        });
        document.body(entry_body(entry, &markers, images), tone);
    }
    if shown == 0 {
        document.markdown(match view {
            ActivityView::Conversation => "*No comments or work notes.*\n",
            ActivityView::Full => "*No activity.*\n",
        });
    }
    document
}

fn entry_body(
    entry: &ActivityEntry,
    markers: &HashMap<String, String>,
    images: &[ImageRef],
) -> String {
    match &entry.kind {
        ActivityKind::WorkNote { text } | ActivityKind::Comment { text } => {
            let mut body = match &entry.html {
                Some(html) if !markers.is_empty() => {
                    description_markdown(html, "", markers).unwrap_or_else(|| text.clone())
                }
                Some(_) => text.clone(),
                None => escape_plain(text),
            };
            if entry.truncated {
                body.push_str("\n\n*(truncated)*");
            }
            body
        }
        ActivityKind::FieldChanges { changes } => changes
            .iter()
            .map(|change| {
                format!(
                    "* {}: {} → {}",
                    escape_plain(&change.field),
                    change_value(&change.old_value),
                    change_value(&change.new_value)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        ActivityKind::Attachment { file_name, sys_id } => {
            let index = images.iter().position(
                |image| matches!(&image.location, ImageLocation::Attachment(id) if id == sys_id),
            );
            match index {
                Some(index) => format!(
                    "[image {}: {}]",
                    index + 1,
                    escape_plain(&images[index].name)
                ),
                None => escape_plain(file_name),
            }
        }
        ActivityKind::Email {
            subject,
            recipients,
            copied,
            ..
        } => {
            let mut body = format!("**Subject:** {}", escape_plain(subject));
            if !recipients.is_empty() {
                body.push_str(&format!("\n**To:** {}", escape_plain(&list(recipients))));
            }
            if !copied.is_empty() {
                body.push_str(&format!("\n**Cc:** {}", escape_plain(&list(copied))));
            }
            body
        }
    }
}

fn list(addresses: &str) -> String {
    addresses
        .split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A single-line field change value; HTML (e.g. a changed description) is converted first.
fn change_value(value: &str) -> String {
    let looks_like_html = value.contains('<') && value.contains('>');
    let text = match looks_like_html
        .then(|| description_markdown(value, value, &HashMap::new()))
        .flatten()
    {
        Some(markdown) => markdown_text(&markdown),
        None => value.to_owned(),
    };
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return "*(empty)*".to_owned();
    }
    let truncated = text.chars().count() > MAX_CHANGE_VALUE;
    if truncated {
        text = text.chars().take(MAX_CHANGE_VALUE + 1).collect();
        // Cut at a word boundary so no URL is linked half.
        match text.rfind(' ') {
            Some(end) => text.truncate(end),
            None => text = text.chars().take(MAX_CHANGE_VALUE).collect(),
        }
    }
    let mut text = escape_plain(&text).trim_end().to_owned();
    if truncated {
        text.push('…');
    }
    text
}

/// The visible text of Markdown (link targets and images dropped).
fn markdown_text(markdown: &str) -> String {
    use pulldown_cmark::{Event, Parser, TagEnd};
    let mut text = String::new();
    for event in Parser::new(markdown) {
        match event {
            Event::Text(value) | Event::Code(value) => text.push_str(&value),
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => text.push(' '),
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"{"result":{"containers":[{"rows":[{"columns":[{"widgets":[{"widget":{"data":{"tabs":[{"widget":{"data":{"stream":{"sys_id":"abc","entries":[
        {"type":"changes","element":"$$field_changes$$","sys_created_on":"2026-12-10 14:25:32","sys_created_on_adjusted":"10.12.2026 15:25:32","name":"Caller","change_entries":[{"field_label":"Incident state","element":"incident_state","old_value":"On Hold","value":"In Progress","show_in_ui":true},{"field_label":"Hidden","old_value":"a","value":"b","show_in_ui":false}]},
        {"type":"journal","element":"comments","sys_created_on":"2026-12-10 14:25:32","sys_created_on_adjusted":"10.12.2026 15:25:32","name":"Caller","value":"macht *mal*!","contains_code":"false"},
        {"type":"journal","element":"work_notes","sys_created_on":"2026-12-10 14:57:13","sys_created_on_adjusted":"10.12.2026 15:57:13","name":"Tech","value":"<p>Bitte <b>pr&uuml;fen</b></p>","contains_code":"true","is_truncated":"True"},
        {"type":"changes","element":"$$field_changes$$","sys_created_on":"2026-12-10 14:00:00","name":"Tech","change_entries":[{"field_label":"Hidden","show_in_ui":false}]},
        {"element":"attachment","sys_created_on":"2026-12-10 14:13:14","sys_created_on_adjusted":"10.12.2026 15:13:14","name":"Caller","attachment":{"file_name":"image.png","sys_id":"0123456789abcdef0123456789abcdef","content_type":"image/png"}},
        {"element":"unknown","sys_created_on":"2026-12-10 14:13:14"}
    ]}}}}]}}}]}]}]}]}}"#;

    const EMAILS: &str = r#"{"result":[
        {"type":{"value":"sent","display_value":"sent"},"subject":{"value":"Case commented","display_value":"Case commented"},"recipients":{"value":"a@x.invalid,b@x.invalid","display_value":"a@x.invalid,b@x.invalid"},"copied":{"value":"","display_value":""},"sys_created_on":{"value":"2026-12-10 14:30:00","display_value":"10.12.2026 15:30:00"}},
        {"type":{"value":"send-ignored","display_value":"send-ignored"},"subject":"ignored","sys_created_on":"2026-12-10 14:31:00"},
        {"type":"received","subject":"Re: Case","recipients":"desk@x.invalid","sys_created_on":"2026-12-10 13:00:00"}
    ]}"#;

    fn entries() -> Vec<ActivityEntry> {
        parse_portal_stream(PAGE.as_bytes(), "abc")
            .unwrap()
            .unwrap()
    }

    #[test]
    fn parses_portal_stream_oldest_first_and_drops_hidden_changes() {
        let entries = entries();

        let kinds: Vec<_> = entries.iter().map(|entry| entry.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                ActivityKind::Attachment {
                    file_name: "image.png".into(),
                    sys_id: "0123456789abcdef0123456789abcdef".into(),
                },
                ActivityKind::FieldChanges {
                    changes: vec![FieldChange {
                        field: "Incident state".into(),
                        old_value: "On Hold".into(),
                        new_value: "In Progress".into(),
                    }]
                },
                ActivityKind::Comment {
                    text: "macht *mal*!".into()
                },
                ActivityKind::WorkNote {
                    text: "Bitte **prüfen**".into()
                },
            ]
        );
        assert_eq!(entries[3].created_on, "10.12.2026 15:57:13");
        assert_eq!(entries[3].sort_key, "2026-12-10 14:57:13");
        assert!(entries[3].truncated);
        assert_eq!(
            entries[3].html.as_deref(),
            Some("<p>Bitte <b>pr&uuml;fen</b></p>")
        );
        assert_eq!(entries[2].html, None);
    }

    #[test]
    fn missing_stream_or_other_record_yields_none() {
        assert_eq!(parse_portal_stream(PAGE.as_bytes(), "other").unwrap(), None);
        assert_eq!(
            parse_portal_stream(br#"{"result":{}}"#, "abc").unwrap(),
            None
        );
        assert!(parse_portal_stream(b"<html>", "abc").is_err());
    }

    #[test]
    fn parses_journal_fallback_with_code_and_multiline_bodies() {
        let text = "10.12.2026 15:57:13 - Tech, A (FIN) (Work notes)\n[code]<p>direkt&uuml;bernommen.</p>[/code]\n\n10.12.2026 15:25:32 - Caller, B (VD) (Additional comments)\nline one\n\nline two\n\n";

        let entries = parse_journal(text);

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].created_on, "10.12.2026 15:25:32");
        assert_eq!(
            entries[0].kind,
            ActivityKind::Comment {
                text: "line one\n\nline two".into()
            }
        );
        assert_eq!(entries[1].author, "Tech, A (FIN)");
        assert_eq!(
            entries[1].kind,
            ActivityKind::WorkNote {
                text: "direktübernommen.".into()
            }
        );
        assert!(parse_journal("").is_empty());
    }

    #[test]
    fn truncated_entries_are_completed_from_the_journal() {
        let mut entries = entries();
        let journal = "10.12.2026 15:57:13 - Tech (Work notes)\nBitte prüfen, alles.\n\n10.12.2026 15:25:32 - Caller (Additional comments)\nmacht *mal*!\n";

        complete_truncated(&mut entries, journal);

        assert_eq!(
            entries[3].kind,
            ActivityKind::WorkNote {
                text: "Bitte prüfen, alles.".into()
            }
        );
        assert!(!entries[3].truncated);
        assert_eq!(entries[3].html, None);
    }

    #[test]
    fn parses_and_merges_emails_by_time() {
        let emails = parse_emails(EMAILS.as_bytes()).unwrap();
        assert_eq!(emails.len(), 2);
        assert_eq!(emails[0].created_on, "10.12.2026 15:30:00");
        assert_eq!(
            emails[1].kind,
            ActivityKind::Email {
                direction: EmailDirection::Received,
                subject: "Re: Case".into(),
                recipients: "desk@x.invalid".into(),
                copied: String::new(),
            }
        );

        let mut merged = entries();
        merge_emails(&mut merged, emails);
        let order: Vec<_> = merged.iter().map(|entry| entry.sort_key.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "2026-12-10 13:00:00",
                "2026-12-10 14:13:14",
                "2026-12-10 14:25:32",
                "2026-12-10 14:25:32",
                "2026-12-10 14:30:00",
                "2026-12-10 14:57:13",
            ]
        );

        let mut fallback =
            parse_journal("10.12.2026 15:25:32 - Caller (Additional comments)\nhi\n");
        merge_emails(&mut fallback, parse_emails(EMAILS.as_bytes()).unwrap());
        assert!(matches!(fallback[0].kind, ActivityKind::Comment { .. }));
        assert!(parse_emails(b"nope").is_err());
    }

    #[test]
    fn conversation_view_hides_changes_and_emails() {
        let mut entries = entries();
        merge_emails(&mut entries, parse_emails(EMAILS.as_bytes()).unwrap());

        let conversation =
            activity_document(&entries, ActivityView::Conversation, &[]).to_markdown();
        let full = activity_document(&entries, ActivityView::Full, &[]).to_markdown();

        assert!(conversation.starts_with("## Conversation\n"));
        assert!(conversation.contains("**10.12.2026 15:25:32** · Caller · *Comment*"));
        assert!(conversation.contains("> macht \\*mal\\*\\!"));
        assert!(conversation.contains("> Bitte **prüfen**"));
        assert!(conversation.contains("> *(truncated)*"));
        assert!(conversation.contains("> image.png"));
        assert!(!conversation.contains("Incident state"));
        assert!(!conversation.contains("Email"));

        assert!(full.starts_with("## Activity\n"));
        assert!(full.contains("> * Incident state: On Hold → In Progress"));
        assert!(full.contains("**10.12.2026 15:30:00** · System · *Email sent*"));
        assert!(full.contains("> **Subject:** Case commented\n> **To:** a@x.invalid, b@x.invalid"));
        assert!(full.contains("*Email received*"));

        assert_eq!(
            activity_document(&[], ActivityView::Full, &[]).to_markdown(),
            "## Activity\n*No activity.*\n"
        );
        assert!(
            activity_document(&[], ActivityView::Conversation, &[])
                .to_markdown()
                .contains("*No comments or work notes.*")
        );
    }

    #[test]
    fn image_attachments_and_inline_journal_images_get_markers() {
        use crate::attachments::Attachment;
        use crate::images::{collect_images, link_inline_images};
        let base = url::Url::parse("https://portal.invalid").unwrap();
        let attachment = Attachment {
            sys_id: "0123456789abcdef0123456789abcdef".into(),
            file_name: "image.png".into(),
            content_type: "image/png".into(),
        };
        let mut images = collect_images("", &base, &[attachment]);
        let mut entries = entries();
        entries[2].html = Some(
            r#"<p>see <img src="/sys_attachment.do?sys_id=0123456789abcdef0123456789abcdef"></p>"#
                .into(),
        );
        link_inline_images(&mut images, &entries, &base);

        let markdown =
            activity_document(&entries, ActivityView::Conversation, &images).to_markdown();

        assert!(markdown.contains("*Attachment*\n\n> [image 1: image.png]"));
        assert!(markdown.contains("> see [image 1: image.png]"));
    }

    #[test]
    fn change_values_are_single_line_text() {
        assert_eq!(change_value(" "), "*(empty)*");
        assert_eq!(change_value("a\nb"), "a b");
        assert_eq!(
            change_value("<p>Hi <a href=\"https://x.invalid\">there</a></p>"),
            "Hi there"
        );
        assert_eq!(change_value("a *b*"), "a \\*b\\*");
        let long = format!("{} https://x.invalid/{}", "a".repeat(290), "b".repeat(50));
        assert_eq!(change_value(&long), format!("{}…", "a".repeat(290)));
    }
}
