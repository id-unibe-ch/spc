use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::assignment::{FieldValue, field_value, find_form, plain_value, text};

/// Value of the "Resolved" incident state.
pub const RESOLVED_STATE: &str = "6";
const STATE_FIELD: &str = "state";
const CODE_FIELD: &str = "close_code";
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
    pub close_code: ChoiceField,
}

impl ResolutionForm {
    /// Fails if the incident is already resolved/closed or the fields cannot be edited.
    pub fn ensure_resolvable(&self) -> anyhow::Result<()> {
        let state = &self.state;
        if state.value == RESOLVED_STATE || state.close_states.contains(&state.value) {
            bail!("incident {} is already {}", self.number, state.display());
        }
        if state.readonly {
            bail!("the state of this incident cannot be changed");
        }
        if self.close_code.readonly {
            bail!("the resolution code of this incident cannot be changed");
        }
        if state.choice(RESOLVED_STATE).is_none() {
            bail!("incident {} cannot be set to Resolved", self.number);
        }
        if self.close_code.choices.is_empty() {
            bail!("the portal offers no resolution codes for this incident");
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
        let choices = &self.close_code.choices;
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
        let choices = &self.close_code.choices;
        let labels = choices.iter().map(|c| c.label().to_owned()).collect();
        let default = choices
            .iter()
            .position(|choice| choice.value == self.close_code.value)
            .unwrap_or(0);
        (labels, default)
    }
}

/// Field values sent to resolve an incident.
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
            bail!("resolution notes are required to resolve an incident");
        }
        Ok(Self {
            code,
            notes: notes.to_owned(),
        })
    }

    pub fn body(&self) -> Value {
        serde_json::json!({
            "state": RESOLVED_STATE,
            "close_code": self.code.value,
            "close_notes": self.notes,
        })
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ResolvedIncident {
    #[serde(default, deserialize_with = "plain_value")]
    pub number: String,
    #[serde(default, deserialize_with = "field_value")]
    pub state: FieldValue,
    #[serde(default, deserialize_with = "field_value")]
    pub close_code: FieldValue,
}

impl ResolvedIncident {
    /// Fails if ServiceNow did not store the requested state and code.
    pub fn verify(&self, resolution: &Resolution) -> anyhow::Result<()> {
        if self.state.value != RESOLVED_STATE {
            bail!(
                "ServiceNow did not resolve the incident (state: {})",
                display(&self.state)
            );
        }
        if self.close_code.value != resolution.code.value {
            bail!(
                "ServiceNow did not apply the resolution code (now: {})",
                display(&self.close_code)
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

pub fn parse_resolve_response(body: &[u8]) -> anyhow::Result<ResolvedIncident> {
    #[derive(Deserialize)]
    struct Envelope {
        result: ResolvedIncident,
    }
    serde_json::from_slice::<Envelope>(body)
        .map(|envelope| envelope.result)
        .context("service portal returned a malformed update response")
}

/// Reads the state and resolution code fields from a Service Portal `form` page.
pub fn parse_resolution_form(body: &[u8], sys_id: &str) -> anyhow::Result<ResolutionForm> {
    let page: Value =
        serde_json::from_slice(body).context("service portal returned a malformed form page")?;
    let form = find_form(&page, sys_id).context("incident form was not found on the portal")?;
    let fields = &form["_fields"];
    Ok(ResolutionForm {
        sys_id: sys_id.to_owned(),
        number: text(form, "display_value"),
        state: parse_choice_field(fields, STATE_FIELD)?,
        close_code: parse_choice_field(fields, CODE_FIELD)?,
    })
}

fn parse_choice_field(fields: &Value, name: &str) -> anyhow::Result<ChoiceField> {
    let field = fields
        .get(name)
        .filter(|field| field.is_object())
        .with_context(|| format!("incident form does not expose {name}"))?;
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
        parse_resolution_form(form_page(state, false).as_bytes(), SYS_ID).unwrap()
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
        assert!(parse_resolution_form(b"{}", SYS_ID).is_err());
    }

    #[test]
    fn refuses_resolved_closed_or_readonly_incidents() {
        for state in ["6", "7"] {
            let error = form(state).ensure_resolvable().unwrap_err();
            assert!(error.to_string().contains("already"), "{error}");
        }
        let readonly = parse_resolution_form(form_page("2", true).as_bytes(), SYS_ID).unwrap();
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
        )
        .unwrap();
        let ignored =
            parse_resolve_response(br#"{"result":{"state":"2","close_code":""}}"#).unwrap();

        assert_eq!(
            resolution.body(),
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
        assert!(parse_resolve_response(b"{}").is_err());
    }
}
