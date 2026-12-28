use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::assignment::{
    AUTOMATIC_GROUP_LABEL, AssignmentField, AssignmentForm, AssignmentUpdate, Choice, FieldValue,
    Target, field_value, find_form, parse_field, plain_value, text,
};
use crate::images::is_valid_sys_id;
use crate::ticket::TicketKind;

/// Service, service offering, and assignment of a record as described by the portal form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CategorizationForm {
    pub assignment: AssignmentForm,
    pub service: AssignmentField,
    pub offering: AssignmentField,
}

/// Fields to change when recategorizing; `None` keeps the current value.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CategorizationUpdate {
    pub service: Option<Target>,
    pub offering: Option<Target>,
    /// Assignment group, assignee, and the (always required) work note.
    pub assignment: AssignmentUpdate,
    /// The group ServiceNow derives from the new service is accepted ("Automatic").
    pub automatic_group: bool,
    /// Explicitly chosen group to restore if ServiceNow routes the record elsewhere.
    pub enforced_group: Option<Target>,
}

impl CategorizationUpdate {
    /// Keeps only the values that differ from the form.
    pub fn new(
        form: &CategorizationForm,
        service: Target,
        offering: Target,
        assignment: AssignmentUpdate,
    ) -> Self {
        Self {
            service: (service.sys_id != form.service.value).then_some(service),
            offering: (offering.sys_id != form.offering.value).then_some(offering),
            assignment,
            ..Self::default()
        }
    }

    /// Whether the service or offering changes, which lets ServiceNow route the group.
    pub fn changes_service(&self) -> bool {
        self.service.is_some() || self.offering.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.service.is_none() && self.offering.is_none() && self.assignment.is_empty()
    }

    pub fn body(&self) -> Value {
        let mut body = match self.assignment.body() {
            Value::Object(body) => body,
            _ => serde_json::Map::new(),
        };
        if let Some(service) = &self.service {
            body.insert("business_service".into(), service.sys_id.clone().into());
        }
        if let Some(offering) = &self.offering {
            body.insert("service_offering".into(), offering.sys_id.clone().into());
        }
        Value::Object(body)
    }

    /// Human-readable `old → new` lines for confirmation and the default work note.
    pub fn describe(&self, form: &CategorizationForm) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(service) = &self.service {
            lines.push(format!(
                "Service: {} → {}",
                form.service.display(),
                service.label
            ));
        }
        if let Some(offering) = &self.offering {
            lines.push(format!(
                "Service offering: {} → {}",
                form.offering.display(),
                offering.label
            ));
        }
        if self.automatic_group {
            lines.push(format!(
                "Assignment group: {} → {AUTOMATIC_GROUP_LABEL}",
                form.assignment.assignment_group.display()
            ));
        } else if let Some(group) = &self.enforced_group
            && self.assignment.assignment_group.is_none()
            && self.changes_service()
        {
            lines.push(format!("Assignment group: {} (kept)", group.label));
        }
        lines.extend(self.assignment.describe(&form.assignment));
        lines
    }

    /// Work note prefilled in the editor, listing the changes.
    pub fn default_work_note(&self, kind: TicketKind, form: &CategorizationForm) -> String {
        let mut without_note = self.clone();
        without_note.assignment.work_note = None;
        let mut note = format!("Recategorizing {}:", kind.noun());
        for change in without_note.describe(form) {
            note.push_str("\n- ");
            note.push_str(&change);
        }
        note
    }
}

/// Trims the note and rejects empty text; every recategorization is documented.
pub fn normalize_work_note(note: &str) -> anyhow::Result<String> {
    let note = note.trim();
    if note.is_empty() {
        bail!("a work note is required when recategorizing");
    }
    Ok(note.to_owned())
}

/// Values returned by ServiceNow after an update (`sysparm_display_value=all`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct UpdatedCategorization {
    #[serde(default, deserialize_with = "plain_value")]
    pub number: String,
    #[serde(default, deserialize_with = "field_value")]
    pub business_service: FieldValue,
    #[serde(default, deserialize_with = "field_value")]
    pub service_offering: FieldValue,
    #[serde(default, deserialize_with = "field_value")]
    pub assignment_group: FieldValue,
    #[serde(default, deserialize_with = "field_value")]
    pub assigned_to: FieldValue,
}

impl UpdatedCategorization {
    /// Describes requested values that ServiceNow stored differently (e.g. reset by a business rule).
    pub fn differences(&self, update: &CategorizationUpdate) -> Vec<String> {
        [
            ("Service", &update.service, &self.business_service),
            ("Service offering", &update.offering, &self.service_offering),
            (
                "Assignment group",
                &update.assignment.assignment_group,
                &self.assignment_group,
            ),
            (
                "Assigned to",
                &update.assignment.assigned_to,
                &self.assigned_to,
            ),
        ]
        .into_iter()
        .filter_map(|(label, target, actual)| {
            let target = target.as_ref()?;
            (target.sys_id != actual.value).then(|| {
                format!(
                    "{label}: requested {}, stored {}",
                    target.label,
                    actual.display()
                )
            })
        })
        .collect()
    }
}

pub fn parse_categorization_form(
    body: &[u8],
    kind: TicketKind,
    sys_id: &str,
) -> anyhow::Result<CategorizationForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_form(&page, kind, sys_id)?;
    let fields = &form["_fields"];
    Ok(CategorizationForm {
        assignment: AssignmentForm {
            sys_id: sys_id.to_owned(),
            number: text(form, "display_value"),
            assignment_group: parse_field(fields, "assignment_group")?,
            assigned_to: parse_field(fields, "assigned_to")?,
        },
        service: parse_field(fields, "business_service")?,
        offering: parse_field(fields, "service_offering")?,
    })
}

/// Separates service and offering in the labels of the combined picker.
pub const SERVICE_OFFERING_SEPARATOR: &str = " › ";

/// An operational service offering with the sys_id of its parent service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OfferingRow {
    pub offering: Choice,
    pub parent: String,
}

/// A service offering together with its service, chosen as one entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceOffering {
    pub service: Choice,
    pub offering: Choice,
}

impl ServiceOffering {
    /// Picker label, so a fuzzy search matches the service or the offering.
    pub fn label(&self) -> String {
        format!(
            "{}{SERVICE_OFFERING_SEPARATOR}{}",
            self.service.label(),
            self.offering.label()
        )
    }

    /// The record's current service and offering, if both are set.
    pub fn current(form: &CategorizationForm) -> Option<Self> {
        let choice = |field: &AssignmentField| Choice {
            sys_id: field.value.clone(),
            name: field.display().to_owned(),
            email: String::new(),
        };
        (!form.service.value.is_empty() && !form.offering.value.is_empty()).then(|| Self {
            service: choice(&form.service),
            offering: choice(&form.offering),
        })
    }

    fn matches(&self, service: &str, offering: &str) -> bool {
        self.service.sys_id == service && self.offering.sys_id == offering
    }
}

/// Pairs offerings with their service among `services`, sorted by service, then offering.
/// Offerings of other services are dropped, and so are services without offerings.
pub fn join_service_offerings(
    services: &[Choice],
    offerings: Vec<OfferingRow>,
) -> Vec<ServiceOffering> {
    let mut pairs: Vec<ServiceOffering> = offerings
        .into_iter()
        .filter_map(|row| {
            let service = services
                .iter()
                .find(|service| service.sys_id == row.parent)?;
            Some(ServiceOffering {
                service: service.clone(),
                offering: row.offering,
            })
        })
        .collect();
    let key = |pair: &ServiceOffering| {
        (
            pair.service.label().to_lowercase(),
            pair.offering.label().to_lowercase(),
        )
    };
    pairs.sort_by_cached_key(key);
    pairs
}

/// Puts the record's current service and offering first if the list does not offer them,
/// so they can be kept; returns the list and the index of the current pair (0 if unset).
pub fn with_current_pair(
    mut pairs: Vec<ServiceOffering>,
    form: &CategorizationForm,
) -> (Vec<ServiceOffering>, usize) {
    let position = pairs
        .iter()
        .position(|pair| pair.matches(&form.service.value, &form.offering.value));
    match (position, ServiceOffering::current(form)) {
        (Some(index), _) => (pairs, index),
        (None, Some(current)) => {
            pairs.insert(0, current);
            (pairs, 0)
        }
        (None, None) => (pairs, 0),
    }
}

/// Finds the pair of an offering given by sys_id, name, or `Service › Offering` label
/// (case-insensitive), for command-line arguments.
pub fn find_service_offering<'a>(
    pairs: &'a [ServiceOffering],
    input: &str,
) -> anyhow::Result<&'a ServiceOffering> {
    let input = input.trim();
    if let Some(pair) = pairs.iter().find(|pair| pair.offering.sys_id == input) {
        return Ok(pair);
    }
    let matches: Vec<_> = pairs
        .iter()
        .filter(|pair| {
            pair.offering.label().eq_ignore_ascii_case(input)
                || pair.label().eq_ignore_ascii_case(input)
        })
        .collect();
    match matches.as_slice() {
        [pair] => Ok(pair),
        [] => bail!("no service offering matches {input:?}"),
        _ => bail!(
            "{input:?} matches several service offerings, choose the service too: {}",
            matches
                .iter()
                .map(|pair| pair.service.label())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Parses a `service_offering` list with `sys_id`, `name`, and the `parent` reference.
pub fn parse_offering_rows(body: &[u8]) -> anyhow::Result<Vec<OfferingRow>> {
    #[derive(Deserialize)]
    struct Envelope {
        result: Vec<Value>,
    }
    let envelope: Envelope = serde_json::from_slice(body)
        .context("service portal returned a malformed service offering list")?;
    Ok(envelope
        .result
        .into_iter()
        .filter_map(|row| {
            let parent = match row.get("parent")? {
                Value::Object(parent) => parent.get("value")?.as_str()?,
                Value::String(parent) => parent.as_str(),
                _ => return None,
            }
            .to_owned();
            let offering: Choice = serde_json::from_value(row).ok()?;
            (is_valid_sys_id(&offering.sys_id) && is_valid_sys_id(&parent))
                .then_some(OfferingRow { offering, parent })
        })
        .collect())
}

pub fn parse_categorization_response(body: &[u8]) -> anyhow::Result<UpdatedCategorization> {
    #[derive(Deserialize)]
    struct Envelope {
        result: UpdatedCategorization,
    }
    serde_json::from_slice::<Envelope>(body)
        .map(|envelope| envelope.result)
        .context("service portal returned a malformed update response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assignment::group_update;

    const SYS_ID: &str = "9bcd98084791d79029ba2959736d43c0";
    const SERVICE: &str = "9918f54fc3518710dcb4b72c05013166";
    const OFFERING: &str = "8f904eb6c3d90710dcb4b72c05013117";
    const GROUP: &str = "81f790c4db7d981064f2949adb9619c4";
    const OTHER: &str = "6ac32cc64750fa506b25ee7c736d435c";

    fn target(sys_id: &str, label: &str) -> Target {
        Target::from_choice(&Choice {
            sys_id: sys_id.into(),
            name: label.into(),
            email: String::new(),
        })
    }

    fn form() -> CategorizationForm {
        let body = format!(
            r#"{{"result":{{"f":{{"table":"incident","sys_id":"{SYS_ID}","display_value":"INC001","_fields":{{
            "business_service":{{"value":"{SERVICE}","displayValue":"Cloud platforms","ed":{{"qualifier":"javascript: x"}}}},
            "service_offering":{{"value":"{OFFERING}","displayValue":"Microsoft Azure","readonly":true}},
            "assignment_group":{{"value":"{GROUP}","displayValue":"ID - Git Support"}},
            "assigned_to":{{"value":""}}}}}}}}}}"#
        );
        parse_categorization_form(body.as_bytes(), TicketKind::Incident, SYS_ID).unwrap()
    }

    fn choice(sys_id: &str, name: &str) -> Choice {
        Choice {
            sys_id: sys_id.into(),
            name: name.into(),
            email: String::new(),
        }
    }

    #[test]
    fn joins_offerings_with_their_services_sorted_and_finds_them_by_name() {
        let body = format!(
            r#"{{"result":[
            {{"sys_id":"{GROUP}","name":"SWITCH Cloud","parent":{{"value":"{SERVICE}","link":"x"}}}},
            {{"sys_id":"{SYS_ID}","name":"Git","parent":"{OTHER}"}},
            {{"sys_id":"{OTHER}","name":"Orphan","parent":"{OFFERING}"}},
            {{"sys_id":"{OFFERING}","name":"Azure","parent":""}},
            {{"sys_id":"b-d","name":"Bad","parent":"{SERVICE}"}}]}}"#
        );
        let rows = parse_offering_rows(body.as_bytes()).unwrap();
        assert_eq!(
            rows.len(),
            3,
            "invalid sys_ids and missing parents are dropped"
        );

        let services = [choice(SERVICE, "Cloud platforms"), choice(OTHER, "Code")];
        let pairs = join_service_offerings(&services, rows);
        let labels: Vec<_> = pairs.iter().map(ServiceOffering::label).collect();
        assert_eq!(labels, ["Cloud platforms › SWITCH Cloud", "Code › Git"]);

        assert_eq!(
            find_service_offering(&pairs, " git ")
                .unwrap()
                .service
                .sys_id,
            OTHER
        );
        assert_eq!(
            find_service_offering(&pairs, GROUP).unwrap().service.sys_id,
            SERVICE
        );
        assert!(find_service_offering(&pairs, "Cloud platforms › switch cloud").is_ok());
        assert!(find_service_offering(&pairs, "Azure").is_err());

        let mut twice = pairs.clone();
        twice.push(ServiceOffering {
            service: choice(SYS_ID, "Mirror"),
            offering: choice(OFFERING, "Git"),
        });
        assert_eq!(
            find_service_offering(&twice, "Git")
                .unwrap_err()
                .to_string(),
            r#""Git" matches several service offerings, choose the service too: Code, Mirror"#
        );
    }

    #[test]
    fn keeps_the_current_service_and_offering_selectable() {
        let form = form();
        let listed = vec![ServiceOffering {
            service: choice(SERVICE, "Cloud platforms"),
            offering: choice(GROUP, "SWITCH Cloud"),
        }];
        let (pairs, default) = with_current_pair(listed.clone(), &form);
        assert_eq!(default, 0);
        assert_eq!(pairs[0].label(), "Cloud platforms › Microsoft Azure");
        assert_eq!(pairs.len(), 2);

        let mut current = listed;
        current.push(pairs[0].clone());
        let (pairs, default) = with_current_pair(current, &form);
        assert_eq!((pairs.len(), default), (2, 1));
    }

    #[test]
    fn parses_service_offering_and_assignment_fields() {
        let form = form();

        assert_eq!(form.assignment.number, "INC001");
        assert_eq!(form.service.value, SERVICE);
        assert_eq!(form.service.display(), "Cloud platforms");
        assert!(form.offering.readonly);
        assert_eq!(form.assignment.assignment_group.value, GROUP);

        let missing = format!(
            r#"{{"f":{{"table":"incident","sys_id":"{SYS_ID}","_fields":{{"assignment_group":{{"value":""}},"assigned_to":{{"value":""}}}}}}}}"#
        );
        assert!(
            parse_categorization_form(missing.as_bytes(), TicketKind::Incident, SYS_ID).is_err()
        );
    }

    #[test]
    fn update_contains_only_changed_fields_and_work_note() {
        let form = form();
        let unchanged = CategorizationUpdate::new(
            &form,
            target(SERVICE, "Cloud platforms"),
            target(OFFERING, "Microsoft Azure"),
            AssignmentUpdate::default(),
        );
        assert!(unchanged.is_empty());

        let mut update = CategorizationUpdate::new(
            &form,
            target(SERVICE, "Cloud platforms"),
            target(OTHER, "SWITCH Cloud"),
            group_update(&form.assignment, target(OTHER, "ID - Cloud"), None),
        );
        assert_eq!(
            update.default_work_note(TicketKind::Incident, &form),
            "Recategorizing incident:\n- Service offering: Microsoft Azure → SWITCH Cloud\n- Assignment group: ID - Git Support → ID - Cloud"
        );
        update.assignment.work_note = Some(normalize_work_note(" moved ").unwrap());

        assert_eq!(
            update.body(),
            serde_json::json!({"service_offering": OTHER, "assignment_group": OTHER, "work_notes": "moved"})
        );
        assert_eq!(
            update.describe(&form),
            vec![
                "Service offering: Microsoft Azure → SWITCH Cloud",
                "Assignment group: ID - Git Support → ID - Cloud",
                "Work note: moved",
            ]
        );
        assert!(normalize_work_note(" \n").is_err());
    }

    #[test]
    fn describes_automatic_and_kept_groups_without_sending_them() {
        let form = form();
        let mut update = CategorizationUpdate::new(
            &form,
            target(SERVICE, "Cloud platforms"),
            target(OTHER, "SWITCH Cloud"),
            AssignmentUpdate::default(),
        );
        update.automatic_group = true;
        assert_eq!(
            update.describe(&form),
            vec![
                "Service offering: Microsoft Azure → SWITCH Cloud",
                "Assignment group: ID - Git Support → Automatic (from service)",
            ]
        );
        assert_eq!(
            update.body(),
            serde_json::json!({"service_offering": OTHER})
        );

        update.automatic_group = false;
        update.enforced_group = Some(target(GROUP, "ID - Git Support"));
        assert_eq!(
            update.describe(&form)[1],
            "Assignment group: ID - Git Support (kept)"
        );
        assert_eq!(
            update.body(),
            serde_json::json!({"service_offering": OTHER})
        );
    }

    #[test]
    fn reports_values_stored_differently_than_requested() {
        let response = parse_categorization_response(
            format!(r#"{{"result":{{"number":"INC001","business_service":{{"value":"{SERVICE}","display_value":"Cloud platforms"}},"service_offering":{{"value":"{OTHER}","display_value":"SWITCH Cloud"}},"assignment_group":{{"value":"{OTHER}","display_value":"ID - Cloud Services"}},"assigned_to":""}}}}"#).as_bytes(),
        )
        .unwrap();
        let update = CategorizationUpdate {
            offering: Some(target(OTHER, "SWITCH Cloud")),
            assignment: AssignmentUpdate {
                assignment_group: Some(target(GROUP, "ID - Git Support")),
                ..AssignmentUpdate::default()
            },
            ..CategorizationUpdate::default()
        };

        assert_eq!(response.number, "INC001");
        assert_eq!(
            response.differences(&update),
            vec!["Assignment group: requested ID - Git Support, stored ID - Cloud Services"]
        );
        assert!(parse_categorization_response(b"{}").is_err());
    }
}
