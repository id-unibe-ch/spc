//! The "new ticket" form: one row per field of the new-record form, edited inline
//! (short description, planned times), in `$EDITOR` (description), or through a picker.

use crossterm::event::{KeyCode, KeyEvent};

use super::picker::{Item, Picker, PickerOutcome, TextInput};
use spc_core::actions::{
    SERVICE_OFFERING_PROMPT, choice_labels, chosen, field_choice, searched_noun,
    service_offering_choices, time_choice,
};
use spc_core::categorization::ServiceOffering;
use spc_core::change::TIME_INPUT_HINT;
use spc_core::creation::{CreateDraft, CreateField, CreateForm, automatic_group_choice};
use spc_core::resolution::FieldChoice;
use spc_core::ticket::TicketKind;

pub const SEARCH_HINT: &str = "type at least 2 characters of a name";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Row {
    TicketType,
    Field(CreateField),
    Submit,
}

pub struct FieldPicker {
    pub field: CreateField,
    pub picker: Picker,
    options: Vec<FieldChoice>,
    required: bool,
    /// Set for the combined service and offering picker; `options` holds their entries.
    pairs: Option<Vec<ServiceOffering>>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum CreateOutcome {
    None,
    Cancel,
    /// The ticket type changed: load its new-record form.
    LoadForm,
    /// A picker was opened: load its options.
    LoadOptions(CreateField),
    /// The combined service and offering picker was opened: load the offerings.
    LoadServiceOfferings,
    /// The search text of a searched field (affected user, configuration item) changed.
    Search(CreateField, String),
    EditDescription,
    Submit,
}

pub struct CreateDialog {
    pub kind: TicketKind,
    pub form: Option<CreateForm>,
    pub draft: CreateDraft,
    pub cursor: usize,
    pub editing: Option<TextInput>,
    pub picker: Option<FieldPicker>,
    pub error: Option<String>,
    /// Identifies the latest form, options, or search request.
    pub generation: u64,
}

impl CreateDialog {
    pub fn new(kind: TicketKind) -> Self {
        Self {
            kind,
            form: None,
            draft: CreateDraft::default(),
            cursor: 1,
            editing: None,
            picker: None,
            error: None,
            generation: 0,
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::TicketType];
        if let Some(form) = &self.form {
            rows.extend(form.offered().into_iter().map(Row::Field));
            rows.push(Row::Submit);
        }
        rows
    }

    pub fn required(&self, field: CreateField) -> bool {
        self.form.as_ref().is_some_and(|form| form.required(field))
    }

    pub fn label(&self, field: CreateField) -> String {
        self.form
            .as_ref()
            .map(|form| form.label(field).to_owned())
            .unwrap_or_default()
    }

    /// Sets the loaded form and preselects its defaults (e.g. the channel of cases, the
    /// automatic assignment group of incidents and cases).
    pub fn form_loaded(&mut self, form: CreateForm) {
        for field in form.offered() {
            if self.draft.get(field).is_some() {
                continue;
            }
            let default =
                if field == CreateField::AssignmentGroup && form.kind.routes_group_by_service() {
                    Some(automatic_group_choice())
                } else {
                    form.default_choice(field)
                };
            if let Some(default) = default {
                self.draft.set(field, Some(default));
            }
        }
        self.form = Some(form);
        self.error = None;
        self.cursor = self.cursor.min(self.rows().len() - 1);
    }

    pub fn options_loaded(&mut self, field: CreateField, options: Vec<FieldChoice>) {
        let current = self.draft.get(field).map(|value| value.value.clone());
        let Some(open) = self.picker.as_mut().filter(|open| open.field == field) else {
            return;
        };
        let (labels, default) = choice_labels(&options, open.required, current.as_deref());
        open.picker.set_items(
            labels
                .into_iter()
                .enumerate()
                .map(|(index, label)| Item::new(index.to_string(), label))
                .collect(),
        );
        if field.is_searched() && options.is_empty() {
            open.picker.hint = Some(format!("no matching {}s", searched_noun(field)));
        }
        if open.picker.query.text.is_empty() {
            open.picker.cursor = default;
        }
        open.options = options;
    }

    /// Fills the combined service and offering picker; the current offering is preselected.
    pub fn service_offerings_loaded(&mut self, pairs: Vec<ServiceOffering>) {
        let current = self
            .draft
            .get(CreateField::Offering)
            .map(|value| value.value.clone());
        let Some(open) = self.picker.as_mut().filter(|open| open.pairs.is_some()) else {
            return;
        };
        let options = service_offering_choices(&pairs);
        let (labels, default) = choice_labels(&options, open.required, current.as_deref());
        open.picker.set_items(
            labels
                .into_iter()
                .enumerate()
                .map(|(index, label)| Item::new(index.to_string(), label))
                .collect(),
        );
        if pairs.is_empty() {
            open.picker.hint = Some("no operational service offerings".to_owned());
        }
        if open.picker.query.text.is_empty() {
            open.picker.cursor = default;
        }
        open.options = options;
        open.pairs = Some(pairs);
    }

    /// Whether `field` is chosen through the combined service and offering picker.
    fn combined(&self, field: CreateField) -> bool {
        matches!(field, CreateField::Service | CreateField::Offering)
            && self.form.as_ref().is_some_and(|form| {
                form.offers(CreateField::Service) && form.offers(CreateField::Offering)
            })
    }

    pub fn options_failed(&mut self, field: CreateField, error: String) {
        if let Some(open) = self.picker.as_mut().filter(|open| open.field == field) {
            open.picker.loading = false;
            open.picker.hint = Some(error);
        }
    }

    fn switch_kind(&mut self) -> CreateOutcome {
        self.kind = match self.kind {
            TicketKind::Incident => TicketKind::UniBeCase,
            TicketKind::UniBeCase => TicketKind::Change,
            TicketKind::Change
            | TicketKind::IncidentTask
            | TicketKind::ChangeTask
            | TicketKind::Problem
            | TicketKind::Outage => TicketKind::Incident,
        };
        self.form = None;
        self.error = None;
        let draft = std::mem::take(&mut self.draft);
        self.draft.short_description = draft.short_description;
        self.draft.description = draft.description;
        CreateOutcome::LoadForm
    }

    fn open_picker(&mut self, field: CreateField) -> CreateOutcome {
        if self.combined(field) {
            let mut picker = Picker::single(SERVICE_OFFERING_PROMPT, Vec::new(), 0);
            picker.loading = true;
            self.picker = Some(FieldPicker {
                field: CreateField::Service,
                picker,
                options: Vec::new(),
                required: self.required(CreateField::Service)
                    || self.required(CreateField::Offering),
                pairs: Some(Vec::new()),
            });
            return CreateOutcome::LoadServiceOfferings;
        }
        if field == CreateField::Offering && self.draft.get(CreateField::Service).is_none() {
            self.error = Some("choose a service first".to_owned());
            return CreateOutcome::None;
        }
        let mut picker = Picker::single(self.label(field), Vec::new(), 0);
        let outcome = if field.is_searched() {
            picker.hint = Some(SEARCH_HINT.to_owned());
            CreateOutcome::None
        } else {
            picker.loading = true;
            CreateOutcome::LoadOptions(field)
        };
        self.picker = Some(FieldPicker {
            field,
            picker,
            options: Vec::new(),
            required: self.required(field),
            pairs: None,
        });
        outcome
    }

    /// Sets service and offering of the chosen combined entry; "(none)" clears both.
    fn set_service_offering(&mut self, pairs: &[ServiceOffering], value: Option<FieldChoice>) {
        let pair = value.and_then(|value| {
            pairs
                .iter()
                .find(|pair| pair.offering.sys_id == value.value)
        });
        self.draft.set(
            CreateField::Service,
            pair.map(|pair| field_choice(&pair.service)),
        );
        self.draft.set(
            CreateField::Offering,
            pair.map(|pair| field_choice(&pair.offering)),
        );
    }

    /// The typed time of `field` (empty clears it); the planned end must follow the start.
    fn time_value(&self, field: CreateField, text: &str) -> anyhow::Result<Option<FieldChoice>> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let start = self.draft.get(CreateField::PlannedStart);
        let after = start
            .filter(|_| field == CreateField::PlannedEnd)
            .map(|start| start.value.as_str());
        time_choice(text, after).map(Some)
    }

    pub fn handle(&mut self, key: KeyEvent) -> CreateOutcome {
        if let Some(mut open) = self.picker.take() {
            match open.picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    if index < open.options.len() + usize::from(!open.required) {
                        let value = chosen(&open.options, open.required, index);
                        match &open.pairs {
                            Some(pairs) => self.set_service_offering(pairs, value),
                            None => self.draft.set(open.field, value),
                        }
                    }
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => {}
                PickerOutcome::QueryChanged if open.field.is_searched() => {
                    let text = open.picker.query.text.trim().to_owned();
                    let field = open.field;
                    self.picker = Some(open);
                    return CreateOutcome::Search(field, text);
                }
                PickerOutcome::QueryChanged | PickerOutcome::None => self.picker = Some(open),
            }
            return CreateOutcome::None;
        }
        let rows = self.rows();
        let row = rows[self.cursor.min(rows.len() - 1)];
        if let Some(mut input) = self.editing.take() {
            match (key.code, row) {
                (KeyCode::Enter, Row::Field(field)) if field.is_time() => {
                    match self.time_value(field, &input.text) {
                        Ok(value) => {
                            self.draft.set(field, value);
                            self.error = None;
                        }
                        Err(error) => {
                            self.error = Some(format!("{error:#}"));
                            self.editing = Some(input);
                        }
                    }
                }
                (KeyCode::Enter, _) => {
                    self.draft.short_description = input.text.trim().to_owned();
                }
                (KeyCode::Esc, _) => self.error = None,
                _ => {
                    input.handle(key);
                    self.editing = Some(input);
                }
            }
            return CreateOutcome::None;
        }
        self.error = None;
        match key.code {
            KeyCode::Esc => CreateOutcome::Cancel,
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                CreateOutcome::None
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.cursor = (self.cursor + 1).min(rows.len() - 1);
                CreateOutcome::None
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if row == Row::TicketType => {
                self.switch_kind()
            }
            KeyCode::Delete | KeyCode::Backspace => {
                match row {
                    Row::Field(CreateField::ShortDescription) => {
                        self.draft.short_description.clear();
                    }
                    Row::Field(CreateField::Description) => self.draft.description.clear(),
                    Row::Field(field) => self.draft.set(field, None),
                    Row::TicketType | Row::Submit => {}
                }
                CreateOutcome::None
            }
            KeyCode::Enter => match row {
                Row::TicketType => self.switch_kind(),
                Row::Field(CreateField::ShortDescription) => {
                    self.editing = Some(TextInput::new(&self.draft.short_description));
                    CreateOutcome::None
                }
                Row::Field(CreateField::Description) => CreateOutcome::EditDescription,
                Row::Field(field) if field.is_time() => {
                    let current = self.draft.display(field);
                    self.editing = Some(TextInput::new(&current));
                    self.error = Some(format!("{}: {TIME_INPUT_HINT}", self.label(field)));
                    CreateOutcome::None
                }
                Row::Field(field) => self.open_picker(field),
                Row::Submit => CreateOutcome::Submit,
            },
            _ => CreateOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;
    use spc_core::assignment::Choice;
    use spc_core::creation::parse_create_form;
    use spc_core::creation::tests::{CHANGE_FORM, INCIDENT_FORM, id};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn dialog() -> CreateDialog {
        let mut dialog = CreateDialog::new(TicketKind::Incident);
        dialog.form_loaded(
            parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap(),
        );
        dialog
    }

    fn row_of(dialog: &CreateDialog, field: CreateField) -> usize {
        dialog
            .rows()
            .iter()
            .position(|row| *row == Row::Field(field))
            .unwrap()
    }

    #[test]
    fn edits_text_inline_and_picks_service_and_offering_together() {
        let mut dialog = dialog();
        assert_eq!(dialog.rows()[1], Row::Field(CreateField::AffectedUser));
        dialog.cursor = row_of(&dialog, CreateField::ShortDescription);
        assert_eq!(dialog.handle(key(KeyCode::Enter)), CreateOutcome::None);
        for c in "Printer".chars() {
            dialog.handle(key(KeyCode::Char(c)));
        }
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(dialog.draft.short_description, "Printer");

        dialog.handle(key(KeyCode::Down));
        assert_eq!(
            dialog.handle(key(KeyCode::Enter)),
            CreateOutcome::EditDescription
        );

        dialog.cursor = row_of(&dialog, CreateField::Offering);
        assert_eq!(
            dialog.handle(key(KeyCode::Enter)),
            CreateOutcome::LoadServiceOfferings
        );
        let choice = |sys_id: String, name: &str| Choice {
            sys_id,
            name: name.into(),
            email: String::new(),
        };
        let pair = |service: &str, offering: String, name: &str| ServiceOffering {
            service: choice(id(1), service),
            offering: choice(offering, name),
        };
        dialog.service_offerings_loaded(vec![
            pair("Printing", id(2), "Office"),
            pair("Printing", id(3), "Plotter"),
        ]);
        let rows = dialog.picker.as_ref().unwrap().picker.rows();
        assert_eq!(rows[1].0.label, "Printing › Plotter");
        for c in "plot".chars() {
            dialog.handle(key(KeyCode::Char(c)));
        }
        dialog.handle(key(KeyCode::Enter));
        assert!(dialog.picker.is_none());
        assert_eq!(dialog.draft.display(CreateField::Service), "Printing");
        assert_eq!(dialog.draft.display(CreateField::Offering), "Plotter");

        dialog.cursor = row_of(&dialog, CreateField::Service);
        dialog.handle(key(KeyCode::Delete));
        assert_eq!(dialog.draft.get(CreateField::Service), None);
        assert_eq!(dialog.draft.get(CreateField::Offering), None);
    }

    #[test]
    fn change_dialog_searches_items_and_edits_planned_times_inline() {
        let mut dialog = CreateDialog::new(TicketKind::Change);
        dialog.form_loaded(parse_create_form(CHANGE_FORM.as_bytes(), TicketKind::Change).unwrap());
        assert_eq!(
            dialog
                .draft
                .get(CreateField::ChangeType)
                .map(|c| c.value.as_str()),
            Some("normal")
        );
        dialog.cursor = row_of(&dialog, CreateField::ConfigurationItem);
        assert_eq!(dialog.handle(key(KeyCode::Enter)), CreateOutcome::None);
        assert_eq!(
            dialog.handle(key(KeyCode::Char('w'))),
            CreateOutcome::Search(CreateField::ConfigurationItem, "w".into())
        );
        dialog.options_loaded(CreateField::ConfigurationItem, Vec::new());
        assert_eq!(
            dialog.picker.as_ref().unwrap().picker.hint.as_deref(),
            Some("no matching operational configuration items")
        );
        dialog.handle(key(KeyCode::Esc));

        let start = row_of(&dialog, CreateField::PlannedStart);
        let end = row_of(&dialog, CreateField::PlannedEnd);
        dialog.cursor = start;
        dialog.handle(key(KeyCode::Enter));
        assert!(dialog.editing.is_some());
        for c in "2026-12-23 08:00".chars() {
            dialog.handle(key(KeyCode::Char(c)));
        }
        dialog.handle(key(KeyCode::Enter));
        assert!(dialog.editing.is_none());
        let stored = dialog
            .draft
            .get(CreateField::PlannedStart)
            .cloned()
            .unwrap();
        assert_eq!(stored.label, "2026-12-23 08:00");

        dialog.cursor = end;
        dialog.handle(key(KeyCode::Enter));
        for c in "2026-12-22 08:00".chars() {
            dialog.handle(key(KeyCode::Char(c)));
        }
        dialog.handle(key(KeyCode::Enter));
        assert!(
            dialog.editing.is_some(),
            "an end before the start is refused"
        );
        assert!(dialog.error.is_some());
        dialog.handle(key(KeyCode::Esc));
        assert_eq!(dialog.draft.get(CreateField::PlannedEnd), None);
    }

    #[test]
    fn user_picker_searches_and_type_switch_keeps_texts() {
        let mut dialog = dialog();
        dialog.cursor = row_of(&dialog, CreateField::AffectedUser);
        assert_eq!(dialog.handle(key(KeyCode::Enter)), CreateOutcome::None);
        assert_eq!(
            dialog.handle(key(KeyCode::Char('m'))),
            CreateOutcome::Search(CreateField::AffectedUser, "m".into())
        );
        dialog.options_loaded(
            CreateField::AffectedUser,
            vec![FieldChoice {
                value: id(3),
                label: "Max Muster".into(),
            }],
        );
        dialog.handle(key(KeyCode::Down));
        dialog.handle(key(KeyCode::Enter));
        assert_eq!(
            dialog.draft.display(CreateField::AffectedUser),
            "Max Muster"
        );

        dialog.draft.short_description = "Kept".into();
        dialog.cursor = 0;
        assert_eq!(dialog.handle(key(KeyCode::Right)), CreateOutcome::LoadForm);
        assert_eq!(dialog.kind, TicketKind::UniBeCase);
        assert!(dialog.form.is_none());
        assert_eq!(dialog.draft.short_description, "Kept");
        assert_eq!(dialog.draft.get(CreateField::AffectedUser), None);
        assert_eq!(dialog.handle(key(KeyCode::Esc)), CreateOutcome::Cancel);
    }
}
