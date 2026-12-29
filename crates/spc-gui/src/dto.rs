//! Serializable shapes exchanged with the frontend.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use spc_core::attachments::Attachment;
use spc_core::attention::Attention;
use spc_core::columns::{ColumnSet, Columns, ListColumn};
use spc_core::images::ImageRef;
use spc_core::presentation::{attachment_label, image_label};
use spc_core::query::{Column, Sort};
use spc_core::saved_lists::{GenericRecord, Source, SourceKind};
use spc_core::ticket::{GroupValue, ListedTicket, TicketKind, TicketSummary};

/// Ticket kinds by their CLI command name (`incident`, `case`, `task`, …).
pub fn kind_id(kind: TicketKind) -> &'static str {
    kind.command()
}

pub fn parse_kind(id: &str) -> Result<TicketKind, String> {
    TicketKind::ALL
        .into_iter()
        .find(|kind| kind.command() == id)
        .ok_or_else(|| format!("unknown ticket type `{id}`"))
}

pub fn column_id(column: Column) -> &'static str {
    column.field()
}

pub fn parse_column(id: &str) -> Result<Column, String> {
    Column::ALL
        .into_iter()
        .find(|column| column.field() == id)
        .ok_or_else(|| format!("unknown column `{id}`"))
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// What the frontend may offer for a kind; core flows still enforce every rule.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KindInfo {
    pub id: &'static str,
    pub noun: String,
    pub plural: String,
    pub read_only: bool,
    pub create: bool,
    pub reply: bool,
    pub categorize: bool,
    pub resolve: bool,
    pub watchers: bool,
    pub images: bool,
    pub change_process: bool,
    pub create_change: bool,
    pub create_incident: bool,
    pub create_task: bool,
    pub sort_columns: Vec<&'static str>,
}

impl KindInfo {
    pub fn new(kind: TicketKind) -> Self {
        let sort_columns = if kind == TicketKind::Outage {
            vec![
                column_id(Column::Number),
                column_id(Column::ShortDescription),
            ]
        } else {
            Column::ALL.into_iter().map(column_id).collect()
        };
        Self {
            id: kind_id(kind),
            noun: capitalize(kind.noun()),
            plural: capitalize(kind.plural()),
            read_only: kind.read_only(),
            create: kind.supports_create(),
            reply: kind.supports_reply(),
            categorize: kind.supports_categorize(),
            resolve: kind.supports_resolve(),
            watchers: kind.supports_watchers(),
            images: kind.supports_images(),
            change_process: kind.supports_change_process(),
            create_change: kind.supports_create_change(),
            create_incident: kind == TicketKind::UniBeCase,
            create_task: kind.task_kind().is_some(),
            sort_columns,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub index: usize,
    pub key: String,
    pub label: String,
    /// `single`, `mixed`, `queue`, `generic`, or `unsupported`.
    pub source: &'static str,
    pub kind: Option<&'static str>,
    pub saved: bool,
    /// Saved lists start with their own order and include inactive tickets.
    pub sort: SortDto,
    pub include_inactive: bool,
}

impl SourceInfo {
    pub fn new(index: usize, source: &Source) -> Self {
        let (kind_name, kind) = match source.kind {
            SourceKind::Single(kind) => ("single", Some(kind_id(kind))),
            SourceKind::Mixed => ("mixed", None),
            SourceKind::Queue => ("queue", None),
            SourceKind::Generic => ("generic", None),
            SourceKind::Unsupported => ("unsupported", None),
        };
        let sort = source
            .saved
            .as_ref()
            .and_then(|saved| saved.initial_sort())
            .unwrap_or_default();
        Self {
            index,
            key: source.saved.as_ref().map_or_else(
                || match source.kind {
                    SourceKind::Single(kind) => format!("kind:{}", kind_id(kind)),
                    SourceKind::Queue => "queue".to_owned(),
                    _ => unreachable!("built-in source has a kind"),
                },
                |saved| format!("saved:{}", saved.sys_id),
            ),
            label: source.label.clone(),
            source: kind_name,
            kind,
            saved: source.saved.is_some(),
            sort: SortDto::from(sort),
            include_inactive: source.saved.is_some(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SortDto {
    pub column: String,
    pub descending: bool,
}

impl From<Sort> for SortDto {
    fn from(sort: Sort) -> Self {
        Self {
            column: column_id(sort.column).to_owned(),
            descending: sort.descending,
        }
    }
}

impl SortDto {
    pub fn to_sort(&self) -> Result<Sort, String> {
        Ok(Sort {
            column: parse_column(&self.column)?,
            descending: self.descending,
        })
    }
}

/// Filter text in the CLI `--filter` language plus the list switches.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub search: String,
    #[serde(default)]
    pub include_inactive: bool,
    pub sort: Option<SortDto>,
    /// Whether the user changed a saved list's order.
    #[serde(default)]
    pub sort_overridden: bool,
    /// Only for mixed saved lists: restrict to one type.
    pub ticket_type: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ColumnInfo {
    pub id: &'static str,
    pub label: &'static str,
}

/// The columns a list kind offers, and which of them are shown, in display order.
#[derive(Debug, Serialize)]
pub struct ColumnSetInfo {
    pub available: Vec<ColumnInfo>,
    pub shown: Vec<&'static str>,
    pub defaults: Vec<&'static str>,
}

impl ColumnSetInfo {
    pub fn new(set: ColumnSet, columns: &Columns) -> Self {
        let ids = |columns: &[ListColumn]| columns.iter().map(|column| column.id()).collect();
        Self {
            available: set
                .available()
                .iter()
                .map(|column| ColumnInfo {
                    id: column.id(),
                    label: column.label(),
                })
                .collect(),
            shown: ids(columns.get(set)),
            defaults: ids(&set.default_columns()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ColumnSettings {
    pub tickets: ColumnSetInfo,
    pub outages: ColumnSetInfo,
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub kind: &'static str,
    pub number: String,
    pub short_description: String,
    pub state: String,
    /// List cell texts by column id.
    pub cells: BTreeMap<&'static str, String>,
    pub attention: Option<AttentionInfo>,
    pub groups: Vec<GroupValue>,
    pub table: Option<String>,
    pub sys_id: Option<String>,
}

impl Row {
    pub fn new(ticket: &ListedTicket, attention: Option<Attention>) -> Self {
        let mut row = Self::from_summary(ticket.kind, &ticket.summary, attention);
        row.groups.clone_from(&ticket.groups);
        row
    }

    pub fn from_summary(
        kind: TicketKind,
        summary: &TicketSummary,
        attention: Option<Attention>,
    ) -> Self {
        Self {
            kind: kind_id(kind),
            number: summary.number.clone(),
            short_description: summary.short_description.clone(),
            state: summary.state.clone(),
            cells: ColumnSet::of(Some(kind))
                .available()
                .iter()
                .chain(ColumnSet::Tickets.available())
                .map(|column| (column.id(), column.text(kind, summary)))
                .collect(),
            attention: attention.map(AttentionInfo::from),
            groups: Vec::new(),
            table: None,
            sys_id: None,
        }
    }

    pub fn generic(record: &GenericRecord) -> Self {
        let mut cells = BTreeMap::new();
        for column in ColumnSet::Tickets.available() {
            let value = match column.id() {
                "number" => record.label().to_owned(),
                "short-description" => record.description().to_owned(),
                "type" => record.table.clone(),
                id => record
                    .values
                    .get(&id.replace('-', "_"))
                    .cloned()
                    .unwrap_or_default(),
            };
            cells.insert(column.id(), value);
        }
        Self {
            kind: "generic",
            number: record.label().to_owned(),
            short_description: record.description().to_owned(),
            state: record.values.get("state").cloned().unwrap_or_default(),
            cells,
            attention: None,
            groups: record.groups.clone(),
            table: Some(record.table.clone()),
            sys_id: Some(record.sys_id.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct AttentionInfo {
    pub keyword: &'static str,
    pub label: &'static str,
    pub marker: &'static str,
}

impl From<Attention> for AttentionInfo {
    fn from(attention: Attention) -> Self {
        Self {
            keyword: attention.keyword(),
            label: attention.label(),
            marker: attention.marker(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub rows: Vec<Row>,
    pub exhausted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailInfo {
    /// Identifies the loaded detail for images, attachments, and re-rendering.
    pub generation: u64,
    pub kind: &'static str,
    pub number: String,
    pub title: String,
    pub metadata: Vec<(String, String)>,
    pub related: Vec<Row>,
    pub related_labels: Vec<String>,
    pub html: String,
    pub sections: Vec<String>,
    pub entries: usize,
    pub attachments: Vec<AttachmentInfo>,
    pub images: Vec<ImageInfo>,
    pub warnings: Vec<String>,
    pub attention: Option<AttentionInfo>,
    /// The updated list row, so the list can refresh it.
    pub row: Row,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    pub index: usize,
    pub label: String,
    pub name: String,
    pub content_type: String,
}

impl AttachmentInfo {
    pub fn new(index: usize, attachment: &Attachment) -> Self {
        Self {
            index,
            label: attachment_label(index + 1, attachment),
            name: attachment.display_name().to_owned(),
            content_type: attachment.display_type().to_owned(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    pub index: usize,
    pub label: String,
    pub name: String,
}

impl ImageInfo {
    pub fn new(index: usize, image: &ImageRef) -> Self {
        Self {
            index,
            label: image_label(index + 1, image),
            name: image.name.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub logged_in: bool,
    pub user: Option<String>,
    pub portal: Option<String>,
    pub build: Option<String>,
    pub warnings: Vec<String>,
    pub kinds: Vec<KindInfo>,
    pub version: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDone {
    pub action: String,
    pub kind: &'static str,
    pub number: String,
    pub error: Option<String>,
    pub notes: Vec<crate::bridge::Note>,
    /// Number and kind of a record the action created.
    pub created: Option<(String, &'static str)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_columns_round_trip_by_id() {
        for kind in TicketKind::ALL {
            assert_eq!(parse_kind(kind_id(kind)).unwrap(), kind);
        }
        for column in Column::ALL {
            assert_eq!(parse_column(column_id(column)).unwrap(), column);
        }
        assert!(parse_kind("nope").is_err());
    }

    #[test]
    fn saved_source_key_is_independent_of_position_and_title() {
        let saved = spc_core::saved_lists::SavedList {
            sys_id: "0123456789abcdef0123456789abcdef".into(),
            title: "Assigned".into(),
            table: "incident".into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        let first = Source::from_saved(saved.clone());
        let renamed = Source::from_saved(spc_core::saved_lists::SavedList {
            title: "Renamed".into(),
            ..saved
        });
        assert_eq!(
            SourceInfo::new(1, &first).key,
            SourceInfo::new(4, &renamed).key
        );
    }

    #[test]
    fn generic_row_exposes_read_only_identity_and_grouping() {
        let record = GenericRecord {
            table: "sysapproval_approver".into(),
            sys_id: "0123456789abcdef0123456789abcdef".into(),
            values: BTreeMap::from([
                ("sysapproval".into(), "CHG001".into()),
                ("state".into(), "Requested".into()),
            ]),
            groups: vec![GroupValue {
                field: "state".into(),
                value: "requested".into(),
                display: "Requested".into(),
            }],
        };
        let row = Row::generic(&record);
        assert_eq!(row.kind, "generic");
        assert_eq!(row.table.as_deref(), Some("sysapproval_approver"));
        assert_eq!(row.sys_id.as_deref(), Some(record.sys_id.as_str()));
        assert_eq!(row.cells["short-description"], "CHG001");
        assert_eq!(row.groups[0].value, "requested");
    }

    #[test]
    fn read_only_kinds_offer_nothing_writable() {
        let problem = KindInfo::new(TicketKind::Problem);
        assert!(problem.read_only && !problem.create && !problem.reply);
        let task = KindInfo::new(TicketKind::IncidentTask);
        assert!(!task.create, "tasks are created from their parent");
        let outage = KindInfo::new(TicketKind::Outage);
        assert_eq!(outage.sort_columns, ["number", "short_description"]);
    }

    #[test]
    fn rows_expose_external_requester_and_raw_creators_by_column_id() {
        let summary = serde_json::from_value(serde_json::json!({
            "number": "INC0001",
            "caller_id": { "display_value": "Extern " },
            "u_affected_user_email": "sender@example.org",
            "opened_by": { "display_value": "Agent" },
            "sys_created_by": "guest"
        }))
        .unwrap();
        let row = Row::from_summary(TicketKind::Incident, &summary, None);
        assert_eq!(row.cells["requester"], "sender@example.org");
        assert_eq!(row.cells["caller"], "Extern ");
        assert_eq!(row.cells["opened-by"], "Agent");
        assert_eq!(row.cells["created-by"], "guest");
        let summary = serde_json::from_value(serde_json::json!({
            "number": "OUT0001",
            "outage_type": "Degradation",
            "begin": "2026-01-01 10:00:00"
        }))
        .unwrap();
        let row = Row::from_summary(TicketKind::Outage, &summary, None);
        assert_eq!(row.cells["type"], "Degradation");
        assert_eq!(row.cells["begin"], "2026-01-01 10:00:00");
    }
}
