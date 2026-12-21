//! Change requests: the change process (`sn_chg_rest` next states and transitions),
//! actual and planned times, and the plan text fields.

use anyhow::{Context, bail};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde_json::Value;

use crate::resolution::FieldChoice;
use crate::ticket::ChangeDetails;

/// Value of the "Closed" state; closing needs a close code and close notes.
pub const CLOSED_STATE: &str = "3";
pub const CLOSE_CODE_FIELD: &str = "close_code";
pub const CLOSE_NOTES_FIELD: &str = "close_notes";
/// Change types `spc` creates (the form also offers "Model", which needs a change model).
pub const CHANGE_TYPES: [&str; 3] = ["normal", "emergency", "standard"];
/// Close codes used when the portal form does not offer any.
pub const FALLBACK_CLOSE_CODES: [(&str, &str); 3] = [
    ("successful", "Successful"),
    ("successful_issues", "Successful with issues"),
    ("unsuccessful", "Unsuccessful"),
];
/// Date and time format of ServiceNow API values (UTC).
const API_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
pub const TIME_INPUT_HINT: &str = "YYYY-MM-DD HH:MM, local time, or \"now\"";

/// A possible move of a change to another state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transition {
    /// The target state (value and label).
    pub to: FieldChoice,
    /// Whether all conditions are met.
    pub available: bool,
    /// ServiceNow moves the change by itself (e.g. after approval).
    pub automatic: bool,
    /// Names of the conditions that are not met.
    pub unmet: Vec<String>,
}

impl Transition {
    /// Picker and `show` label, e.g. "Closed (blocked: Mandatory Close Code and Close Notes)".
    pub fn describe(&self) -> String {
        let label = self.to.label();
        if self.available && self.automatic {
            format!("{label} (automatic)")
        } else if self.available {
            label.to_owned()
        } else if self.unmet.is_empty() {
            format!("{label} (not available)")
        } else {
            format!("{label} (blocked: {})", self.unmet.join("; "))
        }
    }

    /// Whether the state is closed, which first needs a close code and close notes.
    pub fn closes(&self) -> bool {
        self.to.value == CLOSED_STATE
    }

    /// The `sn_chg_rest` update moving the change into the target state.
    pub fn body(&self) -> Value {
        serde_json::json!({ "state": self.to.label().to_lowercase() })
    }
}

/// The current state of a change and the states it can move to next.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NextStates {
    pub current: Option<FieldChoice>,
    pub transitions: Vec<Transition>,
}

impl NextStates {
    /// Finds a transition by target state value or label (case-insensitive).
    pub fn find(&self, input: &str) -> anyhow::Result<&Transition> {
        let input = input.trim();
        self.transitions
            .iter()
            .find(|transition| transition.to.value == input)
            .or_else(|| {
                self.transitions
                    .iter()
                    .find(|transition| transition.to.label().eq_ignore_ascii_case(input))
            })
            .with_context(|| {
                let states: Vec<&str> = self
                    .transitions
                    .iter()
                    .map(|transition| transition.to.label())
                    .collect();
                if states.is_empty() {
                    format!("no state change is possible from {}", self.current_label())
                } else {
                    format!(
                        "the change cannot move to {input:?}; possible next states: {}",
                        states.join(", ")
                    )
                }
            })
    }

    pub fn current_label(&self) -> &str {
        self.current
            .as_ref()
            .map_or("the current state", FieldChoice::label)
    }

    /// One line per possible next state, for `show`.
    pub fn lines(&self) -> Vec<String> {
        self.transitions.iter().map(Transition::describe).collect()
    }
}

/// Parses `GET /api/sn_chg_rest/v1/change/{sys_id}/nextstates`. The current state is the
/// `from_state` of the transitions; it is also part of `available_states` and dropped.
pub fn parse_next_states(body: &[u8]) -> anyhow::Result<NextStates> {
    let value: Value =
        serde_json::from_slice(body).context("ServiceNow returned malformed next states")?;
    let result = value
        .get("result")
        .filter(|result| result.is_object())
        .context("ServiceNow returned malformed next states")?;
    let labels = result.get("state_label").and_then(Value::as_object);
    let label = |state: &str| {
        labels
            .and_then(|labels| labels.get(state))
            .and_then(Value::as_str)
            .unwrap_or(state)
            .to_owned()
    };
    let mut current = None;
    let mut transitions: Vec<Transition> = Vec::new();
    let groups = result
        .get("state_transitions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for entry in groups.iter().flat_map(|group| match group {
        Value::Array(entries) => entries.iter().collect::<Vec<_>>(),
        entry => vec![entry],
    }) {
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let flag = |key: &str| entry.get(key).and_then(Value::as_bool).unwrap_or(false);
        let (from, to) = (text("from_state"), text("to_state"));
        if to.is_empty() || to.chars().any(char::is_control) {
            continue;
        }
        if current.is_none() && !from.is_empty() {
            current = Some(FieldChoice {
                label: label(&from),
                value: from.clone(),
            });
        }
        if to == from {
            continue;
        }
        let unmet = entry
            .get("conditions")
            .and_then(Value::as_array)
            .map(|conditions| {
                conditions
                    .iter()
                    .filter(|condition| {
                        condition.get("passed").and_then(Value::as_bool) == Some(false)
                    })
                    .filter_map(|condition| condition.pointer("/condition/name")?.as_str())
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let transition = Transition {
            to: FieldChoice {
                label: label(&to),
                value: to,
            },
            available: flag("transition_available"),
            automatic: flag("automatic_transition"),
            unmet,
        };
        // Several transitions can lead to the same state; keep the best one.
        match transitions
            .iter_mut()
            .find(|known| known.to.value == transition.to.value)
        {
            Some(known) if !known.available && transition.available => *known = transition,
            Some(_) => {}
            None => transitions.push(transition),
        }
    }
    Ok(NextStates {
        current,
        transitions,
    })
}

/// The actual start or end of the work on a change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkTime {
    Start,
    Finish,
}

impl WorkTime {
    pub fn field(self) -> &'static str {
        match self {
            Self::Start => "work_start",
            Self::Finish => "work_end",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Actual start",
            Self::Finish => "Actual end",
        }
    }

    pub fn current(self, details: &ChangeDetails) -> &str {
        match self {
            Self::Start => &details.work_start,
            Self::Finish => &details.work_end,
        }
    }
}

/// The free-text planning fields of a change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum PlanField {
    Justification,
    Implementation,
    Risk,
    Backout,
    Test,
}

impl PlanField {
    pub const ALL: [PlanField; 5] = [
        Self::Justification,
        Self::Implementation,
        Self::Risk,
        Self::Backout,
        Self::Test,
    ];

    pub fn field(self) -> &'static str {
        match self {
            Self::Justification => "justification",
            Self::Implementation => "implementation_plan",
            Self::Risk => "risk_impact_analysis",
            Self::Backout => "backout_plan",
            Self::Test => "test_plan",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Justification => "Justification",
            Self::Implementation => "Implementation plan",
            Self::Risk => "Risk and impact analysis",
            Self::Backout => "Backout plan",
            Self::Test => "Test plan",
        }
    }

    pub fn current(self, details: &ChangeDetails) -> &str {
        match self {
            Self::Justification => &details.justification,
            Self::Implementation => &details.implementation_plan,
            Self::Risk => &details.risk_impact_analysis,
            Self::Backout => &details.backout_plan,
            Self::Test => &details.test_plan,
        }
    }
}

fn plan_marker(field: PlanField) -> String {
    format!("<!-- spc-plan: {} -->", field.label())
}

/// Prefills all change plans in one editor buffer with boundaries that are not saved.
pub fn plan_template(details: &ChangeDetails) -> String {
    PlanField::ALL
        .iter()
        .map(|&field| {
            format!(
                "{}\n{}\n",
                plan_marker(field),
                field.current(details).trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses the ordered editor-only markers, refusing ambiguous or missing sections.
pub fn parse_plan_template(text: &str) -> anyhow::Result<Vec<(PlanField, String)>> {
    let mut sections = Vec::new();
    let mut content = String::new();
    let mut next = 0;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("<!-- spc-plan:") {
            if next >= PlanField::ALL.len() || line != plan_marker(PlanField::ALL[next]) {
                bail!("invalid change plan section marker or order");
            }
            if next == 0 {
                if !content.trim().is_empty() {
                    bail!("text before the first change plan section");
                }
            } else {
                sections.push((PlanField::ALL[next - 1], content.trim().to_owned()));
            }
            content.clear();
            next += 1;
        } else {
            content.push_str(line);
            content.push('\n');
        }
    }
    if next != PlanField::ALL.len() {
        bail!("missing change plan section marker");
    }
    sections.push((PlanField::ALL[next - 1], content.trim().to_owned()));
    Ok(sections)
}

/// Converts a local `YYYY-MM-DD HH:MM[:SS]` (or "now") to the UTC API value.
pub fn parse_local_time(input: &str) -> anyhow::Result<String> {
    to_api_time(input, &TimeZone::system())
}

fn to_api_time(input: &str, zone: &TimeZone) -> anyhow::Result<String> {
    let input = input.trim();
    if input.eq_ignore_ascii_case("now") {
        return Ok(now());
    }
    let civil: DateTime = input
        .replacen(' ', "T", 1)
        .parse()
        .ok()
        .filter(|_| input.len() <= "YYYY-MM-DD HH:MM:SS".len())
        .with_context(|| format!("{input:?} is not a date and time ({TIME_INPUT_HINT})"))?;
    let zoned = civil
        .to_zoned_datetime(zone.clone())
        .with_context(|| format!("{input:?} does not exist in the local time zone"))?;
    Ok(zoned.timestamp().strftime(API_TIME_FORMAT).to_string())
}

/// The current time as API value.
pub fn now() -> String {
    jiff::Timestamp::now().strftime(API_TIME_FORMAT).to_string()
}

/// Formats an API value (UTC) in local time for previews.
pub fn local_display(api_time: &str) -> String {
    let parsed = api_time
        .replacen(' ', "T", 1)
        .parse::<DateTime>()
        .ok()
        .and_then(|civil| civil.to_zoned_datetime(TimeZone::UTC).ok());
    match parsed {
        Some(zoned) => zoned
            .with_time_zone(TimeZone::system())
            .strftime("%Y-%m-%d %H:%M")
            .to_string(),
        None => api_time.to_owned(),
    }
}

/// Fails unless the planned end is after the planned start (both API values).
pub fn ensure_order(start: &str, end: &str) -> anyhow::Result<()> {
    if !start.is_empty() && !end.is_empty() && end <= start {
        bail!("the planned end must be after the planned start");
    }
    Ok(())
}

/// Whether `value` is an API date-time value (`YYYY-MM-DD HH:MM:SS`).
pub fn is_api_time(value: &str) -> bool {
    value.len() == "YYYY-MM-DD HH:MM:SS".len()
        && value.replacen(' ', "T", 1).parse::<DateTime>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW_CHANGE: &str = r#"{"result":{"available_states":["-4","4","-5"],"state_transitions":[[{"display_value":"New to Assess","from_state":"-5","to_state":"-4","transition_available":true,"automatic_transition":false,"conditions":[{"passed":true,"condition":{"name":"Assignment group is not empty"}}]}],[{"display_value":"New to Canceled","from_state":"-5","to_state":"4","transition_available":true,"automatic_transition":false,"conditions":[]}]],"state_label":{"-4":"Assess","4":"Canceled","-5":"New"}}}"#;
    const REVIEW_CHANGE: &str = r#"{"result":{"available_states":["3","0"],"state_transitions":[[{"display_value":"Review to Closed","from_state":"0","to_state":"3","transition_available":false,"automatic_transition":false,"conditions":[{"passed":true,"condition":{"name":"Not On hold"}},{"passed":false,"condition":{"name":"Mandatory Close Code and Close Notes"}}]}]],"state_label":{"3":"Closed","0":"Review"}}}"#;

    #[test]
    fn parses_next_states_without_the_current_one() {
        let states = parse_next_states(NEW_CHANGE.as_bytes()).unwrap();
        assert_eq!(states.current_label(), "New");
        let targets: Vec<_> = states.transitions.iter().map(|t| t.to.label()).collect();
        assert_eq!(targets, ["Assess", "Canceled"]);
        assert!(states.transitions.iter().all(|t| t.available));
        assert_eq!(states.find("assess").unwrap().to.value, "-4");
        assert_eq!(states.find("4").unwrap().to.label(), "Canceled");
        let error = states.find("Closed").unwrap_err().to_string();
        assert!(error.contains("Assess, Canceled"), "{error}");
        assert_eq!(
            states.find("-4").unwrap().body(),
            serde_json::json!({"state": "assess"})
        );
    }

    #[test]
    fn reports_unmet_conditions_of_blocked_transitions() {
        let states = parse_next_states(REVIEW_CHANGE.as_bytes()).unwrap();
        let closed = states.find("Closed").unwrap();
        assert!(!closed.available);
        assert!(closed.closes());
        assert_eq!(closed.unmet, ["Mandatory Close Code and Close Notes"]);
        assert_eq!(
            states.lines(),
            ["Closed (blocked: Mandatory Close Code and Close Notes)"]
        );
    }

    #[test]
    fn rejects_malformed_next_states() {
        assert!(parse_next_states(b"{}").is_err());
        assert!(parse_next_states(b"nope").is_err());
        let empty = parse_next_states(br#"{"result":{}}"#).unwrap();
        assert!(empty.find("Assess").is_err());
    }

    #[test]
    fn converts_local_times_to_utc_api_values() {
        let zurich_winter = TimeZone::fixed(jiff::tz::offset(1));
        assert_eq!(
            to_api_time("2026-01-15 10:30", &zurich_winter).unwrap(),
            "2026-01-15 09:30:00"
        );
        assert_eq!(
            to_api_time(" 2026-01-15 00:15:20 ", &zurich_winter).unwrap(),
            "2026-01-14 23:15:20"
        );
        for invalid in ["15.01.2026 10:30", "2026-13-01 10:00", "tomorrow", ""] {
            assert!(to_api_time(invalid, &zurich_winter).is_err(), "{invalid}");
        }
        assert!(is_api_time(&to_api_time("now", &zurich_winter).unwrap()));
    }

    #[test]
    fn planned_end_must_follow_start() {
        assert!(ensure_order("2026-01-01 10:00:00", "2026-01-01 11:00:00").is_ok());
        assert!(ensure_order("2026-01-01 10:00:00", "2026-01-01 10:00:00").is_err());
        assert!(ensure_order("", "2026-01-01 10:00:00").is_ok());
    }

    #[test]
    fn combined_plan_round_trips_multiline_text_and_empty_sections() {
        let details = ChangeDetails {
            justification: "Why\n\n# Markdown heading".into(),
            test_plan: "Run tests".into(),
            ..ChangeDetails::default()
        };
        let template = plan_template(&details);
        assert!(template.contains("<!-- spc-plan: Risk and impact analysis -->"));
        let parsed = parse_plan_template(&template).unwrap();
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0], (PlanField::Justification, details.justification));
        assert_eq!(parsed[2], (PlanField::Risk, String::new()));
        assert_eq!(parsed[4], (PlanField::Test, details.test_plan));
    }

    #[test]
    fn combined_plan_rejects_modified_missing_or_duplicate_markers() {
        let template = plan_template(&ChangeDetails::default());
        for invalid in [
            template.replace("<!-- spc-plan: Test plan -->", ""),
            template.replace(
                "<!-- spc-plan: Test plan -->",
                "<!-- spc-plan: Backout plan -->",
            ),
            template.replace("<!-- spc-plan: Test plan -->", "<!-- spc-plan: Testing -->"),
            format!("unmarked text\n{template}"),
        ] {
            assert!(parse_plan_template(&invalid).is_err(), "{invalid}");
        }
    }
}
