use std::collections::HashMap;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::description::description_markdown;
use crate::incident::nullable_string;

const FIELD_CHANGES_ELEMENT: &str = "$$field_changes$$";
const WORK_NOTES_LABEL: &str = "Work notes";
const COMMENTS_LABEL: &str = "Additional comments";

/// One entry of the incident timeline (oldest first).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ActivityEntry {
    /// Timestamp as displayed by the portal (user's timezone and format).
    pub created_on: String,
    pub author: String,
    #[serde(flatten)]
    pub kind: ActivityKind,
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
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub old_value: String,
    pub new_value: String,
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
}

fn default_true() -> bool {
    true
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
    let mut entries: Vec<(String, ActivityEntry)> = entries
        .iter()
        .filter_map(|entry| serde_json::from_value::<RawEntry>(entry.clone()).ok())
        .filter_map(|raw| {
            let sort_key = raw.sys_created_on.clone();
            convert(raw).map(|entry| (sort_key, entry))
        })
        .collect();
    // Stable sort keeps the portal's order (note before its changes) for equal timestamps.
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(Some(entries.into_iter().map(|(_, entry)| entry).collect()))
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
        raw.sys_created_on
    } else {
        raw.sys_created_on_adjusted
    };
    let contains_code = match &raw.contains_code {
        Value::Bool(flag) => *flag,
        Value::String(flag) => flag == "true",
        _ => false,
    };
    let kind = match raw.element.as_str() {
        "work_notes" => ActivityKind::WorkNote {
            text: journal_text(&raw.value, contains_code)?,
        },
        "comments" => ActivityKind::Comment {
            text: journal_text(&raw.value, contains_code)?,
        },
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
        "attachment" => ActivityKind::Attachment {
            file_name: raw.attachment?.file_name,
        },
        _ => return None,
    };
    Some(ActivityEntry {
        created_on,
        author,
        kind,
    })
}

/// Journal values flagged as code (or wrapped in `[code]`) contain HTML.
fn journal_text(value: &str, contains_code: bool) -> Option<String> {
    let value = value.trim();
    let unwrapped = value
        .strip_prefix("[code]")
        .and_then(|value| value.strip_suffix("[/code]"));
    match unwrapped {
        Some(html) => description_markdown(html, "", &HashMap::new()),
        None if contains_code => description_markdown(value, value, &HashMap::new()),
        None => (!value.is_empty()).then(|| value.to_owned()),
    }
}

/// Parses the `comments_and_work_notes` journal text; used when the portal stream is unavailable.
/// Entries look like `<timestamp> - <author> (Work notes|Additional comments)\n<body>`.
pub fn parse_journal(text: &str) -> Vec<ActivityEntry> {
    let mut entries = Vec::new();
    let mut current: Option<(String, String, bool, Vec<&str>)> = None;
    let mut flush = |current: Option<(String, String, bool, Vec<&str>)>| {
        if let Some((created_on, author, work_note, body)) = current
            && let Some(text) = journal_text(&body.join("\n"), false)
        {
            let kind = if work_note {
                ActivityKind::WorkNote { text }
            } else {
                ActivityKind::Comment { text }
            };
            entries.push(ActivityEntry {
                created_on,
                author,
                kind,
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

/// Renders the timeline as Markdown.
pub fn activity_markdown(entries: &[ActivityEntry]) -> String {
    if entries.is_empty() {
        return "*No activity.*\n".to_owned();
    }
    let mut markdown = String::new();
    for entry in entries {
        let label = match &entry.kind {
            ActivityKind::WorkNote { .. } => "Work note",
            ActivityKind::Comment { .. } => "Comment",
            ActivityKind::FieldChanges { .. } => "Changes",
            ActivityKind::Attachment { .. } => "Attachment",
        };
        markdown.push_str(&format!(
            "**{}** · {} · *{label}*\n\n",
            entry.created_on, entry.author
        ));
        match &entry.kind {
            ActivityKind::WorkNote { text } | ActivityKind::Comment { text } => {
                for line in text.lines() {
                    markdown.push_str(&format!("> {line}\n"));
                }
            }
            ActivityKind::FieldChanges { changes } => {
                for change in changes {
                    markdown.push_str(&format!(
                        "* {}: {} → {}\n",
                        change.field,
                        change_value(&change.old_value),
                        change_value(&change.new_value)
                    ));
                }
            }
            ActivityKind::Attachment { file_name } => {
                markdown.push_str(&format!("* {file_name}\n"));
            }
        }
        markdown.push('\n');
    }
    markdown
}

fn change_value(value: &str) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() {
        "*(empty)*".to_owned()
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"{"result":{"containers":[{"rows":[{"columns":[{"widgets":[{"widget":{"data":{"tabs":[{"widget":{"data":{"stream":{"sys_id":"abc","entries":[
        {"type":"changes","element":"$$field_changes$$","sys_created_on":"2026-12-10 14:25:32","sys_created_on_adjusted":"10.12.2026 15:25:32","name":"Caller","change_entries":[{"field_label":"Incident state","element":"incident_state","old_value":"On Hold","value":"In Progress","show_in_ui":true},{"field_label":"Hidden","old_value":"a","value":"b","show_in_ui":false}]},
        {"type":"journal","element":"comments","sys_created_on":"2026-12-10 14:25:32","sys_created_on_adjusted":"10.12.2026 15:25:32","name":"Caller","value":"macht mal!","contains_code":"false"},
        {"type":"journal","element":"work_notes","sys_created_on":"2026-12-10 14:57:13","sys_created_on_adjusted":"10.12.2026 15:57:13","name":"Tech","value":"<p>Bitte <b>pr&uuml;fen</b></p>","contains_code":"true"},
        {"type":"changes","element":"$$field_changes$$","sys_created_on":"2026-12-10 14:00:00","name":"Tech","change_entries":[{"field_label":"Hidden","show_in_ui":false}]},
        {"element":"attachment","sys_created_on":"2026-12-10 14:13:14","sys_created_on_adjusted":"10.12.2026 15:13:14","name":"Caller","attachment":{"file_name":"image.png"}},
        {"element":"unknown","sys_created_on":"2026-12-10 14:13:14"}
    ]}}}}]}}}]}]}]}]}}"#;

    #[test]
    fn parses_portal_stream_oldest_first_and_drops_hidden_changes() {
        let entries = parse_portal_stream(PAGE.as_bytes(), "abc")
            .unwrap()
            .unwrap();

        let kinds: Vec<_> = entries.iter().map(|entry| entry.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                ActivityKind::Attachment {
                    file_name: "image.png".into()
                },
                ActivityKind::FieldChanges {
                    changes: vec![FieldChange {
                        field: "Incident state".into(),
                        old_value: "On Hold".into(),
                        new_value: "In Progress".into(),
                    }]
                },
                ActivityKind::Comment {
                    text: "macht mal!".into()
                },
                ActivityKind::WorkNote {
                    text: "Bitte **prüfen**".into()
                },
            ]
        );
        assert_eq!(entries[3].created_on, "10.12.2026 15:57:13");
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
    fn renders_markdown_for_all_kinds() {
        let entries = parse_portal_stream(PAGE.as_bytes(), "abc")
            .unwrap()
            .unwrap();

        let markdown = activity_markdown(&entries);

        assert!(markdown.contains("**10.12.2026 15:57:13** · Tech · *Work note*"));
        assert!(markdown.contains("> Bitte **prüfen**"));
        assert!(markdown.contains("* Incident state: On Hold → In Progress"));
        assert!(markdown.contains("*Comment*"));
        assert!(markdown.contains("* image.png"));
        assert_eq!(activity_markdown(&[]), "*No activity.*\n");
    }

    #[test]
    fn empty_change_values_are_marked() {
        assert_eq!(change_value(" "), "*(empty)*");
        assert_eq!(change_value("a\nb"), "a b");
    }
}
