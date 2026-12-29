use anyhow::{Context, bail};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::creation::CreateField;
use crate::images::is_valid_sys_id;
use crate::resolution::RESOLVED_STATE;
use crate::watchers::{WatcherList, Watchers};

/// The ServiceNow task tables `spc` works with; everything table-specific is derived from here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicketKind {
    Incident,
    UniBeCase,
    /// A task of an incident (`TASK…`), assigned to another group.
    IncidentTask,
    /// A change request (`CHG…`), which moves through the change process states.
    Change,
    /// A task of a change request (`CTASK…`), assigned to another group.
    ChangeTask,
    /// A problem (`PRB…`); read-only in `spc` (see [`TicketKind::read_only`]).
    Problem,
    /// A ServiceNow outage (`OUT…`); read-only in `spc`.
    Outage,
}

/// [`normalize_record`] plus the kind's raw customer sys_id as `customer_sys_id`, read from the
/// customer field or, in mixed `task` lists, its dot-walked form.
pub(crate) fn normalize_record_for_kind(record: &mut Value, kind: TicketKind) {
    if let Some(fields) = record.as_object_mut()
        && let Some((field, walked)) = kind.customer_field().zip(kind.customer_query_field())
    {
        let customer = [field, walked]
            .into_iter()
            .filter_map(|name| fields.get(name))
            .find_map(|value| match value {
                Value::Object(object) => object
                    .get("value")
                    .and_then(Value::as_str)
                    .filter(|id| is_valid_sys_id(id)),
                _ => None,
            })
            .map(str::to_owned);
        if let Some(customer) = customer {
            fields.insert("customer_sys_id".to_owned(), Value::String(customer));
        }
        // Mixed `task` lists only know the type-specific fields dot-walked.
        if let Some((table, _)) = walked.split_once('.') {
            for name in [
                "caller_id",
                "u_affected_user",
                "u_affected_user_email",
                "u_affected_user_name",
            ] {
                if let Some(value) = fields.remove(&format!("{table}.{name}")) {
                    fields.insert(name.to_owned(), value);
                }
            }
        }
    }
    normalize_record(record);
    if kind == TicketKind::Outage
        && let Some(fields) = record.as_object_mut()
        && let Some(outage_type) = fields.remove("type")
    {
        fields.insert("outage_type".to_owned(), outage_type);
    }
}

/// How a kind is resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolutionStyle {
    /// Closing `state` plus a resolution code in the choice `field` and `close_notes`.
    Code {
        field: &'static str,
        state: &'static str,
    },
    /// A chosen closing state (one of these values) plus `close_notes`.
    CloseState(&'static [&'static str]),
}

impl ResolutionStyle {
    /// What the user picks when resolving, e.g. "resolution code".
    pub fn choice_label(self) -> &'static str {
        match self {
            Self::Code { .. } => "resolution code",
            Self::CloseState(_) => "closing state",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ListedTicket {
    pub kind: TicketKind,
    pub summary: TicketSummary,
    pub groups: Vec<GroupValue>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct GroupValue {
    pub field: String,
    pub value: String,
    pub display: String,
}

pub fn group_heading(current: &[GroupValue], previous: Option<&[GroupValue]>) -> Option<String> {
    if current.is_empty()
        || previous.is_some_and(|previous| {
            current.len() == previous.len()
                && current
                    .iter()
                    .zip(previous)
                    .all(|(left, right)| left.field == right.field && left.value == right.value)
        })
    {
        return None;
    }
    Some(
        current
            .iter()
            .map(|group| {
                let display = if group.display.is_empty() {
                    if group.value.is_empty() {
                        "(empty)"
                    } else {
                        &group.value
                    }
                } else {
                    &group.display
                };
                format!("{}: {display}", group.field.replace('_', " "))
            })
            .collect::<Vec<_>>()
            .join(" / "),
    )
}

impl ListedTicket {
    pub fn from_summary(kind: TicketKind, summary: TicketSummary) -> Self {
        Self {
            kind,
            summary,
            groups: Vec::new(),
        }
    }
}

/// `glide_list` fields of `task` naming the users notified about a ticket.
pub const WATCHER_FIELDS: [&str; 2] = ["watch_list", "work_notes_list"];

impl TicketKind {
    pub const ALL: [TicketKind; 7] = [
        Self::Incident,
        Self::UniBeCase,
        Self::IncidentTask,
        Self::Change,
        Self::ChangeTask,
        Self::Problem,
        Self::Outage,
    ];

    /// Kinds returned by the shared `task` table.
    pub const TASK_KINDS: [TicketKind; 6] = [
        Self::Incident,
        Self::UniBeCase,
        Self::IncidentTask,
        Self::Change,
        Self::ChangeTask,
        Self::Problem,
    ];

    pub fn table(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "sn_customerservice_unibe_case",
            Self::IncidentTask => "incident_task",
            Self::Change => "change_request",
            Self::ChangeTask => "change_task",
            Self::Problem => "problem",
            Self::Outage => "cmdb_ci_outage",
        }
    }

    /// Watcher fields the user can query on this table (`incident_task` refuses queries on
    /// `work_notes_list` with 403).
    pub fn watcher_fields(self) -> &'static [&'static str] {
        match self {
            Self::IncidentTask => &WATCHER_FIELDS[..1],
            Self::Outage => &[],
            _ => &WATCHER_FIELDS,
        }
    }

    /// Watch lists `show` displays (readable on the table).
    pub fn readable_watcher_lists(self) -> &'static [WatcherList] {
        match self {
            Self::IncidentTask => &[WatcherList::Watch],
            Self::Outage => &[],
            _ => &WatcherList::ALL,
        }
    }

    /// Watch lists `watch`/`unwatch` may change: those editable on the portal form (problems
    /// stay read-only; incident tasks have none on their form).
    pub fn editable_watcher_lists(self) -> &'static [WatcherList] {
        match self {
            Self::Incident | Self::UniBeCase | Self::Change => &WatcherList::ALL,
            Self::ChangeTask => &[WatcherList::WorkNotes],
            Self::IncidentTask | Self::Problem | Self::Outage => &[],
        }
    }

    pub fn supports_watchers(self) -> bool {
        !self.editable_watcher_lists().is_empty()
    }

    pub fn from_table(table: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.table() == table)
    }

    /// Singular name used in messages, e.g. "incident".
    pub fn noun(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "UniBe case",
            Self::IncidentTask => "incident task",
            Self::Change => "change",
            Self::ChangeTask => "change task",
            Self::Problem => "problem",
            Self::Outage => "outage",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Incident => "incidents",
            Self::UniBeCase => "UniBe cases",
            Self::IncidentTask => "incident tasks",
            Self::Change => "changes",
            Self::ChangeTask => "change tasks",
            Self::Problem => "problems",
            Self::Outage => "outages",
        }
    }

    /// The `spc` subcommand for this kind.
    pub fn command(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::UniBeCase => "case",
            Self::IncidentTask => "task",
            Self::Change => "change",
            Self::ChangeTask => "change-task",
            Self::Problem => "problem",
            Self::Outage => "outage",
        }
    }

    pub fn resolution(self) -> ResolutionStyle {
        match self {
            Self::Incident => ResolutionStyle::Code {
                field: "close_code",
                state: RESOLVED_STATE,
            },
            Self::UniBeCase => ResolutionStyle::Code {
                field: "resolution_code",
                state: RESOLVED_STATE,
            },
            // Closed Complete, Closed Incomplete, Closed Skipped.
            Self::IncidentTask => ResolutionStyle::CloseState(&["3", "4", "7"]),
            // Changes are closed by a transition (`supports_resolve` is false).
            Self::Change => ResolutionStyle::CloseState(&["3", "4"]),
            // Closed with a close code (successful, with issues, unsuccessful).
            Self::ChangeTask => ResolutionStyle::Code {
                field: "close_code",
                state: "3",
            },
            // Never used: problems are read-only.
            Self::Problem => ResolutionStyle::CloseState(&[]),
            // Never used: outages are read-only.
            Self::Outage => ResolutionStyle::CloseState(&[]),
        }
    }

    /// Whether `spc` refuses every create and update of the kind.
    pub fn read_only(self) -> bool {
        matches!(self, Self::Problem | Self::Outage)
    }

    /// Fails for read-only kinds; every create and update goes through this check.
    pub fn ensure_writable(self) -> anyhow::Result<()> {
        if self.read_only() {
            bail!("{} are read-only in spc", self.plural());
        }
        Ok(())
    }

    /// Raw `state` values of a resolved record that may still be reopened (closed records are
    /// inactive).
    pub fn resolved_states(self) -> &'static [&'static str] {
        match self {
            Self::Incident => &["6"],
            // 6 Resolved, 20 Resolved without Response.
            Self::UniBeCase => &["6", "20"],
            _ => &[],
        }
    }

    /// Reference to the customer the ticket is for (`incident.caller_id`, the case's affected
    /// user); kinds without customer replies have none.
    pub fn customer_field(self) -> Option<&'static str> {
        match self {
            Self::Incident => Some("caller_id"),
            Self::UniBeCase => Some("u_affected_user"),
            _ => None,
        }
    }

    /// [`TicketKind::customer_field`] dot-walked from the shared `task` table, so the same
    /// condition or list field works on every task table (empty for other kinds).
    pub fn customer_query_field(self) -> Option<&'static str> {
        match self {
            Self::Incident => Some("ref_incident.caller_id"),
            Self::UniBeCase => Some("ref_sn_customerservice_unibe_case.u_affected_user"),
            _ => None,
        }
    }

    /// Raw `state` value of a new record.
    pub fn new_state(self) -> Option<&'static str> {
        match self {
            Self::Change => Some("-5"),
            Self::Problem => Some("101"),
            Self::Outage => None,
            _ => Some("1"),
        }
    }

    /// Choice field holding the resolution code, if the kind has one.
    pub fn resolution_code_field(self) -> Option<&'static str> {
        match self.resolution() {
            ResolutionStyle::Code { field, .. } => Some(field),
            ResolutionStyle::CloseState(_) => None,
        }
    }

    /// Whether customer-visible comments can be sent.
    pub fn supports_reply(self) -> bool {
        matches!(self, Self::Incident | Self::UniBeCase)
    }

    /// Whether service, offering, and group are changed together (`categorize`).
    pub fn supports_categorize(self) -> bool {
        matches!(self, Self::Incident | Self::UniBeCase)
    }

    /// Whether ServiceNow routes the record to an assignment group derived from its service, so
    /// "Automatic" is offered and an explicitly chosen group is restored if it is overridden.
    pub fn routes_group_by_service(self) -> bool {
        matches!(self, Self::Incident | Self::UniBeCase)
    }

    /// Whether description images and attachments are shown.
    pub fn supports_images(self) -> bool {
        matches!(
            self,
            Self::Incident | Self::UniBeCase | Self::Problem | Self::Outage
        )
    }

    /// Whether records are resolved or closed with `resolve` (changes use transitions).
    pub fn supports_resolve(self) -> bool {
        !matches!(self, Self::Change | Self::Problem | Self::Outage)
    }

    /// Whether the record follows the change process: state transitions, actual start and
    /// end, plans, and the planned schedule.
    pub fn supports_change_process(self) -> bool {
        matches!(self, Self::Change)
    }

    /// Whether a change prefilled from the record can be created and linked to it.
    pub fn supports_create_change(self) -> bool {
        matches!(self, Self::Incident | Self::UniBeCase)
    }

    /// Whether records are created on their own (tasks are created from their parent).
    pub fn supports_create(self) -> bool {
        self.parent().is_none() && !self.read_only()
    }

    /// Final states besides the resolved one that the resolution form does not mark as
    /// closing (a canceled change task cannot be closed).
    pub fn final_states(self) -> &'static [&'static str] {
        match self {
            Self::ChangeTask => &["4"],
            _ => &[],
        }
    }

    /// The record a task belongs to and the reference field pointing to it.
    pub fn parent(self) -> Option<(TicketKind, &'static str)> {
        match self {
            Self::IncidentTask => Some((Self::Incident, "incident")),
            Self::ChangeTask => Some((Self::Change, "change_request")),
            Self::Incident | Self::UniBeCase | Self::Change | Self::Problem | Self::Outage => None,
        }
    }

    /// The kind of the tasks a record has (`create-task`).
    pub fn task_kind(self) -> Option<TicketKind> {
        match self {
            Self::Incident => Some(Self::IncidentTask),
            Self::Change => Some(Self::ChangeTask),
            Self::UniBeCase
            | Self::IncidentTask
            | Self::ChangeTask
            | Self::Problem
            | Self::Outage => None,
        }
    }

    /// Whether `show` adds kind-specific sections after the description.
    pub fn shows_close_sections(self) -> bool {
        matches!(
            self,
            Self::Change | Self::ChangeTask | Self::Problem | Self::Outage
        )
    }

    /// Fields asked for when creating a record, in prompt order.
    pub fn create_fields(self) -> &'static [CreateField] {
        match self {
            Self::Incident | Self::UniBeCase => &[
                CreateField::AffectedUser,
                CreateField::Channel,
                CreateField::ShortDescription,
                CreateField::Description,
                CreateField::CompetenceCenter,
                CreateField::Service,
                CreateField::Offering,
                CreateField::AssignmentGroup,
            ],
            Self::IncidentTask => &[
                CreateField::ShortDescription,
                CreateField::Description,
                CreateField::AssignmentGroup,
                CreateField::AssignedTo,
            ],
            Self::ChangeTask => &[
                CreateField::ShortDescription,
                CreateField::Description,
                CreateField::ChangeTaskType,
                CreateField::AssignmentGroup,
                CreateField::AssignedTo,
            ],
            Self::Change => &[
                CreateField::ChangeType,
                CreateField::ShortDescription,
                CreateField::Description,
                CreateField::CompetenceCenter,
                CreateField::ConfigurationItem,
                CreateField::AssignmentGroup,
                CreateField::PlannedStart,
                CreateField::PlannedEnd,
            ],
            Self::Problem => &[],
            Self::Outage => &[],
        }
    }

    /// Fields `spc` always requires on creation, whatever the form says.
    pub fn create_requires(self, field: CreateField) -> bool {
        match self {
            Self::Incident | Self::UniBeCase => {
                matches!(
                    field,
                    CreateField::ShortDescription | CreateField::Description
                )
            }
            Self::IncidentTask | Self::ChangeTask => matches!(
                field,
                CreateField::ShortDescription
                    | CreateField::Description
                    | CreateField::AssignmentGroup
            ),
            Self::Change => matches!(
                field,
                CreateField::ChangeType | CreateField::ShortDescription | CreateField::Description
            ),
            Self::Problem => false,
            Self::Outage => false,
        }
    }

    /// Reference field linking a record to its incident (task parent, case and change link).
    pub fn incident_field(self) -> Option<&'static str> {
        match self {
            Self::Incident | Self::ChangeTask | Self::Problem | Self::Outage => None,
            Self::UniBeCase | Self::IncidentTask => Some("incident"),
            Self::Change => Some("u_incident_chg"),
        }
    }

    /// Reference field linking a record to a change (only UniBe cases have one).
    pub fn change_field(self) -> Option<&'static str> {
        matches!(self, Self::UniBeCase).then_some("change")
    }

    /// Reference field linking a record to a problem (only incidents have one).
    pub fn problem_field(self) -> Option<&'static str> {
        matches!(self, Self::Incident).then_some("problem_id")
    }

    /// Fields loaded for `show` in addition to the common ones.
    pub fn detail_fields(self) -> &'static str {
        match self {
            Self::Incident => "problem_id",
            Self::IncidentTask => "",
            Self::UniBeCase => "change",
            Self::Change => {
                "type,phase,approval,risk,cmdb_ci,requested_by,u_change_manager,start_date,end_date,work_start,work_end,justification,implementation_plan,backout_plan,test_plan,risk_impact_analysis,close_code,close_notes,conflict_status,u_incident_chg"
            }
            Self::ChangeTask => {
                "change_request,change_task_type,planned_start_date,planned_end_date,on_hold,on_hold_reason,close_code,close_notes"
            }
            Self::Problem => {
                "cmdb_ci,known_error,resolution_code,cause_notes,workaround,fix_notes,close_notes"
            }
            Self::Outage => "cmdb_ci,begin,end,duration,type,details,message",
        }
    }

    /// Whether the table has a `caller_id` field.
    pub fn has_caller(self) -> bool {
        matches!(self, Self::Incident)
    }

    pub fn create_description_field(self) -> &'static str {
        match self {
            Self::Incident | Self::UniBeCase | Self::Change | Self::Problem => "u_description_html",
            Self::IncidentTask | Self::ChangeTask => "description",
            Self::Outage => "details",
        }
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

impl Reference {
    /// The referenced record's sys_id, taken from the last segment of the API link.
    pub fn sys_id(&self) -> Option<&str> {
        let link = self.link.as_deref()?;
        let path = link.split(['?', '#']).next()?;
        path.rsplit('/').next().filter(|id| is_valid_sys_id(id))
    }
}

/// Raw (non-display) values of a record that drive [`crate::attention`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Tracking {
    #[serde(default, deserialize_with = "nullable_string")]
    pub sys_id: String,
    /// Raw state code, e.g. `1` (New).
    #[serde(default, deserialize_with = "nullable_string")]
    pub state_value: String,
    /// The caller answered and no agent has replied since (set by ServiceNow).
    #[serde(
        default,
        rename = "u_customer_reply_pending",
        deserialize_with = "flag"
    )]
    pub reply_pending: bool,
    /// Raw sys_id of the customer ([`TicketKind::customer_field`]); empty if unknown or none.
    #[serde(default, deserialize_with = "nullable_string")]
    pub customer_sys_id: String,
    /// Last update in UTC (`YYYY-MM-DD HH:MM:SS`, sortable as text).
    #[serde(
        default,
        rename = "sys_updated_on",
        deserialize_with = "nullable_string"
    )]
    pub updated_on: String,
    /// User name of the last updater (`system` for background jobs).
    #[serde(
        default,
        rename = "sys_updated_by",
        deserialize_with = "nullable_string"
    )]
    pub updated_by: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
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
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub cmdb_ci: Option<Reference>,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub caller_id: Option<Reference>,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub u_affected_user: Option<Reference>,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub opened_by: Option<Reference>,
    /// User name that created the record (`guest` for most external senders).
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub sys_created_by: String,
    /// Address of an external sender.
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub u_affected_user_email: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub u_affected_user_name: String,
    #[serde(flatten)]
    pub outage: OutageDetails,
    #[serde(flatten, skip_serializing)]
    pub tracking: Tracking,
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
            cmdb_ci: ticket.cmdb_ci.clone(),
            caller_id: ticket.caller_id.clone(),
            u_affected_user: ticket.u_affected_user.clone(),
            opened_by: ticket.opened_by.clone(),
            sys_created_by: ticket.sys_created_by.clone(),
            u_affected_user_email: ticket.u_affected_user_email.clone(),
            u_affected_user_name: ticket.u_affected_user_name.clone(),
            outage: ticket.outage.clone(),
            tracking: ticket.tracking(),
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
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub sys_created_by: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub u_affected_user_email: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub u_affected_user_name: String,
    #[serde(default, deserialize_with = "optional_reference")]
    pub company: Option<Reference>,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub cmdb_ci: Option<Reference>,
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
    /// The incident of a task, or the incident linked to a case.
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub incident: Option<Reference>,
    /// The change linked to a case.
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub change: Option<Reference>,
    /// The change of a change task.
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub change_request: Option<Reference>,
    /// The problem of an incident.
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub problem_id: Option<Reference>,
    /// Change request fields (close code and notes also of change tasks); empty otherwise.
    #[serde(flatten)]
    pub change_details: ChangeDetails,
    /// Change task fields; empty for other kinds.
    #[serde(flatten)]
    pub change_task: ChangeTaskDetails,
    /// Problem fields; empty for other kinds.
    #[serde(flatten)]
    pub problem: ProblemDetails,
    /// Outage fields; empty for other kinds.
    #[serde(flatten)]
    pub outage: OutageDetails,
    /// Journal text, only used as a fallback source for the activity timeline.
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub comments_and_work_notes: String,
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub state_value: String,
    #[serde(
        default,
        rename = "u_customer_reply_pending",
        deserialize_with = "flag",
        skip_serializing
    )]
    pub reply_pending: bool,
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub customer_sys_id: String,
    #[serde(
        default,
        rename = "sys_updated_on",
        deserialize_with = "nullable_string",
        skip_serializing
    )]
    pub updated_on: String,
    #[serde(
        default,
        rename = "sys_updated_by",
        deserialize_with = "nullable_string",
        skip_serializing
    )]
    pub updated_by: String,
    /// Raw `watch_list` (comma-separated user sys_ids).
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub watch_list: String,
    /// Raw `work_notes_list` (comma-separated user sys_ids).
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub work_notes_list: String,
    /// Display value of `watch_list` (names joined by ", ", although names contain commas).
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub watch_list_display: String,
    #[serde(default, deserialize_with = "nullable_string", skip_serializing)]
    pub work_notes_list_display: String,
    /// Watch lists with resolved names, filled by `actions::load_watchers`.
    #[serde(skip_deserializing, skip_serializing_if = "Watchers::is_empty")]
    pub watchers: Watchers,
}

impl Ticket {
    pub fn tracking(&self) -> Tracking {
        Tracking {
            sys_id: self.sys_id.clone(),
            state_value: self.state_value.clone(),
            reply_pending: self.reply_pending,
            customer_sys_id: self.customer_sys_id.clone(),
            updated_on: self.updated_on.clone(),
            updated_by: self.updated_by.clone(),
        }
    }

    pub fn description_html(&self, kind: TicketKind) -> &str {
        if kind == TicketKind::Outage {
            &self.outage.details
        } else {
            &self.u_description_html
        }
    }

    pub fn description_plain(&self, kind: TicketKind) -> &str {
        if kind == TicketKind::Outage {
            ""
        } else {
            &self.description
        }
    }
}

/// Fields only change requests have (display values); empty ones are omitted from JSON.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeDetails {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub change_type: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub phase: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub approval: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub risk: String,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub requested_by: Option<Reference>,
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub u_change_manager: Option<Reference>,
    /// Planned start.
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub start_date: String,
    /// Planned end.
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub end_date: String,
    /// Actual start.
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub work_start: String,
    /// Actual end.
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub work_end: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub justification: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub implementation_plan: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub backout_plan: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub test_plan: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub risk_impact_analysis: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub close_code: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub close_notes: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub conflict_status: String,
    /// The incident a change was raised for.
    #[serde(
        default,
        deserialize_with = "optional_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub u_incident_chg: Option<Reference>,
}

/// Fields only change tasks have (display values); empty ones are omitted from JSON.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeTaskDetails {
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub change_task_type: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub planned_start_date: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub planned_end_date: String,
    #[serde(
        default,
        deserialize_with = "flag",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub on_hold: bool,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub on_hold_reason: String,
}

/// Fields only problems have (display values); empty ones are omitted from JSON.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProblemDetails {
    #[serde(
        default,
        deserialize_with = "flag",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub known_error: bool,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub resolution_code: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub cause_notes: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub workaround: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub fix_notes: String,
}

/// Fields only outages have; the table exposes scheduled/actual interval and public details.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OutageDetails {
    #[serde(
        default,
        rename = "outage_type",
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub outage_type: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub begin: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub end: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub duration: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub details: String,
    #[serde(
        default,
        deserialize_with = "nullable_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub message: String,
}

/// Records linked to a ticket: an incident's tasks, case, and changes; the incident of a
/// task, case, or change; the change of a case or change task; the cases and tasks of a change;
/// the problem of an incident and the incidents of a problem.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Related {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incident: Option<TicketSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub incidents: Vec<TicketSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<TicketSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case: Option<TicketSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<TicketSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<TicketSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TicketSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<TicketSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub change_tasks: Vec<TicketSummary>,
}

impl Related {
    pub fn is_empty(&self) -> bool {
        self.rows().is_empty()
    }

    /// Linked records as (kind, row), in display order.
    pub fn rows(&self) -> Vec<(TicketKind, &TicketSummary)> {
        let mut rows = Vec::new();
        rows.extend(self.incident.iter().map(|row| (TicketKind::Incident, row)));
        rows.extend(self.incidents.iter().map(|row| (TicketKind::Incident, row)));
        rows.extend(self.problem.iter().map(|row| (TicketKind::Problem, row)));
        rows.extend(self.case.iter().map(|row| (TicketKind::UniBeCase, row)));
        rows.extend(self.cases.iter().map(|row| (TicketKind::UniBeCase, row)));
        rows.extend(self.change.iter().map(|row| (TicketKind::Change, row)));
        rows.extend(self.tasks.iter().map(|row| (TicketKind::IncidentTask, row)));
        rows.extend(self.changes.iter().map(|row| (TicketKind::Change, row)));
        rows.extend(
            self.change_tasks
                .iter()
                .map(|row| (TicketKind::ChangeTask, row)),
        );
        rows
    }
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

/// Fields whose raw value is kept when a record is requested with `sysparm_display_value=all`.
const RAW_FIELDS: [&str; 7] = [
    "watch_list",
    "work_notes_list",
    "sys_updated_on",
    "sys_updated_by",
    "u_customer_reply_pending",
    "on_hold",
    "known_error",
];

/// Reference fields of [`Ticket`] and [`TicketSummary`]; other objects with a `link` are too.
const REFERENCE_FIELDS: [&str; 14] = [
    "assignment_group",
    "assigned_to",
    "caller_id",
    "u_affected_user",
    "opened_by",
    "company",
    "u_technical_service",
    "service_offering",
    "business_service",
    "u_competence_center",
    "incident",
    "change_request",
    "problem_id",
    "cmdb_ci",
];

/// Flattens a record requested with `sysparm_display_value=all` (`{display_value, value}` per
/// field) to the shape of `sysparm_display_value=true`: references keep `display_value` and
/// `link`, [`RAW_FIELDS`] keep their raw value, and the raw state code becomes `state_value`.
/// Records already in display shape are left unchanged.
pub(crate) fn normalize_record(record: &mut Value) {
    let Some(fields) = record.as_object_mut() else {
        return;
    };
    let raw_state = fields
        .get("state")
        .and_then(|state| state.get("value"))
        .cloned();
    for list in WatcherList::ALL {
        let display = fields
            .get(list.field())
            .and_then(|field| field.get("display_value"))
            .cloned();
        if let Some(display) = display {
            fields.insert(format!("{}_display", list.field()), display);
        }
    }
    for (name, value) in fields.iter_mut() {
        let Value::Object(object) = value else {
            continue;
        };
        if !object.contains_key("display_value") {
            continue;
        }
        if object.contains_key("link") || REFERENCE_FIELDS.contains(&name.as_str()) {
            object.remove("value");
            continue;
        }
        let key = if RAW_FIELDS.contains(&name.as_str()) {
            "value"
        } else {
            "display_value"
        };
        if let Some(inner) = object.get(key) {
            *value = inner.clone();
        }
    }
    if let Some(raw_state) = raw_state {
        fields.insert("state_value".to_owned(), raw_state);
    }
}

pub fn parse_list_response(body: &[u8], kind: TicketKind) -> anyhow::Result<Vec<TicketSummary>> {
    let parse = || -> anyhow::Result<Vec<TicketSummary>> {
        let mut response: Value = serde_json::from_slice(body)?;
        let rows = response
            .get_mut("result")
            .and_then(Value::as_array_mut)
            .context("missing result array")?;
        rows.iter_mut()
            .for_each(|record| normalize_record_for_kind(record, kind));
        Ok(serde_json::from_value(Value::Array(std::mem::take(rows)))?)
    };
    parse().with_context(|| format!("service portal returned a malformed {} list", kind.noun()))
}

pub fn parse_lookup_response(
    body: &[u8],
    kind: TicketKind,
    requested_number: &str,
) -> anyhow::Result<Ticket> {
    let noun = kind.noun();
    let parse = || -> anyhow::Result<Vec<Ticket>> {
        let mut response: Value = serde_json::from_slice(body)?;
        let result = response
            .get_mut("result")
            .map(Value::take)
            .context("missing result")?;
        let mut records = match result {
            Value::Array(records) => records,
            record @ Value::Object(_) => vec![record],
            _ => bail!("unexpected result"),
        };
        records
            .iter_mut()
            .for_each(|record| normalize_record_for_kind(record, kind));
        Ok(serde_json::from_value(Value::Array(records))?)
    };
    let mut tickets =
        parse().with_context(|| format!("service portal returned a malformed {noun} response"))?;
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

/// Accepts booleans and ServiceNow's `"true"`/`"false"` strings; anything else is `false`.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Bool(value) => value,
        Value::String(value) => value.eq_ignore_ascii_case("true"),
        _ => false,
    })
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
    fn reference_sys_id_comes_from_a_valid_link_segment() {
        let id = "0123456789abcdef0123456789abcdef";
        let reference = |link: Option<String>| Reference {
            display_value: "x".into(),
            link,
        };
        let linked = reference(Some(format!("https://x/api/now/table/incident/{id}?a=b")));
        assert_eq!(linked.sys_id(), Some(id));
        assert_eq!(
            reference(Some("https://x/api/now/table/incident/a^b".into())).sys_id(),
            None
        );
        assert_eq!(reference(None).sys_id(), None);
    }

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
    fn detail_keeps_display_text_raw_tracking_and_references_from_display_all() {
        let body = br#"{"result":{"sys_id":{"display_value":"abc","value":"abc"},"number":{"display_value":"INC1","value":"INC1"},"state":{"display_value":"On Hold","value":"3"},"caller_id":{"display_value":"Ann","value":"0123456789abcdef0123456789abcdef"},"u_customer_reply_pending":{"display_value":"false","value":"false"},"sys_updated_on":{"display_value":"01.02.2026 09:00:00","value":"2026-02-01 08:00:00"},"sys_updated_by":{"display_value":"ann","value":"ann"}}}"#;

        let ticket = parse_lookup_response(body, TicketKind::Incident, "INC1").unwrap();

        assert_eq!(ticket.state, "On Hold");
        assert_eq!(ticket.caller_id.as_ref().unwrap().display_value, "Ann");
        let tracking = ticket.tracking();
        assert_eq!(tracking.sys_id, "abc");
        assert_eq!(tracking.state_value, "3");
        assert!(!tracking.reply_pending);
        assert_eq!(tracking.updated_on, "2026-02-01 08:00:00");
        assert_eq!(tracking.updated_by, "ann");
        assert_eq!(tracking.customer_sys_id, "0123456789abcdef0123456789abcdef");
        // Other kinds take their own customer field only.
        let case = parse_lookup_response(
            &String::from_utf8_lossy(body)
                .replace("INC1", "CS1")
                .into_bytes(),
            TicketKind::UniBeCase,
            "CS1",
        )
        .unwrap();
        assert!(case.tracking().customer_sys_id.is_empty());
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
    fn parses_outage_schedule_public_details_and_configuration_item() {
        let body = br#"{"result":{"sys_id":"0123456789abcdef0123456789abcdef","number":"OUT0001072",
            "short_description":"Mail unavailable","cmdb_ci":{"display_value":"Exchange",
            "value":"0123456789abcdef0123456789abcdef","link":"https://x/api/now/table/cmdb_ci/0123456789abcdef0123456789abcdef"},
            "begin":{"value":"2026-12-04 12:27:57","display_value":"04.12.2026 13:27:57"},
            "end":{"value":"2026-12-04 12:28:01","display_value":"04.12.2026 13:28:01"},
            "duration":{"value":"1970-01-02 00:00:04","display_value":"4 Seconds"},
            "type":{"value":"planned","display_value":"Planned"},
            "details":{"value":"Maintenance window","display_value":"Maintenance window"},
            "message":{"value":"Use webmail","display_value":"Use webmail"}}}"#;

        let outage = parse_lookup_response(body, TicketKind::Outage, "OUT0001072").unwrap();

        assert_eq!(outage.cmdb_ci.as_ref().unwrap().display_value, "Exchange");
        assert_eq!(outage.outage.outage_type, "Planned");
        assert_eq!(outage.outage.begin, "04.12.2026 13:27:57");
        assert_eq!(outage.outage.end, "04.12.2026 13:28:01");
        assert_eq!(outage.outage.duration, "4 Seconds");
        assert_eq!(outage.outage.details, "Maintenance window");
        assert_eq!(outage.outage.message, "Use webmail");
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
