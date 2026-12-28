//! Creating incidents, UniBe cases, tasks, and changes: the new-record portal form, the user's draft,
//! and the validated request that is sent to ServiceNow.

use std::collections::BTreeMap;

use anyhow::{Context, bail};
use pulldown_cmark::{Event, Options, Parser, html};
use serde::Deserialize;
use serde_json::Value;

use crate::assignment::{
    AUTOMATIC_GROUP_LABEL, FieldValue, Target, enforced_group_notice, field_value, find_new_form,
    literal_qualifier, text,
};
use crate::change::{CHANGE_TYPES, ensure_order, is_api_time};
use crate::images::is_valid_sys_id;
use crate::journal::quote;
use crate::resolution::FieldChoice;
use crate::ticket::TicketKind;

const CALLER_FIELD: &str = "caller_id";
/// Mandatory on the incident form, but not needed by the service desk; never asked or sent.
const IGNORED_FIELDS: [&str; 1] = ["u_technical_service"];
const MAX_SHORT_DESCRIPTION: usize = 160;

/// Ticket fields `spc` asks for when creating a ticket, in prompt order.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CreateField {
    AffectedUser,
    Channel,
    ShortDescription,
    Description,
    CompetenceCenter,
    Service,
    Offering,
    AssignmentGroup,
    AssignedTo,
    /// Normal, emergency, or standard change.
    ChangeType,
    /// Planning, implementation, testing, or review change task.
    ChangeTaskType,
    ConfigurationItem,
    PlannedStart,
    PlannedEnd,
}

impl CreateField {
    pub const ALL: [CreateField; 14] = [
        Self::AffectedUser,
        Self::Channel,
        Self::ShortDescription,
        Self::Description,
        Self::CompetenceCenter,
        Self::Service,
        Self::Offering,
        Self::AssignmentGroup,
        Self::AssignedTo,
        Self::ChangeType,
        Self::ChangeTaskType,
        Self::ConfigurationItem,
        Self::PlannedStart,
        Self::PlannedEnd,
    ];

    /// The default ServiceNow field name; incident and case descriptions use HTML instead.
    pub fn name(self) -> &'static str {
        match self {
            Self::ShortDescription => "short_description",
            Self::Description => "description",
            Self::AffectedUser => "u_affected_user",
            Self::Channel => "contact_type",
            Self::CompetenceCenter => "u_competence_center",
            Self::Service => "business_service",
            Self::Offering => "service_offering",
            Self::AssignmentGroup => "assignment_group",
            Self::AssignedTo => "assigned_to",
            Self::ChangeType => "type",
            Self::ChangeTaskType => "change_task_type",
            Self::ConfigurationItem => "cmdb_ci",
            Self::PlannedStart => "start_date",
            Self::PlannedEnd => "end_date",
        }
    }

    pub fn default_label(self) -> &'static str {
        match self {
            Self::ShortDescription => "Short description",
            Self::Description => "Description",
            Self::AffectedUser => "Affected user",
            Self::Channel => "Channel",
            Self::CompetenceCenter => "Competence center",
            Self::Service => "Service",
            Self::Offering => "Service offering",
            Self::AssignmentGroup => "Assignment group",
            Self::AssignedTo => "Assigned to",
            Self::ChangeType | Self::ChangeTaskType => "Type",
            Self::ConfigurationItem => "Configuration item",
            Self::PlannedStart => "Planned start date",
            Self::PlannedEnd => "Planned end date",
        }
    }

    /// Free text instead of a value chosen from a list.
    pub fn is_text(self) -> bool {
        matches!(self, Self::ShortDescription | Self::Description)
    }

    /// A date and time typed as local `YYYY-MM-DD HH:MM`, stored as UTC API value.
    pub fn is_time(self) -> bool {
        matches!(self, Self::PlannedStart | Self::PlannedEnd)
    }

    /// Found by searching for a name instead of choosing from a full list.
    pub fn is_searched(self) -> bool {
        matches!(self, Self::AffectedUser | Self::ConfigurationItem)
    }

    /// Whether the stored value can be compared with the requested one after creation.
    fn compared(self) -> bool {
        !self.is_text() && !self.is_time()
    }

    /// Asked for even when the table's form does not show the field (the column exists).
    fn always_offered(self) -> bool {
        matches!(
            self,
            Self::ShortDescription
                | Self::Description
                | Self::AffectedUser
                | Self::Channel
                | Self::CompetenceCenter
        )
    }
}

/// A field of the new-record form.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FormField {
    pub label: String,
    /// Default value of the new record.
    pub value: String,
    pub display_value: String,
    pub mandatory: bool,
    pub readonly: bool,
    pub visible: bool,
    pub choices: Vec<FieldChoice>,
    /// Reference qualifier; usually unevaluated `javascript:` on the new-record form.
    pub qualifier: String,
}

impl FormField {
    fn display(&self) -> &str {
        if let Some(choice) = self
            .choices
            .iter()
            .find(|choice| choice.value == self.value)
        {
            return choice.label();
        }
        if self.display_value.is_empty() {
            &self.value
        } else {
            &self.display_value
        }
    }
}

/// The new-record form of a table: which fields exist, are mandatory, and their defaults.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateForm {
    pub kind: TicketKind,
    fields: BTreeMap<String, FormField>,
}

impl CreateForm {
    pub fn new(kind: TicketKind, fields: BTreeMap<String, FormField>) -> Self {
        Self { kind, fields }
    }

    pub fn field(&self, field: CreateField) -> Option<&FormField> {
        self.fields.get(self.field_name(field))
    }

    fn field_name(&self, field: CreateField) -> &'static str {
        if field == CreateField::Description {
            self.kind.create_description_field()
        } else {
            field.name()
        }
    }

    pub fn label(&self, field: CreateField) -> &str {
        self.field(field)
            .map(|form| form.label.as_str())
            .filter(|label| !label.is_empty())
            .unwrap_or(field.default_label())
    }

    /// Whether the user is asked for this field.
    pub fn offers(&self, field: CreateField) -> bool {
        if field == CreateField::Description && self.kind.supports_create() {
            return true;
        }
        // The change type is read-only on the form but chosen when creating through the API.
        if field == CreateField::ChangeType && self.kind.create_requires(field) {
            return true;
        }
        match self.field(field) {
            Some(form) => !form.readonly,
            None => field.always_offered(),
        }
    }

    /// Fields the user is asked for, in prompt order.
    pub fn offered(&self) -> Vec<CreateField> {
        self.kind
            .create_fields()
            .iter()
            .copied()
            .filter(|field| self.offers(*field))
            .collect()
    }

    pub fn required(&self, field: CreateField) -> bool {
        match field {
            _ if self.kind.create_requires(field) => true,
            CreateField::AffectedUser if self.kind.has_caller() => {
                self.is_mandatory(field.name()) || self.is_mandatory(CALLER_FIELD)
            }
            _ => self.is_mandatory(self.field_name(field)),
        }
    }

    fn is_mandatory(&self, name: &str) -> bool {
        self.fields.get(name).is_some_and(|field| field.mandatory)
    }

    /// The form's default for a choice field (e.g. the channel of new UniBe cases).
    pub fn default_choice(&self, field: CreateField) -> Option<FieldChoice> {
        let form = self.field(field)?;
        form.choices
            .iter()
            .find(|choice| choice.value == form.value)
            .cloned()
    }

    /// Selectable values of a choice field taken from the form (channel, change type),
    /// without the "-- None --" entry.
    pub fn choices(&self, field: CreateField) -> Vec<FieldChoice> {
        let choices = self
            .field(field)
            .map(|form| form.choices.clone())
            .unwrap_or_default();
        if field != CreateField::ChangeType {
            return choices;
        }
        CHANGE_TYPES
            .iter()
            .map(|value| {
                choices
                    .iter()
                    .find(|choice| choice.value == *value)
                    .cloned()
                    .unwrap_or_else(|| FieldChoice {
                        value: (*value).to_owned(),
                        label: capitalized(value),
                    })
            })
            .collect()
    }

    /// Selectable values of any choice field of the form (e.g. `close_code`).
    pub fn choices_named(&self, name: &str) -> Vec<FieldChoice> {
        self.fields
            .get(name)
            .map(|field| field.choices.clone())
            .unwrap_or_default()
    }

    /// The assignment group qualifier if it is a plain encoded query.
    pub fn group_qualifier(&self) -> &str {
        self.field(CreateField::AssignmentGroup)
            .map(|field| literal_qualifier(&field.qualifier))
            .filter(|qualifier| !qualifier.is_empty() && !qualifier.starts_with("javascript:"))
            .unwrap_or("active=true")
    }

    /// The assignee qualifier if it is a plain encoded query; empty otherwise.
    pub fn user_qualifier(&self) -> &str {
        self.field(CreateField::AssignedTo)
            .map(|field| literal_qualifier(&field.qualifier))
            .filter(|qualifier| !qualifier.starts_with("javascript:"))
            .unwrap_or_default()
    }

    /// Mandatory, editable form fields `spc` does not ask for: those with a default are sent
    /// with it, the others are returned as missing labels.
    fn unasked_mandatory(&self) -> (Vec<(&str, &FormField)>, Vec<String>) {
        let mut defaults = Vec::new();
        let mut missing = Vec::new();
        for (name, field) in &self.fields {
            let asked = CreateField::ALL
                .iter()
                .any(|known| self.field_name(*known) == name)
                || (name == CALLER_FIELD && self.kind.has_caller())
                || IGNORED_FIELDS.contains(&name.as_str());
            if asked || !field.mandatory || field.readonly || !field.visible {
                continue;
            }
            if field.value.is_empty() {
                missing.push(field.label.clone());
            } else {
                defaults.push((name.as_str(), field));
            }
        }
        (defaults, missing)
    }
}

/// Values entered so far; choice and reference fields hold value (or sys_id) and label.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CreateDraft {
    pub short_description: String,
    pub description: String,
    values: BTreeMap<CreateField, FieldChoice>,
}

impl CreateDraft {
    pub fn get(&self, field: CreateField) -> Option<&FieldChoice> {
        self.values.get(&field)
    }

    /// Sets a choice or reference field; `None` clears it. A different competence center
    /// clears the service and offering, a different service the offering.
    pub fn set(&mut self, field: CreateField, value: Option<FieldChoice>) {
        if self.get(field) != value.as_ref() {
            let dependents: &[CreateField] = match field {
                CreateField::CompetenceCenter => &[CreateField::Service, CreateField::Offering],
                CreateField::Service => &[CreateField::Offering],
                CreateField::AssignmentGroup => &[CreateField::AssignedTo],
                _ => &[],
            };
            for dependent in dependents {
                self.values.remove(dependent);
            }
        }
        match value {
            Some(value) => {
                self.values.insert(field, value);
            }
            None => {
                self.values.remove(&field);
            }
        }
    }

    /// The value as shown in forms; empty if unset.
    pub fn display(&self, field: CreateField) -> String {
        match field {
            CreateField::ShortDescription => self.short_description.clone(),
            CreateField::Description => self.description.clone(),
            _ => self
                .get(field)
                .map(|value| value.label().to_owned())
                .unwrap_or_default(),
        }
    }

    /// Validates the draft against the form and builds the request.
    pub fn request(&self, form: &CreateForm) -> anyhow::Result<CreateRequest> {
        let short_description = self.short_description.trim();
        if short_description.chars().any(char::is_control) {
            bail!("the short description must be a single line");
        }
        if short_description.chars().count() > MAX_SHORT_DESCRIPTION {
            bail!("the short description is longer than {MAX_SHORT_DESCRIPTION} characters");
        }
        let description = self.description.trim();

        let mut missing = Vec::new();
        let mut fields = Vec::new();
        let mut automatic_group = false;
        for field in form.offered() {
            let value = match field {
                CreateField::ShortDescription => {
                    (!short_description.is_empty()).then(|| plain(short_description))
                }
                CreateField::Description => (!description.is_empty()).then(|| {
                    if form.kind.supports_create() {
                        plain(&description_html(description))
                    } else {
                        plain(description)
                    }
                }),
                CreateField::AssignmentGroup
                    if self
                        .get(field)
                        .is_some_and(|value| value.value == AUTOMATIC_GROUP) =>
                {
                    if !form.kind.routes_group_by_service() {
                        bail!(
                            "{}s do not derive the assignment group from the service",
                            form.kind.noun()
                        );
                    }
                    automatic_group = true;
                    continue;
                }
                _ => self.get(field).cloned(),
            };
            match value {
                Some(value) => {
                    validate_value(form, field, &value)?;
                    fields.push((field, value));
                }
                None if form.required(field) => missing.push(form.label(field).to_owned()),
                None => {}
            }
        }
        if !missing.is_empty() {
            bail!("missing mandatory fields: {}", missing.join(", "));
        }
        let time = |field| self.get(field).map_or("", |value| value.value.as_str());
        ensure_order(
            time(CreateField::PlannedStart),
            time(CreateField::PlannedEnd),
        )?;
        let (defaults, unsupported) = form.unasked_mandatory();
        if !unsupported.is_empty() {
            bail!(
                "the {} form requires fields spc cannot set: {}",
                form.kind.noun(),
                unsupported.join(", ")
            );
        }
        Ok(CreateRequest {
            kind: form.kind,
            description_preview: (!description.is_empty()).then(|| description.to_owned()),
            labels: CreateField::ALL
                .into_iter()
                .map(|field| (field, form.label(field).to_owned()))
                .collect(),
            fields,
            defaults: defaults
                .into_iter()
                .map(|(name, field)| {
                    (
                        name.to_owned(),
                        FieldChoice {
                            value: field.value.clone(),
                            label: format!("{}: {} (default)", field.label, field.display()),
                        },
                    )
                })
                .collect(),
            links: Vec::new(),
            automatic_group,
        })
    }
}

/// Value of the assignment group choice that leaves the group to ServiceNow's service routing.
pub const AUTOMATIC_GROUP: &str = "automatic";

/// The "Automatic (from service)" assignment group choice.
pub fn automatic_group_choice() -> FieldChoice {
    FieldChoice {
        value: AUTOMATIC_GROUP.to_owned(),
        label: AUTOMATIC_GROUP_LABEL.to_owned(),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn plain(text: &str) -> FieldChoice {
    FieldChoice {
        value: text.to_owned(),
        label: String::new(),
    }
}

fn description_html(markdown: &str) -> String {
    let parser = Parser::new_ext(markdown, Options::all()).map(|event| match event {
        Event::Html(content) | Event::InlineHtml(content) => Event::Text(content),
        other => other,
    });
    let mut html_text = String::new();
    html::push_html(&mut html_text, parser);
    html_text
}

fn validate_value(
    form: &CreateForm,
    field: CreateField,
    value: &FieldChoice,
) -> anyhow::Result<()> {
    let label = form.label(field);
    match field {
        CreateField::ShortDescription | CreateField::Description => {}
        CreateField::PlannedStart | CreateField::PlannedEnd => {
            if !is_api_time(&value.value) {
                bail!("{label} is not a valid date and time");
            }
        }
        CreateField::Channel | CreateField::ChangeType | CreateField::ChangeTaskType => {
            let choices = form.choices(field);
            if value.value.chars().any(char::is_control)
                || (!choices.is_empty() && !choices.iter().any(|c| c.value == value.value))
            {
                bail!("{label} {:?} is not offered by the form", value.label());
            }
        }
        _ => {
            if !is_valid_sys_id(&value.value) {
                bail!("{label} sys_id is invalid");
            }
        }
    }
    Ok(())
}

/// A validated ticket to create.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateRequest {
    pub kind: TicketKind,
    description_preview: Option<String>,
    labels: BTreeMap<CreateField, String>,
    fields: Vec<(CreateField, FieldChoice)>,
    /// Mandatory fields sent with the form's default value, with a preview line.
    defaults: Vec<(String, FieldChoice)>,
    /// Reference fields set by `spc` itself (e.g. the incident of a new task), with a label.
    links: Vec<(&'static str, String, FieldChoice)>,
    /// No group is sent; ServiceNow derives it from the service.
    automatic_group: bool,
}

impl CreateRequest {
    /// The explicitly chosen group ServiceNow may route away from based on the service.
    pub fn enforced_group(&self) -> Option<Target> {
        if !self.kind.routes_group_by_service() {
            return None;
        }
        self.fields
            .iter()
            .find(|(field, _)| *field == CreateField::AssignmentGroup)
            .map(|(_, value)| Target {
                sys_id: value.value.clone(),
                label: value.label().to_owned(),
            })
    }

    /// Sets reference field `name` (shown as `label`) to the record `sys_id` (shown as `display`).
    pub fn link(
        &mut self,
        name: &'static str,
        label: &str,
        sys_id: &str,
        display: &str,
    ) -> anyhow::Result<()> {
        if !is_valid_sys_id(sys_id) {
            bail!("{label} sys_id is invalid");
        }
        self.links.retain(|(existing, _, _)| *existing != name);
        self.links.push((
            name,
            label.to_owned(),
            FieldChoice {
                value: sys_id.to_owned(),
                label: display.to_owned(),
            },
        ));
        Ok(())
    }

    pub fn body(&self) -> Value {
        let mut body = serde_json::Map::new();
        for (name, value) in &self.defaults {
            body.insert(name.clone(), value.value.clone().into());
        }
        for (name, _, value) in &self.links {
            body.insert((*name).into(), value.value.clone().into());
        }
        for (field, value) in &self.fields {
            let name = if *field == CreateField::Description {
                self.kind.create_description_field()
            } else {
                field.name()
            };
            body.insert(name.into(), value.value.clone().into());
            if *field == CreateField::AffectedUser && self.kind.has_caller() {
                body.insert(CALLER_FIELD.into(), value.value.clone().into());
            }
        }
        Value::Object(body)
    }

    /// Fields to return in the creation response.
    pub fn response_fields(&self) -> String {
        let mut fields = vec!["sys_id", "number"];
        fields.extend(
            self.fields
                .iter()
                .filter(|(field, _)| field.compared())
                .map(|(field, _)| field.name()),
        );
        fields.join(",")
    }

    fn label(&self, field: CreateField) -> &str {
        self.labels
            .get(&field)
            .map_or(field.default_label(), String::as_str)
    }

    /// The record to be created, for the confirmation preview.
    pub fn describe(&self) -> String {
        let mut lines = vec![format!("New {}:", self.kind.noun())];
        for (_, label, value) in &self.links {
            lines.push(format!("  {label}: {}", value.label()));
        }
        for (field, value) in &self.fields {
            match field {
                CreateField::Description => {}
                CreateField::ShortDescription => {
                    lines.push(format!("  {}: {}", self.label(*field), value.value));
                }
                CreateField::AffectedUser if self.kind.has_caller() => lines.push(format!(
                    "  {} (and caller): {}",
                    self.label(*field),
                    value.label()
                )),
                _ => lines.push(format!("  {}: {}", self.label(*field), value.label())),
            }
        }
        if self.automatic_group {
            lines.push(format!(
                "  {}: {AUTOMATIC_GROUP_LABEL}",
                self.label(CreateField::AssignmentGroup)
            ));
        }
        for (_, value) in &self.defaults {
            lines.push(format!("  {}", value.label));
        }
        if self.enforced_group().is_some() {
            lines.push(format!("  {}", enforced_group_notice(self.kind)));
        }
        if let Some(description) = &self.description_preview {
            lines.push(format!("  {}:", self.label(CreateField::Description)));
            lines.push(quote(description));
        }
        lines.join("\n")
    }
}

/// The record returned by ServiceNow after creation (`sysparm_display_value=all`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CreatedTicket {
    pub sys_id: String,
    pub number: String,
    fields: BTreeMap<String, FieldValue>,
}

impl CreatedTicket {
    /// A stored field returned in the creation response.
    pub fn field(&self, name: &str) -> Option<&FieldValue> {
        self.fields.get(name)
    }

    /// Replaces a stored value after a follow-up update changed it.
    pub fn set_field(&mut self, name: &str, value: FieldValue) {
        self.fields.insert(name.to_owned(), value);
    }

    /// Requested values that ServiceNow stored differently (e.g. reset by a business rule).
    pub fn differences(&self, request: &CreateRequest) -> Vec<String> {
        request
            .fields
            .iter()
            .filter(|(field, _)| field.compared())
            .filter_map(|(field, value)| {
                let stored = self.fields.get(field.name())?;
                (stored.value != value.value).then(|| {
                    let now = if stored.value.is_empty() {
                        "empty"
                    } else if stored.display_value.is_empty() {
                        &stored.value
                    } else {
                        &stored.display_value
                    };
                    format!(
                        "{}: requested {}, stored {now}",
                        request.label(*field),
                        value.label()
                    )
                })
            })
            .collect()
    }
}

pub fn parse_create_response(body: &[u8], kind: TicketKind) -> anyhow::Result<CreatedTicket> {
    #[derive(Deserialize)]
    struct Envelope {
        result: serde_json::Map<String, Value>,
    }
    let envelope: Envelope = serde_json::from_slice(body).with_context(|| {
        format!(
            "service portal returned a malformed response for the new {}",
            kind.noun()
        )
    })?;
    let mut fields: BTreeMap<String, FieldValue> = envelope
        .result
        .into_iter()
        .map(|(name, value)| Ok((name, field_value(value)?)))
        .collect::<Result<_, serde_json::Error>>()
        .context("service portal returned malformed field values")?;
    let sys_id = fields.remove("sys_id").unwrap_or_default().value;
    let number = fields.remove("number").unwrap_or_default().value;
    if number.is_empty() || number.chars().any(char::is_control) || !is_valid_sys_id(&sys_id) {
        bail!(
            "ServiceNow did not return the number of the new {}",
            kind.noun()
        );
    }
    Ok(CreatedTicket {
        sys_id,
        number,
        fields,
    })
}

/// Reads the fields of the new-record `form` page.
pub fn parse_create_form(body: &[u8], kind: TicketKind) -> anyhow::Result<CreateForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_new_form(&page, kind)?;
    let fields = form["_fields"]
        .as_object()
        .context("form does not expose its fields")?
        .iter()
        // Dot-walked fields (e.g. `caller_id.phone`) only display related records.
        .filter(|(name, field)| !name.contains('.') && field.is_object())
        .map(|(name, field)| (name.clone(), parse_form_field(field)))
        .collect();
    Ok(CreateForm::new(kind, fields))
}

fn parse_form_field(field: &Value) -> FormField {
    let flag = |key: &str| field.get(key).and_then(Value::as_bool);
    FormField {
        label: text(field, "label"),
        value: text(field, "value"),
        display_value: text(field, "displayValue"),
        mandatory: flag("mandatory").unwrap_or(false),
        readonly: flag("readonly").unwrap_or(false) || flag("sys_readonly").unwrap_or(false),
        visible: flag("visible").unwrap_or(true),
        choices: field
            .get("choices")
            .and_then(Value::as_array)
            .map(|choices| {
                choices
                    .iter()
                    .map(|choice| FieldChoice {
                        value: text(choice, "value"),
                        label: text(choice, "label"),
                    })
                    .filter(|choice| {
                        !choice.value.is_empty() && !choice.value.chars().any(char::is_control)
                    })
                    .collect()
            })
            .unwrap_or_default(),
        qualifier: field
            .get("ed")
            .and_then(|ed| ed.get("qualifier"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    }
}

/// Finds a choice by value (or sys_id) or by label (case-insensitive), for command-line arguments.
pub fn find_choice<'a>(
    choices: &'a [FieldChoice],
    label: &str,
    input: &str,
) -> anyhow::Result<&'a FieldChoice> {
    let input = input.trim();
    if let Some(choice) = choices.iter().find(|choice| choice.value == input) {
        return Ok(choice);
    }
    let matches: Vec<_> = choices
        .iter()
        .filter(|choice| choice.label().eq_ignore_ascii_case(input))
        .collect();
    match matches.as_slice() {
        [choice] => Ok(choice),
        [] => bail!("no {} matches {input:?}", label.to_lowercase()),
        _ => bail!("{input:?} matches several {} entries", label.to_lowercase()),
    }
}

/// Portal form fixtures; also used by the tests of dependent crates (`test-support`).
#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub mod tests {
    use super::*;

    pub const INCIDENT_FORM: &str = r#"{"result":{"containers":[{"form":{
        "table":"incident","sys_id":"-1","_fields":{
        "short_description":{"label":"Short description","mandatory":false,"readonly":false,"visible":true,"value":""},
        "u_description_html":{"label":"Description (HTML)","mandatory":true,"readonly":false,"visible":true,"value":""},
        "caller_id":{"label":"Caller","mandatory":false,"value":""},
        "caller_id.phone":{"label":"Business phone","mandatory":true,"value":""},
        "u_affected_user":{"label":"Affected user","mandatory":false,"value":""},
        "contact_type":{"label":"Channel","mandatory":true,"value":"","choices":[
            {"label":"-- None --","value":""},{"label":"E-Mail","value":"email"},{"label":"Phone","value":"phone"}]},
        "u_competence_center":{"label":"Competence Center","mandatory":true,"value":"",
            "ed":{"qualifier":"javascript:new global.BiHaTask().getCompetenceCenterRefQual(current);"}},
        "u_technical_service":{"label":"Technical service","mandatory":true,"value":""},
        "business_service":{"label":"Service","mandatory":true,"value":""},
        "service_offering":{"label":"Service offering","mandatory":true,"value":""},
        "assignment_group":{"label":"Assignment group","mandatory":true,"value":"",
            "ed":{"qualifier":"active=true^typeLIKEabc"}},
        "impact":{"label":"Impact","mandatory":true,"value":"3","choices":[{"label":"3 - Low","value":"3"}]},
        "opened_by":{"label":"Opened by","mandatory":true,"readonly":true,"value":"0123456789abcdef0123456789abcdef"},
        "state":{"label":"State","mandatory":false,"value":"1"}}}}]}}"#;

    pub const CASE_FORM: &str = r#"{"result":{"form":{"table":"sn_customerservice_unibe_case","_fields":{
        "short_description":{"label":"Short description","mandatory":true,"value":""},
        "u_description_html":{"label":"Description (HTML)","mandatory":true,"value":""},
        "contact_type":{"label":"Channel","mandatory":false,"value":"web","choices":[
            {"label":"Web","value":"web"},{"label":"Phone","value":"phone"}]},
        "business_service":{"label":"Service","mandatory":false,"value":""},
        "service_offering":{"label":"Service offering","mandatory":false,"value":""},
        "assignment_group":{"label":"Assignment group","mandatory":true,"value":""}}}}}"#;

    pub const CHANGE_FORM: &str = r#"{"result":{"containers":[{"form":{
        "table":"change_request","sys_id":"-1","_fields":{
        "type":{"label":"Type","mandatory":false,"readonly":true,"value":"normal","choices":[
            {"label":"Standard","value":"standard"},{"label":"Normal","value":"normal"},
            {"label":"Emergency","value":"emergency"},{"label":"Model","value":"model"}]},
        "short_description":{"label":"Short description","mandatory":true,"value":""},
        "description":{"label":"Description","mandatory":false,"value":""},
        "u_competence_center":{"label":"Competence Center","mandatory":false,"value":""},
        "cmdb_ci":{"label":"Configuration item","mandatory":true,"value":""},
        "assignment_group":{"label":"Assignment group","mandatory":false,"value":"",
            "ed":{"qualifier":"active=true"}},
        "start_date":{"label":"Planned start date","mandatory":false,"value":""},
        "end_date":{"label":"Planned end date","mandatory":false,"value":""},
        "risk":{"label":"Risk","mandatory":true,"value":"3","choices":[{"label":"Moderate","value":"3"}]},
        "close_code":{"label":"Close code","mandatory":false,"value":"","choices":[
            {"label":"-- None --","value":""},{"label":"Successful","value":"successful"},
            {"label":"Unsuccessful","value":"unsuccessful"}]}}}}]}}"#;

    pub fn change_draft() -> CreateDraft {
        let mut draft = CreateDraft {
            short_description: "Patch web".into(),
            description: "Kernel update.".into(),
            ..CreateDraft::default()
        };
        draft.set(
            CreateField::ChangeType,
            Some(choice("emergency", "Emergency")),
        );
        draft.set(
            CreateField::ConfigurationItem,
            Some(choice(&id(3), "web01")),
        );
        draft.set(CreateField::AssignmentGroup, Some(choice(&id(6), "Desk")));
        draft.set(
            CreateField::PlannedStart,
            Some(choice("2026-12-23 08:00:00", "2026-12-23 09:00")),
        );
        draft.set(
            CreateField::PlannedEnd,
            Some(choice("2026-12-23 10:00:00", "2026-12-23 11:00")),
        );
        draft
    }

    #[test]
    fn change_form_offers_change_types_and_close_codes() {
        let form = parse_create_form(CHANGE_FORM.as_bytes(), TicketKind::Change).unwrap();
        assert!(form.offers(CreateField::ChangeType));
        assert!(form.required(CreateField::ConfigurationItem));
        assert_eq!(
            form.choices(CreateField::ChangeType),
            vec![
                choice("normal", "Normal"),
                choice("emergency", "Emergency"),
                choice("standard", "Standard")
            ]
        );
        assert_eq!(
            form.choices_named("close_code"),
            vec![
                choice("successful", "Successful"),
                choice("unsuccessful", "Unsuccessful")
            ]
        );
    }

    #[test]
    fn change_request_sends_type_ci_schedule_and_rejects_reversed_times() {
        let form = parse_create_form(CHANGE_FORM.as_bytes(), TicketKind::Change).unwrap();
        let request = change_draft().request(&form).unwrap();
        let body = request.body();
        assert_eq!(body["type"], "emergency");
        assert_eq!(body["cmdb_ci"], id(3));
        assert_eq!(body["start_date"], "2026-12-23 08:00:00");
        assert_eq!(body["end_date"], "2026-12-23 10:00:00");
        assert_eq!(body["risk"], "3");
        assert!(body.get("caller_id").is_none());

        let mut reversed = change_draft();
        reversed.set(
            CreateField::PlannedEnd,
            Some(choice("2026-12-23 07:00:00", "2026-12-23 08:00")),
        );
        assert!(reversed.request(&form).is_err());
    }

    pub fn id(n: u8) -> String {
        format!("{n:032x}")
    }

    pub fn choice(value: &str, label: &str) -> FieldChoice {
        FieldChoice {
            value: value.to_owned(),
            label: label.to_owned(),
        }
    }

    pub fn incident_draft() -> CreateDraft {
        let mut draft = CreateDraft {
            short_description: "  Printer broken ".into(),
            description: "It jams.\n".into(),
            ..CreateDraft::default()
        };
        draft.set(CreateField::AffectedUser, Some(choice(&id(1), "Ann")));
        draft.set(CreateField::Channel, Some(choice("phone", "Phone")));
        draft.set(CreateField::CompetenceCenter, Some(choice(&id(2), "ID")));
        draft.set(CreateField::Service, Some(choice(&id(4), "Workplace")));
        draft.set(CreateField::Offering, Some(choice(&id(5), "Printing")));
        draft.set(CreateField::AssignmentGroup, Some(choice(&id(6), "Desk")));
        draft
    }

    #[test]
    fn automatic_group_is_not_sent_and_explicit_groups_are_enforced() {
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        assert!(form.required(CreateField::AssignmentGroup));
        let mut draft = incident_draft();
        let explicit = draft.request(&form).unwrap();
        assert_eq!(
            explicit.enforced_group().map(|group| group.sys_id),
            Some(id(6))
        );
        assert!(explicit.describe().contains("spc moves it back"));

        draft.set(CreateField::AssignmentGroup, Some(automatic_group_choice()));
        let automatic = draft.request(&form).unwrap();
        assert!(automatic.body().get("assignment_group").is_none());
        assert_eq!(automatic.enforced_group(), None);
        let preview = automatic.describe();
        assert!(preview.contains("Assignment group: Automatic (from service)"));
        assert!(!preview.contains("spc moves it back"));
    }

    #[test]
    fn parses_new_form_fields_labels_and_mandatory_flags() {
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        assert_eq!(
            form.label(CreateField::CompetenceCenter),
            "Competence Center"
        );
        let offered = form.offered();
        assert_eq!(offered.len(), TicketKind::Incident.create_fields().len());
        assert!(!offered.contains(&CreateField::AssignedTo));
        assert!(form.required(CreateField::Channel));
        assert!(form.required(CreateField::Description));
        assert!(!form.required(CreateField::AffectedUser));
        assert_eq!(
            form.choices(CreateField::Channel),
            vec![choice("email", "E-Mail"), choice("phone", "Phone")]
        );
        assert_eq!(form.group_qualifier(), "active=true^typeLIKEabc");

        let case = parse_create_form(CASE_FORM.as_bytes(), TicketKind::UniBeCase).unwrap();
        assert!(case.offers(CreateField::CompetenceCenter));
        assert!(!case.required(CreateField::CompetenceCenter));
        assert_eq!(
            case.default_choice(CreateField::Channel),
            Some(choice("web", "Web"))
        );
        assert_eq!(case.group_qualifier(), "active=true");
    }

    #[test]
    fn builds_body_with_caller_and_form_defaults_and_previews_every_field() {
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        let request = incident_draft().request(&form).unwrap();
        assert_eq!(
            request.body(),
            serde_json::json!({
                "short_description": "Printer broken",
                "u_description_html": "<p>It jams.</p>\n",
                "u_affected_user": id(1),
                "caller_id": id(1),
                "contact_type": "phone",
                "u_competence_center": id(2),
                "business_service": id(4),
                "service_offering": id(5),
                "assignment_group": id(6),
                "impact": "3",
            })
        );
        let preview = request.describe();
        for expected in [
            "New incident:",
            "Short description: Printer broken",
            "Affected user (and caller): Ann",
            "Channel: Phone",
            "Competence Center: ID",
            "Service: Workplace",
            "Service offering: Printing",
            "Assignment group: Desk",
            "Impact: 3 - Low (default)",
            "│ It jams.",
        ] {
            assert!(preview.contains(expected), "{expected:?} in {preview}");
        }
        assert!(
            request
                .response_fields()
                .starts_with("sys_id,number,u_affected_user")
        );
    }

    #[test]
    fn changing_competence_center_or_service_clears_dependent_choices() {
        let mut draft = incident_draft();
        draft.set(CreateField::CompetenceCenter, Some(choice(&id(2), "ID")));
        assert!(draft.get(CreateField::Offering).is_some());
        draft.set(CreateField::Service, Some(choice(&id(7), "Mail")));
        assert_eq!(draft.get(CreateField::Offering), None);
        draft.set(CreateField::Offering, Some(choice(&id(5), "Printing")));
        draft.set(CreateField::CompetenceCenter, Some(choice(&id(8), "UB")));
        assert_eq!(draft.get(CreateField::Service), None);
        assert_eq!(draft.get(CreateField::Offering), None);
        assert!(draft.get(CreateField::AssignmentGroup).is_some());
    }

    #[test]
    fn rejects_missing_mandatory_and_invalid_values() {
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        let mut draft = incident_draft();
        draft.set(CreateField::Channel, None);
        draft.set(CreateField::CompetenceCenter, None);
        let error = draft.request(&form).unwrap_err().to_string();
        assert_eq!(
            error,
            "missing mandatory fields: Channel, Competence Center, Service, Service offering"
        );

        let mut draft = incident_draft();
        draft.set(CreateField::Channel, Some(choice("fax", "Fax")));
        assert!(draft.request(&form).is_err());
        let mut draft = incident_draft();
        draft.set(CreateField::Service, Some(choice("x'", "Bad")));
        assert!(draft.request(&form).is_err());
        let mut draft = incident_draft();
        draft.short_description = "a\nb".into();
        assert!(draft.request(&form).is_err());
        let mut draft = incident_draft();
        draft.short_description = " ".into();
        assert!(draft.request(&form).is_err());
        let mut draft = incident_draft();
        draft.description.clear();
        assert_eq!(
            draft.request(&form).unwrap_err().to_string(),
            "missing mandatory fields: Description (HTML)"
        );
        let case_form = parse_create_form(CASE_FORM.as_bytes(), TicketKind::UniBeCase).unwrap();
        let mut case = CreateDraft {
            short_description: "Question".into(),
            ..CreateDraft::default()
        };
        case.set(CreateField::AssignmentGroup, Some(choice(&id(6), "Desk")));
        assert_eq!(
            case.request(&case_form).unwrap_err().to_string(),
            "missing mandatory fields: Description (HTML)"
        );
    }

    #[test]
    fn refuses_unknown_mandatory_fields_without_default() {
        let body = INCIDENT_FORM.replace(
            r#""state":{"#,
            r#""u_unknown":{"label":"Unknown","mandatory":true,"value":""},"state":{"#,
        );
        let form = parse_create_form(body.as_bytes(), TicketKind::Incident).unwrap();
        let error = incident_draft().request(&form).unwrap_err().to_string();
        assert!(error.contains("cannot set: Unknown"), "{error}");
    }

    #[test]
    fn case_needs_only_its_mandatory_fields_and_has_no_caller() {
        let form = parse_create_form(CASE_FORM.as_bytes(), TicketKind::UniBeCase).unwrap();
        let mut draft = CreateDraft {
            short_description: "Question".into(),
            description: "See *details*.".into(),
            ..CreateDraft::default()
        };
        draft.set(CreateField::AffectedUser, Some(choice(&id(1), "Ann")));
        draft.set(CreateField::AssignmentGroup, Some(choice(&id(6), "Desk")));
        let body = draft.request(&form).unwrap().body();
        assert_eq!(
            body,
            serde_json::json!({
                "short_description": "Question",
                "u_description_html": "<p>See <em>details</em>.</p>\n",
                "u_affected_user": id(1),
                "assignment_group": id(6),
            })
        );
    }

    #[test]
    fn renders_markdown_and_escapes_raw_html_in_creation_body() {
        let form = parse_create_form(CASE_FORM.as_bytes(), TicketKind::UniBeCase).unwrap();
        let mut draft = CreateDraft {
            short_description: "Question".into(),
            description: "# Heading\n\nA **bold** <script>alert(1)</script> line.".into(),
            ..CreateDraft::default()
        };
        draft.set(CreateField::AssignmentGroup, Some(choice(&id(6), "Desk")));
        let request = draft.request(&form).unwrap();
        let body = request.body();
        let html = body["u_description_html"].as_str().unwrap();
        assert!(html.contains("<h1>Heading</h1>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(!body.as_object().unwrap().contains_key("description"));
        assert!(request.describe().contains("A **bold** <script>"));
    }

    #[test]
    fn html_description_is_sent_even_if_form_omits_or_locks_field() {
        let mut form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        form.fields.remove("u_description_html");
        assert!(form.offers(CreateField::Description));
        assert!(form.required(CreateField::Description));
        assert!(
            incident_draft()
                .request(&form)
                .unwrap()
                .body()
                .get("u_description_html")
                .is_some()
        );

        form.fields.insert(
            "u_description_html".into(),
            FormField {
                readonly: true,
                mandatory: true,
                ..FormField::default()
            },
        );
        assert!(form.offers(CreateField::Description));
        assert!(incident_draft().request(&form).is_ok());
    }

    #[test]
    fn parses_response_and_reports_changed_values() {
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        let request = incident_draft().request(&form).unwrap();
        let body = format!(
            r#"{{"result":{{"sys_id":{{"value":"{}"}},"number":{{"value":"INC0000123"}},
            "assignment_group":{{"value":"{}","display_value":"Other"}},
            "contact_type":{{"value":"phone","display_value":"Phone"}}}}}}"#,
            id(9),
            id(7)
        );
        let created = parse_create_response(body.as_bytes(), TicketKind::Incident).unwrap();
        assert_eq!(created.number, "INC0000123");
        assert_eq!(
            created.differences(&request),
            vec!["Assignment group: requested Desk, stored Other".to_owned()]
        );
        assert!(parse_create_response(br#"{"result":{}}"#, TicketKind::Incident).is_err());
    }

    #[test]
    fn finds_choices_by_value_or_label() {
        let choices = [choice("email", "E-Mail"), choice("phone", "Phone")];
        assert_eq!(
            find_choice(&choices, "Channel", "phone").unwrap().value,
            "phone"
        );
        assert_eq!(
            find_choice(&choices, "Channel", " e-mail ").unwrap().value,
            "email"
        );
        assert!(find_choice(&choices, "Channel", "fax").is_err());
    }
}
