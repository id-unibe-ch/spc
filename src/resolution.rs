use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::assignment::{FieldValue, field_value, find_form, find_new_form, text};
use crate::ticket::TicketKind;

/// Value of the "Resolved" state (shared by incidents and UniBe cases).
pub const RESOLVED_STATE: &str = "6";
const STATE_FIELD: &str = "state";
const NOTES_FIELD: &str = "close_notes";
const MAX_CODE_LENGTH: usize = 40;

/// A selectable value of a choice field.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldChoice {
    pub value: String,
    pub label: String,
}

impl FieldChoice {
    pub fn label(&self) -> &str {
        if self.label.is_empty() {
            &self.value
        } else {
            &self.label
        }
    }
}

/// A choice field as described by the Service Portal form.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChoiceField {
    pub value: String,
    pub display_value: String,
    /// Selectable values without the empty "-- None --" entry.
    pub choices: Vec<FieldChoice>,
    pub readonly: bool,
    /// Values ServiceNow treats as closed (`close_states` attribute).
    pub close_states: Vec<String>,
}

impl ChoiceField {
    pub fn display(&self) -> &str {
        if !self.display_value.is_empty() {
            &self.display_value
        } else if let Some(choice) = self.choice(&self.value) {
            choice.label()
        } else if self.value.is_empty() {
            "-"
        } else {
            &self.value
        }
    }

    pub fn choice(&self, value: &str) -> Option<&FieldChoice> {
        self.choices.iter().find(|choice| choice.value == value)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResolutionForm {
    pub sys_id: String,
    pub number: String,
    pub state: ChoiceField,
    /// The resolution code field (`TicketKind::resolution_code_field`).
    pub code: ChoiceField,
}

impl ResolutionForm {
    /// Fails if the record is already resolved/closed or the fields cannot be edited.
    pub fn ensure_resolvable(&self) -> anyhow::Result<()> {
        let state = &self.state;
        let number = &self.number;
        if state.value == RESOLVED_STATE || state.close_states.contains(&state.value) {
            bail!("{number} is already {}", state.display());
        }
        if state.readonly {
            bail!("the state of {number} cannot be changed");
        }
        if self.code.readonly {
            bail!("the resolution code of {number} cannot be changed");
        }
        if state.choice(RESOLVED_STATE).is_none() {
            bail!("{number} cannot be set to Resolved");
        }
        if self.code.choices.is_empty() {
            bail!("the portal offers no resolution codes for {number}");
        }
        Ok(())
    }

    pub fn resolved_label(&self) -> &str {
        self.state
            .choice(RESOLVED_STATE)
            .map_or("Resolved", FieldChoice::label)
    }

    /// Matches `--code` against code values and labels, case-insensitively.
    pub fn find_code(&self, input: &str) -> anyhow::Result<&FieldChoice> {
        let input = input.trim();
        let choices = &self.code.choices;
        choices
            .iter()
            .find(|choice| choice.value == input)
            .or_else(|| {
                choices.iter().find(|choice| {
                    choice.value.eq_ignore_ascii_case(input)
                        || choice.label.eq_ignore_ascii_case(input)
                })
            })
            .with_context(|| {
                let valid: Vec<&str> = choices.iter().map(FieldChoice::label).collect();
                format!(
                    "unknown resolution code `{input}`; choose one of: {}",
                    valid.join(", ")
                )
            })
    }

    /// Picker labels and the index of the current resolution code.
    pub fn code_picker(&self) -> (Vec<String>, usize) {
        let choices = &self.code.choices;
        let labels = choices.iter().map(|c| c.label().to_owned()).collect();
        let default = choices
            .iter()
            .position(|choice| choice.value == self.code.value)
            .unwrap_or(0);
        (labels, default)
    }
}

/// Field values sent to resolve a record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resolution {
    pub code: FieldChoice,
    pub notes: String,
}

impl Resolution {
    pub fn new(code: FieldChoice, notes: &str) -> anyhow::Result<Self> {
        if code.value.is_empty()
            || code.value.len() > MAX_CODE_LENGTH
            || code.value.chars().any(char::is_control)
        {
            bail!("resolution code is invalid");
        }
        let notes = notes.trim();
        if notes.is_empty() {
            bail!("resolution notes are required");
        }
        Ok(Self {
            code,
            notes: notes.to_owned(),
        })
    }

    pub fn body(&self, kind: TicketKind) -> Value {
        let mut body = serde_json::Map::new();
        body.insert(STATE_FIELD.into(), RESOLVED_STATE.into());
        body.insert(
            kind.resolution_code_field().into(),
            self.code.value.clone().into(),
        );
        body.insert(NOTES_FIELD.into(), self.notes.clone().into());
        Value::Object(body)
    }

    pub fn describe(&self, form: &ResolutionForm) -> Vec<String> {
        vec![
            format!(
                "State: {} → {}",
                form.state.display(),
                form.resolved_label()
            ),
            format!("Resolution code: {}", self.code.label()),
        ]
    }
}

/// Values returned by ServiceNow after resolving (`sysparm_display_value=all`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResolvedTicket {
    pub number: String,
    pub state: FieldValue,
    pub code: FieldValue,
}

impl ResolvedTicket {
    /// Fails if ServiceNow did not store the requested state and code.
    pub fn verify(&self, resolution: &Resolution) -> anyhow::Result<()> {
        if self.state.value != RESOLVED_STATE {
            bail!(
                "ServiceNow did not resolve {} (state: {})",
                self.number,
                display(&self.state)
            );
        }
        if self.code.value != resolution.code.value {
            bail!(
                "ServiceNow did not apply the resolution code (now: {})",
                display(&self.code)
            );
        }
        Ok(())
    }
}

pub fn display(field: &FieldValue) -> &str {
    if field.display_value.is_empty() {
        &field.value
    } else {
        &field.display_value
    }
}

pub fn parse_resolve_response(body: &[u8], kind: TicketKind) -> anyhow::Result<ResolvedTicket> {
    #[derive(Deserialize)]
    struct Envelope {
        result: serde_json::Map<String, Value>,
    }
    let mut result = serde_json::from_slice::<Envelope>(body)
        .context("service portal returned a malformed update response")?
        .result;
    let mut field = |name: &str| -> anyhow::Result<FieldValue> {
        match result.remove(name) {
            Some(value) => {
                field_value(value).context("service portal returned a malformed update response")
            }
            None => Ok(FieldValue::default()),
        }
    };
    Ok(ResolvedTicket {
        number: field("number")?.value,
        state: field(STATE_FIELD)?,
        code: field(kind.resolution_code_field())?,
    })
}

/// Reads the state and resolution code fields from a Service Portal `form` page.
pub fn parse_resolution_form(
    body: &[u8],
    kind: TicketKind,
    sys_id: &str,
) -> anyhow::Result<ResolutionForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_form(&page, kind, sys_id)?;
    let fields = &form["_fields"];
    Ok(ResolutionForm {
        sys_id: sys_id.to_owned(),
        number: text(form, "display_value"),
        state: parse_choice_field(fields, STATE_FIELD)?,
        code: parse_choice_field(fields, kind.resolution_code_field())?,
    })
}

/// Reads the state choices from the new-record `form` page, adding known states it omits
/// (forms only offer states reachable from "New").
pub fn parse_state_choices(body: &[u8], kind: TicketKind) -> anyhow::Result<Vec<FieldChoice>> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_new_form(&page, kind)?;
    let mut choices = parse_choice_field(&form["_fields"], STATE_FIELD)?.choices;
    if choices.is_empty() {
        bail!("form offers no {} states", kind.noun());
    }
    for choice in fallback_states(kind) {
        if !choices.iter().any(|known| known.value == choice.value) {
            choices.push(choice);
        }
    }
    Ok(choices)
}

/// States known to exist on each table, used when the portal cannot be asked.
pub fn fallback_states(kind: TicketKind) -> Vec<FieldChoice> {
    let states: &[(&str, &str)] = match kind {
        TicketKind::Incident => &[
            ("1", "New"),
            ("2", "In Progress"),
            ("3", "On Hold"),
            (RESOLVED_STATE, "Resolved"),
            ("7", "Closed"),
            ("8", "Canceled"),
        ],
        TicketKind::UniBeCase => &[
            ("1", "New"),
            ("10", "Open"),
            ("18", "Awaiting Info"),
            ("21", "On Hold"),
            (RESOLVED_STATE, "Resolved"),
            ("20", "Resolved without Response"),
            ("3", "Closed"),
        ],
    };
    states
        .iter()
        .map(|(value, label)| FieldChoice {
            value: (*value).to_owned(),
            label: (*label).to_owned(),
        })
        .collect()
}

fn parse_choice_field(fields: &Value, name: &str) -> anyhow::Result<ChoiceField> {
    let field = fields
        .get(name)
        .filter(|field| field.is_object())
        .with_context(|| format!("form does not expose {name}"))?;
    let choices = field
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
        .unwrap_or_default();
    let close_states = field
        .get("attributes")
        .map(|attributes| text(attributes, "close_states"))
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|state| !state.is_empty())
        .map(str::to_owned)
        .collect();
    let flag = |key: &str| field.get(key).and_then(Value::as_bool).unwrap_or(false);
    Ok(ChoiceField {
        value: text(field, "value"),
        display_value: text(field, "displayValue"),
        choices,
        readonly: flag("readonly") || flag("sys_readonly"),
        close_states,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYS_ID: &str = "9bcd98084791d79029ba2959736d43c0";

    fn form_page(state: &str, code_readonly: bool) -> String {
        format!(
            r#"{{"result":{{"containers":[{{"widgets":[{{"data":{{"f":{{"table":"incident","sys_id":"{SYS_ID}","display_value":"INC001","_fields":{{
                "state":{{"value":"{state}","displayValue":"","readonly":false,"attributes":{{"close_states":"7;8"}},"choices":[{{"label":"New","value":"1"}},{{"label":"In Progress","value":"2"}},{{"label":"Resolved","value":"6"}},{{"label":"Closed","value":"7"}}]}},
                "close_code":{{"value":"","readonly":{code_readonly},"choices":[{{"label":"-- None --","value":""}},{{"label":"Known Error","value":"Known error"}},{{"label":"Solution provided","value":"Solution provided"}}]}}}}}}}}}}]}}]}}}}"#
        )
    }

    fn form(state: &str) -> ResolutionForm {
        parse_resolution_form(
            form_page(state, false).as_bytes(),
            TicketKind::Incident,
            SYS_ID,
        )
        .unwrap()
    }

    #[test]
    fn parses_state_and_codes_without_none_entry() {
        let form = form("2");

        assert_eq!(form.number, "INC001");
        assert_eq!(form.state.display(), "In Progress");
        assert_eq!(form.state.close_states, ["7", "8"]);
        assert_eq!(form.resolved_label(), "Resolved");
        let (labels, default) = form.code_picker();
        assert_eq!(labels, ["Known Error", "Solution provided"]);
        assert_eq!(default, 0);
        assert!(form.ensure_resolvable().is_ok());
        assert!(parse_resolution_form(b"{}", TicketKind::Incident, SYS_ID).is_err());
    }

    #[test]
    fn refuses_resolved_closed_or_readonly_records() {
        for state in ["6", "7"] {
            let error = form(state).ensure_resolvable().unwrap_err();
            assert!(error.to_string().contains("already"), "{error}");
        }
        let readonly = parse_resolution_form(
            form_page("2", true).as_bytes(),
            TicketKind::Incident,
            SYS_ID,
        )
        .unwrap();
        assert!(readonly.ensure_resolvable().is_err());
    }

    #[test]
    fn finds_codes_by_value_or_label() {
        let form = form("2");

        assert_eq!(form.find_code("Known error").unwrap().label, "Known Error");
        assert_eq!(form.find_code("known ERROR").unwrap().value, "Known error");
        let error = form.find_code("Fixed").unwrap_err().to_string();
        assert!(error.contains("Known Error, Solution provided"), "{error}");
    }

    #[test]
    fn builds_body_and_preview_and_verifies_response() {
        let form = form("2");
        let resolution =
            Resolution::new(form.find_code("Known error").unwrap().clone(), " Fixed \n").unwrap();
        let resolved = parse_resolve_response(
            br#"{"result":{"number":"INC001","state":{"value":"6","display_value":"Resolved"},"close_code":{"value":"Known error","display_value":"Known Error"}}}"#,
            TicketKind::Incident,
        )
        .unwrap();
        let ignored = parse_resolve_response(
            br#"{"result":{"state":"2","close_code":""}}"#,
            TicketKind::Incident,
        )
        .unwrap();

        assert_eq!(
            resolution.body(TicketKind::Incident),
            serde_json::json!({"state": "6", "close_code": "Known error", "close_notes": "Fixed"})
        );
        assert_eq!(
            resolution.describe(&form),
            [
                "State: In Progress → Resolved",
                "Resolution code: Known Error"
            ]
        );
        assert!(resolved.verify(&resolution).is_ok());
        assert!(ignored.verify(&resolution).is_err());
        assert!(Resolution::new(resolution.code.clone(), "  ").is_err());
        assert!(parse_resolve_response(b"{}", TicketKind::Incident).is_err());
    }
}
