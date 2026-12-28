use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::assignment::{FieldValue, field_value, find_form, find_new_form, text};
use crate::ticket::{ResolutionStyle, TicketKind};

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
    /// The resolution code field (`TicketKind::resolution_code_field`), or for kinds closed
    /// by state (`ResolutionStyle::CloseState`) the closing states offered by the state field.
    pub code: ChoiceField,
    /// Whether `code` holds closing states instead of resolution codes.
    pub close_by_state: bool,
    /// The state set together with a resolution code (`ResolutionStyle::Code`).
    pub resolved_state: &'static str,
}

impl ResolutionForm {
    /// Fails if the record is already resolved/closed or the fields cannot be edited.
    pub fn ensure_resolvable(&self) -> anyhow::Result<()> {
        let state = &self.state;
        let number = &self.number;
        let closed = if self.close_by_state {
            self.code.choice(&state.value).is_some()
        } else {
            state.value == self.resolved_state
        };
        if closed || state.close_states.contains(&state.value) {
            bail!("{number} is already {}", state.display());
        }
        if state.readonly {
            bail!("the state of {number} cannot be changed");
        }
        if self.close_by_state {
            if self.code.choices.is_empty() {
                bail!("the portal offers no closing states for {number}");
            }
            return Ok(());
        }
        if self.code.readonly {
            bail!("the resolution code of {number} cannot be changed");
        }
        if state.choice(self.resolved_state).is_none() {
            bail!("{number} cannot be set to {}", self.resolved_label());
        }
        if self.code.choices.is_empty() {
            bail!("the portal offers no resolution codes for {number}");
        }
        Ok(())
    }

    pub fn resolved_label(&self) -> &str {
        self.state
            .choice(self.resolved_state)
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
                let what = if self.close_by_state {
                    "closing state"
                } else {
                    "resolution code"
                };
                format!(
                    "unknown {what} `{input}`; choose one of: {}",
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
    pub kind: TicketKind,
    /// The resolution code, or the closing state for `ResolutionStyle::CloseState`.
    pub code: FieldChoice,
    pub notes: String,
}

impl Resolution {
    pub fn new(kind: TicketKind, code: FieldChoice, notes: &str) -> anyhow::Result<Self> {
        let style = kind.resolution();
        let valid = match style {
            ResolutionStyle::Code { .. } => {
                !code.value.is_empty()
                    && code.value.len() <= MAX_CODE_LENGTH
                    && !code.value.chars().any(char::is_control)
            }
            ResolutionStyle::CloseState(states) => states.contains(&code.value.as_str()),
        };
        if !valid {
            bail!("{} is invalid", style.choice_label());
        }
        let notes = notes.trim();
        if notes.is_empty() {
            bail!("resolution notes are required");
        }
        Ok(Self {
            kind,
            code,
            notes: notes.to_owned(),
        })
    }

    /// The state the record is set to.
    pub fn state(&self) -> &str {
        match self.kind.resolution() {
            ResolutionStyle::Code { state, .. } => state,
            ResolutionStyle::CloseState(_) => &self.code.value,
        }
    }

    pub fn body(&self) -> Value {
        let mut body = serde_json::Map::new();
        body.insert(STATE_FIELD.into(), self.state().into());
        if let Some(field) = self.kind.resolution_code_field() {
            body.insert(field.into(), self.code.value.clone().into());
        }
        body.insert(NOTES_FIELD.into(), self.notes.clone().into());
        Value::Object(body)
    }

    pub fn describe(&self, form: &ResolutionForm) -> Vec<String> {
        match self.kind.resolution() {
            ResolutionStyle::Code { .. } => vec![
                format!(
                    "State: {} → {}",
                    form.state.display(),
                    form.resolved_label()
                ),
                format!("Resolution code: {}", self.code.label()),
            ],
            ResolutionStyle::CloseState(_) => vec![format!(
                "State: {} → {}",
                form.state.display(),
                self.code.label()
            )],
        }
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
        if self.state.value != resolution.state() {
            bail!(
                "ServiceNow did not resolve {} (state: {})",
                self.number,
                display(&self.state)
            );
        }
        if resolution.kind.resolution_code_field().is_some()
            && self.code.value != resolution.code.value
        {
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
        code: match kind.resolution_code_field() {
            Some(name) => field(name)?,
            None => FieldValue::default(),
        },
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
    let mut state = parse_choice_field(fields, STATE_FIELD)?;
    // Final states the form does not announce through its `close_states` attribute.
    for value in kind.final_states() {
        if !state.close_states.iter().any(|known| known == value) {
            state.close_states.push((*value).to_owned());
        }
    }
    let (code, close_by_state, resolved_state) = match kind.resolution() {
        ResolutionStyle::Code { field, state } => {
            (parse_choice_field(fields, field)?, false, state)
        }
        ResolutionStyle::CloseState(values) => {
            let known = if state.choices.is_empty() {
                fallback_states(kind)
            } else {
                state.choices.clone()
            };
            let choices = values
                .iter()
                .filter_map(|value| known.iter().find(|choice| choice.value == *value))
                .cloned()
                .collect();
            let code = ChoiceField {
                choices,
                readonly: state.readonly,
                ..ChoiceField::default()
            };
            (code, true, "")
        }
    };
    Ok(ResolutionForm {
        sys_id: sys_id.to_owned(),
        number: text(form, "display_value"),
        state,
        code,
        close_by_state,
        resolved_state,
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
        TicketKind::IncidentTask => &[
            ("-5", "Pending"),
            ("1", "Open"),
            ("2", "Work in Progress"),
            ("3", "Closed Complete"),
            ("4", "Closed Incomplete"),
            ("7", "Closed Skipped"),
        ],
        TicketKind::ChangeTask => &[
            ("-5", "Pending"),
            ("1", "Open"),
            ("2", "In Progress"),
            ("3", "Closed"),
            ("4", "Canceled"),
        ],
        TicketKind::Change => &[
            ("-5", "New"),
            ("-4", "Assess"),
            ("-3", "Authorize"),
            ("-2", "Scheduled"),
            ("-1", "Implement"),
            ("0", "Review"),
            ("3", "Closed"),
            ("4", "Canceled"),
        ],
        TicketKind::Problem => &[
            ("101", "New"),
            ("102", "Assess"),
            ("103", "Root Cause Analysis"),
            ("104", "Fix in Progress"),
            ("106", "Resolved"),
            ("107", "Closed"),
        ],
        TicketKind::Outage => &[],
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

    fn task_form(state: &str) -> ResolutionForm {
        let page = format!(
            r#"{{"result":{{"form":{{"table":"incident_task","sys_id":"{SYS_ID}","display_value":"TASK001","_fields":{{
                "state":{{"value":"{state}","displayValue":"","readonly":false,"choices":[{{"label":"Pending","value":"-5"}},{{"label":"Open","value":"1"}},{{"label":"Work in Progress","value":"2"}},{{"label":"Closed Complete","value":"3"}},{{"label":"Closed Incomplete","value":"4"}},{{"label":"Closed Skipped","value":"7"}}]}}}}}}}}}}"#
        );
        parse_resolution_form(page.as_bytes(), TicketKind::IncidentTask, SYS_ID).unwrap()
    }

    #[test]
    fn tasks_close_with_a_closing_state_and_notes() {
        let form = task_form("2");
        let (labels, default) = form.code_picker();
        assert_eq!(
            labels,
            ["Closed Complete", "Closed Incomplete", "Closed Skipped"]
        );
        assert_eq!(default, 0);
        assert!(form.ensure_resolvable().is_ok());
        for state in ["3", "7"] {
            let error = task_form(state).ensure_resolvable().unwrap_err();
            assert!(error.to_string().contains("already"), "{error}");
        }

        let skipped = form.find_code("closed skipped").unwrap().clone();
        let resolution = Resolution::new(TicketKind::IncidentTask, skipped, " Done ").unwrap();
        assert_eq!(resolution.state(), "7");
        assert_eq!(
            resolution.body(),
            serde_json::json!({"state": "7", "close_notes": "Done"})
        );
        let resolved = FieldChoice {
            value: "6".into(),
            label: "Resolved".into(),
        };
        assert!(Resolution::new(TicketKind::IncidentTask, resolved, "Done").is_err());
    }

    #[test]
    fn change_tasks_close_with_a_close_code_and_notes() {
        let form = |state: &str| {
            let page = format!(
                r#"{{"result":{{"form":{{"table":"change_task","sys_id":"{SYS_ID}","display_value":"CTASK001","_fields":{{
                "state":{{"value":"{state}","readonly":false,"choices":[{{"label":"Pending","value":"-5"}},{{"label":"Open","value":"1"}},{{"label":"In Progress","value":"2"}},{{"label":"Closed","value":"3"}},{{"label":"Canceled","value":"4"}}]}},
                "close_code":{{"value":"","readonly":false,"choices":[{{"label":"-- None --","value":""}},{{"label":"Successful","value":"successful"}},{{"label":"Successful with issues","value":"successful_issues"}},{{"label":"Unsuccessful","value":"unsuccessful"}}]}}}}}}}}}}"#
            );
            parse_resolution_form(page.as_bytes(), TicketKind::ChangeTask, SYS_ID).unwrap()
        };
        let open = form("1");
        assert!(open.ensure_resolvable().is_ok());
        assert_eq!(open.resolved_label(), "Closed");
        for state in ["3", "4"] {
            let error = form(state).ensure_resolvable().unwrap_err();
            assert!(error.to_string().contains("already"), "{error}");
        }

        let code = open.find_code("successful with issues").unwrap().clone();
        let resolution = Resolution::new(TicketKind::ChangeTask, code, " Done ").unwrap();
        assert_eq!(resolution.state(), "3");
        assert_eq!(
            resolution.body(),
            serde_json::json!({"state": "3", "close_code": "successful_issues", "close_notes": "Done"})
        );
        assert_eq!(
            resolution.describe(&open),
            [
                "State: Open → Closed",
                "Resolution code: Successful with issues"
            ]
        );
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
        let resolution = Resolution::new(
            TicketKind::Incident,
            form.find_code("Known error").unwrap().clone(),
            " Fixed \n",
        )
        .unwrap();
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
        assert!(Resolution::new(TicketKind::Incident, resolution.code.clone(), "  ").is_err());
        assert!(parse_resolve_response(b"{}", TicketKind::Incident).is_err());
    }
}
