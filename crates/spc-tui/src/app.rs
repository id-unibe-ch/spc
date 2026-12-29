//! TUI state and event handling. Network work runs in spawned tasks that report
//! back through [`Message`]s; stale results are dropped by generation counters.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::widgets::TableState;
use ratatui_image::Resize;
use ratatui_image::picker::Picker as ImagePicker;
use ratatui_image::protocol::Protocol;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::bridge::{Bridge, Note, Prompt};
use super::columns::{ColumnDialog, ColumnOutcome};
use super::create::{CreateDialog, CreateOutcome};
use super::detail::RenderedDetail;
use super::filter::{EMPTY_LABEL, EMPTY_VALUE, FilterDialog, FilterOutcome};
use super::picker::{Item, Picker, PickerOutcome, TextInput};
use spc_core::actions::{self, CreateInput};
use spc_core::activity::ActivityView;
use spc_core::assignment::Choice;
use spc_core::attachments::{self, Attachment};
use spc_core::attention::{self, Attention};
use spc_core::categorization::ServiceOffering;
use spc_core::change::WorkTime;
use spc_core::client::{CurrentUser, ServiceNowClient};
use spc_core::columns::{ColumnSet, Columns, ListColumn};
use spc_core::creation::{CreateField, CreateForm, CreatedTicket};
use spc_core::detail::{Detail, fetch_detail};
use spc_core::editor::Header;
use spc_core::images::{self, ImageRef};
use spc_core::journal::JournalKind;
use spc_core::markdown::Link;
use spc_core::query::{Column, ListQuery, Sort};
use spc_core::queue::QueueEntry;
use spc_core::resolution::{FieldChoice, fallback_states};
use spc_core::saved_lists::{GenericRecord, ListEntry, SavedList, Source, SourceKind};
use spc_core::seen::Seen;
use spc_core::ticket::{ListRequest, ListedTicket, Ticket, TicketKind, TicketSummary};

pub const KINDS: [TicketKind; 7] = TicketKind::ALL;
pub const BUILTIN_SOURCE_COUNT: usize = KINDS.len() + 1;
pub const PAGE_SIZE: u32 = 50;
/// Load the next page once the selection is this close to the last loaded row.
pub const PREFETCH_ROWS: usize = 5;
const DETAIL_DELAY: Duration = Duration::from_millis(150);
const USER_SEARCH_DELAY: Duration = Duration::from_millis(300);
const MIN_USER_SEARCH: usize = 2;

pub enum Message {
    Input(Event),
    ListLoaded {
        index: usize,
        generation: u64,
        offset: usize,
        result: anyhow::Result<Vec<ListEntry>>,
    },
    QueueLoaded {
        index: usize,
        generation: u64,
        result: anyhow::Result<Vec<QueueEntry>>,
    },
    MyListsLoaded(anyhow::Result<Vec<SavedList>>),
    DetailDue {
        generation: u64,
    },
    DetailLoaded {
        generation: u64,
        result: anyhow::Result<Box<Detail>>,
    },
    GenericDetailLoaded {
        generation: u64,
        result: anyhow::Result<GenericRecord>,
    },
    StatesLoaded {
        kind: TicketKind,
        result: anyhow::Result<Vec<FieldChoice>>,
    },
    GenericStatesLoaded {
        source: usize,
        result: anyhow::Result<Vec<FieldChoice>>,
    },
    GroupsLoaded(anyhow::Result<Vec<Choice>>),
    UserSearchDue {
        generation: u64,
        text: String,
    },
    UsersLoaded {
        generation: u64,
        result: anyhow::Result<Vec<Choice>>,
    },
    ImageFetched {
        generation: u64,
        result: anyhow::Result<Arc<DynamicImage>>,
    },
    ImageEncoded {
        generation: u64,
        area: Rect,
        result: anyhow::Result<Protocol>,
    },
    ImageOpened(anyhow::Result<PathBuf>),
    AttachmentOpened(anyhow::Result<PathBuf>),
    AttachmentDownloaded(anyhow::Result<PathBuf>),
    Prompt(Prompt),
    CreateFormLoaded {
        generation: u64,
        result: anyhow::Result<CreateForm>,
    },
    CreateOptionsLoaded {
        generation: u64,
        field: CreateField,
        result: anyhow::Result<Vec<FieldChoice>>,
    },
    CreateServiceOfferingsLoaded {
        generation: u64,
        result: anyhow::Result<Vec<ServiceOffering>>,
    },
    CreateSearchDue {
        generation: u64,
        field: CreateField,
        text: String,
    },
    CreateDescription(anyhow::Result<Option<String>>),
    Created {
        kind: TicketKind,
        result: anyhow::Result<Option<CreatedTicket>>,
        notes: Vec<Note>,
    },
    ActionDone {
        kind: TicketKind,
        number: String,
        result: anyhow::Result<()>,
        notes: Vec<Note>,
    },
    /// A newer spc release exists.
    UpdateAvailable(String),
    /// A background problem, e.g. with the daemon started along.
    Warning(String),
}

pub fn kind_label(kind: TicketKind) -> String {
    let plural = kind.plural();
    let mut chars = plural.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn kind_index(kind: TicketKind) -> usize {
    KINDS
        .iter()
        .position(|candidate| *candidate == kind)
        .expect("every ticket kind is listed")
}

/// Whether moving the selection to `selected` should fetch the next page.
pub fn needs_more(selected: Option<usize>, len: usize, loading: bool, exhausted: bool) -> bool {
    !loading && !exhausted && selected.is_some_and(|index| index + PREFETCH_ROWS >= len)
}

fn row_identity(row: &ListedTicket) -> (TicketKind, String) {
    let tracking = &row.summary.tracking;
    (
        row.kind,
        if tracking.sys_id.is_empty() {
            row.summary.number.clone()
        } else {
            tracking.sys_id.clone()
        },
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus {
    Kinds,
    List,
    Detail,
}

pub struct TicketList {
    pub query: ListQuery,
    pub rows: Vec<ListEntry>,
    pub table: TableState,
    pub loading: bool,
    pub exhausted: bool,
    pub error: Option<String>,
    pub sort_overridden: bool,
    queue_attention: Vec<Attention>,
    generation: u64,
    started: bool,
}

impl TicketList {
    fn new(saved: Option<&SavedList>) -> Self {
        Self {
            query: saved.map_or_else(ListQuery::active, |saved| ListQuery {
                sort: saved.initial_sort().unwrap_or_default(),
                ..ListQuery::default()
            }),
            rows: Vec::new(),
            table: TableState::default(),
            loading: false,
            exhausted: false,
            error: None,
            sort_overridden: false,
            queue_attention: Vec::new(),
            generation: 0,
            started: false,
        }
    }

    pub fn selected(&self) -> Option<&ListedTicket> {
        self.selected_entry().and_then(ListEntry::ticket)
    }

    pub fn selected_entry(&self) -> Option<&ListEntry> {
        self.table.selected().and_then(|index| self.rows.get(index))
    }
}

pub struct GenericDetailView {
    pub label: String,
    pub record: Option<GenericRecord>,
    pub error: Option<String>,
    pub scroll: usize,
}

pub struct DetailView {
    pub kind: TicketKind,
    pub number: String,
    pub content: Option<Box<Detail>>,
    pub error: Option<String>,
    pub loading: bool,
    pub scroll: usize,
    /// Rendered pane for the width and activity view it was rendered at.
    pub cache: Option<(u16, ActivityView, RenderedDetail)>,
}

pub struct ImageViewer {
    pub index: usize,
    pub count: usize,
    pub name: String,
    generation: u64,
    image: Option<Arc<DynamicImage>>,
    pub protocol: Option<(Rect, Protocol)>,
    encoding: Option<Rect>,
    pub error: Option<String>,
    /// Area available for the image at the last render.
    pub area: Option<Rect>,
}

pub enum Modal {
    Help(usize),
    Search(TextInput),
    Input {
        title: String,
        input: TextInput,
        reply: oneshot::Sender<Option<String>>,
    },
    Sort(Picker),
    CreateKind(Picker),
    Columns(Box<ColumnDialog>),
    Filter(Box<FilterDialog>),
    Create(Box<CreateDialog>),
    Pick {
        picker: Picker,
        reply: oneshot::Sender<Option<usize>>,
    },
    Confirm {
        preview: String,
        prompt: String,
        scroll: usize,
        reply: oneshot::Sender<bool>,
    },
    Message {
        title: String,
        notes: Vec<Note>,
        scroll: usize,
    },
    Images(Box<ImageViewer>),
    OpenImage(Picker),
    /// Picker of the links in the detail pane.
    OpenLink(Picker, Vec<Link>),
    Attachments(Picker),
    AttachmentAction {
        index: usize,
        picker: Picker,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    WorkNote,
    RemindMe,
    Reply,
    Resolve,
    Categorize,
    AssignedTo,
    AssignToMe,
    AssignmentGroup,
    Watch,
    CreateTask,
    CreateIncident,
    CreateChange,
    Transition,
    Plan,
    Schedule,
    WorkStart,
    WorkFinish,
}

pub struct Compose {
    pub initial: String,
    pub header: Header,
    pub reply: oneshot::Sender<anyhow::Result<Option<String>>>,
}

pub struct App {
    client: Arc<ServiceNowClient>,
    tx: UnboundedSender<Message>,
    me: Option<Item>,
    image_picker: Option<ImagePicker>,
    pub focus: Focus,
    pub kind: usize,
    pub sources: Vec<Source>,
    pub lists: Vec<TicketList>,
    user_name: Option<String>,
    /// The current user's sys_id, so replies on their own tickets are not marked.
    user_sys_id: Option<String>,
    /// Which ticket versions the user has opened, for the "updated" marker.
    seen: Seen,
    /// The shown list columns, from `config.toml`.
    pub columns: Columns,
    pub detail: Option<DetailView>,
    pub generic_detail: Option<GenericDetailView>,
    detail_generation: u64,
    pub modal: Option<Modal>,
    pub status: Option<Note>,
    pub action: Option<String>,
    action_source: Option<usize>,
    states: [Option<Vec<Item>>; KINDS.len()],
    groups: Option<Vec<Item>>,
    user_search_generation: u64,
    image_generation: u64,
    compose: Option<Compose>,
    /// The create dialog while its confirmation and request run.
    create_stash: Option<Box<CreateDialog>>,
    /// List index and number to select once that list's first page has loaded.
    pending_select: Option<(usize, String)>,
    clear: bool,
    pub quit: bool,
    /// Visible list rows and detail lines at the last render, for paging and scrolling.
    pub list_height: usize,
    pub detail_height: usize,
    /// Conversation or full timeline in the detail pane, kept across tickets.
    pub activity_view: ActivityView,
}

impl App {
    pub fn new(
        client: Arc<ServiceNowClient>,
        tx: UnboundedSender<Message>,
        user: &CurrentUser,
        image_picker: Option<ImagePicker>,
    ) -> Self {
        let me = user
            .user_sys_id
            .as_deref()
            .filter(|id| images::is_valid_sys_id(id))
            .map(|id| Item::new(id, format!("Me ({})", user.name())));
        let mut seen_warning = None;
        // Tests must not read or write the user's real store.
        let seen = if cfg!(test) {
            Seen::disabled()
        } else {
            Seen::load_or_warn(&mut |warning| seen_warning = Some(warning))
        };
        let columns = if cfg!(test) {
            Columns::default()
        } else {
            Columns::load().unwrap_or_else(|error| {
                seen_warning = Some(format!("{error:#}; showing the default columns"));
                Columns::default()
            })
        };
        Self {
            client,
            tx,
            me,
            image_picker,
            focus: Focus::List,
            kind: 0,
            sources: KINDS
                .into_iter()
                .map(Source::default)
                .chain(std::iter::once(Source::queue()))
                .collect(),
            lists: KINDS
                .iter()
                .map(|_| TicketList::new(None))
                .chain(std::iter::once_with(|| TicketList::new(None)))
                .collect(),
            user_name: user.user_name.clone(),
            user_sys_id: user.user_sys_id.clone(),
            seen,
            columns,
            detail: None,
            generic_detail: None,
            detail_generation: 0,
            modal: None,
            status: seen_warning.map(Note::Warning),
            action: None,
            action_source: None,
            states: Default::default(),
            groups: None,
            user_search_generation: 0,
            image_generation: 0,
            compose: None,
            create_stash: None,
            pending_select: None,
            clear: false,
            quit: false,
            list_height: 10,
            detail_height: 10,
            activity_view: ActivityView::default(),
        }
    }

    pub fn start(&mut self) {
        self.load_page(self.kind, true);
        if let Some(user_name) = &self.user_name {
            let client = self.client.clone();
            let tx = self.tx.clone();
            let user_name = user_name.clone();
            tokio::spawn(async move {
                Self::send(
                    &tx,
                    Message::MyListsLoaded(client.my_lists(&user_name).await),
                );
            });
        } else {
            self.warn("My lists unavailable: current user name is missing");
        }
    }

    pub fn list(&self) -> &TicketList {
        &self.lists[self.kind]
    }

    pub fn graphics(&self) -> bool {
        self.image_picker.is_some()
    }

    pub fn take_compose(&mut self) -> Option<Compose> {
        self.compose.take()
    }

    /// Whether the screen must be fully redrawn (e.g. to remove image graphics).
    pub fn take_clear(&mut self) -> bool {
        std::mem::take(&mut self.clear)
    }

    fn send(tx: &UnboundedSender<Message>, message: Message) {
        // The receiver only disappears when the UI is shutting down.
        let _ = tx.send(message);
    }

    pub(super) fn warn(&mut self, text: impl Into<String>) {
        self.status = Some(Note::Warning(text.into()));
    }

    fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Note::Info(text.into()));
    }

    // ----- list -----

    fn load_page(&mut self, index: usize, reset: bool) {
        if self.sources[index].kind == SourceKind::Queue {
            self.load_queue(index, reset);
            return;
        }
        let list = &mut self.lists[index];
        if reset {
            list.generation += 1;
            list.rows.clear();
            list.table = TableState::default();
            list.exhausted = false;
            list.error = None;
        } else if list.loading || list.exhausted {
            return;
        }
        list.loading = true;
        list.started = true;
        let source = self.sources[index].clone();
        let generation = list.generation;
        let offset = list.rows.len();
        let query = list.query.clone();
        let sort_overridden = list.sort_overridden;
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match ListRequest::new(PAGE_SIZE, offset as u32) {
                Ok(request) => match &source.saved {
                    Some(saved) => {
                        client
                            .saved_entries(saved, source.kind, &query, sort_overridden, request)
                            .await
                    }
                    None => {
                        let SourceKind::Single(kind) = source.kind else {
                            unreachable!("default source has a kind")
                        };
                        client.list(kind, &query, request).await.map(|rows| {
                            rows.into_iter()
                                .map(|summary| {
                                    ListEntry::from(ListedTicket::from_summary(kind, summary))
                                })
                                .collect()
                        })
                    }
                },
                Err(error) => Err(error),
            };
            Self::send(
                &tx,
                Message::ListLoaded {
                    index,
                    generation,
                    offset,
                    result,
                },
            );
        });
        if reset && index == self.kind {
            self.schedule_detail();
        }
    }

    fn reload(&mut self) {
        self.load_page(self.kind, true);
    }

    fn load_queue(&mut self, index: usize, reset: bool) {
        if !reset {
            return;
        }
        let Some(user_sys_id) = self
            .user_sys_id
            .as_deref()
            .filter(|id| images::is_valid_sys_id(id))
        else {
            self.warn("cannot load Queue: current user id is missing");
            return;
        };
        let Some(user_name) = self.user_name.as_deref() else {
            self.warn("cannot load Queue: current user name is missing");
            return;
        };
        // `Seen` deliberately is not `Clone`; serialize its public persisted state to give the
        // background request a snapshot without moving the live store out of the UI.
        let seen = match serde_json::to_vec(&self.seen)
            .and_then(|bytes| serde_json::from_slice::<Seen>(&bytes))
        {
            Ok(seen) => seen,
            Err(error) => {
                self.warn(format!(
                    "could not snapshot seen tickets for Queue: {error}"
                ));
                return;
            }
        };
        let list = &mut self.lists[index];
        list.generation += 1;
        list.loading = true;
        list.started = true;
        list.error = None;
        let generation = list.generation;
        let client = self.client.clone();
        let tx = self.tx.clone();
        let user_sys_id = user_sys_id.to_owned();
        let user_name = user_name.to_owned();
        tokio::spawn(async move {
            let result = spc_core::queue::load(&client, &user_sys_id, &user_name, &seen).await;
            Self::send(
                &tx,
                Message::QueueLoaded {
                    index,
                    generation,
                    result,
                },
            );
        });
    }

    fn queue_loaded(
        &mut self,
        index: usize,
        generation: u64,
        result: anyhow::Result<Vec<QueueEntry>>,
    ) {
        let outcome = {
            let Some(list) = self.lists.get_mut(index) else {
                return;
            };
            if generation != list.generation {
                return;
            }
            list.loading = false;
            match result {
                Ok(entries) => {
                    let selected = list.selected().map(row_identity);
                    let rows: Vec<_> = entries
                        .iter()
                        .map(|entry| ListEntry::from(entry.ticket.clone()))
                        .collect();
                    let selected_index = selected.and_then(|identity| {
                        rows.iter().position(|row| {
                            row.ticket()
                                .is_some_and(|row| row_identity(row) == identity)
                        })
                    });
                    list.rows = rows;
                    list.queue_attention = entries.iter().map(|entry| entry.attention).collect();
                    list.exhausted = true;
                    list.error = None;
                    list.table.select(selected_index);
                    let selected = list
                        .selected()
                        .map(|row| (row.kind, row.summary.number.clone()));
                    Ok((selected_index, selected))
                }
                Err(error) => {
                    let text = format!("could not load Queue: {error:#}");
                    list.error = Some(text.clone());
                    Err(text)
                }
            }
        };
        match outcome {
            Ok((selected_index, selected)) if index == self.kind => {
                if selected_index.is_none()
                    || self.detail.as_ref().is_some_and(|detail| {
                        selected.as_ref() != Some(&(detail.kind, detail.number.clone()))
                    })
                {
                    self.invalidate_detail();
                }
            }
            Ok(_) => {}
            Err(text) => self.warn(text),
        }
    }

    fn invalidate_detail(&mut self) {
        self.detail_generation += 1;
        self.detail = None;
        self.generic_detail = None;
    }

    fn list_loaded(
        &mut self,
        index: usize,
        generation: u64,
        offset: usize,
        result: anyhow::Result<Vec<ListEntry>>,
    ) {
        let list = &mut self.lists[index];
        if generation != list.generation || offset != list.rows.len() {
            return;
        }

        list.loading = false;
        match result {
            Ok(rows) => {
                list.exhausted = rows.len() < PAGE_SIZE as usize;
                list.rows.extend(rows);
                list.error = None;
                let pending = self
                    .pending_select
                    .take_if(|(pending, _)| *pending == index && offset == 0)
                    .and_then(|(_, number)| {
                        list.rows.iter().position(|row| {
                            row.ticket().is_some_and(|row| row.summary.number == number)
                        })
                    });
                if let Some(position) = pending {
                    list.table.select(Some(position));
                    if index == self.kind {
                        self.schedule_detail();
                    }
                } else if list.table.selected().is_none() && !list.rows.is_empty() {
                    list.table.select(Some(0));
                    if index == self.kind {
                        self.schedule_detail();
                    }
                }
                let list = &self.lists[index];
                if needs_more(
                    list.table.selected(),
                    list.rows.len(),
                    list.loading,
                    list.exhausted,
                ) {
                    self.load_page(index, false);
                }
            }
            Err(error) => {
                let text = format!("could not load {}: {error:#}", self.sources[index].label);
                list.error = Some(text.clone());
                self.warn(text);
            }
        }
    }

    fn my_lists_loaded(&mut self, result: anyhow::Result<Vec<SavedList>>) {
        match result {
            Ok(saved) => {
                for entry in saved.into_iter().map(Source::from_saved) {
                    self.lists.push(TicketList::new(entry.saved.as_ref()));
                    self.sources.push(entry);
                }
            }
            Err(error) => self.warn(format!("could not load My lists: {error:#}")),
        }
    }

    fn select_row(&mut self, target: usize) {
        let list = &mut self.lists[self.kind];
        if list.rows.is_empty() {
            return;
        }
        let target = target.min(list.rows.len() - 1);
        if list.table.selected() == Some(target) {
            return;
        }
        list.table.select(Some(target));
        if needs_more(Some(target), list.rows.len(), list.loading, list.exhausted) {
            self.load_page(self.kind, false);
        }
        self.schedule_detail();
    }

    pub(super) fn row_attention(
        &self,
        list_index: usize,
        row_index: usize,
        row: &ListEntry,
    ) -> Option<Attention> {
        if self.sources[list_index].kind == SourceKind::Queue {
            self.lists[list_index]
                .queue_attention
                .get(row_index)
                .copied()
        } else {
            row.ticket()
                .and_then(|row| self.attention(row.kind, &row.summary))
        }
    }

    /// What the row needs from the agent (see [`Attention`]).
    pub fn attention(&self, kind: TicketKind, summary: &TicketSummary) -> Option<Attention> {
        attention::Context {
            seen: &self.seen,
            user_name: self.user_name.as_deref(),
            user_sys_id: self.user_sys_id.as_deref(),
        }
        .attention(kind, &summary.tracking)
    }

    /// Selects the next loaded row (wrapping around) that needs attention.
    fn next_attention(&mut self) {
        let list = self.list();
        let count = list.rows.len();
        let current = list.table.selected().unwrap_or(count.saturating_sub(1));
        let next = (1..=count)
            .map(|offset| (current + offset) % count)
            .find(|&index| {
                let row = &list.rows[index];
                self.row_attention(self.kind, index, row).is_some()
            });
        match next {
            Some(index) => self.select_row(index),
            None => self.info("no loaded ticket needs attention"),
        }
    }

    fn move_rows(&mut self, delta: isize) {
        let current = self.list().table.selected().unwrap_or(0);
        self.select_row(current.saturating_add_signed(delta));
    }

    fn switch_kind(&mut self, index: usize) {
        if index == self.kind || index >= self.sources.len() {
            return;
        }
        if self.sources[index].kind == SourceKind::Unsupported {
            self.warn("this list's table is not supported");
            return;
        }
        self.kind = index;
        if !self.lists[index].started {
            self.load_page(index, true);
        } else {
            self.schedule_detail();
        }
    }

    // ----- detail -----

    fn schedule_detail(&mut self) {
        self.detail_generation += 1;
        if let Some(ListEntry::Generic(record)) = self.list().selected_entry() {
            let record = record.clone();
            self.detail = None;
            self.generic_detail = Some(GenericDetailView {
                label: record.label().to_owned(),
                record: None,
                error: None,
                scroll: 0,
            });
            let client = self.client.clone();
            let tx = self.tx.clone();
            let generation = self.detail_generation;
            tokio::spawn(async move {
                let result = client.generic_detail(&record.table, &record.sys_id).await;
                Self::send(&tx, Message::GenericDetailLoaded { generation, result });
            });
            return;
        }
        self.generic_detail = None;
        let Some((kind, number)) = self
            .list()
            .selected()
            .map(|row| (row.kind, row.summary.number.clone()))
        else {
            self.detail = None;
            return;
        };
        let same = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.kind == kind && detail.number == number);
        if same {
            // Selection did not change tickets (e.g. a page was appended).
            return;
        }
        self.detail = Some(DetailView {
            kind,
            number,
            content: None,
            error: None,
            loading: true,
            scroll: 0,
            cache: None,
        });
        let generation = self.detail_generation;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DETAIL_DELAY).await;
            Self::send(&tx, Message::DetailDue { generation });
        });
    }

    /// Reloads the shown ticket, keeping the current content until the new one arrives.
    fn reload_detail(&mut self) {
        if self.generic_detail.is_some() {
            self.schedule_detail();
            return;
        }
        self.detail_generation += 1;
        if let Some(detail) = &mut self.detail {
            detail.loading = true;
            self.load_detail(self.detail_generation);
        }
    }

    fn load_detail(&self, generation: u64) {
        let Some(detail) = &self.detail else {
            return;
        };
        let kind = detail.kind;
        let number = detail.number.clone();
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = fetch_detail(&client, kind, &number).await.map(Box::new);
            Self::send(&tx, Message::DetailLoaded { generation, result });
        });
    }

    fn detail_loaded(&mut self, generation: u64, result: anyhow::Result<Box<Detail>>) {
        if let Ok(content) = &result {
            self.update_row(content.kind, &content.ticket);
        }
        if generation != self.detail_generation {
            return;
        }
        let Some(view) = &mut self.detail else {
            return;
        };
        view.loading = false;
        view.cache = None;
        match result {
            Ok(mut content) => {
                if let Some(warning) = content.warnings.last() {
                    self.status = Some(Note::Warning(warning.clone()));
                }
                let tracking = content.ticket.tracking();
                content.attention = attention::Context {
                    seen: &self.seen,
                    user_name: self.user_name.as_deref(),
                    user_sys_id: self.user_sys_id.as_deref(),
                }
                .attention(content.kind, &tracking);
                view.error = None;
                view.content = Some(content);
                let mut warning = None;
                self.seen
                    .mark_and_save(&tracking, &mut |text| warning = Some(text));
                if let Some(warning) = warning {
                    self.warn(warning);
                }
            }
            Err(error) => view.error = Some(format!("{error:#}")),
        }
    }

    fn update_row(&mut self, kind: TicketKind, ticket: &Ticket) {
        for list in &mut self.lists {
            if let Some(row) = list
                .rows
                .iter_mut()
                .filter_map(|row| match row {
                    ListEntry::Ticket(row) => Some(row),
                    ListEntry::Generic(_) => None,
                })
                .find(|row| row.kind == kind && row.summary.number == ticket.number)
            {
                row.summary = TicketSummary::from_ticket(ticket);
            }
        }
    }

    fn scroll_detail(&mut self, delta: isize) {
        let height = self.detail_height;
        if let Some(detail) = &mut self.generic_detail {
            detail.scroll = detail
                .scroll
                .saturating_add_signed(delta)
                .min(u16::MAX as usize);
            return;
        }
        if let Some(detail) = &mut self.detail {
            let lines = detail
                .cache
                .as_ref()
                .map_or(0, |(_, _, rendered)| rendered.text.lines.len());
            let max = lines.saturating_sub(height);
            detail.scroll = detail.scroll.saturating_add_signed(delta).min(max);
        }
    }

    /// Images of the shown ticket, once loaded.
    fn images(&self) -> Option<(&str, &[ImageRef])> {
        let content = self.detail.as_ref()?.content.as_ref()?;
        Some((&content.ticket.number, &content.images))
    }

    fn attachments(&self) -> Option<&[Attachment]> {
        let content = self.detail.as_ref()?.content.as_ref()?;
        Some(&content.attachments)
    }

    fn choose_attachment(&mut self) {
        let Some(attachments) = self.attachments() else {
            self.warn("the ticket is still loading");
            return;
        };
        if attachments.is_empty() {
            self.info("this ticket has no attachments");
            return;
        }
        let labels = attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                spc_core::presentation::attachment_label(index + 1, attachment)
            })
            .collect();
        self.modal = Some(Modal::Attachments(Picker::single(
            "Choose attachment",
            labels,
            0,
        )));
    }

    fn attachment_action(&mut self, index: usize, open: bool) {
        let Some(attachment) = self
            .attachments()
            .and_then(|attachments| attachments.get(index))
            .cloned()
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.info(format!(
            "{} {}…",
            if open { "opening" } else { "downloading" },
            attachment.display_name()
        ));
        tokio::spawn(async move {
            if open {
                let result = attachments::open(&client, &attachment).await;
                Self::send(&tx, Message::AttachmentOpened(result));
            } else {
                let result = attachments::download(&client, &attachment, None).await;
                Self::send(&tx, Message::AttachmentDownloaded(result));
            }
        });
    }

    // ----- images -----

    fn open_viewer(&mut self) {
        if self.image_picker.is_none() {
            self.warn("this terminal cannot show images; press o to open one in the browser");
            return;
        }
        let Some((_, images)) = self.images() else {
            return;
        };
        if images.is_empty() {
            self.info("this ticket has no images");
            return;
        }
        let count = images.len();
        self.modal = Some(Modal::Images(Box::new(ImageViewer {
            index: 0,
            count,
            name: String::new(),
            generation: 0,
            image: None,
            protocol: None,
            encoding: None,
            error: None,
            area: None,
        })));
        self.show_image(0);
    }

    fn show_image(&mut self, index: usize) {
        self.image_generation += 1;
        let generation = self.image_generation;
        let Some(image) = self
            .images()
            .and_then(|(_, images)| images.get(index))
            .cloned()
        else {
            return;
        };
        let Some(Modal::Images(viewer)) = &mut self.modal else {
            return;
        };
        viewer.index = index;
        viewer.name = super::render::image_title(index, &image);
        viewer.generation = generation;
        viewer.image = None;
        viewer.protocol = None;
        viewer.encoding = None;
        viewer.error = None;
        self.clear = true;
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match images::fetch(&client, &image).await {
                Ok(download) => tokio::task::spawn_blocking(move || {
                    image::load_from_memory(&download.bytes)
                        .map(Arc::new)
                        .map_err(|error| anyhow::anyhow!("could not decode image: {error}"))
                })
                .await
                .unwrap_or_else(|error| Err(anyhow::anyhow!("image decoding failed: {error}"))),
                Err(error) => Err(error),
            };
            Self::send(&tx, Message::ImageFetched { generation, result });
        });
    }

    /// Encodes the viewer image for the area it was last rendered in.
    pub fn after_draw(&mut self) {
        let Some(picker) = self.image_picker.clone() else {
            return;
        };
        let Some(Modal::Images(viewer)) = &mut self.modal else {
            return;
        };
        let (Some(image), Some(area)) = (viewer.image.clone(), viewer.area) else {
            return;
        };
        let current = viewer.protocol.as_ref().map(|(area, _)| *area);
        if current == Some(area) || viewer.encoding == Some(area) {
            return;
        }
        viewer.encoding = Some(area);
        let generation = viewer.generation;
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = picker
                .new_protocol((*image).clone(), area.as_size(), Resize::Fit(None))
                .map_err(|error| anyhow::anyhow!("could not render image: {error}"));
            Self::send(
                &tx,
                Message::ImageEncoded {
                    generation,
                    area,
                    result,
                },
            );
        });
    }

    fn open_image(&mut self, index: usize) {
        let Some((number, images)) = self.images() else {
            return;
        };
        let number = number.to_owned();
        let images = images.to_vec();
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.info(format!("opening image {}…", index + 1));
        tokio::spawn(async move {
            let result = actions::open_image(&client, &number, &images, index).await;
            Self::send(&tx, Message::ImageOpened(result));
        });
    }

    fn choose_image_to_open(&mut self) {
        let Some((_, images)) = self.images() else {
            self.warn("the ticket is still loading");
            return;
        };
        match images.len() {
            0 => self.info("this ticket has no images"),
            1 => self.open_image(0),
            _ => {
                let labels = images
                    .iter()
                    .enumerate()
                    .map(|(index, image)| super::render::image_title(index, image))
                    .collect();
                self.modal = Some(Modal::OpenImage(Picker::single(
                    "Open image in browser",
                    labels,
                    0,
                )));
            }
        }
    }

    fn toggle_activity_view(&mut self) {
        self.activity_view = self.activity_view.toggled();
        if let Some(detail) = &mut self.detail {
            detail.cache = None;
        }
        self.info(format!(
            "showing the {}",
            self.activity_view.title().to_lowercase()
        ));
    }

    /// Scrolls the detail pane so the next or previous section or timeline entry is on top.
    fn jump_detail(&mut self, anchor: Anchor, forward: bool) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        let Some((_, _, rendered)) = &detail.cache else {
            return;
        };
        let lines = match anchor {
            Anchor::Section => &rendered.sections,
            Anchor::Entry => &rendered.entries,
        };
        let max = rendered.text.lines.len().saturating_sub(self.detail_height);
        let current = detail.scroll;
        let target = if forward {
            lines
                .iter()
                .copied()
                .find(|&line| line > current && current < max)
        } else {
            lines.iter().rev().copied().find(|&line| line < current)
        };
        match target {
            Some(line) => {
                detail.scroll = line.min(max);
                self.focus = Focus::Detail;
            }
            None => {
                let what = match anchor {
                    Anchor::Section => "section",
                    Anchor::Entry => "timeline entry",
                };
                let direction = if forward { "next" } else { "previous" };
                self.info(format!("no {direction} {what}"));
            }
        }
    }

    fn choose_link_to_open(&mut self) {
        let Some((_, _, rendered)) = self
            .detail
            .as_ref()
            .and_then(|detail| detail.cache.as_ref())
        else {
            self.warn("the ticket is still loading");
            return;
        };
        let links = rendered.links.clone();
        match links.len() {
            0 => self.info("this ticket has no links"),
            1 => self.open_link(&links[0]),
            _ => {
                let labels = links
                    .iter()
                    .enumerate()
                    .map(|(index, link)| link_label(index, link))
                    .collect();
                self.modal = Some(Modal::OpenLink(
                    Picker::single("Open link in browser", labels, 0),
                    links,
                ));
            }
        }
    }

    fn open_link(&mut self, link: &Link) {
        match open::that_detached(&link.url) {
            Ok(()) => self.info(format!("opened {}", link.url)),
            Err(error) => self.warn(format!("could not open {}: {error}", link.url)),
        }
    }

    // ----- filter options -----

    fn open_multi(&mut self, column: Column) {
        let generic_table = self.sources[self.kind]
            .saved
            .as_ref()
            .filter(|_| self.sources[self.kind].kind == SourceKind::Generic)
            .map(|saved| saved.table.clone());
        let state_kind = match self.sources[self.kind].kind {
            SourceKind::Single(kind) => Some(kind),
            SourceKind::Mixed => match &self.modal {
                Some(Modal::Filter(dialog)) => dialog.ticket_type(),
                _ => None,
            },
            SourceKind::Queue | SourceKind::Generic | SourceKind::Unsupported => None,
        };
        let users = self.base_user_items();
        let Some(Modal::Filter(dialog)) = &mut self.modal else {
            return;
        };
        let selected = dialog.selected_items(column);
        let mut picker = Picker::multi(column.label(), Vec::new(), selected);
        match column {
            Column::State => {
                if let Some(table) = generic_table {
                    picker.loading = true;
                    let source = self.kind;
                    let client = self.client.clone();
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        let result = client.table_state_choices(&table).await;
                        Self::send(&tx, Message::GenericStatesLoaded { source, result });
                    });
                    dialog.multi = Some((column, picker));
                    return;
                }
                let Some(kind) = state_kind else { return };
                let index = kind_index(kind);
                match &self.states[index] {
                    Some(items) => picker.set_items(items.clone()),
                    None => {
                        picker.loading = true;
                        let client = self.client.clone();
                        let tx = self.tx.clone();
                        tokio::spawn(async move {
                            let result = client.state_choices(kind).await;
                            Self::send(&tx, Message::StatesLoaded { kind, result });
                        });
                    }
                }
            }
            Column::AssignmentGroup => match &self.groups {
                Some(items) => picker.set_items(items.clone()),
                None => {
                    picker.loading = true;
                    let client = self.client.clone();
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        let result = client.active_groups().await;
                        Self::send(&tx, Message::GroupsLoaded(result));
                    });
                }
            },
            Column::AssignedTo => {
                picker.set_items(users);
                picker.hint = Some(user_search_hint());
            }
            _ => return,
        }
        dialog.multi = Some((column, picker));
    }

    fn base_user_items(&self) -> Vec<Item> {
        let mut items = vec![Item::new(EMPTY_VALUE, EMPTY_LABEL)];
        items.extend(self.me.clone());
        items
    }

    fn multi_picker(&mut self, column: Column) -> Option<&mut Picker> {
        match &mut self.modal {
            Some(Modal::Filter(dialog)) => match &mut dialog.multi {
                Some((open, picker)) if *open == column => Some(picker),
                _ => None,
            },
            _ => None,
        }
    }

    fn states_loaded(&mut self, kind: TicketKind, result: anyhow::Result<Vec<FieldChoice>>) {
        let choices = result.unwrap_or_else(|error| {
            self.warn(format!(
                "could not load states ({error:#}); using the built-in list"
            ));
            fallback_states(kind)
        });
        let items: Vec<Item> = choices
            .iter()
            .map(|choice| Item::new(&choice.value, choice.label()))
            .collect();
        self.states[kind_index(kind)] = Some(items.clone());
        let dialog_kind = match self.sources[self.kind].kind {
            SourceKind::Single(kind) => Some(kind),
            SourceKind::Mixed => match &self.modal {
                Some(Modal::Filter(dialog)) => dialog.ticket_type(),
                _ => None,
            },
            SourceKind::Queue | SourceKind::Generic | SourceKind::Unsupported => None,
        };
        if dialog_kind == Some(kind)
            && let Some(picker) = self.multi_picker(Column::State)
        {
            picker.set_items(items);
        }
    }

    fn groups_loaded(&mut self, result: anyhow::Result<Vec<Choice>>) {
        match result {
            Ok(groups) => {
                let mut items = vec![Item::new(EMPTY_VALUE, EMPTY_LABEL)];
                items.extend(
                    groups
                        .iter()
                        .map(|group| Item::new(&group.sys_id, &group.name)),
                );
                self.groups = Some(items.clone());
                if let Some(picker) = self.multi_picker(Column::AssignmentGroup) {
                    picker.set_items(items);
                }
            }
            Err(error) => {
                let text = format!("could not load groups: {error:#}");
                if let Some(picker) = self.multi_picker(Column::AssignmentGroup) {
                    picker.loading = false;
                    picker.hint = Some(text.clone());
                }
                self.warn(text);
            }
        }
    }

    fn user_query_changed(&mut self) {
        self.user_search_generation += 1;
        let generation = self.user_search_generation;
        let base = self.base_user_items();
        let tx = self.tx.clone();
        let Some(picker) = self.multi_picker(Column::AssignedTo) else {
            return;
        };
        let text = picker.query.text.trim().to_owned();
        if text.chars().count() < MIN_USER_SEARCH {
            picker.set_items(base);
            picker.hint = Some(user_search_hint());
            return;
        }
        picker.loading = true;
        picker.hint = None;
        tokio::spawn(async move {
            tokio::time::sleep(USER_SEARCH_DELAY).await;
            Self::send(&tx, Message::UserSearchDue { generation, text });
        });
    }

    fn search_users(&self, generation: u64, text: String) {
        if generation != self.user_search_generation {
            return;
        }
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = client.search_users(&text).await;
            Self::send(&tx, Message::UsersLoaded { generation, result });
        });
    }

    fn users_loaded(&mut self, generation: u64, result: anyhow::Result<Vec<Choice>>) {
        if generation != self.user_search_generation {
            return;
        }
        let mut items = self.base_user_items();
        let Some(picker) = self.multi_picker(Column::AssignedTo) else {
            return;
        };
        match result {
            Ok(users) => {
                items.extend(users.iter().map(|user| Item::new(&user.sys_id, &user.name)));
                let none = users.is_empty();
                picker.set_items(items);
                if none {
                    picker.hint = Some("no matching active users".to_owned());
                }
            }
            Err(error) => {
                picker.loading = false;
                picker.hint = Some(format!("user search failed: {error:#}"));
            }
        }
    }

    // ----- actions -----

    fn start_action(&mut self, action: Action) {
        if matches!(self.list().selected_entry(), Some(ListEntry::Generic(_))) {
            self.warn("this record is read-only in spc");
            return;
        }
        let Some((kind, number)) = self
            .list()
            .selected()
            .map(|row| (row.kind, row.summary.number.clone()))
        else {
            return;
        };
        if kind.read_only() {
            return;
        }
        let unsupported = match action {
            Action::Reply => (!kind.supports_reply()).then_some("replies"),
            Action::Categorize => (!kind.supports_categorize()).then_some("categorization"),
            Action::Watch => (!kind.supports_watchers()).then_some("changing watch lists"),
            Action::CreateTask => kind.task_kind().is_none().then_some("creating tasks"),
            Action::CreateIncident => {
                (kind != TicketKind::UniBeCase).then_some("creating an incident")
            }
            Action::CreateChange => (!kind.supports_create_change()).then_some("creating a change"),
            Action::Resolve => (!kind.supports_resolve()).then_some("resolving (press t)"),
            Action::Transition => (!kind.supports_change_process()).then_some("state transitions"),
            Action::Plan => (!kind.supports_change_process()).then_some("plans"),
            Action::Schedule => (!kind.supports_change_process()).then_some("schedules"),
            Action::WorkStart | Action::WorkFinish => {
                (!kind.supports_change_process()).then_some("actual start and end times")
            }
            _ => None,
        };
        if unsupported.is_some() {
            return;
        }
        if let Some(running) = &self.action {
            self.warn(format!("wait until “{running}” has finished"));
            return;
        }
        if action == Action::AssignToMe && self.me.is_none() {
            self.warn("could not determine your user id");
            return;
        }
        let label = match action {
            Action::WorkNote => "work note",
            Action::RemindMe => "remind me",
            Action::Reply => "reply",
            Action::Resolve => "resolve",
            Action::Categorize => "categorize",
            Action::AssignedTo => "assign",
            Action::AssignToMe => "assign to me",
            Action::AssignmentGroup => "assignment group",
            Action::Watch => "watch list of",
            Action::CreateTask => "create task for",
            Action::CreateIncident => "create incident for",
            Action::CreateChange => "create change for",
            Action::Transition => "transition",
            Action::Plan => "plan",
            Action::Schedule => "schedule",
            Action::WorkStart => "start",
            Action::WorkFinish => "finish",
        };
        self.action = Some(format!("{label} {number}"));
        self.action_source = Some(self.kind);
        self.status = None;
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut ui = Bridge::new(tx.clone());
            let client = &*client;
            let result = match action {
                Action::WorkNote => {
                    actions::add_journal(
                        client,
                        kind,
                        &number,
                        JournalKind::WorkNote,
                        None,
                        &mut ui,
                    )
                    .await
                }
                Action::RemindMe => actions::remind_me(client, kind, &number, None, &mut ui).await,
                Action::Reply => {
                    actions::add_journal(client, kind, &number, JournalKind::Comment, None, &mut ui)
                        .await
                }
                Action::Resolve => {
                    actions::resolve(client, kind, &number, None, None, &mut ui).await
                }
                Action::Categorize => {
                    actions::categorize(client, kind, &number, None, &mut ui).await
                }
                Action::AssignedTo => {
                    actions::assigned_to(client, kind, &number, false, &mut ui).await
                }
                Action::AssignToMe => {
                    actions::assigned_to(client, kind, &number, true, &mut ui).await
                }
                Action::AssignmentGroup => {
                    actions::assignment_group(client, kind, &number, None, &mut ui).await
                }
                Action::Watch => actions::manage_watchers(client, kind, &number, &mut ui).await,
                Action::CreateTask => {
                    actions::create_task(client, kind, &number, CreateInput::default(), &mut ui)
                        .await
                        .map(drop)
                }
                Action::CreateIncident => actions::create_incident_from_case(
                    client,
                    &number,
                    CreateInput::default(),
                    &mut ui,
                )
                .await
                .map(drop),
                Action::CreateChange => actions::create_change_from(
                    client,
                    kind,
                    &number,
                    CreateInput::default(),
                    &mut ui,
                )
                .await
                .map(drop),
                Action::Transition => {
                    actions::transition_change(client, &number, None, None, None, &mut ui).await
                }
                Action::Plan => actions::edit_plan(client, &number, None, None, &mut ui).await,
                Action::Schedule => actions::schedule(client, &number, None, None, &mut ui).await,
                Action::WorkStart => {
                    actions::work_time(client, &number, WorkTime::Start, None, &mut ui).await
                }
                Action::WorkFinish => {
                    actions::work_time(client, &number, WorkTime::Finish, None, &mut ui).await
                }
            };
            Self::send(
                &tx,
                Message::ActionDone {
                    kind,
                    number,
                    result,
                    notes: ui.notes,
                },
            );
        });
    }

    fn action_done(
        &mut self,
        kind: TicketKind,
        number: String,
        result: anyhow::Result<()>,
        mut notes: Vec<Note>,
    ) {
        let action = self.action.take().unwrap_or_default();
        let action_source = self.action_source.take();
        if let Err(error) = &result {
            notes.push(Note::Warning(format!("{error:#}")));
        }
        let problem = notes.iter().any(|note| matches!(note, Note::Warning(_)));
        if problem {
            self.modal = Some(Modal::Message {
                title: if result.is_err() {
                    format!("{action} failed")
                } else {
                    action
                },
                notes,
                scroll: 0,
            });
        } else {
            self.status = notes.pop();
        }
        let shown = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.kind == kind && detail.number == number);
        if shown {
            self.reload_detail();
        }
        if let Some(index) = action_source
            && self.sources[index].kind == SourceKind::Queue
        {
            self.load_page(index, true);
        }
    }

    // ----- create -----

    fn open_create(&mut self) {
        if self.sources[self.kind].kind == SourceKind::Generic
            || matches!(self.list().selected_entry(), Some(ListEntry::Generic(_)))
        {
            self.warn("this record is read-only in spc");
            return;
        }
        if let Some(running) = &self.action {
            self.warn(format!("wait until “{running}” has finished"));
            return;
        }
        let kinds: Vec<_> = KINDS
            .into_iter()
            .filter(|kind| kind.supports_create())
            .collect();
        let current = match self.sources[self.kind].kind {
            SourceKind::Single(kind) => Some(kind),
            _ => self.list().selected().map(|row| row.kind),
        };
        let default = kinds
            .iter()
            .position(|kind| Some(*kind) == current)
            .unwrap_or(0);
        let labels = kinds
            .iter()
            .map(|kind| format!("New {}", kind.noun()))
            .collect();
        self.modal = Some(Modal::CreateKind(Picker::single("Create", labels, default)));
    }

    fn create_dialog(&mut self) -> Option<&mut CreateDialog> {
        match &mut self.modal {
            Some(Modal::Create(dialog)) => Some(dialog),
            _ => None,
        }
    }

    fn load_create_form(&self, dialog: &mut CreateDialog) {
        dialog.generation += 1;
        let generation = dialog.generation;
        let kind = dialog.kind;
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = client.create_form(kind).await;
            Self::send(&tx, Message::CreateFormLoaded { generation, result });
        });
    }

    fn load_create_options(&self, dialog: &mut CreateDialog, field: CreateField) {
        let Some(form) = dialog.form.clone() else {
            return;
        };
        dialog.generation += 1;
        let generation = dialog.generation;
        let draft = dialog.draft.clone();
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = actions::field_options(&client, &form, field, &draft).await;
            Self::send(
                &tx,
                Message::CreateOptionsLoaded {
                    generation,
                    field,
                    result,
                },
            );
        });
    }

    fn load_service_offerings(&self, dialog: &mut CreateDialog) {
        dialog.generation += 1;
        let generation = dialog.generation;
        let draft = dialog.draft.clone();
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = actions::service_offering_options(&client, &draft).await;
            Self::send(
                &tx,
                Message::CreateServiceOfferingsLoaded { generation, result },
            );
        });
    }

    fn create_query(&self, dialog: &mut CreateDialog, field: CreateField, text: String) {
        dialog.generation += 1;
        let generation = dialog.generation;
        let Some(open) = dialog.picker.as_mut() else {
            return;
        };
        if text.chars().count() < MIN_USER_SEARCH {
            open.picker.set_items(Vec::new());
            open.picker.hint = Some(super::create::SEARCH_HINT.to_owned());
            return;
        }
        open.picker.loading = true;
        open.picker.hint = None;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(USER_SEARCH_DELAY).await;
            Self::send(
                &tx,
                Message::CreateSearchDue {
                    generation,
                    field,
                    text,
                },
            );
        });
    }

    fn create_search(&mut self, generation: u64, field: CreateField, text: String) {
        if self.create_dialog().map(|dialog| dialog.generation) != Some(generation) {
            return;
        }
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = actions::search_options(&client, field, &text).await;
            Self::send(
                &tx,
                Message::CreateOptionsLoaded {
                    generation,
                    field,
                    result,
                },
            );
        });
    }

    fn create_key(&mut self, mut dialog: Box<CreateDialog>, key: KeyEvent) {
        match dialog.handle(key) {
            CreateOutcome::Cancel => return,
            CreateOutcome::None => {}
            CreateOutcome::LoadForm => self.load_create_form(&mut dialog),
            CreateOutcome::LoadOptions(field) => self.load_create_options(&mut dialog, field),
            CreateOutcome::LoadServiceOfferings => self.load_service_offerings(&mut dialog),
            CreateOutcome::Search(field, text) => self.create_query(&mut dialog, field, text),
            CreateOutcome::EditDescription => {
                let (reply, answer) = oneshot::channel();
                let header = actions::editor_header(
                    &format!(
                        "New {}: {}",
                        dialog.kind.noun(),
                        dialog.draft.short_description
                    ),
                    "Description of the ticket.",
                    dialog.kind.supports_create(),
                );
                self.compose = Some(Compose {
                    initial: dialog.draft.description.clone(),
                    header,
                    reply,
                });
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let result = answer
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("the editor was dismissed")));
                    Self::send(&tx, Message::CreateDescription(result));
                });
            }
            CreateOutcome::Submit => {
                let request = dialog.form.as_ref().map(|form| dialog.draft.request(form));
                match request {
                    Some(Ok(request)) => {
                        self.submit_create(dialog, request);
                        return;
                    }
                    Some(Err(error)) => dialog.error = Some(format!("{error:#}")),
                    None => {}
                }
            }
        }
        self.modal = Some(Modal::Create(dialog));
    }

    fn submit_create(
        &mut self,
        dialog: Box<CreateDialog>,
        request: spc_core::creation::CreateRequest,
    ) {
        if let Some(running) = &self.action {
            let running = running.clone();
            self.modal = Some(Modal::Create(dialog));
            self.warn(format!("wait until “{running}” has finished"));
            return;
        }
        let kind = request.kind;
        self.action = Some(format!("create {}", kind.noun()));
        self.status = None;
        self.create_stash = Some(dialog);
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut ui = Bridge::new(tx.clone());
            let result = actions::submit_create(&client, &request, &mut ui).await;
            Self::send(
                &tx,
                Message::Created {
                    kind,
                    result,
                    notes: ui.notes,
                },
            );
        });
    }

    fn created(
        &mut self,
        kind: TicketKind,
        result: anyhow::Result<Option<CreatedTicket>>,
        notes: Vec<Note>,
    ) {
        let action = self.action.take().unwrap_or_default();
        let mut dialog = self.create_stash.take();
        let created = match result {
            Ok(Some(created)) => created,
            Ok(None) => {
                self.modal = dialog.map(Modal::Create);
                return;
            }
            Err(error) => {
                if let Some(dialog) = &mut dialog {
                    dialog.error = Some(format!("{error:#}"));
                }
                self.modal = dialog.map(Modal::Create);
                return;
            }
        };
        let source_index = self.kind;
        let index = match self.sources[self.kind].kind {
            SourceKind::Single(current) if current == kind => self.kind,
            SourceKind::Mixed | SourceKind::Queue if self.sources[self.kind].saved.is_some() => {
                self.kind
            }
            _ => kind_index(kind),
        };
        self.pending_select = Some((index, created.number.clone()));
        let started = self.lists[index].started;
        self.switch_kind(index);
        if started {
            self.load_page(index, true);
        }
        if self.sources[source_index].kind == SourceKind::Queue {
            self.load_page(source_index, true);
        }
        self.focus = Focus::List;
        if notes.iter().any(|note| matches!(note, Note::Warning(_))) {
            self.modal = Some(Modal::Message {
                title: action,
                notes,
                scroll: 0,
            });
        } else {
            self.status = notes.into_iter().last();
        }
    }

    fn prompt(&mut self, prompt: Prompt) {
        match prompt {
            Prompt::Pick {
                prompt,
                labels,
                default,
                reply,
            } => {
                self.modal = Some(Modal::Pick {
                    picker: Picker::single(prompt, labels, default),
                    reply,
                });
            }
            Prompt::Confirm {
                preview,
                prompt,
                reply,
            } => {
                self.modal = Some(Modal::Confirm {
                    preview,
                    prompt,
                    scroll: 0,
                    reply,
                });
            }
            Prompt::Input {
                prompt,
                initial,
                reply,
            } => {
                self.modal = Some(Modal::Input {
                    title: prompt,
                    input: TextInput::new(&initial),
                    reply,
                });
            }
            Prompt::Compose {
                initial,
                header,
                reply,
            } => {
                self.compose = Some(Compose {
                    initial,
                    header,
                    reply,
                });
            }
        }
    }

    // ----- events -----

    pub fn handle(&mut self, message: Message) {
        match message {
            Message::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                self.key(key);
            }
            Message::Input(_) => {}
            Message::ListLoaded {
                index,
                generation,
                offset,
                result,
            } => self.list_loaded(index, generation, offset, result),
            Message::QueueLoaded {
                index,
                generation,
                result,
            } => self.queue_loaded(index, generation, result),
            Message::MyListsLoaded(result) => self.my_lists_loaded(result),
            Message::DetailDue { generation } => {
                if generation == self.detail_generation {
                    self.load_detail(generation);
                }
            }
            Message::DetailLoaded { generation, result } => self.detail_loaded(generation, result),
            Message::GenericDetailLoaded { generation, result } => {
                if generation == self.detail_generation
                    && let Some(view) = &mut self.generic_detail
                {
                    match result {
                        Ok(record) => view.record = Some(record),
                        Err(error) => view.error = Some(format!("{error:#}")),
                    }
                }
            }
            Message::StatesLoaded { kind, result } => self.states_loaded(kind, result),
            Message::GenericStatesLoaded { source, result } => {
                if source == self.kind
                    && let Some(picker) = self.multi_picker(Column::State)
                {
                    match result {
                        Ok(choices) => picker.set_items(
                            choices
                                .iter()
                                .map(|choice| Item::new(&choice.value, choice.label()))
                                .collect(),
                        ),
                        Err(error) => {
                            picker.loading = false;
                            picker.hint = Some(format!("could not load states: {error:#}"));
                        }
                    }
                }
            }
            Message::GroupsLoaded(result) => self.groups_loaded(result),
            Message::UserSearchDue { generation, text } => self.search_users(generation, text),
            Message::UsersLoaded { generation, result } => self.users_loaded(generation, result),
            Message::ImageFetched { generation, result } => {
                if let Some(Modal::Images(viewer)) = &mut self.modal
                    && viewer.generation == generation
                {
                    match result {
                        Ok(image) => viewer.image = Some(image),
                        Err(error) => viewer.error = Some(format!("{error:#}")),
                    }
                }
            }
            Message::ImageEncoded {
                generation,
                area,
                result,
            } => {
                if let Some(Modal::Images(viewer)) = &mut self.modal
                    && viewer.generation == generation
                {
                    viewer.encoding = None;
                    match result {
                        Ok(protocol) => {
                            viewer.protocol = Some((area, protocol));
                            self.clear = true;
                        }
                        Err(error) => viewer.error = Some(format!("{error:#}")),
                    }
                }
            }
            Message::ImageOpened(result) => match result {
                Ok(path) => self.info(format!("opened {}", path.display())),
                Err(error) => self.warn(format!("could not open the image: {error:#}")),
            },
            Message::AttachmentOpened(result) => match result {
                Ok(path) => self.info(format!("opened {}", path.display())),
                Err(error) => self.warn(format!("could not open the attachment: {error:#}")),
            },
            Message::AttachmentDownloaded(result) => match result {
                Ok(path) => self.info(format!("downloaded {}", path.display())),
                Err(error) => self.warn(format!("could not download the attachment: {error:#}")),
            },
            Message::Prompt(prompt) => self.prompt(prompt),
            Message::CreateFormLoaded { generation, result } => {
                if let Some(dialog) = self.create_dialog()
                    && dialog.generation == generation
                {
                    match result {
                        Ok(form) => dialog.form_loaded(form),
                        Err(error) => dialog.error = Some(format!("{error:#}")),
                    }
                }
            }
            Message::CreateOptionsLoaded {
                generation,
                field,
                result,
            } => {
                if let Some(dialog) = self.create_dialog()
                    && dialog.generation == generation
                {
                    match result {
                        Ok(options) => dialog.options_loaded(field, options),
                        Err(error) => dialog.options_failed(field, format!("{error:#}")),
                    }
                }
            }
            Message::CreateServiceOfferingsLoaded { generation, result } => {
                if let Some(dialog) = self.create_dialog()
                    && dialog.generation == generation
                {
                    match result {
                        Ok(pairs) => dialog.service_offerings_loaded(pairs),
                        Err(error) => {
                            dialog.options_failed(CreateField::Service, format!("{error:#}"));
                        }
                    }
                }
            }
            Message::CreateSearchDue {
                generation,
                field,
                text,
            } => self.create_search(generation, field, text),
            Message::CreateDescription(result) => {
                if let Some(dialog) = self.create_dialog() {
                    match result {
                        Ok(text) => dialog.draft.description = text.unwrap_or_default(),
                        Err(error) => dialog.error = Some(format!("{error:#}")),
                    }
                }
            }
            Message::Created {
                kind,
                result,
                notes,
            } => self.created(kind, result, notes),
            Message::ActionDone {
                kind,
                number,
                result,
                notes,
            } => self.action_done(kind, number, result, notes),
            Message::UpdateAvailable(text) | Message::Warning(text) => self.add_warning(text),
        }
    }

    /// Joins an existing warning (e.g. the portal build) instead of replacing it.
    /// Appends to a shown warning instead of replacing it.
    fn add_warning(&mut self, text: String) {
        match &mut self.status {
            Some(Note::Warning(warning)) => {
                warning.push_str("; ");
                warning.push_str(&text);
            }
            _ => self.warn(text),
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if let Some(modal) = self.modal.take() {
            self.modal_key(modal, key);
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.modal = Some(Modal::Help(0)),
            KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => self.focus_next(),
            KeyCode::BackTab | KeyCode::Char('h') | KeyCode::Left => self.focus_previous(),
            KeyCode::Enter => match self.focus {
                Focus::Kinds => self.focus = Focus::List,
                Focus::List => self.focus = Focus::Detail,
                Focus::Detail => {}
            },
            KeyCode::Down | KeyCode::Char('j') => self.navigate(1),
            KeyCode::Up | KeyCode::Char('k') => self.navigate(-1),
            KeyCode::PageDown => self.navigate(self.page() as isize),
            KeyCode::PageUp => self.navigate(-(self.page() as isize)),
            KeyCode::Home => self.navigate(isize::MIN / 2),
            KeyCode::End => self.navigate(isize::MAX / 2),
            KeyCode::Char('r') => {
                self.reload();
                self.info(format!("reloading {}", self.sources[self.kind].label));
            }
            KeyCode::Char('f') => {
                let kind = match self.sources[self.kind].kind {
                    SourceKind::Single(kind) => Some(kind),
                    SourceKind::Mixed
                    | SourceKind::Queue
                    | SourceKind::Generic
                    | SourceKind::Unsupported => None,
                };
                let query = &self.list().query;
                let mixed = matches!(
                    self.sources[self.kind].kind,
                    SourceKind::Mixed | SourceKind::Queue
                );
                if self.sources[self.kind].kind == SourceKind::Queue {
                    self.info("Queue includes all eligible tickets; filtering is unavailable");
                    return;
                }
                let dialog = if self.sources[self.kind].kind == SourceKind::Generic {
                    FilterDialog::for_generic(query)
                } else if kind == Some(TicketKind::Outage) {
                    FilterDialog::for_kind(query, mixed, kind)
                } else {
                    FilterDialog::new(query, mixed)
                };
                self.modal = Some(Modal::Filter(Box::new(dialog)));
            }
            KeyCode::Char('s') => self.open_sort(),
            KeyCode::Char('V') => self.open_columns(),
            KeyCode::Char('/') => {
                if self.sources[self.kind].kind == SourceKind::Queue {
                    self.info("Queue membership is fixed; search is unavailable");
                    return;
                }
                let current = self.list().query.search.clone().unwrap_or_default();
                self.modal = Some(Modal::Search(TextInput::new(&current)));
            }
            KeyCode::Char('u') => self.next_attention(),
            KeyCode::Char('i') => self.open_viewer(),
            KeyCode::Char('o') => self.choose_image_to_open(),
            KeyCode::Char('L') => self.choose_link_to_open(),
            KeyCode::Char('v') => self.toggle_activity_view(),
            KeyCode::Char(']') => self.jump_detail(Anchor::Entry, true),
            KeyCode::Char('[') => self.jump_detail(Anchor::Entry, false),
            KeyCode::Char('}') => self.jump_detail(Anchor::Section, true),
            KeyCode::Char('{') => self.jump_detail(Anchor::Section, false),
            KeyCode::Char('D') => self.choose_attachment(),
            KeyCode::Char('w') => self.start_action(Action::WorkNote),
            KeyCode::Char('M') => self.start_action(Action::RemindMe),
            KeyCode::Char('R') => self.start_action(Action::Reply),
            KeyCode::Char('x') => self.start_action(Action::Resolve),
            KeyCode::Char('c') => self.start_action(Action::Categorize),
            KeyCode::Char('a') => self.start_action(Action::AssignedTo),
            KeyCode::Char('A') => self.start_action(Action::AssignToMe),
            KeyCode::Char('g') => self.start_action(Action::AssignmentGroup),
            KeyCode::Char('W') => self.start_action(Action::Watch),
            KeyCode::Char('n') => self.open_create(),
            KeyCode::Char('T') => self.start_action(Action::CreateTask),
            KeyCode::Char('I') => self.start_action(Action::CreateIncident),
            KeyCode::Char('C') => self.start_action(Action::CreateChange),
            KeyCode::Char('t') => self.start_action(Action::Transition),
            KeyCode::Char('p') => self.start_action(Action::Plan),
            KeyCode::Char('d') => self.start_action(Action::Schedule),
            KeyCode::Char('S') => self.start_action(Action::WorkStart),
            KeyCode::Char('F') => self.start_action(Action::WorkFinish),
            _ => {}
        }
    }

    fn page(&self) -> usize {
        match self.focus {
            Focus::Detail => self.detail_height.max(1),
            _ => self.list_height.max(1),
        }
    }

    fn focus_next(&mut self) {
        self.focus = match self.focus {
            Focus::Kinds => Focus::List,
            Focus::List | Focus::Detail => Focus::Detail,
        };
    }

    fn focus_previous(&mut self) {
        self.focus = match self.focus {
            Focus::Kinds | Focus::List => Focus::Kinds,
            Focus::Detail => Focus::List,
        };
    }

    fn navigate(&mut self, delta: isize) {
        match self.focus {
            Focus::Kinds => {
                let mut target = self
                    .kind
                    .saturating_add_signed(delta)
                    .min(self.sources.len() - 1);
                let direction = delta.signum();
                while self.sources[target].kind == SourceKind::Unsupported {
                    let next = target
                        .saturating_add_signed(direction)
                        .min(self.sources.len() - 1);
                    if next == target {
                        return;
                    }
                    target = next;
                }
                self.switch_kind(target);
            }
            Focus::List => self.move_rows(delta),
            Focus::Detail => self.scroll_detail(delta),
        }
    }

    fn open_sort(&mut self) {
        if self.sources[self.kind].kind == SourceKind::Queue {
            self.info("Queue is ordered oldest first; sorting is unavailable");
            return;
        }
        let sort = self.list().query.sort;
        let columns = self.sort_columns();
        let labels = columns
            .iter()
            .map(|column| {
                if *column == sort.column {
                    let arrow = if sort.descending { "▼" } else { "▲" };
                    format!("{} {arrow} (Enter toggles direction)", column.label())
                } else {
                    column.label().to_owned()
                }
            })
            .collect();
        let current = columns
            .iter()
            .position(|column| *column == sort.column)
            .unwrap_or(0);
        self.modal = Some(Modal::Sort(Picker::single("Sort by", labels, current)));
    }

    fn open_columns(&mut self) {
        let set = ColumnSet::of(match self.sources[self.kind].kind {
            SourceKind::Single(kind) => Some(kind),
            SourceKind::Mixed
            | SourceKind::Queue
            | SourceKind::Generic
            | SourceKind::Unsupported => None,
        });
        let dialog = ColumnDialog::new(set, self.columns.get(set));
        self.modal = Some(Modal::Columns(Box::new(dialog)));
    }

    /// Shows the chosen columns and keeps them in `config.toml`.
    fn apply_columns(&mut self, set: ColumnSet, columns: Vec<ListColumn>) {
        self.columns.set(set, columns);
        // Tests must not write the user's configuration.
        if !cfg!(test)
            && let Err(error) = self.columns.save(set)
        {
            self.warn(format!("{error:#}; the columns apply until you quit"));
        }
    }

    fn sort_columns(&self) -> Vec<Column> {
        let outage = match self.sources[self.kind].kind {
            SourceKind::Single(kind) => kind == TicketKind::Outage,
            SourceKind::Mixed
            | SourceKind::Queue
            | SourceKind::Generic
            | SourceKind::Unsupported => false,
        };
        if outage {
            vec![Column::Number, Column::ShortDescription]
        } else {
            Column::ALL.to_vec()
        }
    }

    fn apply_query(&mut self, query: ListQuery) {
        if self.lists[self.kind].query != query {
            self.lists[self.kind].query = query;
            self.reload();
        }
    }

    /// Handles a key for the open modal; the modal is put back unless it was closed.
    fn modal_key(&mut self, modal: Modal, key: KeyEvent) {
        self.modal = match modal {
            Modal::Help(scroll) => match key.code {
                KeyCode::Esc | KeyCode::Char('q' | '?') | KeyCode::Enter => None,
                code => Some(Modal::Help(scroll_by(scroll, code))),
            },
            Modal::CreateKind(mut picker) => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    if let Some(kind) = KINDS
                        .into_iter()
                        .filter(|kind| kind.supports_create())
                        .nth(index)
                    {
                        let mut dialog = Box::new(CreateDialog::new(kind));
                        self.load_create_form(&mut dialog);
                        Some(Modal::Create(dialog))
                    } else {
                        None
                    }
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::CreateKind(picker)),
            },
            Modal::Message {
                title,
                notes,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => None,
                code => {
                    scroll = scroll_by(scroll, code);
                    Some(Modal::Message {
                        title,
                        notes,
                        scroll,
                    })
                }
            },
            Modal::Search(mut input) => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    let text = input.text.trim();
                    let mut query = self.list().query.clone();
                    query.search = (!text.is_empty()).then(|| text.to_owned());
                    if let Err(error) = query.encode() {
                        self.warn(format!("{error:#}"));
                        Some(Modal::Search(input))
                    } else {
                        self.apply_query(query);
                        None
                    }
                }
                _ => {
                    input.handle(key);
                    Some(Modal::Search(input))
                }
            },
            Modal::Input {
                title,
                mut input,
                reply,
            } => match key.code {
                KeyCode::Esc => {
                    let _ = reply.send(None);
                    None
                }
                KeyCode::Enter => {
                    let _ = reply.send(Some(input.text));
                    None
                }
                _ => {
                    input.handle(key);
                    Some(Modal::Input {
                        title,
                        input,
                        reply,
                    })
                }
            },
            Modal::Create(dialog) => {
                self.create_key(dialog, key);
                return;
            }
            Modal::Sort(mut picker) => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    let column = self.sort_columns()[index];
                    let mut query = self.list().query.clone();
                    query.sort = if query.sort.column == column {
                        Sort {
                            column,
                            descending: !query.sort.descending,
                        }
                    } else {
                        Sort {
                            column,
                            descending: false,
                        }
                    };
                    let changed = self.list().query.sort != query.sort;
                    if changed {
                        self.lists[self.kind].sort_overridden = true;
                    }
                    self.apply_query(query);
                    None
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::Sort(picker)),
            },
            Modal::Columns(mut dialog) => match dialog.handle(key) {
                ColumnOutcome::Apply(columns) => {
                    self.apply_columns(dialog.set, columns);
                    None
                }
                ColumnOutcome::Cancel => None,
                ColumnOutcome::None => Some(Modal::Columns(dialog)),
            },
            Modal::Filter(mut dialog) => match dialog.handle(key) {
                FilterOutcome::Cancel => None,
                FilterOutcome::Apply(_) => {
                    let query = dialog.query();
                    match query.encode() {
                        Ok(_) => {
                            let cleared_state = self.list().query.ticket_type.is_some()
                                && query.ticket_type.is_none()
                                && self.list().query.filters.contains_key(&Column::State);
                            self.apply_query(query);
                            if cleared_state {
                                self.info("State filter cleared for All ticket types");
                            }
                            None
                        }
                        Err(error) => {
                            self.warn(format!("{error:#}"));
                            Some(Modal::Filter(dialog))
                        }
                    }
                }
                FilterOutcome::OpenMulti(column) => {
                    self.modal = Some(Modal::Filter(dialog));
                    self.open_multi(column);
                    return;
                }
                FilterOutcome::MultiQueryChanged(Column::AssignedTo) => {
                    self.modal = Some(Modal::Filter(dialog));
                    self.user_query_changed();
                    return;
                }
                FilterOutcome::MultiQueryChanged(_) | FilterOutcome::None => {
                    Some(Modal::Filter(dialog))
                }
            },
            Modal::Pick { mut picker, reply } => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    let _ = reply.send(Some(index));
                    None
                }
                PickerOutcome::Cancel => {
                    let _ = reply.send(None);
                    None
                }
                _ => Some(Modal::Pick { picker, reply }),
            },
            Modal::Confirm {
                preview,
                prompt,
                mut scroll,
                reply,
            } => match key.code {
                KeyCode::Char('y' | 'Y') => {
                    let _ = reply.send(true);
                    None
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                    let _ = reply.send(false);
                    None
                }
                code => {
                    scroll = scroll_by(scroll, code);
                    Some(Modal::Confirm {
                        preview,
                        prompt,
                        scroll,
                        reply,
                    })
                }
            },
            Modal::Images(viewer) => match key.code {
                KeyCode::Esc | KeyCode::Char('q' | 'i') => {
                    self.clear = true;
                    None
                }
                KeyCode::Char('o') | KeyCode::Enter => {
                    let index = viewer.index;
                    self.modal = Some(Modal::Images(viewer));
                    self.open_image(index);
                    return;
                }
                KeyCode::Right | KeyCode::Char('l' | 'n' | ' ') if viewer.count > 1 => {
                    let next = (viewer.index + 1) % viewer.count;
                    self.modal = Some(Modal::Images(viewer));
                    self.show_image(next);
                    return;
                }
                KeyCode::Left | KeyCode::Char('h' | 'p') if viewer.count > 1 => {
                    let previous = (viewer.index + viewer.count - 1) % viewer.count;
                    self.modal = Some(Modal::Images(viewer));
                    self.show_image(previous);
                    return;
                }
                _ => Some(Modal::Images(viewer)),
            },
            Modal::OpenLink(mut picker, links) => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    self.open_link(&links[index]);
                    None
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::OpenLink(picker, links)),
            },
            Modal::OpenImage(mut picker) => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    self.open_image(index);
                    None
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::OpenImage(picker)),
            },
            Modal::Attachments(mut picker) => match picker.handle(key) {
                PickerOutcome::Accept(Some(index)) => {
                    self.modal = Some(Modal::AttachmentAction {
                        index,
                        picker: Picker::single(
                            "Attachment action",
                            vec!["Open".to_owned(), "Download".to_owned()],
                            0,
                        ),
                    });
                    return;
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::Attachments(picker)),
            },
            Modal::AttachmentAction { index, mut picker } => match picker.handle(key) {
                PickerOutcome::Accept(Some(action)) => {
                    self.attachment_action(index, action == 0);
                    None
                }
                PickerOutcome::Accept(None) | PickerOutcome::Cancel => None,
                _ => Some(Modal::AttachmentAction { index, picker }),
            },
        };
    }
}

fn user_search_hint() -> String {
    format!("type at least {MIN_USER_SEARCH} characters to search active users")
}

fn scroll_by(scroll: usize, code: KeyCode) -> usize {
    match code {
        KeyCode::Down | KeyCode::Char('j') => scroll + 1,
        KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
        KeyCode::PageDown => scroll + 10,
        KeyCode::PageUp => scroll.saturating_sub(10),
        _ => scroll,
    }
}

#[derive(Clone, Copy)]
enum Anchor {
    Section,
    Entry,
}

fn link_label(index: usize, link: &Link) -> String {
    if link.text.is_empty() || link.text == link.url {
        format!("[{}] {}", index + 1, link.url)
    } else {
        format!("[{}] {} — {}", index + 1, link.text, link.url)
    }
}

#[cfg(test)]
mod tests {
    use mockito::{Matcher, Server};
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::*;
    use spc_core::credentials::LoginProfile;
    use spc_core::ticket::Related;

    fn key(code: KeyCode) -> Message {
        Message::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn rows(from: usize, count: usize) -> String {
        let rows: Vec<String> = (from..from + count)
            .map(|n| format!(r#"{{"number":"INC{n:07}","short_description":"Row {n}"}}"#))
            .collect();
        format!(r#"{{"result":[{}]}}"#, rows.join(","))
    }

    fn app(server: &Server) -> (App, UnboundedReceiver<Message>) {
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let client = Arc::new(ServiceNowClient::new(&profile).unwrap());
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_sys_id":"0123456789abcdef0123456789abcdef"}"#).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        (App::new(client, tx, &user, None), rx)
    }

    #[tokio::test]
    async fn column_dialog_applies_on_enter_and_cancels_on_escape() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        let initial = app.columns.clone();
        app.handle(key(KeyCode::Char('V')));
        assert!(matches!(app.modal, Some(Modal::Columns(_))));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Char(' ')));
        app.handle(key(KeyCode::Esc));
        assert_eq!(app.columns, initial);

        app.handle(key(KeyCode::Char('V')));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Char(' ')));
        app.handle(key(KeyCode::Enter));
        assert!(!app.columns.tickets.contains(&ListColumn::Type));
        assert_eq!(app.columns.outages, initial.outages);
        assert!(app.modal.is_none());

        app.kind = kind_index(TicketKind::Outage);
        app.handle(key(KeyCode::Char('V')));
        let Some(Modal::Columns(dialog)) = &app.modal else {
            panic!("missing column dialog");
        };
        assert_eq!(dialog.set, ColumnSet::Outages);
    }

    #[tokio::test]
    async fn attachment_key_opens_attachment_and_action_pickers() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        let ticket: Ticket = serde_json::from_str(r#"{"number":"INC001"}"#).unwrap();
        app.detail = Some(DetailView {
            kind: TicketKind::Incident,
            number: ticket.number.clone(),
            content: Some(Box::new(Detail {
                kind: TicketKind::Incident,
                ticket,
                activity: Vec::new(),
                attachments: vec![Attachment {
                    sys_id: "abc123".into(),
                    file_name: "report.pdf".into(),
                    content_type: "application/pdf".into(),
                }],
                images: Vec::new(),
                related: Related::default(),
                next_states: None,
                warnings: Vec::new(),
                attention: None,
            })),
            error: None,
            loading: false,
            scroll: 0,
            cache: None,
        });

        app.handle(key(KeyCode::Char('D')));
        assert!(matches!(app.modal, Some(Modal::Attachments(_))));

        app.handle(key(KeyCode::Enter));
        assert!(matches!(
            app.modal,
            Some(Modal::AttachmentAction { index: 0, .. })
        ));
    }

    /// Handles messages until `done` holds.
    async fn pump(app: &mut App, rx: &mut UnboundedReceiver<Message>, done: impl Fn(&App) -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done(app) {
                let message = rx.recv().await.expect("channel open");
                app.handle(message);
            }
        })
        .await
        .expect("condition reached in time");
    }

    fn page(server: &mut Server, query: &str, offset: &str, body: String) -> mockito::Mock {
        server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), query.into()),
                Matcher::UrlEncoded("sysparm_offset".into(), offset.into()),
                Matcher::UrlEncoded("sysparm_limit".into(), "50".into()),
            ]))
            .with_body(body)
    }

    fn queue_entry(
        kind: TicketKind,
        number: &str,
        sys_id: &str,
        attention: Attention,
    ) -> QueueEntry {
        let mut summary: TicketSummary = serde_json::from_value(serde_json::json!({
            "number": number,
            "short_description": number,
        }))
        .unwrap();
        summary.tracking.sys_id = sys_id.into();
        QueueEntry {
            ticket: ListedTicket::from_summary(kind, summary),
            attention,
        }
    }

    #[tokio::test]
    async fn detail_keys_jump_between_entries_and_sections_toggle_view_and_pick_links() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        let ticket: Ticket = serde_json::from_str(
            r#"{"number":"INC0000001","short_description":"Mail",
                "description":"See https://x.invalid/a and https://x.invalid/b"}"#,
        )
        .unwrap();
        let activity = spc_core::activity::parse_journal(
            "10.12.2026 15:57:13 - Tech (Additional comments)\nOne\n\n\
             10.12.2026 15:58:13 - Tech (Work notes)\nTwo\n",
        );
        let content = Detail {
            kind: TicketKind::Incident,
            ticket,
            activity,
            attachments: Vec::new(),
            images: Vec::new(),
            related: Related::default(),
            next_states: None,
            warnings: Vec::new(),
            attention: None,
        };
        let rendered = super::super::detail::render(&content, app.activity_view, 60, false);
        let entries = rendered.entries.clone();
        let sections = rendered.sections.clone();
        assert_eq!(entries.len(), 2);
        app.detail_height = 1;
        app.detail = Some(DetailView {
            kind: TicketKind::Incident,
            number: "INC0000001".into(),
            content: Some(Box::new(content)),
            error: None,
            loading: false,
            scroll: 0,
            cache: Some((60, app.activity_view, rendered)),
        });

        app.handle(key(KeyCode::Char(']')));
        assert_eq!(app.detail.as_ref().unwrap().scroll, entries[0]);
        assert_eq!(app.focus, Focus::Detail);
        app.handle(key(KeyCode::Char(']')));
        assert_eq!(app.detail.as_ref().unwrap().scroll, entries[1]);
        app.handle(key(KeyCode::Char('[')));
        assert_eq!(app.detail.as_ref().unwrap().scroll, entries[0]);
        app.handle(key(KeyCode::Char('{')));
        let previous = *sections
            .iter()
            .rev()
            .find(|&&line| line < entries[0])
            .unwrap();
        assert_eq!(app.detail.as_ref().unwrap().scroll, previous);

        app.handle(key(KeyCode::Char('L')));
        let Some(Modal::OpenLink(_, links)) = &app.modal else {
            panic!("link picker expected");
        };
        assert_eq!(links.len(), 2);
        assert_eq!(links[1].url, "https://x.invalid/b");
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        app.handle(key(KeyCode::Char('v')));
        assert_eq!(app.activity_view, ActivityView::Full);
        assert!(app.detail.as_ref().unwrap().cache.is_none());
    }

    #[tokio::test]
    async fn work_note_runs_through_editor_and_confirm_modal() {
        const SYS_ID: &str = "0123456789abcdef0123456789abcdef";
        let mut server = Server::new_async().await;
        let _list = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "0".into()))
            .with_body(rows(0, 1))
            .create_async()
            .await;
        let _ticket = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "number=INC0000000".into(),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{SYS_ID}","number":"INC0000000"}}]}}"#
            ))
            .create_async()
            .await;
        let _activity = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":{{"stream":{{"sys_id":"{SYS_ID}","entries":[]}}}}}}"#
            ))
            .create_async()
            .await;
        let patch = server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/incident/{SYS_ID}").as_str(),
            )
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(
                serde_json::json!({ "work_notes": "Checked" }),
            ))
            .with_body(r#"{"result":{"number":"INC0000000"}}"#)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        app.start();
        pump(&mut app, &mut rx, |app| app.list().rows.len() == 1).await;

        app.handle(key(KeyCode::Char('w')));
        assert!(app.action.is_some());
        pump(&mut app, &mut rx, |app| app.compose.is_some()).await;
        let compose = app.take_compose().unwrap();
        assert!(
            compose
                .header
                .get("purpose")
                .is_some_and(|purpose| purpose.contains("Work note"))
        );
        compose.reply.send(Ok(Some("Checked".into()))).unwrap();

        pump(&mut app, &mut rx, |app| {
            matches!(app.modal, Some(Modal::Confirm { .. }))
        })
        .await;
        app.handle(key(KeyCode::Char('w')));
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        app.handle(key(KeyCode::Char('y')));
        pump(&mut app, &mut rx, |app| app.action.is_none()).await;

        assert_eq!(
            app.status,
            Some(Note::Info("Added work note to INC0000000.".into()))
        );
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn loads_next_page_near_the_end_and_reloads_on_sort() {
        let mut server = Server::new_async().await;
        let first = page(
            &mut server,
            "active=true^ORDERBYDESCnumber",
            "0",
            rows(0, 50),
        )
        .create_async()
        .await;
        let second = page(
            &mut server,
            "active=true^ORDERBYDESCnumber",
            "50",
            rows(50, 3),
        )
        .create_async()
        .await;
        let sorted = page(&mut server, "active=true^ORDERBYstate", "0", rows(0, 1))
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);

        app.start();
        pump(&mut app, &mut rx, |app| app.list().rows.len() == 50).await;
        assert_eq!(app.list().table.selected(), Some(0));
        assert!(!app.list().exhausted);

        app.handle(key(KeyCode::End));
        pump(&mut app, &mut rx, |app| app.list().rows.len() == 53).await;
        assert!(app.list().exhausted);
        assert_eq!(
            app.list().rows[52].ticket().unwrap().summary.number,
            "INC0000052"
        );

        app.handle(key(KeyCode::Char('s')));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        pump(&mut app, &mut rx, |app| {
            !app.list().loading && app.list().rows.len() == 1
        })
        .await;

        first.assert_async().await;
        second.assert_async().await;
        sorted.assert_async().await;
    }

    #[tokio::test]
    async fn outage_sorting_only_offers_supported_columns() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        app.kind = kind_index(TicketKind::Outage);

        assert_eq!(
            app.sort_columns(),
            [Column::Number, Column::ShortDescription]
        );
    }

    #[tokio::test]
    async fn queue_load_is_complete_preserves_selection_and_does_not_open_details() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        let index = KINDS.len();
        app.kind = index;
        app.lists[index].generation = 1;
        app.lists[index].loading = true;
        app.handle(Message::QueueLoaded {
            index,
            generation: 1,
            result: Ok(vec![
                queue_entry(
                    TicketKind::Incident,
                    "INC0000001",
                    "11111111111111111111111111111111",
                    Attention::Updated,
                ),
                queue_entry(
                    TicketKind::Change,
                    "CHG0000002",
                    "22222222222222222222222222222222",
                    Attention::Reply,
                ),
            ]),
        });
        assert_eq!(app.list().rows.len(), 2);
        assert!(app.list().exhausted);
        assert_eq!(app.list().table.selected(), None);
        assert!(app.detail.is_none());
        assert_eq!(
            app.row_attention(index, 0, &app.list().rows[0]),
            Some(Attention::Updated)
        );
        assert!(!needs_more(
            Some(1),
            app.list().rows.len(),
            false,
            app.list().exhausted
        ));

        app.lists[index].table.select(Some(1));
        app.lists[index].generation = 2;
        app.lists[index].loading = true;
        app.handle(Message::QueueLoaded {
            index,
            generation: 2,
            result: Ok(vec![
                queue_entry(
                    TicketKind::Change,
                    "CHG0000002",
                    "22222222222222222222222222222222",
                    Attention::Reply,
                ),
                queue_entry(
                    TicketKind::Incident,
                    "INC0000001",
                    "11111111111111111111111111111111",
                    Attention::Updated,
                ),
            ]),
        });
        assert_eq!(app.list().table.selected(), Some(0));
        assert_eq!(app.list().selected().unwrap().summary.number, "CHG0000002");
        assert!(app.detail.is_none());

        app.handle(Message::QueueLoaded {
            index,
            generation: 1,
            result: Ok(vec![queue_entry(
                TicketKind::Problem,
                "PRB0000003",
                "33333333333333333333333333333333",
                Attention::New,
            )]),
        });
        assert_eq!(app.list().rows.len(), 2);
        assert_eq!(app.list().table.selected(), Some(0));

        app.handle(key(KeyCode::Char('f')));
        assert!(app.modal.is_none());
        assert!(matches!(app.status, Some(Note::Info(_))));
        app.handle(key(KeyCode::Char('s')));
        assert!(matches!(app.status, Some(Note::Info(_))));
        app.handle(key(KeyCode::Char('/')));
        assert!(app.modal.is_none());
    }

    #[tokio::test]
    async fn queue_refresh_without_selected_ticket_keeps_order_and_opens_nothing() {
        let server = Server::new_async().await;
        let (mut app, mut rx) = app(&server);
        let index = KINDS.len();
        app.kind = index;
        app.lists[index].generation = 1;
        app.handle(Message::QueueLoaded {
            index,
            generation: 1,
            result: Ok(vec![
                queue_entry(
                    TicketKind::Incident,
                    "INC0000001",
                    "11111111111111111111111111111111",
                    Attention::Updated,
                ),
                queue_entry(
                    TicketKind::Change,
                    "CHG0000002",
                    "22222222222222222222222222222222",
                    Attention::Updated,
                ),
                queue_entry(
                    TicketKind::UniBeCase,
                    "UniBe0003",
                    "33333333333333333333333333333333",
                    Attention::Reply,
                ),
            ]),
        });
        assert_eq!(app.list().table.selected(), None);
        assert!(app.detail.is_none());

        // The user opened the oldest Updated ticket, which then leaves the queue.
        app.lists[index].table.select(Some(0));
        app.detail = Some(DetailView {
            kind: TicketKind::Incident,
            number: "INC0000001".into(),
            content: None,
            error: None,
            loading: false,
            scroll: 0,
            cache: None,
        });
        app.lists[index].generation = 2;
        app.handle(Message::QueueLoaded {
            index,
            generation: 2,
            result: Ok(vec![
                queue_entry(
                    TicketKind::Change,
                    "CHG0000002",
                    "22222222222222222222222222222222",
                    Attention::Updated,
                ),
                queue_entry(
                    TicketKind::UniBeCase,
                    "UniBe0003",
                    "33333333333333333333333333333333",
                    Attention::Reply,
                ),
            ]),
        });

        let rows: Vec<_> = app
            .list()
            .rows
            .iter()
            .map(|row| row.ticket().unwrap())
            .map(|row| (row.kind, row.summary.number.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (TicketKind::Change, "CHG0000002"),
                (TicketKind::UniBeCase, "UniBe0003")
            ]
        );
        assert_eq!(app.list().table.selected(), None);
        assert!(app.detail.is_none());
        tokio::time::sleep(DETAIL_DELAY * 2).await;
        while let Ok(message) = rx.try_recv() {
            assert!(
                !matches!(
                    message,
                    Message::DetailDue { .. } | Message::DetailLoaded { .. }
                ),
                "queue refresh must not open the next ticket"
            );
        }
    }

    #[tokio::test]
    async fn mixed_source_loads_and_keeps_stale_pages_out() {
        let mut server = Server::new_async().await;
        let task = server
            .mock("GET", "/api/now/v2/table/task")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "active=true^ORDERBYsys_class_name^ORDERBYDESCnumber^ORDERBYsys_id".into(),
            ))
            .with_body(r#"{"result":[{"sys_class_name":{"value":"incident","display_value":"Incident"},"number":{"value":"INC0000000","display_value":"INC0000000"}},{"sys_class_name":{"value":"sn_customerservice_unibe_case","display_value":"UniBe0001"},"number":{"value":"UniBe0001","display_value":"UniBe0001"}}]}"#)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        app.handle(Message::MyListsLoaded(Ok(vec![
            SavedList {
                sys_id: String::new(),
                title: "Assigned".into(),
                table: "task".into(),
                condition: "active=true^GROUPBYsys_class_name".into(),
                fixed_query: String::new(),
            },
            SavedList {
                sys_id: String::new(),
                title: "Requests".into(),
                table: "sc_req_item".into(),
                condition: String::new(),
                fixed_query: String::new(),
            },
        ])));
        assert_eq!(app.sources.len(), BUILTIN_SOURCE_COUNT + 2);
        assert_eq!(
            app.sources[BUILTIN_SOURCE_COUNT + 1].kind,
            SourceKind::Generic
        );
        app.switch_kind(BUILTIN_SOURCE_COUNT);
        assert_eq!(app.sources[app.kind].kind, SourceKind::Mixed);
        pump(&mut app, &mut rx, |app| app.list().rows.len() == 2).await;
        assert_eq!(
            app.list().rows[0].ticket().unwrap().summary.number,
            "INC0000000"
        );
        app.select_row(1);
        assert_eq!(app.detail.as_ref().unwrap().kind, TicketKind::UniBeCase);
        app.list_loaded(
            BUILTIN_SOURCE_COUNT,
            0,
            0,
            Ok(vec![
                ListedTicket::from_summary(
                    TicketKind::Incident,
                    TicketSummary {
                        number: "INC-stale".into(),
                        ..TicketSummary::default()
                    },
                )
                .into(),
            ]),
        );
        assert_eq!(app.list().rows.len(), 2);
        app.handle(key(KeyCode::Char('f')));
        app.open_multi(Column::State);
        task.assert_async().await;
    }

    #[tokio::test]
    async fn generic_source_opens_read_only_details() {
        let mut server = Server::new_async().await;
        let metadata = server.mock("GET", "/api/now/ui/meta/sysapproval_approver")
            .with_body(r#"{"result":{"columns":{"sys_id":{"cansort":true},"state":{"cansort":true,"filterable":true,"cangroup":true,"choices":[{"value":"requested","label":"Requested"}]},"sysapproval":{"cansort":true}}}}"#)
            .expect(2)
            .create_async().await;
        let page = server.mock("GET", "/api/now/v2/table/sysapproval_approver")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[{"sys_id":"0123456789abcdef0123456789abcdef","state":{"value":"requested","display_value":"Requested"},"sysapproval":{"value":"abc","display_value":"CHG001"}}]}"#)
            .create_async().await;
        let detail = server.mock("GET", "/api/now/v2/table/sysapproval_approver/0123456789abcdef0123456789abcdef")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"sys_id":"0123456789abcdef0123456789abcdef","state":"Requested","comments":"Details"}}"#)
            .create_async().await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        app.handle(Message::MyListsLoaded(Ok(vec![SavedList {
            sys_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            title: "Approvals".into(),
            table: "sysapproval_approver".into(),
            condition: "GROUPBYstate".into(),
            fixed_query: String::new(),
        }])));
        app.switch_kind(BUILTIN_SOURCE_COUNT);
        pump(&mut app, &mut rx, |app| {
            app.generic_detail
                .as_ref()
                .is_some_and(|view| view.record.is_some())
        })
        .await;
        assert_eq!(
            app.generic_detail
                .as_ref()
                .unwrap()
                .record
                .as_ref()
                .unwrap()
                .values["comments"],
            "Details"
        );
        assert!(app.detail.is_none());
        app.handle(key(KeyCode::Char('w')));
        assert_eq!(
            app.status,
            Some(Note::Warning("this record is read-only in spc".into()))
        );
        app.handle(key(KeyCode::Char('n')));
        assert!(app.modal.is_none());
        app.handle(key(KeyCode::Char('f')));
        app.open_multi(Column::State);
        pump(&mut app, &mut rx, |app| {
            matches!(&app.modal, Some(Modal::Filter(dialog)) if dialog.multi.as_ref().is_some_and(|(_, picker)| !picker.loading))
        })
        .await;
        assert!(
            app.multi_picker(Column::State)
                .unwrap()
                .rows()
                .iter()
                .any(|(item, _)| item.label == "Requested")
        );
        metadata.assert_async().await;
        page.assert_async().await;
        detail.assert_async().await;
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn mixed_row_action_uses_its_own_table() {
        let mut server = Server::new_async().await;
        let case = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::UrlEncoded("sysparm_query".into(), "number=UniBe0001".into()))
            .with_body(r#"{"result":[{"sys_id":"0123456789abcdef0123456789abcdef","number":"UniBe0001"}]}"#)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        let saved = SavedList {
            sys_id: String::new(),
            title: "Assigned".into(),
            table: "task".into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        app.sources.push(Source::from_saved(saved.clone()));
        app.lists.push(TicketList::new(Some(&saved)));
        app.kind = BUILTIN_SOURCE_COUNT;
        app.lists[BUILTIN_SOURCE_COUNT].rows.push(
            ListedTicket::from_summary(
                TicketKind::UniBeCase,
                TicketSummary {
                    number: "UniBe0001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[BUILTIN_SOURCE_COUNT].table.select(Some(0));
        app.start_action(Action::WorkNote);
        pump(&mut app, &mut rx, |app| app.compose.is_some()).await;
        case.assert_async().await;
        app.take_compose().unwrap().reply.send(Ok(None)).unwrap();
        pump(&mut app, &mut rx, |app| app.action.is_none()).await;
    }

    #[tokio::test]
    async fn returning_to_all_clears_state_filter_with_notice() {
        use super::super::filter::Row as FilterRow;
        use spc_core::query::{Filter, MultiFilter};

        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        let saved = SavedList {
            sys_id: String::new(),
            title: "Assigned".into(),
            table: "task".into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        app.sources.push(Source::from_saved(saved.clone()));
        app.lists.push(TicketList::new(Some(&saved)));
        app.kind = BUILTIN_SOURCE_COUNT;
        app.lists[BUILTIN_SOURCE_COUNT].query.ticket_type = Some(TicketKind::Incident);
        app.lists[BUILTIN_SOURCE_COUNT].query.set_filter(
            Column::State,
            Filter::Multi(MultiFilter {
                values: vec![spc_core::query::Selection {
                    value: "1".into(),
                    label: "New".into(),
                }],
                include_empty: false,
            }),
        );
        app.handle(key(KeyCode::Char('f')));
        if let Some(Modal::Filter(dialog)) = &mut app.modal {
            dialog.cursor = dialog
                .rows()
                .iter()
                .position(|row| *row == FilterRow::TicketType)
                .unwrap();
        } else {
            panic!("expected filter dialog");
        }
        for _ in 0..6 {
            app.handle(key(KeyCode::Enter));
        }
        app.handle(key(KeyCode::Char('a')));
        assert_eq!(app.list().query.ticket_type, None);
        assert!(!app.list().query.filters.contains_key(&Column::State));
        assert_eq!(
            app.status,
            Some(Note::Info(
                "State filter cleared for All ticket types".into()
            ))
        );
    }

    #[test]
    fn prefetches_near_the_end_once() {
        assert!(!needs_more(Some(10), 50, false, false));
        assert!(needs_more(Some(45), 50, false, false));
        assert!(needs_more(Some(49), 50, false, false));
        assert!(!needs_more(Some(49), 50, true, false));
        assert!(!needs_more(Some(49), 50, false, true));
        assert!(!needs_more(None, 0, false, false));
    }

    #[tokio::test]
    async fn task_rows_ignore_unsupported_actions() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        for (kind, number) in [
            (TicketKind::IncidentTask, "TASK001"),
            (TicketKind::ChangeTask, "CTASK001"),
        ] {
            app.kind = kind_index(kind);
            app.lists[app.kind].rows.push(
                ListedTicket::from_summary(
                    kind,
                    TicketSummary {
                        number: number.into(),
                        ..TicketSummary::default()
                    },
                )
                .into(),
            );
            app.lists[app.kind].table.select(Some(0));
            app.status = Some(Note::Info("unchanged".into()));
            for code in ['R', 'c', 'I', 'T', 'C', 't'] {
                app.handle(key(KeyCode::Char(code)));
                assert_eq!(app.status, Some(Note::Info("unchanged".into())));
                assert!(app.action.is_none() && app.modal.is_none());
            }
        }
    }

    #[tokio::test]
    async fn missing_and_unsupported_targets_are_noops_even_while_busy() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        app.status = Some(Note::Info("unchanged".into()));
        app.action = Some("another action".into());
        app.handle(key(KeyCode::Char('w')));
        assert_eq!(app.status, Some(Note::Info("unchanged".into())));
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Incident,
                TicketSummary {
                    number: "INC001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        app.handle(key(KeyCode::Char('t')));
        assert_eq!(app.status, Some(Note::Info("unchanged".into())));
        app.handle(key(KeyCode::Char('w')));
        assert_eq!(
            app.status,
            Some(Note::Warning(
                "wait until “another action” has finished".into()
            ))
        );
    }

    #[tokio::test]
    async fn create_picker_is_available_without_selection_and_can_be_cancelled() {
        let server = Server::new_async().await;
        let (mut app, mut rx) = app(&server);
        for index in 0..app.sources.len() {
            app.kind = index;
            app.handle(key(KeyCode::Char('n')));
            let Some(Modal::CreateKind(picker)) = &app.modal else {
                panic!("expected create picker");
            };
            let labels: Vec<_> = picker
                .rows()
                .iter()
                .map(|(item, _)| item.label.as_str())
                .collect();
            assert_eq!(labels, ["New incident", "New UniBe case", "New change"]);
            app.handle(key(KeyCode::Esc));
            assert!(app.modal.is_none());
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn problem_rows_ignore_every_action() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        app.kind = kind_index(TicketKind::Problem);
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Problem,
                TicketSummary {
                    number: "PRB001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        app.status = Some(Note::Info("unchanged".into()));
        for code in [
            'w', 'M', 'R', 'x', 'c', 'g', 'a', 'A', 'W', 'T', 'I', 'C', 't', 'S', 'p', 'd',
        ] {
            app.handle(key(KeyCode::Char(code)));
            assert_eq!(app.status, Some(Note::Info("unchanged".into())), "{code}");
            assert!(app.action.is_none() && app.modal.is_none(), "{code}");
        }
        app.handle(key(KeyCode::Char('n')));
        assert!(matches!(app.modal, Some(Modal::CreateKind(_))));
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[tokio::test]
    async fn reminder_key_asks_for_time_and_can_be_cancelled() {
        let mut server = Server::new_async().await;
        let _ticket = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(mockito::Matcher::Any)
            .with_body(
                r#"{"result":[{"sys_id":"abc123","number":"INC001","short_description":"Broken"}]}"#,
            )
            .create_async()
            .await;
        let patch = server
            .mock("PATCH", mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        app.kind = kind_index(TicketKind::Incident);
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Incident,
                TicketSummary {
                    number: "INC001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        app.handle(key(KeyCode::Char('M')));
        pump(&mut app, &mut rx, |app| {
            matches!(app.modal, Some(Modal::Input { .. }))
        })
        .await;
        app.handle(key(KeyCode::Esc));
        pump(&mut app, &mut rx, |app| app.action.is_none()).await;
        assert_eq!(app.status, Some(Note::Info("Cancelled.".into())));
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn outage_rows_ignore_every_action() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        app.kind = kind_index(TicketKind::Outage);
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Outage,
                TicketSummary {
                    number: "OUT0001072".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        app.status = Some(Note::Info("unchanged".into()));
        for code in [
            'w', 'M', 'R', 'x', 'c', 'g', 'a', 'A', 'W', 'T', 'I', 'C', 't', 'S', 'p', 'd',
        ] {
            app.handle(key(KeyCode::Char(code)));
            assert_eq!(app.status, Some(Note::Info("unchanged".into())), "{code}");
            assert!(app.action.is_none() && app.modal.is_none(), "{code}");
        }
        app.handle(key(KeyCode::Char('n')));
        assert!(matches!(app.modal, Some(Modal::CreateKind(_))));
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[tokio::test]
    async fn change_rows_ignore_unsupported_actions_and_others_ignore_change_actions() {
        let server = Server::new_async().await;
        let (mut app, _rx) = app(&server);
        app.kind = kind_index(TicketKind::Change);
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Change,
                TicketSummary {
                    number: "CHG001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        app.status = Some(Note::Info("unchanged".into()));
        for code in ['R', 'c', 'x', 'C'] {
            app.handle(key(KeyCode::Char(code)));
            assert_eq!(app.status, Some(Note::Info("unchanged".into())));
            assert!(app.action.is_none() && app.modal.is_none());
        }

        app.kind = kind_index(TicketKind::Incident);
        app.lists[app.kind].rows.push(
            ListedTicket::from_summary(
                TicketKind::Incident,
                TicketSummary {
                    number: "INC001".into(),
                    ..TicketSummary::default()
                },
            )
            .into(),
        );
        app.lists[app.kind].table.select(Some(0));
        for code in ['t', 'p', 'd', 'S', 'F'] {
            app.handle(key(KeyCode::Char(code)));
            assert_eq!(app.status, Some(Note::Info("unchanged".into())));
            assert!(app.action.is_none() && app.modal.is_none());
        }
    }

    #[test]
    fn kind_labels_are_capitalized() {
        assert_eq!(kind_label(TicketKind::Incident), "Incidents");
        assert_eq!(kind_label(TicketKind::UniBeCase), "UniBe cases");
    }

    #[tokio::test]
    async fn create_dialog_previews_and_only_posts_after_yes_then_selects_the_ticket() {
        use spc_core::creation::tests::{CASE_FORM, INCIDENT_FORM, id};
        let mut server = Server::new_async().await;
        let _incidents = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_body(rows(0, 1))
            .create_async()
            .await;
        let _cases = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[{"number":"UniBe0000041"},{"number":"UniBe0000042"}]}"#)
            .create_async()
            .await;
        for (table, form) in [
            ("incident", INCIDENT_FORM),
            ("sn_customerservice_unibe_case", CASE_FORM),
        ] {
            server
                .mock("GET", "/api/now/sp/page")
                .match_query(Matcher::UrlEncoded("table".into(), table.into()))
                .with_body(form)
                .create_async()
                .await;
        }
        let _groups = server
            .mock("GET", "/api/now/v2/table/sys_user_group")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Desk"}}]}}"#,
                id(6)
            ))
            .create_async()
            .await;
        let post = server
            .mock("POST", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Jam",
                "u_description_html": "<p>Paper jam</p>\n",
                "contact_type": "web",
                "assignment_group": id(6),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"UniBe0000042"}}}}"#,
                id(9)
            ))
            .expect(1)
            .create_async()
            .await;
        let (mut app, mut rx) = app(&server);
        app.start();
        pump(&mut app, &mut rx, |app| app.list().rows.len() == 1).await;

        app.handle(key(KeyCode::Char('n')));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        pump(&mut app, &mut rx, |app| match &app.modal {
            Some(Modal::Create(dialog)) => {
                dialog.form.as_ref().map(|form| form.kind) == Some(TicketKind::UniBeCase)
            }
            _ => false,
        })
        .await;
        let rows = app.create_dialog().unwrap().rows();
        let row_of = |field| {
            rows.iter()
                .position(|row| *row == super::super::create::Row::Field(field))
                .unwrap()
        };
        let (short, group) = (
            row_of(CreateField::ShortDescription),
            row_of(CreateField::AssignmentGroup),
        );
        app.handle(key(KeyCode::Up));
        for _ in 0..short {
            app.handle(key(KeyCode::Down));
        }
        app.handle(key(KeyCode::Enter));
        for c in "Jam".chars() {
            app.handle(key(KeyCode::Char(c)));
        }
        app.handle(key(KeyCode::Enter));
        app.create_dialog().unwrap().draft.description = "Paper jam".into();
        for _ in short..group {
            app.handle(key(KeyCode::Down));
        }
        app.handle(key(KeyCode::Enter));
        pump(&mut app, &mut rx, |app| match &app.modal {
            Some(Modal::Create(dialog)) => {
                dialog.picker.as_ref().is_some_and(|p| !p.picker.loading)
            }
            _ => false,
        })
        .await;
        // "Automatic (from service)" is preselected; pick the explicit group below it.
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        for _ in group..rows.len() {
            app.handle(key(KeyCode::Down));
        }

        for answer in ['n', 'y'] {
            app.handle(key(KeyCode::Enter));
            assert!(app.action.is_some());
            pump(&mut app, &mut rx, |app| {
                matches!(app.modal, Some(Modal::Confirm { .. }))
            })
            .await;
            let Some(Modal::Confirm { preview, .. }) = &app.modal else {
                unreachable!()
            };
            for expected in [
                "New UniBe case:",
                "Short description: Jam",
                "│ Paper jam",
                "Channel: Web",
                "Assignment group: Desk",
            ] {
                assert!(
                    preview.contains(expected),
                    "{expected} missing in\n{preview}"
                );
            }
            app.handle(key(KeyCode::Char(answer)));
            pump(&mut app, &mut rx, |app| app.action.is_none()).await;
            if answer == 'n' {
                assert!(matches!(app.modal, Some(Modal::Create(_))));
                assert!(!post.matched_async().await);
            }
        }
        post.assert_async().await;
        assert!(app.modal.is_none());
        assert_eq!(
            app.status,
            Some(Note::Info("Created UniBe case UniBe0000042.".into()))
        );
        pump(&mut app, &mut rx, |app| {
            app.list()
                .selected()
                .is_some_and(|row| row.summary.number == "UniBe0000042")
        })
        .await;
        assert_eq!(app.kind, kind_index(TicketKind::UniBeCase));
    }
}
