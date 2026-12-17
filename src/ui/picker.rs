//! Fuzzy single/multi-select list used for action prompts, filters, and sorting.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;

/// A single-line text field; the cursor always sits at the end.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextInput {
    pub text: String,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
        }
    }

    /// Applies an editing key; returns whether the text changed.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let changed = !self.text.is_empty();
                self.text.clear();
                changed
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let trimmed = self.text.trim_end();
                let cut = trimmed
                    .rfind(char::is_whitespace)
                    .map_or(0, |index| index + 1);
                let changed = cut != self.text.len();
                self.text.truncate(cut);
                changed
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !c.is_control() =>
            {
                self.text.push(c);
                true
            }
            KeyCode::Backspace => self.text.pop().is_some(),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub value: String,
    pub label: String,
}

impl Item {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// What a key press did to the picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PickerOutcome {
    None,
    /// The search text changed (remote pickers reload their items).
    QueryChanged,
    /// Single mode: index into the original items. Multi mode: see [`Picker::selected`].
    Accept(Option<usize>),
    Cancel,
}

pub struct Picker {
    pub title: String,
    items: Vec<Item>,
    pub query: TextInput,
    /// Indexes into `items` that match the query, best first.
    filtered: Vec<usize>,
    pub cursor: usize,
    multi: bool,
    selected: Vec<Item>,
    /// Shown instead of the list while items are being loaded.
    pub loading: bool,
    pub hint: Option<String>,
    matcher: SkimMatcherV2,
}

impl Picker {
    pub fn single(title: impl Into<String>, labels: Vec<String>, default: usize) -> Self {
        let items = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| Item::new(index.to_string(), label))
            .collect();
        let mut picker = Self::new(title.into(), items, false, Vec::new());
        picker.cursor = default.min(picker.filtered.len().saturating_sub(1));
        picker
    }

    pub fn multi(title: impl Into<String>, items: Vec<Item>, selected: Vec<Item>) -> Self {
        Self::new(title.into(), items, true, selected)
    }

    fn new(title: String, items: Vec<Item>, multi: bool, selected: Vec<Item>) -> Self {
        let mut picker = Self {
            title,
            items,
            query: TextInput::default(),
            filtered: Vec::new(),
            cursor: 0,
            multi,
            selected,
            loading: false,
            hint: None,
            matcher: SkimMatcherV2::default(),
        };
        picker.refilter();
        picker
    }

    pub fn is_multi(&self) -> bool {
        self.multi
    }

    #[cfg(test)]
    pub fn selected(&self) -> &[Item] {
        &self.selected
    }

    pub fn into_selected(self) -> Vec<Item> {
        self.selected
    }

    /// Replaces the items; selected items stay listed even if no longer present.
    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.loading = false;
        self.hint = None;
        self.refilter();
    }

    fn refilter(&mut self) {
        let query = self.query.text.trim();
        if query.is_empty() {
            self.filtered = (0..self.items.len()).collect();
        } else {
            let mut scored: Vec<(i64, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    self.matcher
                        .fuzzy_match(&item.label, query)
                        .map(|score| (score, index))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            self.filtered = scored.into_iter().map(|(_, index)| index).collect();
        }
        self.cursor = self.cursor.min(self.row_count().saturating_sub(1));
    }

    /// Selected items missing from the current items; listed first so they can be unselected.
    fn orphans(&self) -> impl Iterator<Item = &Item> {
        self.selected.iter().filter(|selected| {
            self.multi && !self.items.iter().any(|item| item.value == selected.value)
        })
    }

    fn row_count(&self) -> usize {
        self.orphans().count() + self.filtered.len()
    }

    /// Visible rows as `(item, checked)`.
    pub fn rows(&self) -> Vec<(&Item, bool)> {
        let mut rows: Vec<(&Item, bool)> = self.orphans().map(|item| (item, true)).collect();
        rows.extend(
            self.filtered
                .iter()
                .map(|&index| &self.items[index])
                .map(|item| (item, self.is_selected(item))),
        );
        rows
    }

    fn is_selected(&self, item: &Item) -> bool {
        self.selected
            .iter()
            .any(|selected| selected.value == item.value)
    }

    fn toggle(&mut self) {
        let Some(item) = self
            .rows()
            .get(self.cursor)
            .map(|(item, _)| (*item).clone())
        else {
            return;
        };
        if let Some(position) = self
            .selected
            .iter()
            .position(|selected| selected.value == item.value)
        {
            self.selected.remove(position);
        } else {
            self.selected.push(item);
        }
        self.cursor = self.cursor.min(self.row_count().saturating_sub(1));
    }

    pub fn handle(&mut self, key: KeyEvent) -> PickerOutcome {
        let rows = self.row_count();
        match key.code {
            KeyCode::Esc => PickerOutcome::Cancel,
            KeyCode::Enter if self.multi => PickerOutcome::Accept(None),
            KeyCode::Enter => PickerOutcome::Accept(self.filtered.get(self.cursor).copied()),
            KeyCode::Tab if self.multi => {
                self.toggle();
                PickerOutcome::None
            }
            KeyCode::Char(' ') if self.multi && self.query.text.is_empty() => {
                self.toggle();
                PickerOutcome::None
            }
            KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                PickerOutcome::None
            }
            KeyCode::Down => {
                self.cursor = (self.cursor + 1).min(rows.saturating_sub(1));
                PickerOutcome::None
            }
            KeyCode::PageUp => {
                self.cursor = self.cursor.saturating_sub(10);
                PickerOutcome::None
            }
            KeyCode::PageDown => {
                self.cursor = (self.cursor + 10).min(rows.saturating_sub(1));
                PickerOutcome::None
            }
            _ if self.query.handle(key) => {
                self.cursor = 0;
                self.refilter();
                PickerOutcome::QueryChanged
            }
            _ => PickerOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(picker: &mut Picker, text: &str) {
        for c in text.chars() {
            picker.handle(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn single_picker_starts_at_default_and_returns_original_index() {
        let labels = vec!["Unassigned".into(), "Service Desk".into(), "Network".into()];
        let mut picker = Picker::single("Group", labels, 2);
        assert_eq!(picker.cursor, 2);

        type_text(&mut picker, "desk");
        assert_eq!(picker.rows().len(), 1);
        assert_eq!(
            picker.handle(key(KeyCode::Enter)),
            PickerOutcome::Accept(Some(1))
        );
        assert_eq!(picker.handle(key(KeyCode::Esc)), PickerOutcome::Cancel);
    }

    #[test]
    fn empty_match_accepts_nothing() {
        let mut picker = Picker::single("Group", vec!["Desk".into()], 0);
        type_text(&mut picker, "zzz");
        assert_eq!(
            picker.handle(key(KeyCode::Enter)),
            PickerOutcome::Accept(None)
        );
    }

    #[test]
    fn multi_picker_toggles_and_keeps_selection_across_item_changes() {
        let mut picker = Picker::multi(
            "Assigned to",
            vec![Item::new("", "(empty)"), Item::new("u1", "Ada")],
            Vec::new(),
        );
        picker.handle(key(KeyCode::Down));
        picker.handle(key(KeyCode::Char(' ')));
        assert_eq!(picker.selected(), [Item::new("u1", "Ada")]);

        picker.set_items(vec![Item::new("u2", "Grace")]);
        let rows = picker.rows();
        assert_eq!(rows[0], (&Item::new("u1", "Ada"), true));
        assert_eq!(rows[1], (&Item::new("u2", "Grace"), false));

        picker.handle(key(KeyCode::Up));
        picker.handle(key(KeyCode::Tab));
        assert!(picker.selected().is_empty());
        assert_eq!(
            picker.handle(key(KeyCode::Enter)),
            PickerOutcome::Accept(None)
        );
    }

    #[test]
    fn query_changes_are_reported() {
        let mut picker = Picker::multi("Users", Vec::new(), Vec::new());
        assert_eq!(
            picker.handle(key(KeyCode::Char('a'))),
            PickerOutcome::QueryChanged
        );
        assert_eq!(
            picker.handle(key(KeyCode::Backspace)),
            PickerOutcome::QueryChanged
        );
        assert_eq!(picker.handle(key(KeyCode::Backspace)), PickerOutcome::None);
    }

    #[test]
    fn text_input_edits_at_the_end() {
        let mut input = TextInput::new("hello world");
        input.handle(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(input.text, "hello ");
        input.handle(key(KeyCode::Char('x')));
        input.handle(key(KeyCode::Backspace));
        input.handle(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(input.text, "");
    }
}
