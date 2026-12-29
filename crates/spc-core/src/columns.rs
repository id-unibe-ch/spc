//! The configurable columns of the ticket lists, shared by every front end.

use anyhow::bail;

use crate::ticket::{Reference, TicketKind, TicketSummary};

/// Display name ServiceNow gives the placeholder user of senders without an account.
const EXTERNAL_USER: &str = "Extern";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListColumn {
    Number,
    /// Ticket type in mixed lists, outage type in outage lists.
    Type,
    Attention,
    Priority,
    State,
    /// Who the ticket is for, naming external senders by their email address.
    Requester,
    Caller,
    OpenedBy,
    CreatedBy,
    AssignmentGroup,
    AssignedTo,
    ShortDescription,
    Begin,
    End,
    ConfigurationItem,
}

impl ListColumn {
    pub fn id(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Type => "type",
            Self::Attention => "attention",
            Self::Priority => "priority",
            Self::State => "state",
            Self::Requester => "requester",
            Self::Caller => "caller",
            Self::OpenedBy => "opened-by",
            Self::CreatedBy => "created-by",
            Self::AssignmentGroup => "assignment-group",
            Self::AssignedTo => "assigned-to",
            Self::ShortDescription => "short-description",
            Self::Begin => "begin",
            Self::End => "end",
            Self::ConfigurationItem => "configuration-item",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Number => "Number",
            Self::Type => "Type",
            Self::Attention => "Attention",
            Self::Priority => "Priority",
            Self::State => "State",
            Self::Requester => "Requester",
            Self::Caller => "Caller",
            Self::OpenedBy => "Opened by",
            Self::CreatedBy => "Created by",
            Self::AssignmentGroup => "Assignment group",
            Self::AssignedTo => "Assigned to",
            Self::ShortDescription => "Short description",
            Self::Begin => "Begin",
            Self::End => "End",
            Self::ConfigurationItem => "Configuration item",
        }
    }

    /// The text of the column for a row; empty when there is no value. The attention marker
    /// depends on local state, so front ends render [`ListColumn::Attention`] themselves.
    pub fn text(self, kind: TicketKind, ticket: &TicketSummary) -> String {
        match self {
            Self::Number => ticket.number.clone(),
            Self::Type if kind == TicketKind::Outage => ticket.outage.outage_type.clone(),
            Self::Type => kind.noun().to_owned(),
            Self::Attention => String::new(),
            Self::Priority => ticket.priority.clone(),
            Self::State => ticket.state.clone(),
            Self::Requester => requester(kind, ticket),
            Self::Caller => display(customer(kind, ticket)),
            Self::OpenedBy => display(&ticket.opened_by),
            Self::CreatedBy => ticket.sys_created_by.clone(),
            Self::AssignmentGroup => display(&ticket.assignment_group),
            Self::AssignedTo => display(&ticket.assigned_to),
            Self::ShortDescription => ticket.short_description.clone(),
            Self::Begin => ticket.outage.begin.clone(),
            Self::End => ticket.outage.end.clone(),
            Self::ConfigurationItem => display(&ticket.cmdb_ci),
        }
    }
}

fn display(reference: &Option<Reference>) -> String {
    reference
        .as_ref()
        .map(|reference| reference.display_value.clone())
        .unwrap_or_default()
}

/// The incident's caller or the case's affected user.
fn customer(kind: TicketKind, ticket: &TicketSummary) -> &Option<Reference> {
    match kind {
        TicketKind::UniBeCase => &ticket.u_affected_user,
        _ => &ticket.caller_id,
    }
}

fn is_named(name: &str) -> bool {
    !name.trim().is_empty() && name.trim() != EXTERNAL_USER
}

/// The customer of an incident or case, falling back to the sender's address for external
/// customers; who opened the ticket for every other kind.
fn requester(kind: TicketKind, ticket: &TicketSummary) -> String {
    if !matches!(kind, TicketKind::Incident | TicketKind::UniBeCase) {
        return display(&ticket.opened_by);
    }
    let customer = display(customer(kind, ticket));
    if is_named(&customer) {
        return customer;
    }
    [
        ticket.u_affected_user_email.clone(),
        display(&ticket.u_affected_user),
        ticket.u_affected_user_name.clone(),
    ]
    .into_iter()
    .find(|name| is_named(name))
    .unwrap_or(customer)
}

/// Which lists a set of columns applies to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColumnSet {
    Tickets,
    /// Outages have no state, priority, assignment, or customer.
    Outages,
}

impl ColumnSet {
    pub fn of(kind: Option<TicketKind>) -> Self {
        if kind == Some(TicketKind::Outage) {
            Self::Outages
        } else {
            Self::Tickets
        }
    }

    /// Key in the `[columns]` section of `config.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Tickets => "tickets",
            Self::Outages => "outages",
        }
    }

    pub fn available(self) -> &'static [ListColumn] {
        use ListColumn::*;
        match self {
            Self::Tickets => &[
                Number,
                Type,
                Attention,
                Priority,
                State,
                Requester,
                Caller,
                OpenedBy,
                CreatedBy,
                AssignmentGroup,
                AssignedTo,
                ShortDescription,
            ],
            Self::Outages => &[
                Number,
                Attention,
                Type,
                Begin,
                End,
                ConfigurationItem,
                ShortDescription,
            ],
        }
    }

    pub fn default_columns(self) -> Vec<ListColumn> {
        use ListColumn::*;
        match self {
            Self::Tickets => vec![
                Number,
                Type,
                Attention,
                Priority,
                State,
                Requester,
                AssignmentGroup,
                AssignedTo,
                ShortDescription,
            ],
            Self::Outages => self.available().to_vec(),
        }
    }

    /// Parses column ids in display order, ignoring duplicates; `number` is added in front
    /// when missing.
    pub fn parse<S: AsRef<str>>(self, names: &[S]) -> anyhow::Result<Vec<ListColumn>> {
        let mut columns = Vec::new();
        for name in names {
            let name = name.as_ref().trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let Some(column) = self
                .available()
                .iter()
                .copied()
                .find(|column| column.id() == name)
            else {
                let valid: Vec<_> = self.available().iter().map(|column| column.id()).collect();
                bail!(
                    "unknown {} column {name:?} (expected one of {})",
                    self.key(),
                    valid.join(", ")
                );
            };
            if !columns.contains(&column) {
                columns.push(column);
            }
        }
        if !columns.contains(&ListColumn::Number) {
            columns.insert(0, ListColumn::Number);
        }
        Ok(columns)
    }
}

/// The columns shown per set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Columns {
    pub tickets: Vec<ListColumn>,
    pub outages: Vec<ListColumn>,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            tickets: ColumnSet::Tickets.default_columns(),
            outages: ColumnSet::Outages.default_columns(),
        }
    }
}

impl Columns {
    pub fn get(&self, set: ColumnSet) -> &[ListColumn] {
        match set {
            ColumnSet::Tickets => &self.tickets,
            ColumnSet::Outages => &self.outages,
        }
    }

    pub fn set(&mut self, set: ColumnSet, columns: Vec<ListColumn>) {
        match set {
            ColumnSet::Tickets => self.tickets = columns,
            ColumnSet::Outages => self.outages = columns,
        }
    }

    /// The columns of a list; `type` of a single-kind ticket list is left out as it would
    /// repeat one value. `kind` is `None` for mixed lists.
    pub fn visible(&self, kind: Option<TicketKind>) -> Vec<ListColumn> {
        let set = ColumnSet::of(kind);
        visible(self.get(set), set, kind.is_none())
    }
}

/// See [`Columns::visible`].
pub fn visible(columns: &[ListColumn], set: ColumnSet, mixed: bool) -> Vec<ListColumn> {
    columns
        .iter()
        .copied()
        .filter(|column| set == ColumnSet::Outages || mixed || *column != ListColumn::Type)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(name: &str) -> Option<Reference> {
        serde_json::from_value(serde_json::json!({ "display_value": name })).ok()
    }

    fn external() -> TicketSummary {
        TicketSummary {
            caller_id: reference("Extern "),
            u_affected_user: reference("Extern "),
            u_affected_user_email: "ann@example.org".into(),
            u_affected_user_name: "Ann".into(),
            opened_by: reference("Agent"),
            ..TicketSummary::default()
        }
    }

    #[test]
    fn requester_names_external_senders_by_address() {
        let mut ticket = external();
        for kind in [TicketKind::Incident, TicketKind::UniBeCase] {
            assert_eq!(ListColumn::Requester.text(kind, &ticket), "ann@example.org");
        }
        ticket.u_affected_user_email.clear();
        assert_eq!(
            ListColumn::Requester.text(TicketKind::Incident, &ticket),
            "Ann"
        );
        ticket.u_affected_user = reference("Bob");
        assert_eq!(
            ListColumn::Requester.text(TicketKind::Incident, &ticket),
            "Bob"
        );
        ticket.caller_id = reference("Cara");
        assert_eq!(
            ListColumn::Requester.text(TicketKind::Incident, &ticket),
            "Cara"
        );
        assert_eq!(
            ListColumn::Requester.text(TicketKind::Change, &ticket),
            "Agent"
        );
    }

    #[test]
    fn requester_keeps_the_placeholder_without_alternatives() {
        let ticket = TicketSummary {
            caller_id: reference("Extern "),
            ..TicketSummary::default()
        };
        assert_eq!(
            ListColumn::Requester.text(TicketKind::Incident, &ticket),
            "Extern "
        );
    }

    #[test]
    fn parses_columns_in_order_and_keeps_number() {
        let columns = ColumnSet::Tickets
            .parse(&["State", " requester ", "state"])
            .unwrap();
        assert_eq!(
            columns,
            [ListColumn::Number, ListColumn::State, ListColumn::Requester]
        );
        let error = ColumnSet::Outages.parse(&["state"]).unwrap_err();
        assert!(error.to_string().contains("configuration-item"));
    }

    #[test]
    fn type_is_only_visible_in_mixed_and_outage_lists() {
        let columns = Columns::default();
        assert!(
            !columns
                .visible(Some(TicketKind::Incident))
                .contains(&ListColumn::Type)
        );
        assert!(columns.visible(None).contains(&ListColumn::Type));
        assert!(
            columns
                .visible(Some(TicketKind::Outage))
                .contains(&ListColumn::Type)
        );
    }
}
