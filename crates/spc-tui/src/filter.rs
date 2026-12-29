//! Filter dialog: the active toggle, a text filter per free-text column, and a
//! multiselect per choice column. Changes only reach the list on apply.

use crossterm::event::{KeyCode, KeyEvent};

use super::picker::{Item, Picker, PickerOutcome, TextInput};
use spc_core::attention::Attention;
use spc_core::query::{
    Column, Filter, FilterKind, ListQuery, MultiFilter, Selection, TextFilter, TextOperator,
};
use spc_core::ticket::TicketKind;

/// Picker value standing for "field is empty"; never sent to ServiceNow.
pub const EMPTY_VALUE: &str = "\u{1}empty";
pub const EMPTY_LABEL: &str = "(empty)";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Row {
    Active,
    TicketType,
    Attention,
    Column(Column),
    Apply,
}

/// What the dialog asks the app to do after a key press.
#[derive(Debug, Eq, PartialEq)]
pub enum FilterOutcome {
    None,
    /// Open the multiselect for this column (the app loads its options).
    OpenMulti(Column),
    /// The multiselect's search text changed.
    MultiQueryChanged(Column),
    Apply(ListQuery),
    Cancel,
}

pub struct FilterDialog {
    query: ListQuery,
    mixed: bool,
    kind: Option<TicketKind>,
    generic: bool,
    pub cursor: usize,
    /// Inline editor for the text filter under the cursor.
    pub editing: Option<TextInput>,
    /// Open multiselect and the column it edits.
    pub multi: Option<(Column, Picker)>,
}

impl FilterDialog {
    pub fn new(query: &ListQuery, mixed: bool) -> Self {
        Self::for_kind(query, mixed, None)
    }

    pub fn for_kind(query: &ListQuery, mixed: bool, kind: Option<TicketKind>) -> Self {
        Self {
            query: query.clone(),
            mixed,
            kind,
            generic: false,
            cursor: 0,
            editing: None,
            multi: None,
        }
    }

    pub fn for_generic(query: &ListQuery) -> Self {
        let mut dialog = Self::for_kind(query, false, None);
        dialog.generic = true;
        dialog
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Active];
        if self.mixed {
            rows.push(Row::TicketType);
        }
        if self.kind != Some(TicketKind::Outage) && !self.generic {
            rows.push(Row::Attention);
        }
        let columns = if self.kind == Some(TicketKind::Outage) {
            vec![Column::Number, Column::ShortDescription]
        } else {
            Column::filterable().collect()
        };
        rows.extend(columns.into_iter().map(Row::Column));
        rows.push(Row::Apply);
        rows
    }

    pub fn active_only(&self) -> bool {
        self.query.active_only
    }

    pub fn ticket_type(&self) -> Option<TicketKind> {
        self.query.ticket_type
    }

    pub fn attention(&self) -> Option<Attention> {
        self.query.attention
    }

    pub fn state_enabled(&self) -> bool {
        self.kind != Some(TicketKind::Outage) && (!self.mixed || self.query.ticket_type.is_some())
    }

    pub fn filter(&self, column: Column) -> Option<&Filter> {
        self.query.filters.get(&column)
    }

    /// Operator shown for a text row, even before a value is entered.
    pub fn operator(&self, column: Column) -> TextOperator {
        self.text_filter(column).operator
    }

    /// The multiselect's current choices as picker items, "(empty)" included.
    pub fn selected_items(&self, column: Column) -> Vec<Item> {
        let Some(Filter::Multi(filter)) = self.filter(column) else {
            return Vec::new();
        };
        let mut items: Vec<Item> = filter
            .values
            .iter()
            .map(|selection| Item::new(&selection.value, &selection.label))
            .collect();
        if filter.include_empty {
            items.insert(0, Item::new(EMPTY_VALUE, EMPTY_LABEL));
        }
        items
    }

    fn current_row(&self) -> Row {
        self.rows()[self.cursor]
    }

    fn text_filter(&self, column: Column) -> TextFilter {
        match self.filter(column) {
            Some(Filter::Text(filter)) => filter.clone(),
            _ => TextFilter::default(),
        }
    }

    pub fn handle(&mut self, key: KeyEvent) -> FilterOutcome {
        if let Some((column, picker)) = &mut self.multi {
            let column = *column;
            return match picker.handle(key) {
                PickerOutcome::Accept(_) => {
                    let (_, picker) = self.multi.take().expect("multiselect is open");
                    self.set_multi(column, picker.into_selected());
                    FilterOutcome::None
                }
                PickerOutcome::Cancel => {
                    self.multi = None;
                    FilterOutcome::None
                }
                PickerOutcome::QueryChanged => FilterOutcome::MultiQueryChanged(column),
                PickerOutcome::None => FilterOutcome::None,
            };
        }
        let row = self.current_row();
        if let Some(input) = &mut self.editing {
            let Row::Column(column) = row else {
                self.editing = None;
                return FilterOutcome::None;
            };
            match key.code {
                KeyCode::Enter => {
                    let value = input.text.trim().to_owned();
                    let mut filter = self.text_filter(column);
                    filter.value = value;
                    self.editing = None;
                    self.query.set_filter(column, Filter::Text(filter));
                }
                KeyCode::Esc => self.editing = None,
                _ => {
                    input.handle(key);
                }
            }
            return FilterOutcome::None;
        }

        let rows = self.rows();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => FilterOutcome::Cancel,
            KeyCode::Char('a') => FilterOutcome::Apply(self.query.clone()),
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                FilterOutcome::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(rows.len() - 1);
                FilterOutcome::None
            }
            KeyCode::Backspace | KeyCode::Delete => {
                match self.current_row() {
                    Row::Column(column) => {
                        self.query.filters.remove(&column);
                    }
                    Row::Active => self.query.active_only = false,
                    Row::TicketType => {
                        self.query.ticket_type = None;
                        self.query.filters.remove(&Column::State);
                    }
                    Row::Attention => self.query.attention = None,
                    Row::Apply => {}
                }
                FilterOutcome::None
            }
            KeyCode::Tab => {
                if let Row::Column(column) = self.current_row()
                    && column.filter_kind() == Some(FilterKind::Text)
                {
                    let mut filter = self.text_filter(column);
                    filter.operator = filter.operator.next();
                    // Keep the operator choice even while the value is still empty.
                    self.query.filters.insert(column, Filter::Text(filter));
                }
                FilterOutcome::None
            }
            KeyCode::Char(' ') | KeyCode::Enter => match self.current_row() {
                Row::Active => {
                    self.query.active_only = !self.query.active_only;
                    FilterOutcome::None
                }
                Row::TicketType => {
                    self.query.ticket_type = match self.query.ticket_type {
                        None => Some(TicketKind::Incident),
                        Some(TicketKind::Incident) => Some(TicketKind::UniBeCase),
                        Some(TicketKind::UniBeCase) => Some(TicketKind::IncidentTask),
                        Some(TicketKind::IncidentTask) => Some(TicketKind::Change),
                        Some(TicketKind::Change) => Some(TicketKind::ChangeTask),
                        Some(TicketKind::ChangeTask) => Some(TicketKind::Problem),
                        Some(TicketKind::Problem) => None,
                        Some(TicketKind::Outage) => None,
                    };
                    self.query.filters.remove(&Column::State);
                    FilterOutcome::None
                }
                Row::Attention => {
                    self.query.attention = match self.query.attention {
                        None => Some(Attention::Reply),
                        Some(Attention::Reply) => Some(Attention::ResolvedReply),
                        Some(Attention::ResolvedReply) => Some(Attention::New),
                        Some(_) => None,
                    };
                    FilterOutcome::None
                }
                Row::Apply => FilterOutcome::Apply(self.query.clone()),
                Row::Column(column) if column == Column::State && !self.state_enabled() => {
                    FilterOutcome::None
                }
                Row::Column(column) => match column.filter_kind() {
                    Some(FilterKind::Text) => {
                        self.editing = Some(TextInput::new(&self.text_filter(column).value));
                        FilterOutcome::None
                    }
                    Some(FilterKind::Multi) => FilterOutcome::OpenMulti(column),
                    None => FilterOutcome::None,
                },
            },
            _ => FilterOutcome::None,
        }
    }

    /// The query to apply; text filters without a value are dropped.
    pub fn query(&self) -> ListQuery {
        let mut query = self.query.clone();
        query.filters.retain(|_, filter| !filter_is_empty(filter));
        query
    }

    fn set_multi(&mut self, column: Column, selected: Vec<Item>) {
        let include_empty = selected.iter().any(|item| item.value == EMPTY_VALUE);
        let values = selected
            .into_iter()
            .filter(|item| item.value != EMPTY_VALUE)
            .map(|item| Selection {
                value: item.value,
                label: item.label,
            })
            .collect();
        self.query.set_filter(
            column,
            Filter::Multi(MultiFilter {
                values,
                include_empty,
            }),
        );
    }
}

fn filter_is_empty(filter: &Filter) -> bool {
    match filter {
        Filter::Text(filter) => filter.value.trim().is_empty(),
        Filter::Multi(filter) => filter.is_empty(),
    }
}

/// One-line summary of a query for the list title.
pub fn summary(query: &ListQuery) -> String {
    let mut parts = Vec::new();
    if let Some(kind) = query.ticket_type {
        parts.push(format!("type: {}", kind.plural()));
    }
    if query.active_only {
        parts.push("active".to_owned());
    }
    if let Some(attention) = query.attention {
        parts.push(format!("attention: {}", attention.keyword()));
    }
    for (column, filter) in &query.filters {
        if filter_is_empty(filter) {
            continue;
        }
        parts.push(format!(
            "{}: {}",
            column.label(),
            filter.describe(EMPTY_LABEL)
        ));
    }
    if let Some(search) = &query.search {
        parts.push(format!("search \"{search}\""));
    }
    if parts.is_empty() {
        "all".to_owned()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn row_index(row: Row) -> usize {
        FilterDialog::new(&ListQuery::default(), false)
            .rows()
            .iter()
            .position(|r| *r == row)
            .unwrap()
    }

    #[test]
    fn edits_text_filter_with_operator_and_applies() {
        let mut dialog = FilterDialog::new(&ListQuery::active(), false);
        dialog.cursor = row_index(Row::Column(Column::ShortDescription));
        dialog.handle(key(KeyCode::Tab));
        assert_eq!(
            dialog.operator(Column::ShortDescription),
            TextOperator::StartsWith
        );
        dialog.handle(key(KeyCode::Enter));
        for c in "vpn".chars() {
            dialog.handle(key(KeyCode::Char(c)));
        }
        dialog.handle(key(KeyCode::Enter));
        assert!(dialog.editing.is_none());

        dialog.cursor = row_index(Row::Active);
        dialog.handle(key(KeyCode::Char(' ')));
        let FilterOutcome::Apply(query) = dialog.handle(key(KeyCode::Char('a'))) else {
            panic!("expected apply");
        };
        assert!(!query.active_only);
        assert_eq!(
            dialog.query().encode().unwrap(),
            "short_descriptionSTARTSWITHvpn^ORDERBYDESCnumber"
        );
    }

    #[test]
    fn attention_cycles_through_server_side_values() {
        let mut dialog = FilterDialog::new(&ListQuery::active(), false);
        dialog.cursor = row_index(Row::Attention);
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.attention(), Some(Attention::Reply));
        assert!(
            dialog
                .query()
                .encode()
                .unwrap()
                .starts_with("active=true^u_customer_reply_pending=true^stateNOT IN6,20^")
        );
        assert_eq!(summary(&dialog.query()), "active · attention: reply");
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.attention(), Some(Attention::ResolvedReply));
        assert_eq!(
            summary(&dialog.query()),
            "active · attention: resolved-reply"
        );
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(
            dialog.query().encode().unwrap(),
            "active=true^stateIN1,-5,101^ORDERBYDESCnumber"
        );
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.attention(), None);
    }

    #[test]
    fn outage_filter_omits_state_and_attention() {
        let dialog = FilterDialog::for_kind(&ListQuery::active(), false, Some(TicketKind::Outage));

        assert_eq!(
            dialog.rows(),
            [
                Row::Active,
                Row::Column(Column::Number),
                Row::Column(Column::ShortDescription),
                Row::Apply,
            ]
        );
        assert!(!dialog.state_enabled());
    }

    #[test]
    fn operator_without_value_is_not_applied() {
        let mut dialog = FilterDialog::new(&ListQuery::default(), false);
        dialog.cursor = row_index(Row::Column(Column::Number));
        dialog.handle(key(KeyCode::Tab));
        assert!(dialog.query().filters.is_empty());
    }

    #[test]
    fn multiselect_maps_empty_item_and_clears_with_backspace() {
        let mut dialog = FilterDialog::new(&ListQuery::default(), false);
        dialog.cursor = row_index(Row::Column(Column::State));
        assert_eq!(
            dialog.handle(key(KeyCode::Enter)),
            FilterOutcome::OpenMulti(Column::State)
        );
        let items = vec![Item::new(EMPTY_VALUE, EMPTY_LABEL), Item::new("1", "New")];
        dialog.multi = Some((Column::State, Picker::multi("State", items, Vec::new())));
        dialog.handle(key(KeyCode::Char(' ')));
        dialog.handle(key(KeyCode::Down));
        dialog.handle(key(KeyCode::Char(' ')));
        dialog.handle(key(KeyCode::Enter));
        assert!(dialog.multi.is_none());
        assert_eq!(
            dialog.query().encode().unwrap(),
            "stateIN1^ORstateISEMPTY^ORDERBYDESCnumber"
        );
        assert_eq!(dialog.selected_items(Column::State).len(), 2);
        assert_eq!(summary(&dialog.query()), "State: New, (empty)");

        dialog.handle(key(KeyCode::Backspace));
        assert!(dialog.query().filters.is_empty());
        assert_eq!(dialog.handle(key(KeyCode::Esc)), FilterOutcome::Cancel);
    }

    #[test]
    fn mixed_type_filter_disables_state_for_all_and_clears_it_on_switch() {
        let mut dialog = FilterDialog::new(&ListQuery::default(), true);
        assert!(dialog.rows().contains(&Row::TicketType));
        dialog.cursor = dialog
            .rows()
            .iter()
            .position(|row| *row == Row::Column(Column::State))
            .unwrap();
        assert_eq!(dialog.handle(key(KeyCode::Enter)), FilterOutcome::None);
        dialog.cursor = dialog
            .rows()
            .iter()
            .position(|row| *row == Row::TicketType)
            .unwrap();
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::Incident));
        assert!(dialog.state_enabled());
        dialog.query.set_filter(
            Column::State,
            Filter::Multi(MultiFilter {
                values: vec![Selection {
                    value: "1".into(),
                    label: "New".into(),
                }],
                include_empty: false,
            }),
        );
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::UniBeCase));
        assert!(!dialog.query().filters.contains_key(&Column::State));
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::IncidentTask));
        assert!(dialog.state_enabled());
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::Change));
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::ChangeTask));
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), Some(TicketKind::Problem));
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.ticket_type(), None);
        assert!(!dialog.state_enabled());
    }
}
