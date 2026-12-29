//! The dialog that shows, hides, and reorders list columns.

use crossterm::event::{KeyCode, KeyEvent};
use spc_core::columns::{ColumnSet, ListColumn};

pub enum ColumnOutcome {
    None,
    Apply(Vec<ListColumn>),
    Cancel,
}

pub struct ColumnDialog {
    pub set: ColumnSet,
    /// Every column of the set in display order, with whether it is shown.
    pub rows: Vec<(ListColumn, bool)>,
    pub cursor: usize,
}

impl ColumnDialog {
    pub fn new(set: ColumnSet, shown: &[ListColumn]) -> Self {
        let mut dialog = Self {
            set,
            rows: Vec::new(),
            cursor: 0,
        };
        dialog.select(shown);
        dialog
    }

    /// Lists the shown columns first, then the hidden ones.
    fn select(&mut self, shown: &[ListColumn]) {
        let hidden = self
            .set
            .available()
            .iter()
            .filter(|column| !shown.contains(column));
        self.rows = shown
            .iter()
            .map(|column| (*column, true))
            .chain(hidden.map(|column| (*column, false)))
            .collect();
    }

    pub fn handle(&mut self, key: KeyEvent) -> ColumnOutcome {
        let last = self.rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return ColumnOutcome::Cancel,
            KeyCode::Enter => {
                return ColumnOutcome::Apply(
                    self.rows
                        .iter()
                        .filter(|(_, shown)| *shown)
                        .map(|(column, _)| *column)
                        .collect(),
                );
            }
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Char('K') if self.cursor > 0 => {
                self.rows.swap(self.cursor, self.cursor - 1);
                self.cursor -= 1;
            }
            KeyCode::Char('J') if self.cursor < last => {
                self.rows.swap(self.cursor, self.cursor + 1);
                self.cursor += 1;
            }
            KeyCode::Char(' ') => {
                if let Some((column, shown)) = self.rows.get_mut(self.cursor)
                    && *column != ListColumn::Number
                {
                    *shown = !*shown;
                }
            }
            KeyCode::Char('r') => self.select(&self.set.default_columns()),
            _ => {}
        }
        ColumnOutcome::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn toggles_and_moves_columns_but_keeps_number() {
        let mut dialog =
            ColumnDialog::new(ColumnSet::Tickets, &[ListColumn::Number, ListColumn::State]);
        let mut press = |code| dialog.handle(KeyEvent::new(code, KeyModifiers::NONE));
        press(KeyCode::Char(' '));
        press(KeyCode::Down);
        press(KeyCode::Char('K'));
        press(KeyCode::Down);
        press(KeyCode::Down);
        press(KeyCode::Char(' '));
        let ColumnOutcome::Apply(columns) = press(KeyCode::Enter) else {
            panic!("not applied");
        };
        assert_eq!(
            columns,
            [ListColumn::State, ListColumn::Number, ListColumn::Type]
        );
        dialog.handle(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        let ColumnOutcome::Apply(columns) =
            dialog.handle(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("not applied");
        };
        assert_eq!(columns, ColumnSet::Tickets.default_columns());
    }
}
