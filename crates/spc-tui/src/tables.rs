//! Text tables shared by the CLI and the TUI.

use comfy_table::{Attribute, Cell, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use spc_core::attention::Attention;
use spc_core::presentation::{metadata_rows, reference, text_or};
use spc_core::ticket::{Related, Ticket, TicketKind};

pub fn new_table() -> Table {
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic);
    table
}

pub fn header(label: &str) -> Cell {
    Cell::new(label).add_attribute(Attribute::Bold)
}

/// Linked records (incident, case, tasks), wrapped to `width` columns when given.
pub fn related_table(related: &Related, width: Option<u16>) -> String {
    let mut table = new_table();
    if let Some(width) = width {
        table.set_width(width);
    }
    table.set_header(
        [
            "Type",
            "Number",
            "State",
            "Assignment group",
            "Assigned to",
            "Short description",
        ]
        .map(header),
    );
    for (kind, row) in related.rows() {
        let mut noun = kind.noun().chars();
        let noun: String = noun
            .next()
            .map(|first| first.to_uppercase().chain(noun).collect())
            .unwrap_or_default();
        table.add_row([
            noun,
            row.number.clone(),
            text_or(&row.state, "-"),
            reference(&row.assignment_group, "-"),
            reference(&row.assigned_to, "-"),
            row.short_description.clone(),
        ]);
    }
    table.to_string()
}

/// The metadata table, wrapped to `width` columns when given.
pub fn metadata_table(
    kind: TicketKind,
    ticket: &Ticket,
    attention: Option<Attention>,
    width: Option<u16>,
) -> String {
    let mut table = new_table();
    if let Some(width) = width {
        table.set_width(width);
    }
    for (label, value) in metadata_rows(kind, ticket, attention) {
        table.add_row([header(label), Cell::new(value)]);
    }
    table.to_string()
}
