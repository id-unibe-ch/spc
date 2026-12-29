//! The `--columns` option and the text helpers of the compact `status` and `queue` rows.

use clap::Args;
use ratatui::text::Line;

use spc_core::columns::{ColumnSet, Columns, ListColumn};
use spc_core::ticket::{TicketKind, TicketSummary};

#[derive(Debug, Default, Args)]
pub struct ColumnArgs {
    /// Columns to show, in order, replacing the `[columns]` setting of config.toml: number,
    /// type, attention, priority, state, requester, caller, opened-by, created-by,
    /// assignment-group, assigned-to, short-description (outages: number, attention, type,
    /// begin, end, configuration-item, short-description)
    #[arg(long, global = true, value_name = "LIST", value_delimiter = ',')]
    pub columns: Vec<String>,
}

impl ColumnArgs {
    pub fn resolve(&self, set: ColumnSet) -> anyhow::Result<Vec<ListColumn>> {
        if self.columns.is_empty() {
            Ok(Columns::load()?.get(set).to_vec())
        } else {
            set.parse(&self.columns)
        }
    }
}

pub fn clean(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub fn width(value: &str) -> usize {
    Line::from(value).width()
}

pub fn shorten(value: &str, max_width: usize) -> String {
    let value = clean(value);
    if width(&value) <= max_width {
        return value;
    }
    if max_width == 0 {
        return String::new();
    }
    let mut result = String::new();
    for character in value.chars() {
        result.push(character);
        if width(&result) >= max_width {
            result.pop();
            break;
        }
    }
    result.push('…');
    result
}

/// The value of a column in a compact row; priorities are abbreviated (`3 - Moderate` → `P3`).
pub fn compact(column: ListColumn, kind: TicketKind, ticket: &TicketSummary) -> String {
    let value = clean(&column.text(kind, ticket));
    let value = value.trim();
    if column == ListColumn::Priority
        && let Some(level) = value
            .split_whitespace()
            .next()
            .filter(|level| level.parse::<u8>().is_ok())
    {
        return format!("P{level}");
    }
    value.to_owned()
}
