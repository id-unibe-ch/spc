//! Watch lists of a ticket: `watch_list` (notified about customer-visible comments) and
//! `work_notes_list` (notified about work notes). Both are `glide_list` fields holding
//! comma-separated `sys_user` sys_ids (or, rarely, email addresses).

use std::collections::HashMap;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::assignment::{find_form, plain_value, text};
use crate::images::is_valid_sys_id;
use crate::ticket::TicketKind;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WatcherList {
    /// Notified about additional (customer-visible) comments.
    Watch,
    /// Notified about work notes.
    WorkNotes,
}

impl WatcherList {
    pub const ALL: [WatcherList; 2] = [Self::Watch, Self::WorkNotes];

    pub fn field(self) -> &'static str {
        match self {
            Self::Watch => "watch_list",
            Self::WorkNotes => "work_notes_list",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Watch => "Watch list",
            Self::WorkNotes => "Work notes list",
        }
    }
}

/// One entry of a watch list: a user sys_id (or an email address) and its display name.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Watcher {
    pub value: String,
    pub name: String,
}

impl Watcher {
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.value
        } else {
            &self.name
        }
    }
}

/// The readable watch lists of a ticket with resolved names (omitted from JSON when empty).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Watchers {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watch_list: Vec<Watcher>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub work_notes_list: Vec<Watcher>,
}

impl Watchers {
    pub fn is_empty(&self) -> bool {
        self.watch_list.is_empty() && self.work_notes_list.is_empty()
    }

    pub fn get(&self, list: WatcherList) -> &[Watcher] {
        match list {
            WatcherList::Watch => &self.watch_list,
            WatcherList::WorkNotes => &self.work_notes_list,
        }
    }

    /// Builds the lists from `(raw value, display value)` pairs; `names` maps sys_ids to
    /// display names, the display value fills names of users that are not readable.
    pub fn from_raw(
        watch_list: (&str, &str),
        work_notes_list: (&str, &str),
        names: &HashMap<String, String>,
    ) -> Self {
        let resolve = |(raw, display): (&str, &str)| {
            let mut entries: Vec<Watcher> = parse_entries(raw)
                .into_iter()
                .map(|value| Watcher {
                    name: names.get(&value).cloned().unwrap_or_default(),
                    value,
                })
                .collect();
            names_from_display(&mut entries, display);
            entries
        };
        Self {
            watch_list: resolve(watch_list),
            work_notes_list: resolve(work_notes_list),
        }
    }
}

/// Fills names of entries whose user is not readable from the record's display value, using
/// the known names around them as separators (names themselves contain ", ").
fn names_from_display(entries: &mut [Watcher], display: &str) {
    let mut rest = display;
    for index in 0..entries.len() {
        if !entries[index].name.is_empty() {
            let Some(after) = rest.strip_prefix(entries[index].name.as_str()) else {
                return;
            };
            rest = after.strip_prefix(", ").unwrap_or(after);
            continue;
        }
        let name = match entries.get(index + 1) {
            None => rest,
            Some(next) if !next.name.is_empty() => match rest.find(&format!(", {}", next.name)) {
                Some(end) => &rest[..end],
                None => return,
            },
            // Two unknown names in a row cannot be told apart.
            Some(_) => return,
        };
        if name.is_empty() {
            return;
        }
        entries[index].name = name.to_owned();
        let after = &rest[name.len()..];
        rest = after.strip_prefix(", ").unwrap_or(after);
    }
}

/// Splits a raw `glide_list` value into its entries (trimmed, without empties and duplicates).
pub fn parse_entries(raw: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        if !entries.iter().any(|known| known == entry) {
            entries.push(entry.to_owned());
        }
    }
    entries
}

/// Names of a list for display; `;` separates them because names contain commas.
pub fn display_list(watchers: &[Watcher]) -> String {
    if watchers.is_empty() {
        "-".to_owned()
    } else {
        watchers
            .iter()
            .map(Watcher::label)
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchOp {
    Add,
    Remove,
}

/// A watch list field as described by the Service Portal form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatcherField {
    pub list: WatcherList,
    pub readonly: bool,
    pub entries: Vec<Watcher>,
}

/// The watch lists the portal form exposes for a record (missing lists are not editable).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatcherForm {
    pub sys_id: String,
    pub number: String,
    pub fields: Vec<WatcherField>,
}

impl WatcherForm {
    pub fn field(&self, list: WatcherList) -> Option<&WatcherField> {
        self.fields.iter().find(|field| field.list == list)
    }
}

/// Finds the watch list fields of the record's form in a Service Portal `form` page response.
pub fn parse_watcher_form(
    body: &[u8],
    kind: TicketKind,
    sys_id: &str,
) -> anyhow::Result<WatcherForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_form(&page, kind, sys_id)?;
    let fields = &form["_fields"];
    let mut parsed = Vec::new();
    for list in WatcherList::ALL {
        let Some(field) = fields.get(list.field()).filter(|field| field.is_object()) else {
            continue;
        };
        let values = parse_entries(&text(field, "value"));
        let names: Vec<&str> = field
            .get("display_value_list")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        // Names are only trusted when they line up with the values.
        let aligned = names.len() == values.len();
        let entries = values
            .into_iter()
            .enumerate()
            .map(|(index, value)| Watcher {
                name: if aligned {
                    names[index].to_owned()
                } else {
                    String::new()
                },
                value,
            })
            .collect();
        parsed.push(WatcherField {
            list,
            readonly: field
                .get("readonly")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || field
                    .get("sys_readonly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            entries,
        });
    }
    Ok(WatcherForm {
        sys_id: sys_id.to_owned(),
        number: text(form, "display_value"),
        fields: parsed,
    })
}

/// New values of the changed lists; unchanged lists are not sent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WatcherUpdate {
    pub changes: Vec<ListChange>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListChange {
    pub list: WatcherList,
    pub before: Vec<Watcher>,
    pub after: Vec<Watcher>,
}

impl WatcherUpdate {
    /// Adds `user` to or removes it from each of `fields`, skipping lists that do not change.
    pub fn new(fields: &[&WatcherField], op: WatchOp, user: &Watcher) -> Self {
        let changes = fields
            .iter()
            .filter_map(|field| {
                let present = field.entries.iter().any(|entry| entry.value == user.value);
                let after = match (op, present) {
                    (WatchOp::Add, false) => {
                        let mut after = field.entries.clone();
                        after.push(user.clone());
                        after
                    }
                    (WatchOp::Remove, true) => field
                        .entries
                        .iter()
                        .filter(|entry| entry.value != user.value)
                        .cloned()
                        .collect(),
                    _ => return None,
                };
                Some(ListChange {
                    list: field.list,
                    before: field.entries.clone(),
                    after,
                })
            })
            .collect();
        Self { changes }
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Validates the entries and builds the PATCH body (full new value per changed list).
    pub fn body(&self) -> anyhow::Result<Value> {
        let mut body = serde_json::Map::new();
        for change in &self.changes {
            let mut values = Vec::new();
            for entry in &change.after {
                let value = entry.value.as_str();
                if value.is_empty()
                    || value.contains([',', '^'])
                    || value.chars().any(char::is_control)
                {
                    bail!("{} entry {value:?} is invalid", change.list.label());
                }
                values.push(value);
            }
            body.insert(change.list.field().to_owned(), values.join(",").into());
        }
        Ok(Value::Object(body))
    }

    /// Human-readable `old → new` lines for confirmation.
    pub fn describe(&self) -> Vec<String> {
        self.changes
            .iter()
            .map(|change| {
                format!(
                    "{}: {} → {}",
                    change.list.label(),
                    display_list(&change.before),
                    display_list(&change.after)
                )
            })
            .collect()
    }
}

/// Values returned by ServiceNow after an update (`sysparm_display_value=all`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct UpdatedWatchers {
    #[serde(default, deserialize_with = "plain_value")]
    pub number: String,
    #[serde(default, deserialize_with = "plain_value")]
    pub watch_list: String,
    #[serde(default, deserialize_with = "plain_value")]
    pub work_notes_list: String,
}

impl UpdatedWatchers {
    pub fn raw(&self, list: WatcherList) -> &str {
        match list {
            WatcherList::Watch => &self.watch_list,
            WatcherList::WorkNotes => &self.work_notes_list,
        }
    }

    /// Fails if ServiceNow did not store the requested entries.
    pub fn verify(&self, update: &WatcherUpdate) -> anyhow::Result<()> {
        for change in &update.changes {
            let mut stored = parse_entries(self.raw(change.list));
            let mut wanted: Vec<String> = change.after.iter().map(|e| e.value.clone()).collect();
            stored.sort();
            wanted.sort();
            if stored != wanted {
                bail!(
                    "ServiceNow did not apply the {} change",
                    change.list.label().to_lowercase()
                );
            }
        }
        Ok(())
    }
}

pub fn parse_update_response(body: &[u8]) -> anyhow::Result<UpdatedWatchers> {
    #[derive(Deserialize)]
    struct Envelope {
        result: UpdatedWatchers,
    }
    serde_json::from_slice::<Envelope>(body)
        .map(|envelope| envelope.result)
        .context("service portal returned a malformed update response")
}

/// User sys_ids of the lists, for resolving their names.
pub fn user_ids<'a>(raws: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for raw in raws {
        for entry in parse_entries(raw) {
            if is_valid_sys_id(&entry) && !ids.contains(&entry) {
                ids.push(entry);
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aed4f80adb170c5078ed3e4822961945";
    const B: &str = "4b989d451be1f410acdb642abb4bcbac";

    fn watcher(value: &str, name: &str) -> Watcher {
        Watcher {
            value: value.into(),
            name: name.into(),
        }
    }

    fn field(list: WatcherList, entries: Vec<Watcher>) -> WatcherField {
        WatcherField {
            list,
            readonly: false,
            entries,
        }
    }

    #[test]
    fn parses_entries_without_empties_and_duplicates() {
        assert_eq!(
            parse_entries(&format!(" {A},,{B}, {A} ,")),
            vec![A.to_owned(), B.to_owned()]
        );
        assert!(parse_entries("").is_empty());
    }

    #[test]
    fn resolves_names_and_keeps_unknown_entries() {
        let names = HashMap::from([(A.to_owned(), "Blaser, Michael (ID)".to_owned())]);
        let watchers = Watchers::from_raw((&format!("{A},x@unibe.ch"), ""), ("", ""), &names);
        assert_eq!(
            display_list(&watchers.watch_list),
            "Blaser, Michael (ID); x@unibe.ch"
        );
        assert_eq!(display_list(&watchers.work_notes_list), "-");
        assert_eq!(
            serde_json::to_value(&watchers).unwrap(),
            serde_json::json!({"watch_list": [
                {"value": A, "name": "Blaser, Michael (ID)"},
                {"value": "x@unibe.ch", "name": ""}
            ]})
        );
    }

    #[test]
    fn takes_unreadable_users_from_the_display_value() {
        let names = HashMap::from([(A.to_owned(), "Sfetea, Florin (ID)".to_owned())]);
        let display = "Sfetea, Florin (ID), Imhof, Bernhard (ID)";
        let watchers = Watchers::from_raw(("", ""), (&format!("{A},{B}"), display), &names);
        assert_eq!(
            display_list(&watchers.work_notes_list),
            "Sfetea, Florin (ID); Imhof, Bernhard (ID)"
        );
        let first_unknown = Watchers::from_raw(
            (
                &format!("{B},{A}"),
                "Imhof, Bernhard (ID), Sfetea, Florin (ID)",
            ),
            ("", ""),
            &names,
        );
        assert_eq!(first_unknown.watch_list[0].name, "Imhof, Bernhard (ID)");
        // Two unknown neighbours stay labelled by their value.
        let ambiguous = Watchers::from_raw((&format!("{B},{B}0"), "X, Y, Z"), ("", ""), &names);
        assert_eq!(display_list(&ambiguous.watch_list), format!("{B}; {B}0"));
    }

    #[test]
    fn adding_skips_lists_already_containing_the_user() {
        let watch = field(WatcherList::Watch, vec![watcher(A, "Anna")]);
        let notes = field(WatcherList::WorkNotes, vec![]);
        let update = WatcherUpdate::new(&[&watch, &notes], WatchOp::Add, &watcher(A, "Anna"));
        assert_eq!(update.describe(), vec!["Work notes list: - → Anna"]);
        assert_eq!(
            update.body().unwrap(),
            serde_json::json!({"work_notes_list": A})
        );
        assert!(WatcherUpdate::new(&[&watch], WatchOp::Add, &watcher(A, "Anna")).is_empty());
    }

    #[test]
    fn removing_keeps_other_entries() {
        let watch = field(
            WatcherList::Watch,
            vec![watcher(A, "Anna"), watcher("x@unibe.ch", "")],
        );
        let update = WatcherUpdate::new(&[&watch], WatchOp::Remove, &watcher(A, "Anna"));
        assert_eq!(
            update.describe(),
            vec!["Watch list: Anna; x@unibe.ch → x@unibe.ch"]
        );
        assert_eq!(
            update.body().unwrap(),
            serde_json::json!({"watch_list": "x@unibe.ch"})
        );
        assert!(WatcherUpdate::new(&[&watch], WatchOp::Remove, &watcher(B, "Bob")).is_empty());
    }

    #[test]
    fn rejects_entries_that_would_corrupt_the_list() {
        let notes = field(WatcherList::WorkNotes, vec![]);
        let update = WatcherUpdate::new(&[&notes], WatchOp::Add, &watcher("a,b", ""));
        assert!(update.body().is_err());
    }

    #[test]
    fn verifies_stored_values_in_any_order() {
        let watch = field(WatcherList::Watch, vec![watcher(A, "Anna")]);
        let update = WatcherUpdate::new(&[&watch], WatchOp::Add, &watcher(B, "Bob"));
        let stored = UpdatedWatchers {
            watch_list: format!("{B},{A}"),
            ..UpdatedWatchers::default()
        };
        stored.verify(&update).unwrap();
        let ignored = UpdatedWatchers {
            watch_list: A.into(),
            ..UpdatedWatchers::default()
        };
        assert!(ignored.verify(&update).is_err());
    }

    #[test]
    fn parses_form_fields_and_skips_missing_lists() {
        let body = serde_json::json!({"result": {"form": {
            "table": "change_task", "sys_id": A, "display_value": "CTASK0011104",
            "_fields": {
                "work_notes_list": {
                    "value": format!("{A},{B}"),
                    "display_value_list": ["Blaser, Michael (ID)", "Bob"],
                    "readonly": false
                }
            }
        }}});
        let form =
            parse_watcher_form(body.to_string().as_bytes(), TicketKind::ChangeTask, A).unwrap();
        assert_eq!(form.number, "CTASK0011104");
        assert!(form.field(WatcherList::Watch).is_none());
        let notes = form.field(WatcherList::WorkNotes).unwrap();
        assert_eq!(
            notes.entries,
            vec![watcher(A, "Blaser, Michael (ID)"), watcher(B, "Bob")]
        );
    }
}
