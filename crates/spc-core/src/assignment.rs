use std::collections::HashSet;

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::images::is_valid_sys_id;
use crate::ticket::{TicketKind, nullable_string};

pub const UNASSIGNED: &str = "Unassigned";

/// An editable reference field as described by the Service Portal form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssignmentField {
    pub value: String,
    pub display_value: String,
    /// Reference qualifier already evaluated by ServiceNow for this record.
    pub qualifier: String,
    pub readonly: bool,
}

impl AssignmentField {
    pub fn display(&self) -> &str {
        if self.value.is_empty() {
            UNASSIGNED
        } else if self.display_value.is_empty() {
            &self.value
        } else {
            &self.display_value
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssignmentForm {
    pub sys_id: String,
    pub number: String,
    pub assignment_group: AssignmentField,
    pub assigned_to: AssignmentField,
}

/// A group or user that may be assigned.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Choice {
    pub sys_id: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub email: String,
}

impl Choice {
    pub fn label(&self) -> String {
        let name = if self.name.is_empty() {
            &self.sys_id
        } else {
            &self.name
        };
        if self.email.is_empty() {
            name.clone()
        } else {
            format!("{name} <{}>", self.email)
        }
    }
}

/// Field values to send in a record update; an empty value clears the field.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AssignmentUpdate {
    pub assignment_group: Option<Target>,
    pub assigned_to: Option<Target>,
    /// Work note added with the change; ServiceNow requires one when the group changes.
    pub work_note: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub sys_id: String,
    pub label: String,
}

impl Target {
    pub fn unassigned() -> Self {
        Self {
            sys_id: String::new(),
            label: UNASSIGNED.to_owned(),
        }
    }

    pub fn from_choice(choice: &Choice) -> Self {
        Self {
            sys_id: choice.sys_id.clone(),
            label: choice.label(),
        }
    }
}

impl AssignmentUpdate {
    pub fn is_empty(&self) -> bool {
        self.assignment_group.is_none() && self.assigned_to.is_none()
    }

    pub fn body(&self) -> Value {
        let mut body = serde_json::Map::new();
        if let Some(group) = &self.assignment_group {
            body.insert("assignment_group".into(), group.sys_id.clone().into());
        }
        if let Some(user) = &self.assigned_to {
            body.insert("assigned_to".into(), user.sys_id.clone().into());
        }
        if let Some(note) = &self.work_note {
            body.insert("work_notes".into(), note.clone().into());
        }
        Value::Object(body)
    }

    /// Human-readable `old → new` lines for confirmation and result output.
    pub fn describe(&self, form: &AssignmentForm) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(group) = &self.assignment_group {
            lines.push(format!(
                "Assignment group: {} → {}",
                form.assignment_group.display(),
                group.label
            ));
        }
        if let Some(user) = &self.assigned_to {
            lines.push(format!(
                "Assigned to: {} → {}",
                form.assigned_to.display(),
                user.label
            ));
        }
        if let Some(note) = &self.work_note {
            lines.push(format!("Work note: {}", note.replace('\n', "\n    ")));
        }
        lines
    }
}

/// Values returned by ServiceNow after an update (`sysparm_display_value=all`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct UpdatedAssignment {
    #[serde(default, deserialize_with = "plain_value")]
    pub number: String,
    #[serde(default, deserialize_with = "field_value")]
    pub assignment_group: FieldValue,
    #[serde(default, deserialize_with = "field_value")]
    pub assigned_to: FieldValue,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FieldValue {
    pub value: String,
    pub display_value: String,
}

impl FieldValue {
    pub fn display(&self) -> &str {
        if self.value.is_empty() {
            UNASSIGNED
        } else if self.display_value.is_empty() {
            &self.value
        } else {
            &self.display_value
        }
    }
}

impl UpdatedAssignment {
    /// Fails if ServiceNow did not store the requested values.
    pub fn verify(&self, update: &AssignmentUpdate) -> anyhow::Result<()> {
        for (label, target, actual) in [
            (
                "assignment group",
                &update.assignment_group,
                &self.assignment_group,
            ),
            ("assigned to", &update.assigned_to, &self.assigned_to),
        ] {
            if let Some(target) = target
                && target.sys_id != actual.value
            {
                bail!(
                    "ServiceNow did not apply the {label} change (now: {})",
                    actual.display()
                );
            }
        }
        Ok(())
    }
}

/// Accepts a plain string or a `{value, display_value}` object and keeps the value.
pub(crate) fn plain_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    field_value(deserializer).map(|field| field.value)
}

pub(crate) fn field_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<FieldValue, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(match &value {
        Value::Object(_) => FieldValue {
            value: text("value"),
            display_value: text("display_value"),
        },
        Value::String(raw) => FieldValue {
            value: raw.clone(),
            display_value: String::new(),
        },
        _ => FieldValue::default(),
    })
}

pub fn parse_update_response(body: &[u8]) -> anyhow::Result<UpdatedAssignment> {
    #[derive(Deserialize)]
    struct Envelope {
        result: UpdatedAssignment,
    }
    serde_json::from_slice::<Envelope>(body)
        .map(|envelope| envelope.result)
        .context("service portal returned a malformed update response")
}

pub fn parse_choices(body: &[u8]) -> anyhow::Result<Vec<Choice>> {
    #[derive(Deserialize)]
    struct Envelope {
        result: Vec<Choice>,
    }
    let envelope: Envelope =
        serde_json::from_slice(body).context("service portal returned a malformed choice list")?;
    Ok(envelope
        .result
        .into_iter()
        .filter(|choice| is_valid_sys_id(&choice.sys_id))
        .collect())
}

/// Extracts user sys_ids from a `sys_user_grmember` response.
pub fn parse_member_ids(body: &[u8]) -> anyhow::Result<HashSet<String>> {
    parse_reference_ids(body, "user")
}

/// Extracts the valid sys_ids of reference `field` from a group member list response.
pub fn parse_reference_ids(body: &[u8], field: &str) -> anyhow::Result<HashSet<String>> {
    #[derive(Deserialize)]
    struct Envelope {
        result: Vec<Value>,
    }
    let envelope: Envelope = serde_json::from_slice(body)
        .context("service portal returned a malformed group member list")?;
    Ok(envelope
        .result
        .iter()
        .filter_map(|member| match member.get(field)? {
            Value::Object(user) => user.get("value")?.as_str(),
            Value::String(user) => Some(user.as_str()),
            _ => None,
        })
        .filter(|id| is_valid_sys_id(id))
        .map(str::to_owned)
        .collect())
}

/// Finds the record's form in a Service Portal `form` page response.
pub fn parse_assignment_form(
    body: &[u8],
    kind: TicketKind,
    sys_id: &str,
) -> anyhow::Result<AssignmentForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_form(&page, kind, sys_id)?;
    let fields = &form["_fields"];
    Ok(AssignmentForm {
        sys_id: sys_id.to_owned(),
        number: text(form, "display_value"),
        assignment_group: parse_field(fields, "assignment_group")?,
        assigned_to: parse_field(fields, "assigned_to")?,
    })
}

pub(crate) fn find_form<'a>(
    page: &'a Value,
    kind: TicketKind,
    sys_id: &str,
) -> anyhow::Result<&'a Value> {
    search_form(page, kind.table(), Some(sys_id))
        .with_context(|| format!("{} form was not found on the portal", kind.noun()))
}

/// Finds the new-record form (`sys_id=-1`), which carries no `sys_id` of its own.
pub(crate) fn find_new_form(page: &Value, kind: TicketKind) -> anyhow::Result<&Value> {
    search_form(page, kind.table(), None)
        .with_context(|| format!("{} form was not found on the portal", kind.noun()))
}

fn search_form<'a>(value: &'a Value, table: &str, sys_id: Option<&str>) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if map.get("table").and_then(Value::as_str) == Some(table)
                && sys_id.is_none_or(|id| map.get("sys_id").and_then(Value::as_str) == Some(id))
                && map.get("_fields").is_some_and(Value::is_object)
            {
                return Some(value);
            }
            map.values()
                .find_map(|child| search_form(child, table, sys_id))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|child| search_form(child, table, sys_id)),
        _ => None,
    }
}

pub(crate) fn parse_field(fields: &Value, name: &str) -> anyhow::Result<AssignmentField> {
    let field = fields
        .get(name)
        .filter(|field| field.is_object())
        .with_context(|| format!("form does not expose {name}"))?;
    let value = text(field, "value");
    if !value.is_empty() && !is_valid_sys_id(&value) {
        bail!("form returned an invalid {name} value");
    }
    let qualifier = field
        .get("ed")
        .and_then(|ed| ed.get("qualifier"))
        .and_then(Value::as_str)
        .or_else(|| field.get("reference_qual").and_then(Value::as_str))
        .map(literal_qualifier)
        .unwrap_or_default()
        .to_owned();
    if qualifier.chars().any(char::is_control) {
        bail!("form returned an invalid {name} qualifier");
    }
    let flag = |key: &str| field.get(key).and_then(Value::as_bool).unwrap_or(false);
    Ok(AssignmentField {
        value,
        display_value: text(field, "displayValue"),
        qualifier,
        readonly: flag("readonly") || flag("sys_readonly"),
    })
}

pub(crate) fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Picker labels with "Unassigned" first, and the index of the current value.
pub fn picker_items(choices: &[Choice], current: &str) -> (Vec<String>, usize) {
    let mut labels = vec![UNASSIGNED.to_owned()];
    labels.extend(choices.iter().map(Choice::label));
    let default = if current.is_empty() {
        0
    } else {
        choices
            .iter()
            .position(|choice| choice.sys_id == current)
            .map_or(0, |index| index + 1)
    };
    (labels, default)
}

/// Picker labels for a mandatory field (no "Unassigned"), and the index of the current value.
pub fn required_picker_items(choices: &[Choice], current: &str) -> (Vec<String>, usize) {
    let labels = choices.iter().map(Choice::label).collect();
    let default = choices
        .iter()
        .position(|choice| choice.sys_id == current)
        .unwrap_or(0);
    (labels, default)
}

/// Puts the field's current value first if the choice list does not offer it, so it can be kept.
pub fn with_current(mut choices: Vec<Choice>, field: &AssignmentField) -> Vec<Choice> {
    if !field.value.is_empty() && !choices.iter().any(|choice| choice.sys_id == field.value) {
        choices.insert(
            0,
            Choice {
                sys_id: field.value.clone(),
                name: field.display().to_owned(),
                email: String::new(),
            },
        );
    }
    choices
}

/// Maps a picker index (0 = "Unassigned") to the chosen target.
pub fn selected_target(choices: &[Choice], index: usize) -> anyhow::Result<Target> {
    match index {
        0 => Ok(Target::unassigned()),
        index => choices
            .get(index - 1)
            .map(Target::from_choice)
            .context("invalid selection"),
    }
}

/// Builds an assignment group change, clearing an assignee who is not valid for the new group.
pub fn group_update(
    form: &AssignmentForm,
    group: Target,
    valid_users: Option<&[Choice]>,
) -> AssignmentUpdate {
    if group.sys_id == form.assignment_group.value {
        return AssignmentUpdate::default();
    }
    let assignee = &form.assigned_to.value;
    let clear_assignee = !assignee.is_empty()
        && valid_users.is_some_and(|users| !users.iter().any(|user| &user.sys_id == assignee));
    AssignmentUpdate {
        assignment_group: Some(group),
        assigned_to: clear_assignee.then(Target::unassigned),
        work_note: None,
    }
}

pub fn default_work_note(kind: TicketKind, group: &Target) -> String {
    format!("Moving {} to {}", kind.noun(), group.label)
}

/// Picker label of the assignment group ServiceNow derives from the service.
pub const AUTOMATIC_GROUP_LABEL: &str = "Automatic (from service)";

/// Preview line announcing that an explicitly chosen group is restored after routing.
pub fn enforced_group_notice(kind: TicketKind) -> String {
    format!(
        "If ServiceNow routes the {} to another group, spc moves it back with an automatic work note.",
        kind.noun()
    )
}

/// Work note sent with the update that restores the requested group after ServiceNow routed
/// the record to `routed` (the group-change business rule requires one).
pub fn rerouted_work_note(kind: TicketKind, routed: &FieldValue, requested: &Target) -> String {
    format!(
        "ServiceNow routed this {} to {} based on its service; moving it to {} as requested.",
        kind.noun(),
        routed.display(),
        requested.label
    )
}

/// Trims the note and rejects empty text, which the group-change business rule would refuse.
pub fn normalize_work_note(note: &str) -> anyhow::Result<String> {
    let note = note.trim();
    if note.is_empty() {
        bail!("a work note is required when changing the assignment group");
    }
    Ok(note.to_owned())
}

pub fn assignee_update(form: &AssignmentForm, user: Target) -> AssignmentUpdate {
    if user.sys_id == form.assigned_to.value {
        return AssignmentUpdate::default();
    }
    AssignmentUpdate {
        assigned_to: Some(user),
        ..AssignmentUpdate::default()
    }
}

/// Finds the current user among the users valid for the record.
pub fn find_me<'a>(
    kind: TicketKind,
    users: &'a [Choice],
    user_sys_id: &str,
    group: &str,
) -> anyhow::Result<&'a Choice> {
    users
        .iter()
        .find(|user| user.sys_id == user_sys_id)
        .with_context(|| format!("you cannot be assigned to {} of {group}", kind.plural()))
}

/// Unwraps qualifiers that are a quoted string literal in JavaScript
/// (`javascript:'active=true'`), which ServiceNow returns unevaluated; others are kept.
pub fn literal_qualifier(qualifier: &str) -> &str {
    let trimmed = qualifier.trim();
    trimmed
        .strip_prefix("javascript:")
        .map(|script| script.trim().trim_end_matches(';').trim_end())
        .and_then(|script| {
            ['\'', '"'].into_iter().find_map(|quote| {
                let inner = script.strip_prefix(quote)?.strip_suffix(quote)?;
                (!inner.contains(quote) && !inner.contains('\\')).then_some(inner)
            })
        })
        .unwrap_or(trimmed)
}

/// Joins a server-provided qualifier with additional encoded-query terms.
pub fn encoded_query(qualifier: &str, extra: &str) -> String {
    match (qualifier.is_empty(), extra.is_empty()) {
        (true, _) => extra.to_owned(),
        (false, true) => qualifier.to_owned(),
        (false, false) => format!("{qualifier}^{extra}"),
    }
}

/// A user reference qualifier with its `roles=` conditions separated out, because
/// the Table API rejects many queries on the `sys_user.roles` field.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UserQualifier {
    /// Conditions on other fields, still to be applied to `sys_user`.
    pub rest: String,
    /// AND-ed clauses; a user must hold at least one role of every clause.
    pub role_clauses: Vec<Vec<String>>,
}

/// Separates AND-ed clauses made only of `roles=<name>` terms from the rest of the qualifier.
/// Qualifiers with several queries (`^NQ`) are kept unchanged.
pub fn split_user_qualifier(qualifier: &str) -> UserQualifier {
    if qualifier.contains("^NQ") {
        return UserQualifier {
            rest: qualifier.to_owned(),
            role_clauses: Vec::new(),
        };
    }
    let mut clauses: Vec<Vec<&str>> = Vec::new();
    for term in qualifier.split('^').filter(|term| !term.is_empty()) {
        match (term.strip_prefix("OR"), clauses.last_mut()) {
            (Some(term), Some(clause)) => clause.push(term),
            _ => clauses.push(vec![term]),
        }
    }
    let mut split = UserQualifier::default();
    let mut rest = Vec::new();
    for clause in clauses {
        let roles: Option<Vec<String>> = clause
            .iter()
            .map(|term| {
                term.strip_prefix("roles=")
                    .filter(|role| is_role_name(role))
                    .map(str::to_owned)
            })
            .collect();
        match roles {
            Some(roles) => split.role_clauses.push(roles),
            None => rest.push(clause.join("^OR")),
        }
    }
    split.rest = rest.join("^");
    split
}

fn is_role_name(role: &str) -> bool {
    !role.is_empty()
        && role
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_role_clauses_from_user_qualifier() {
        let split =
            split_user_qualifier("active=true^roles=a^ORroles=b.c^nameLIKEx^ORemailLIKEy^roles=d");
        assert_eq!(split.rest, "active=true^nameLIKEx^ORemailLIKEy");
        assert_eq!(
            split.role_clauses,
            vec![vec!["a".to_owned(), "b.c".to_owned()], vec!["d".to_owned()]]
        );

        let mixed = split_user_qualifier("roles=a^ORactive=true");
        assert_eq!(mixed.rest, "roles=a^ORactive=true");
        assert!(mixed.role_clauses.is_empty());

        let multi = split_user_qualifier("roles=a^NQroles=b");
        assert_eq!(multi.rest, "roles=a^NQroles=b");
        assert!(multi.role_clauses.is_empty());
    }

    const GROUP: &str = "3cb15a42db1f0c5078ed3e48229619c8";
    const OTHER: &str = "fa84a8d3db8e901064f2949adb9619c5";
    const USER: &str = "cdd0b489dbe12c10a306174b069619b1";

    fn choice(sys_id: &str, name: &str) -> Choice {
        Choice {
            sys_id: sys_id.into(),
            name: name.into(),
            email: String::new(),
        }
    }

    fn field(value: &str, display: &str) -> AssignmentField {
        AssignmentField {
            value: value.into(),
            display_value: display.into(),
            qualifier: String::new(),
            readonly: false,
        }
    }

    fn form(group: &str, user: &str) -> AssignmentForm {
        AssignmentForm {
            sys_id: "9bcd98084791d79029ba2959736d43c0".into(),
            number: "INC001".into(),
            assignment_group: field(group, "Servicedesk"),
            assigned_to: field(user, "Kevin"),
        }
    }

    #[test]
    fn parses_nested_portal_form_fields() {
        let body = br#"{"result":{"containers":[{"widgets":[{"data":{"f":{"table":"incident","sys_id":"9bcd98084791d79029ba2959736d43c0","display_value":"INC001","_fields":{
            "assignment_group":{"value":"3cb15a42db1f0c5078ed3e48229619c8","displayValue":"Servicedesk","readonly":false,"reference_qual":"fallback","ed":{"qualifier":"active=true^typeLIKEabc"}},
            "assigned_to":{"value":"","displayValue":"","sys_readonly":true,"reference_qual":"roles=itil"}}}}}]}]}}"#;

        let form = parse_assignment_form(
            body,
            TicketKind::Incident,
            "9bcd98084791d79029ba2959736d43c0",
        )
        .unwrap();

        assert_eq!(form.number, "INC001");
        assert_eq!(form.assignment_group.value, GROUP);
        assert_eq!(form.assignment_group.qualifier, "active=true^typeLIKEabc");
        assert!(!form.assignment_group.readonly);
        assert_eq!(form.assigned_to.qualifier, "roles=itil");
        assert!(form.assigned_to.readonly);
        assert_eq!(form.assigned_to.display(), UNASSIGNED);
    }

    #[test]
    fn rejects_missing_forms_and_invalid_values() {
        let other = br#"{"result":{"f":{"table":"incident","sys_id":"abc","_fields":{}}}}"#;
        let invalid = br#"{"f":{"table":"incident","sys_id":"abc123","_fields":{"assignment_group":{"value":"x^ORy"},"assigned_to":{"value":""}}}}"#;

        assert!(parse_assignment_form(other, TicketKind::Incident, "abc123").is_err());
        assert!(parse_assignment_form(invalid, TicketKind::Incident, "abc123").is_err());
        assert!(parse_assignment_form(b"{}", TicketKind::Incident, "abc123").is_err());
    }

    #[test]
    fn parses_choices_and_members_dropping_invalid_ids() {
        let choices = parse_choices(
            br#"{"result":[{"sys_id":"abc123","name":"Ada","email":null},{"sys_id":"x^ORy","name":"Bad"}]}"#,
        )
        .unwrap();
        let members = parse_member_ids(
            br#"{"result":[{"user":{"value":"abc123","link":"x"}},{"user":"def456"},{"user":""},{"user":{"value":"x^y"}}]}"#,
        )
        .unwrap();

        assert_eq!(choices, vec![choice("abc123", "Ada")]);
        assert_eq!(members, HashSet::from(["abc123".into(), "def456".into()]));
        assert!(parse_choices(b"{}").is_err());
    }

    #[test]
    fn picker_puts_unassigned_first_and_preselects_current() {
        let choices = [choice(GROUP, "Servicedesk"), choice(OTHER, "Systeme")];

        assert_eq!(picker_items(&choices, OTHER).1, 2);
        assert_eq!(picker_items(&choices, "").1, 0);
        assert_eq!(picker_items(&choices, "unknown").1, 0);
        assert_eq!(picker_items(&choices, GROUP).0[0], UNASSIGNED);
        assert_eq!(selected_target(&choices, 0).unwrap(), Target::unassigned());
        assert_eq!(selected_target(&choices, 2).unwrap().sys_id, OTHER);
        assert!(selected_target(&choices, 3).is_err());
    }

    #[test]
    fn required_picker_omits_unassigned_and_keeps_current_value() {
        let choices = vec![choice(GROUP, "Servicedesk")];

        assert_eq!(
            required_picker_items(&choices, GROUP),
            (vec!["Servicedesk".to_owned()], 0)
        );
        assert_eq!(required_picker_items(&choices, "unknown").1, 0);

        let kept = with_current(choices.clone(), &field(OTHER, "Systeme"));
        assert_eq!(
            kept,
            vec![choice(OTHER, "Systeme"), choice(GROUP, "Servicedesk")]
        );
        assert_eq!(required_picker_items(&kept, GROUP).1, 1);
        assert_eq!(with_current(choices.clone(), &field(GROUP, "x")), choices);
        assert_eq!(with_current(choices.clone(), &field("", "")), choices);
    }

    #[test]
    fn group_change_clears_assignee_invalid_for_new_group() {
        let current = form(GROUP, USER);
        let target = Target::from_choice(&choice(OTHER, "Systeme"));

        let invalid = group_update(&current, target.clone(), Some(&[]));
        let valid = group_update(&current, target.clone(), Some(&[choice(USER, "Kevin")]));
        let to_unassigned = group_update(&current, Target::unassigned(), None);

        assert_eq!(invalid.assigned_to, Some(Target::unassigned()));
        assert_eq!(valid.assigned_to, None);
        assert_eq!(to_unassigned.assigned_to, None);
        assert_eq!(
            invalid.body(),
            serde_json::json!({"assignment_group": OTHER, "assigned_to": ""})
        );
        assert_eq!(
            invalid.describe(&current),
            vec![
                "Assignment group: Servicedesk → Systeme",
                "Assigned to: Kevin → Unassigned"
            ]
        );
        assert!(group_update(&current, Target::from_choice(&choice(GROUP, "")), None).is_empty());
    }

    #[test]
    fn assignee_change_is_noop_for_current_user_and_finds_me() {
        let current = form(GROUP, USER);
        let users = [choice(USER, "Kevin")];

        assert!(assignee_update(&current, Target::from_choice(&users[0])).is_empty());
        assert_eq!(
            assignee_update(&current, Target::unassigned()).body(),
            serde_json::json!({"assigned_to": ""})
        );
        assert_eq!(
            find_me(TicketKind::Incident, &users, USER, "Servicedesk")
                .unwrap()
                .name,
            "Kevin"
        );
        assert!(find_me(TicketKind::Incident, &users, OTHER, "Servicedesk").is_err());
    }

    #[test]
    fn verifies_update_response_values() {
        let response = parse_update_response(
            br#"{"result":{"number":{"value":"INC001","display_value":"INC001"},"assignment_group":{"value":"fa84a8d3db8e901064f2949adb9619c5","display_value":"Systeme"},"assigned_to":""}}"#,
        )
        .unwrap();
        let applied = AssignmentUpdate {
            assignment_group: Some(Target::from_choice(&choice(OTHER, "Systeme"))),
            assigned_to: Some(Target::unassigned()),
            work_note: None,
        };
        let ignored = AssignmentUpdate {
            assigned_to: Some(Target::from_choice(&choice(USER, "Kevin"))),
            ..AssignmentUpdate::default()
        };

        assert_eq!(response.number, "INC001");
        assert_eq!(response.assignment_group.display(), "Systeme");
        assert!(response.verify(&applied).is_ok());
        assert!(response.verify(&ignored).is_err());
        assert!(parse_update_response(b"{}").is_err());
    }

    #[test]
    fn group_change_carries_work_note() {
        let current = form(GROUP, "");
        let target = Target::from_choice(&choice(OTHER, "Systeme"));
        let mut update = group_update(&current, target.clone(), None);
        update.work_note =
            Some(normalize_work_note(&default_work_note(TicketKind::Incident, &target)).unwrap());

        assert_eq!(
            update.body(),
            serde_json::json!({"assignment_group": OTHER, "work_notes": "Moving incident to Systeme"})
        );
        assert_eq!(
            update.describe(&current).last().unwrap(),
            "Work note: Moving incident to Systeme"
        );
        assert_eq!(normalize_work_note("  custom  ").unwrap(), "custom");
        assert!(normalize_work_note(" \n ").is_err());
    }

    #[test]
    fn unwraps_literal_javascript_qualifiers() {
        assert_eq!(literal_qualifier("javascript:'active=true'"), "active=true");
        assert_eq!(literal_qualifier(" javascript: \"a=b^c=d\"; "), "a=b^c=d");
        assert_eq!(literal_qualifier("javascript:x('a')"), "javascript:x('a')");
        assert_eq!(
            literal_qualifier("javascript:'a' + 'b'"),
            "javascript:'a' + 'b'"
        );
        assert_eq!(literal_qualifier("roles=itil"), "roles=itil");
    }

    #[test]
    fn joins_qualifier_and_terms() {
        assert_eq!(encoded_query("", "ORDERBYname"), "ORDERBYname");
        assert_eq!(encoded_query("active=true", ""), "active=true");
        assert_eq!(
            encoded_query("roles=itil^ORroles=x", "sys_idINa,b"),
            "roles=itil^ORroles=x^sys_idINa,b"
        );
    }
}
