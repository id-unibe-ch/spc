use std::collections::BTreeMap;

use crate::attention::Attention;
use crate::ticket::TicketKind;
use anyhow::bail;

pub const OUTAGE_ACTIVE_QUERY: &str = "end>=javascript:gs.nowDateTime()^ORendISEMPTY";

/// Columns shown in the ticket list; each maps to a ServiceNow field.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Column {
    Number,
    ShortDescription,
    State,
    Priority,
    AssignmentGroup,
    AssignedTo,
}

/// How a column can be filtered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterKind {
    Text,
    Multi,
}

impl Column {
    pub const ALL: [Column; 6] = [
        Column::Number,
        Column::ShortDescription,
        Column::State,
        Column::Priority,
        Column::AssignmentGroup,
        Column::AssignedTo,
    ];

    pub fn field(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::ShortDescription => "short_description",
            Self::State => "state",
            Self::Priority => "priority",
            Self::AssignmentGroup => "assignment_group",
            Self::AssignedTo => "assigned_to",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Number => "Number",
            Self::ShortDescription => "Short description",
            Self::State => "State",
            Self::Priority => "Priority",
            Self::AssignmentGroup => "Assignment group",
            Self::AssignedTo => "Assigned to",
        }
    }

    pub fn filter_kind(self) -> Option<FilterKind> {
        match self {
            Self::Number | Self::ShortDescription => Some(FilterKind::Text),
            Self::State | Self::AssignmentGroup | Self::AssignedTo => Some(FilterKind::Multi),
            Self::Priority => None,
        }
    }

    /// Columns that can be filtered, in display order.
    pub fn filterable() -> impl Iterator<Item = Column> {
        Self::ALL
            .into_iter()
            .filter(|column| column.filter_kind().is_some())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextOperator {
    #[default]
    Contains,
    StartsWith,
    Equals,
}

impl TextOperator {
    fn code(self) -> &'static str {
        match self {
            Self::Contains => "LIKE",
            Self::StartsWith => "STARTSWITH",
            Self::Equals => "=",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::StartsWith => "starts with",
            Self::Equals => "equals",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Contains => Self::StartsWith,
            Self::StartsWith => Self::Equals,
            Self::Equals => Self::Contains,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextFilter {
    pub operator: TextOperator,
    pub value: String,
}

/// A selected value of a multiselect filter with the label shown to the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selection {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MultiFilter {
    pub values: Vec<Selection>,
    /// Also match records where the field is empty.
    pub include_empty: bool,
}

impl MultiFilter {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && !self.include_empty
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Filter {
    Text(TextFilter),
    Multi(MultiFilter),
}

impl Filter {
    fn is_empty(&self) -> bool {
        match self {
            Self::Text(filter) => filter.value.trim().is_empty(),
            Self::Multi(filter) => filter.is_empty(),
        }
    }

    fn encode(&self, field: &str) -> anyhow::Result<Option<String>> {
        if self.is_empty() {
            return Ok(None);
        }
        Ok(Some(match self {
            Self::Text(filter) => {
                format!(
                    "{field}{}{}",
                    filter.operator.code(),
                    query_value(&filter.value)?
                )
            }
            Self::Multi(filter) => {
                let values = filter
                    .values
                    .iter()
                    .map(|selection| list_value(&selection.value))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                match (values.is_empty(), filter.include_empty) {
                    (true, _) => format!("{field}ISEMPTY"),
                    (false, false) => format!("{field}IN{}", values.join(",")),
                    (false, true) => {
                        format!("{field}IN{}^OR{field}ISEMPTY", values.join(","))
                    }
                }
            }
        }))
    }

    /// Short human-readable description, e.g. `contains "vpn"` or `New, In Progress`.
    pub fn describe(&self, empty_label: &str) -> String {
        match self {
            Self::Text(filter) => format!("{} \"{}\"", filter.operator.label(), filter.value),
            Self::Multi(filter) => {
                let mut labels: Vec<&str> = filter
                    .values
                    .iter()
                    .map(|selection| selection.label.as_str())
                    .collect();
                if filter.include_empty {
                    labels.push(empty_label);
                }
                labels.join(", ")
            }
        }
    }
}

/// Operators available to [`Condition`]s built outside the column filters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operator {
    Equals,
    NotEquals,
    Like,
    NotLike,
    StartsWith,
    In,
    NotIn,
    IsEmpty,
    IsNotEmpty,
}

impl Operator {
    fn code(self) -> &'static str {
        match self {
            Self::Equals => "=",
            Self::NotEquals => "!=",
            Self::Like => "LIKE",
            Self::NotLike => "NOT LIKE",
            Self::StartsWith => "STARTSWITH",
            Self::In => "IN",
            Self::NotIn => "NOT IN",
            Self::IsEmpty => "ISEMPTY",
            Self::IsNotEmpty => "ISNOTEMPTY",
        }
    }
}

/// A single `<field><operator><value>` comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Atom {
    pub field: &'static str,
    pub operator: Operator,
    pub values: Vec<String>,
}

impl Atom {
    pub fn new(field: &'static str, operator: Operator, values: Vec<String>) -> Self {
        Self {
            field,
            operator,
            values,
        }
    }

    fn encode(&self) -> anyhow::Result<String> {
        let value = match self.operator {
            Operator::IsEmpty | Operator::IsNotEmpty => {
                if !self.values.is_empty() {
                    bail!("{} takes no value", self.operator.code());
                }
                String::new()
            }
            Operator::In | Operator::NotIn => {
                if self.values.is_empty() {
                    bail!("{} needs at least one value", self.operator.code());
                }
                self.values
                    .iter()
                    .map(|value| list_value(value))
                    .collect::<anyhow::Result<Vec<_>>>()?
                    .join(",")
            }
            _ => match self.values.as_slice() {
                [value] if !value.trim().is_empty() => query_value(value)?.to_owned(),
                _ => bail!("{} needs exactly one value", self.operator.code()),
            },
        };
        Ok(format!("{}{}{value}", self.field, self.operator.code()))
    }
}

/// Atoms combined with OR; a query's conditions are combined with AND.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Condition {
    pub any_of: Vec<Atom>,
}

impl Condition {
    pub fn encode(&self) -> anyhow::Result<String> {
        if self.any_of.is_empty() {
            bail!("empty filter condition");
        }
        Ok(self
            .any_of
            .iter()
            .map(Atom::encode)
            .collect::<anyhow::Result<Vec<_>>>()?
            .join("^OR"))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sort {
    pub column: Column,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self {
            column: Column::Number,
            descending: true,
        }
    }
}

/// Filter, search, and ordering of a ticket list, encoded as a ServiceNow query.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListQuery {
    pub active_only: bool,
    pub filters: BTreeMap<Column, Filter>,
    /// Additional AND-combined conditions, e.g. from the CLI filter language.
    pub conditions: Vec<Condition>,
    /// Only available for a saved list on the shared task table; None means both supported types.
    pub ticket_type: Option<TicketKind>,
    /// Full-text search over the table's text index.
    pub search: Option<String>,
    /// Only tickets with this server-side attention (`Updated` is local and never set here).
    pub attention: Option<Attention>,
    pub sort: Sort,
}

impl ListQuery {
    /// Active tickets, newest first; the TUI's starting point.
    pub fn active() -> Self {
        Self {
            active_only: true,
            ..Self::default()
        }
    }

    /// Stores a filter, dropping it when it would not restrict anything.
    pub fn set_filter(&mut self, column: Column, filter: Filter) {
        if filter.is_empty() {
            self.filters.remove(&column);
        } else {
            self.filters.insert(column, filter);
        }
    }

    pub fn encode(&self) -> anyhow::Result<String> {
        self.encode_with_active_clause("active=true")
    }

    /// Encodes the default active-only restriction for a specific table.
    pub fn encode_for(&self, kind: TicketKind) -> anyhow::Result<String> {
        if kind == TicketKind::Outage && self.attention.is_some() {
            bail!("outages do not support attention filtering");
        }
        let active_clause = match kind {
            TicketKind::Outage => OUTAGE_ACTIVE_QUERY,
            _ => "active=true",
        };
        self.encode_with_active_clause(active_clause)
    }

    fn encode_with_active_clause(&self, active_clause: &str) -> anyhow::Result<String> {
        let mut terms = Vec::new();
        if self.active_only {
            terms.push(active_clause.to_owned());
        }
        for (column, filter) in &self.filters {
            if let Some(term) = filter.encode(column.field())? {
                terms.push(term);
            }
        }
        for condition in &self.conditions {
            terms.push(condition.encode()?);
        }
        for condition in self
            .attention
            .and_then(Attention::conditions)
            .unwrap_or_default()
        {
            terms.push(condition.encode()?);
        }
        if let Some(search) = self.search.as_deref().filter(|s| !s.trim().is_empty()) {
            terms.push(format!("123TEXTQUERY321={}", query_value(search)?));
        }
        let direction = if self.sort.descending {
            "ORDERBYDESC"
        } else {
            "ORDERBY"
        };
        terms.push(format!("{direction}{}", self.sort.column.field()));
        Ok(terms.join("^"))
    }
}

/// Rejects characters that would change the meaning of an encoded query.
fn query_value(value: &str) -> anyhow::Result<&str> {
    let value = value.trim();
    if value.chars().any(char::is_control) {
        bail!("filter values cannot contain control characters");
    }
    if value.contains('^') {
        bail!("filter values cannot contain '^'");
    }
    Ok(value)
}

fn list_value(value: &str) -> anyhow::Result<&str> {
    let value = query_value(value)?;
    if value.is_empty() || value.contains(',') {
        bail!("invalid filter value {value:?}");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(value: &str) -> Selection {
        Selection {
            value: value.to_owned(),
            label: value.to_uppercase(),
        }
    }

    #[test]
    fn default_query_matches_the_cli_list_order() {
        assert_eq!(ListQuery::default().encode().unwrap(), "ORDERBYDESCnumber");
        assert_eq!(
            ListQuery::active().encode().unwrap(),
            "active=true^ORDERBYDESCnumber"
        );
    }

    #[test]
    fn outage_active_query_includes_open_ended_and_future_records() {
        assert_eq!(
            ListQuery::active().encode_for(TicketKind::Outage).unwrap(),
            "end>=javascript:gs.nowDateTime()^ORendISEMPTY^ORDERBYDESCnumber"
        );
        assert_eq!(
            ListQuery::default().encode_for(TicketKind::Outage).unwrap(),
            "ORDERBYDESCnumber"
        );
        let query = ListQuery {
            attention: Some(Attention::New),
            ..ListQuery::default()
        };
        assert!(query.encode_for(TicketKind::Outage).is_err());
    }

    #[test]
    fn encodes_text_multi_search_and_sort() {
        let mut query = ListQuery::active();
        query.set_filter(
            Column::ShortDescription,
            Filter::Text(TextFilter {
                operator: TextOperator::Contains,
                value: " vpn ".into(),
            }),
        );
        query.set_filter(
            Column::Number,
            Filter::Text(TextFilter {
                operator: TextOperator::StartsWith,
                value: "INC04".into(),
            }),
        );
        query.set_filter(
            Column::State,
            Filter::Multi(MultiFilter {
                values: vec![selection("1"), selection("2")],
                include_empty: false,
            }),
        );
        query.set_filter(
            Column::AssignedTo,
            Filter::Multi(MultiFilter {
                values: vec![selection("abc123")],
                include_empty: true,
            }),
        );
        query.set_filter(
            Column::AssignmentGroup,
            Filter::Multi(MultiFilter {
                values: Vec::new(),
                include_empty: true,
            }),
        );
        query.search = Some("printer".into());
        query.sort = Sort {
            column: Column::Priority,
            descending: false,
        };

        assert_eq!(
            query.encode().unwrap(),
            "active=true^numberSTARTSWITHINC04^short_descriptionLIKEvpn^stateIN1,2\
             ^assignment_groupISEMPTY^assigned_toINabc123^ORassigned_toISEMPTY\
             ^123TEXTQUERY321=printer^ORDERBYpriority"
        );
    }

    #[test]
    fn empty_filters_are_dropped() {
        let mut query = ListQuery::default();
        query.set_filter(
            Column::Number,
            Filter::Text(TextFilter {
                operator: TextOperator::Equals,
                value: "INC1".into(),
            }),
        );
        query.set_filter(Column::Number, Filter::Text(TextFilter::default()));
        query.set_filter(Column::State, Filter::Multi(MultiFilter::default()));
        query.search = Some("  ".into());

        assert!(query.filters.is_empty());
        assert_eq!(query.encode().unwrap(), "ORDERBYDESCnumber");
    }

    #[test]
    fn rejects_values_that_would_inject_query_terms() {
        for filter in [
            Filter::Text(TextFilter {
                operator: TextOperator::Contains,
                value: "a^ORactive=false".into(),
            }),
            Filter::Text(TextFilter {
                operator: TextOperator::Equals,
                value: "a\nb".into(),
            }),
            Filter::Multi(MultiFilter {
                values: vec![selection("1,2")],
                include_empty: false,
            }),
        ] {
            let mut query = ListQuery::default();
            query.set_filter(Column::Number, filter);
            assert!(query.encode().is_err());
        }
        let query = ListQuery {
            search: Some("x^y".into()),
            ..ListQuery::default()
        };
        assert!(query.encode().is_err());
    }

    #[test]
    fn encodes_conditions_as_or_groups_combined_with_and() {
        let query = ListQuery {
            conditions: vec![
                Condition {
                    any_of: vec![
                        Atom::new("assigned_to.name", Operator::Like, vec!["ada".into()]),
                        Atom::new("assigned_to", Operator::IsEmpty, Vec::new()),
                    ],
                },
                Condition {
                    any_of: vec![Atom::new(
                        "priority",
                        Operator::NotIn,
                        vec!["4".into(), "5".into()],
                    )],
                },
            ],
            ..ListQuery::active()
        };
        assert_eq!(
            query.encode().unwrap(),
            "active=true^assigned_to.nameLIKEada^ORassigned_toISEMPTY\
             ^priorityNOT IN4,5^ORDERBYDESCnumber"
        );
    }

    #[test]
    fn rejects_invalid_conditions() {
        for atom in [
            Atom::new("state", Operator::In, Vec::new()),
            Atom::new("state", Operator::In, vec!["1,2".into()]),
            Atom::new("number", Operator::Like, vec!["a^ORb".into()]),
            Atom::new("number", Operator::Like, vec![" ".into()]),
            Atom::new("number", Operator::IsEmpty, vec!["x".into()]),
        ] {
            let query = ListQuery {
                conditions: vec![Condition { any_of: vec![atom] }],
                ..ListQuery::default()
            };
            assert!(query.encode().is_err());
        }
    }

    #[test]
    fn describes_filters() {
        let text = Filter::Text(TextFilter {
            operator: TextOperator::StartsWith,
            value: "INC".into(),
        });
        let multi = Filter::Multi(MultiFilter {
            values: vec![selection("a")],
            include_empty: true,
        });
        assert_eq!(text.describe("(empty)"), "starts with \"INC\"");
        assert_eq!(multi.describe("(empty)"), "A, (empty)");
    }
}
