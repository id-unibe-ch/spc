use anyhow::{Context, bail};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The ServiceNow task tables `spc` works with; everything table-specific is derived from here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicketKind {
    Incident,
    UniBeCase,
}

#[derive(Clone, Debug)]
pub struct ListedTicket {
    pub kind: TicketKind,
    pub summary: TicketSummary,
}

impl ListedTicket {
    pub fn from_summary(kind: TicketKind, summary: TicketSummary) -> Self {
        Self { kind, summary }
    }
}

impl TicketKind {
    pub fn table(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "sn_customerservice_unibe_case",
        }
    }

    /// Singular name used in messages, e.g. "incident".
    pub fn noun(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "UniBe case",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Incident => "incidents",
            Self::UniBeCase => "UniBe cases",
        }
    }

    /// The `spc` subcommand for this kind.
    pub fn command(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "case",
        }
    }

    /// Choice field holding the resolution code.
    pub fn resolution_code_field(self) -> &'static str {
        match self {
            Self::Incident => "close_code",
            Self::UniBeCase => "resolution_code",
        }
    }

    /// Whether the table has a `caller_id` field.
    pub fn has_caller(self) -> bool {
        matches!(self, Self::Incident)
    }
}

/// A ServiceNow reference field (user, group, service, ...).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Reference {
    #[serde(alias = "value")]
    pub display_value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TicketSummary {
    pub number: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub short_description: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub state: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub priority: String,
    #[serde(default, deserialize_with = "optional_reference")]
    pub assignment_group: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub assigned_to: Option<Reference>,
}

impl TicketSummary {
    /// The list row as it looks after the ticket was reloaded.
    pub fn from_ticket(ticket: &Ticket) -> Self {
        Self {
            number: ticket.number.clone(),
            short_description: ticket.short_description.clone(),
            state: ticket.state.clone(),
            priority: ticket.priority.clone(),
            assignment_group: ticket.assignment_group.clone(),
            assigned_to: ticket.assigned_to.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Ticket {
    #[serde(default, deserialize_with = "nullable_string")]
    pub sys_id: String,
    pub number: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub short_description: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub state: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub priority: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub impact: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub urgency: String,
    #[serde(default, deserialize_with = "optional_reference")]
    pub caller_id: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub u_affected_user: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub opened_by: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub company: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub assigned_to: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub assignment_group: Option<Reference>,
    #[serde(default, deserialize_with = "nullable_string")]
    pub u_description_html: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub description: String,
    #[serde(default, deserialize_with = "optional_reference")]
    pub u_technical_service: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub service_offering: Option<Reference>,
    #[serde(default, deserialize_with = "optional_reference")]
    pub business_service: Option<Reference>,
    /// How the customer contacted the service desk (`contact_type`, shown as "Channel").
    #[serde(default, deserialize_with = "nullable_string")]
    pub contact_type: String,
    #[serde(default, deserialize_with = "optional_reference")]
    pub u_competence_center: Option<Reference>,
    /// Journal text, only used as a fallback source for the activity timeline.
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub comments_and_work_notes: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListRequest {
    pub limit: u32,
    pub offset: u32,
}

impl ListRequest {
    pub fn new(limit: u32, offset: u32) -> anyhow::Result<Self> {
        if limit == 0 {
            bail!("list limit must be greater than zero");
        }
        Ok(Self { limit, offset })
    }
}

pub fn normalize_number(kind: TicketKind, number: &str) -> anyhow::Result<&str> {
    let number = number.trim();
    if number.is_empty() || number.chars().any(char::is_control) {
        bail!(
            "{} number is empty or contains control characters",
            kind.noun()
        );
    }
    Ok(number)
}

pub fn parse_list_response(body: &[u8], kind: TicketKind) -> anyhow::Result<Vec<TicketSummary>> {
    #[derive(Deserialize)]
    struct TableResponse {
        result: Vec<TicketSummary>,
    }

    serde_json::from_slice::<TableResponse>(body)
        .map(|response| response.result)
        .with_context(|| format!("service portal returned a malformed {} list", kind.noun()))
}

pub fn parse_lookup_response(
    body: &[u8],
    kind: TicketKind,
    requested_number: &str,
) -> anyhow::Result<Ticket> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum LookupResult {
        Many(Vec<Ticket>),
        One(Box<Ticket>),
    }

    #[derive(Deserialize)]
    struct TableResponse {
        result: LookupResult,
    }

    let noun = kind.noun();
    let response: TableResponse = serde_json::from_slice(body)
        .with_context(|| format!("service portal returned a malformed {noun} response"))?;
    let mut tickets = match response.result {
        LookupResult::Many(tickets) => tickets,
        LookupResult::One(ticket) => vec![*ticket],
    };
    match tickets.len() {
        0 => bail!("{noun} {requested_number} was not found"),
        1 if tickets[0].number.eq_ignore_ascii_case(requested_number) => Ok(tickets.remove(0)),
        1 => bail!("returned {noun} number did not match {requested_number}"),
        _ => bail!("{noun} lookup for {requested_number} was ambiguous"),
    }
}

pub(crate) fn nullable_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Accepts reference objects; empty strings, null and malformed values become `None`.
fn optional_reference<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Reference>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Object(_) => serde_json::from_value::<Reference>(value)
            .ok()
            .filter(|reference| !reference.display_value.is_empty()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_limit_and_invalid_numbers() {
        assert!(ListRequest::new(0, 0).is_err());
        assert_eq!(
            normalize_number(TicketKind::Incident, " INC001 ").unwrap(),
            "INC001"
        );
        assert!(normalize_number(TicketKind::Incident, " \t ").is_err());
        assert!(normalize_number(TicketKind::Incident, "INC\n001").is_err());
    }

    #[test]
    fn parses_list_with_empty_and_display_value_groups() {
        let body = br#"{"result":[{"number":"INC002","short_description":"Second","state":"New","priority":"2 - High","assignment_group":{"display_value":"Service Desk","link":"https://x.invalid/g/1"}},{"number":"INC001","short_description":"First","state":"In Progress","priority":"3 - Moderate","assignment_group":""}]}"#;

        let incidents = parse_list_response(body, TicketKind::Incident).unwrap();

        assert_eq!(incidents.len(), 2);
        assert_eq!(
            incidents[0]
                .assignment_group
                .as_ref()
                .unwrap()
                .display_value,
            "Service Desk"
        );
        assert_eq!(incidents[1].assignment_group, None);
    }

    #[test]
    fn parses_single_object_detail_with_value_references_and_nulls() {
        let body = br#"{"result":{"number":"INC0489334","short_description":"Neuer Button","state":"New","priority":"3","assigned_to":"","assignment_group":{"link":"https://x.invalid/g","value":"Servicedesk"},"u_description_html":null,"description":"","u_technical_service":"unexpected","service_offering":{"value":"Portal"},"business_service":42}}"#;

        let incident = parse_lookup_response(body, TicketKind::Incident, "INC0489334").unwrap();

        assert_eq!(incident.assigned_to, None);
        assert_eq!(
            incident.assignment_group.unwrap().display_value,
            "Servicedesk"
        );
        assert_eq!(incident.u_description_html, "");
        assert_eq!(incident.u_technical_service, None);
        assert_eq!(incident.service_offering.unwrap().display_value, "Portal");
        assert_eq!(incident.business_service, None);
    }

    #[test]
    fn parses_people_and_classification_fields() {
        let body = br#"{"result":[{"number":"INC001","impact":"3 - Low","urgency":null,"caller_id":{"display_value":"Caller"},"u_affected_user":{"value":"Affected"},"opened_by":"","company":{"display_value":"Uni Bern"}}]}"#;

        let incident = parse_lookup_response(body, TicketKind::Incident, "INC001").unwrap();

        assert_eq!(incident.impact, "3 - Low");
        assert_eq!(incident.urgency, "");
        assert_eq!(incident.caller_id.unwrap().display_value, "Caller");
        assert_eq!(incident.u_affected_user.unwrap().display_value, "Affected");
        assert_eq!(incident.opened_by, None);
        assert_eq!(incident.company.unwrap().display_value, "Uni Bern");
    }

    #[test]
    fn rejects_missing_mismatched_ambiguous_and_malformed_lookups() {
        let one = br#"{"result":[{"number":"INC002"}]}"#;
        let two = br#"{"result":[{"number":"INC001"},{"number":"INC001"}]}"#;

        for (body, expected) in [
            (&br#"{"result":[]}"#[..], "not found"),
            (&one[..], "did not match"),
            (&two[..], "ambiguous"),
            (&b"{}"[..], "malformed"),
        ] {
            let error = parse_lookup_response(body, TicketKind::Incident, "INC001").unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
        }
    }
}
