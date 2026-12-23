use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use comfy_table::{
    Attribute, Cell, Color, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED,
};
use serde::Serialize;
use url::Url;

use crate::actions::{
    self, Interaction, WatchRequest, load_activity, load_images, load_related, load_watchers,
};
use crate::activity::{ActivityEntry, ActivityView, activity_document};
use crate::attachments::{self, Attachment};
use crate::attention::{self, Attention};
use crate::change::{PlanField, WorkTime};
use crate::client::ServiceNowClient;
use crate::creation::CreateField;
use crate::credentials::KeyringCredentialStore;
use crate::description::description_markdown;
use crate::editor;
use crate::images::{
    self, ImageRef, description_markers, link_inline_images, render_in_terminal,
    terminal_graphics_supported,
};
use crate::journal::JournalKind;
use crate::list_filter::ListOptions;
use crate::markdown::{self, Document, Rendered};
use crate::query::{Column, Sort};
use crate::seen::Seen;
use crate::ticket::{
    ListRequest, Reference, Related, Ticket, TicketKind, TicketSummary, Tracking, normalize_number,
};
use crate::watchers::{WatchOp, WatcherList, display_list};

#[derive(Debug, Subcommand)]
pub enum TicketAction {
    /// List active tickets, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single ticket
    Show(ShowArgs),
    /// List images of a ticket and open one in the browser
    Images(ImagesArgs),
    /// List, download, or open attachments of a ticket
    Attachments(AttachmentsArgs),
    /// Change the assignment group of a ticket
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person a ticket is assigned to
    AssignedTo(AssignedToArgs),
    /// Add yourself or someone else to the watch list or work notes list
    Watch(WatchArgs),
    /// Remove yourself or someone else from the watch list or work notes list
    Unwatch(WatchArgs),
    /// Change service, service offering, and assignment group in one update
    Categorize(CategorizeArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
    /// Add a reminder work note and open a calendar event
    RemindMe(RemindMeArgs),
    /// Add an additional comment that is sent to the customer (opens $VISUAL/$EDITOR)
    Reply(ReplyArgs),
    /// Resolve a ticket with a resolution code and notes
    Resolve(ResolveArgs),
    /// Create a ticket (asks for missing values; always shows a preview)
    Create(CreateArgs),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

/// `spc incident`: the shared actions plus creating tasks.
#[derive(Debug, Args)]
pub struct IncidentCommand {
    #[command(subcommand)]
    pub action: IncidentAction,
}

#[derive(Debug, Subcommand)]
pub enum IncidentAction {
    #[command(flatten)]
    Ticket(TicketAction),
    /// Create a task of an incident for another group (always shows a preview)
    CreateTask(CreateTaskArgs),
    /// Create a change prefilled from an incident and linked to it
    CreateChange(CreateChangeFromArgs),
}

impl IncidentCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.action {
            IncidentAction::Ticket(action) => action.run(TicketKind::Incident).await,
            IncidentAction::CreateTask(args) => {
                args.task.run(TicketKind::Incident, &args.number).await
            }
            IncidentAction::CreateChange(args) => args.run(TicketKind::Incident).await,
        }
    }
}

/// `spc case`: the shared actions plus creating the linked incident.
#[derive(Debug, Args)]
pub struct CaseCommand {
    #[command(subcommand)]
    pub action: CaseAction,
}

#[derive(Debug, Subcommand)]
pub enum CaseAction {
    #[command(flatten)]
    Ticket(TicketAction),
    /// Create an incident prefilled from a case and link the case to it
    CreateIncident(CreateIncidentArgs),
    /// Create a change prefilled from a case and link the case to it
    CreateChange(CreateChangeFromArgs),
}

impl CaseCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.action {
            CaseAction::Ticket(action) => action.run(TicketKind::UniBeCase).await,
            CaseAction::CreateIncident(args) => args.run().await,
            CaseAction::CreateChange(args) => args.run(TicketKind::UniBeCase).await,
        }
    }
}

/// `spc change`: the change process actions.
#[derive(Debug, Args)]
pub struct ChangeCommand {
    #[command(subcommand)]
    pub action: ChangeAction,
}

#[derive(Debug, Subcommand)]
pub enum ChangeAction {
    /// List active changes, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single change, its plans, and its next possible states
    Show(ShowArgs),
    /// Create a change (asks for missing values; always shows a preview)
    Create(CreateChangeArgs),
    /// Move a change to its next state (closing asks for a close code and notes)
    Transition(TransitionArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
    /// Add a reminder work note and open a calendar event
    RemindMe(RemindMeArgs),
    /// Change the assignment group of a change
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person a change is assigned to
    AssignedTo(AssignedToArgs),
    /// Add yourself or someone else to the watch list or work notes list
    Watch(WatchArgs),
    /// Remove yourself or someone else from the watch list or work notes list
    Unwatch(WatchArgs),
    /// Record the actual start of the work (default now)
    Start(WorkTimeArgs),
    /// Record the actual end of the work (default now)
    Finish(WorkTimeArgs),
    /// Edit all plans together, or one named plan, in $VISUAL/$EDITOR
    Plan(PlanArgs),
    /// Set the planned start and end
    Schedule(ScheduleArgs),
    /// List, download, or open attachments of a change
    Attachments(AttachmentsArgs),
    /// Create a task of a change for another group (always shows a preview)
    CreateTask(CreateChangeTaskArgs),
}

impl ChangeCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let kind = TicketKind::Change;
        let action = match self.action {
            ChangeAction::List(args) => TicketAction::List(args),
            ChangeAction::Show(args) => TicketAction::Show(args),
            ChangeAction::WorkNote(args) => TicketAction::WorkNote(args),
            ChangeAction::RemindMe(args) => TicketAction::RemindMe(args),
            ChangeAction::AssignmentGroup(args) => TicketAction::AssignmentGroup(args),
            ChangeAction::AssignedTo(args) => TicketAction::AssignedTo(args),
            ChangeAction::Watch(args) => TicketAction::Watch(args),
            ChangeAction::Unwatch(args) => TicketAction::Unwatch(args),
            ChangeAction::Create(args) => return args.run().await,
            ChangeAction::Transition(args) => return args.run().await,
            ChangeAction::Start(args) => return args.run(WorkTime::Start).await,
            ChangeAction::Finish(args) => return args.run(WorkTime::Finish).await,
            ChangeAction::Plan(args) => return args.run().await,
            ChangeAction::Schedule(args) => return args.run().await,
            ChangeAction::CreateTask(args) => return args.run().await,
            ChangeAction::Attachments(args) => TicketAction::Attachments(args),
        };
        action.run(kind).await
    }
}

/// `spc problem`: problems are only listed and shown (`spc` never changes them).
#[derive(Debug, Args)]
pub struct ProblemCommand {
    #[command(subcommand)]
    pub action: ProblemAction,
}

#[derive(Debug, Subcommand)]
pub enum ProblemAction {
    /// List active problems, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single problem, its cause, workaround, fix, and linked incidents
    Show(ShowArgs),
    /// List images of a problem and open one in the browser
    Images(ImagesArgs),
    /// List, download, or open attachments of a problem
    Attachments(AttachmentsArgs),
}

impl ProblemCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let action = match self.action {
            ProblemAction::List(args) => TicketAction::List(args),
            ProblemAction::Show(args) => TicketAction::Show(args),
            ProblemAction::Images(args) => TicketAction::Images(args),
            ProblemAction::Attachments(args) => TicketAction::Attachments(args),
        };
        action.run(TicketKind::Problem).await
    }
}

/// `spc outage`: outages are only listed and shown.
#[derive(Debug, Args)]
pub struct OutageCommand {
    #[command(subcommand)]
    pub action: OutageAction,
}

#[derive(Debug, Subcommand)]
pub enum OutageAction {
    /// List current and upcoming outages
    List(ListArgs),
    /// Show an outage, its affected configuration item, schedule, and public details
    Show(ShowArgs),
    /// List images of an outage and open one in the browser
    Images(ImagesArgs),
    /// List, download, or open attachments of an outage
    Attachments(AttachmentsArgs),
}

impl OutageCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let action = match self.action {
            OutageAction::List(args) => TicketAction::List(args),
            OutageAction::Show(args) => TicketAction::Show(args),
            OutageAction::Images(args) => TicketAction::Images(args),
            OutageAction::Attachments(args) => TicketAction::Attachments(args),
        };
        action.run(TicketKind::Outage).await
    }
}

/// `spc task` and `spc change-task`: the actions incident and change tasks support.
#[derive(Debug, Args)]
pub struct TaskCommand {
    #[command(subcommand)]
    pub action: TaskAction,
}

#[derive(Debug, Subcommand)]
pub enum TaskAction {
    /// List active tasks, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single task and the record it belongs to
    Show(ShowArgs),
    /// Change the assignment group of a task
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person a task is assigned to
    AssignedTo(AssignedToArgs),
    /// Add yourself or someone else to the work notes list (change tasks only)
    Watch(WatchArgs),
    /// Remove yourself or someone else from the work notes list (change tasks only)
    Unwatch(WatchArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
    /// Add a reminder work note and open a calendar event
    RemindMe(RemindMeArgs),
    /// Close a task with a closing state or close code and notes
    Resolve(ResolveArgs),
    /// List, download, or open attachments of a task
    Attachments(AttachmentsArgs),
}

impl TaskCommand {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        let action = match self.action {
            TaskAction::List(args) => TicketAction::List(args),
            TaskAction::Show(args) => TicketAction::Show(args),
            TaskAction::AssignmentGroup(args) => TicketAction::AssignmentGroup(args),
            TaskAction::AssignedTo(args) => TicketAction::AssignedTo(args),
            TaskAction::Watch(args) => TicketAction::Watch(args),
            TaskAction::Unwatch(args) => TicketAction::Unwatch(args),
            TaskAction::WorkNote(args) => TicketAction::WorkNote(args),
            TaskAction::RemindMe(args) => TicketAction::RemindMe(args),
            TaskAction::Resolve(args) => TicketAction::Resolve(args),
            TaskAction::Attachments(args) => TicketAction::Attachments(args),
        };
        action.run(kind).await
    }
}

impl TicketAction {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        match self {
            TicketAction::List(args) => args.run(kind).await,
            TicketAction::Show(args) => args.run(kind).await,
            TicketAction::Images(args) => args.run(kind).await,
            TicketAction::Attachments(args) => args.run(kind).await,
            TicketAction::AssignmentGroup(args) => args.run(kind).await,
            TicketAction::AssignedTo(args) => args.run(kind).await,
            TicketAction::Watch(args) => args.run(kind, WatchOp::Add).await,
            TicketAction::Unwatch(args) => args.run(kind, WatchOp::Remove).await,
            TicketAction::Categorize(args) => args.run(kind).await,
            TicketAction::WorkNote(args) => args.run(kind).await,
            TicketAction::RemindMe(args) => args.run(kind).await,
            TicketAction::Reply(args) => args.run(kind).await,
            TicketAction::Resolve(args) => args.run(kind).await,
            TicketAction::Create(args) => args.run(kind).await,
        }
    }
}

async fn client() -> anyhow::Result<ServiceNowClient> {
    super::connect(&KeyringCredentialStore::load()?).await
}

fn print_warning(text: String) {
    eprintln!("warning: {text}");
}

/// The current user's user name and sys_id, looked up only when a marker depends on them
/// ([`Attention::Updated`], replies on the user's own tickets); the others need no request.
#[derive(Default)]
struct AttentionUser {
    name: Option<String>,
    sys_id: Option<String>,
}

impl AttentionUser {
    fn context<'a>(&'a self, seen: &'a Seen) -> attention::Context<'a> {
        attention::Context {
            seen,
            user_name: self.name.as_deref(),
            user_sys_id: self.sys_id.as_deref(),
        }
    }
}

async fn attention_user(
    client: &ServiceNowClient,
    kind: TicketKind,
    seen: &Seen,
    trackings: &[&Tracking],
) -> AttentionUser {
    let unknown = AttentionUser::default();
    let context = unknown.context(seen);
    let needed = trackings
        .iter()
        .any(|tracking| context.needs_user(kind, tracking));
    if !needed {
        return AttentionUser::default();
    }
    match client.current_user().await {
        Ok(user) => AttentionUser {
            name: user.user_name.filter(|name| !name.is_empty()),
            sys_id: user.user_sys_id.filter(|id| !id.is_empty()),
        },
        Err(error) => {
            print_warning(format!(
                "could not load the current user; updates and own tickets are not marked: \
                 {error:#}"
            ));
            AttentionUser::default()
        }
    }
}

/// A list row with what it needs from the agent (`attention` is omitted from JSON when none).
#[derive(Serialize)]
pub struct ListRow {
    #[serde(flatten)]
    pub summary: TicketSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention: Option<Attention>,
}

/// Asks through dialoguer prompts and `$EDITOR`, printing results to stdout.
pub(crate) struct Terminal;

impl Interaction for Terminal {
    async fn pick(
        &mut self,
        prompt: &str,
        labels: Vec<String>,
        default: usize,
    ) -> anyhow::Result<Option<usize>> {
        Ok(dialoguer::FuzzySelect::new()
            .with_prompt(format!("{prompt} (type to filter, Esc to cancel)"))
            .items(&labels)
            .default(default)
            .interact_opt()?)
    }

    async fn input(&mut self, prompt: &str, initial: &str) -> anyhow::Result<Option<String>> {
        Ok(Some(
            dialoguer::Input::<String>::new()
                .with_prompt(prompt)
                .with_initial_text(initial)
                .allow_empty(true)
                .interact_text()?,
        ))
    }

    async fn compose(
        &mut self,
        initial: &str,
        header: editor::Header,
    ) -> anyhow::Result<Option<String>> {
        editor::edit(initial, &header)
    }

    async fn confirm(&mut self, preview: String, prompt: &str) -> anyhow::Result<bool> {
        eprintln!("{preview}");
        Ok(dialoguer::Confirm::new()
            .with_prompt(prompt)
            .default(false)
            .interact_opt()?
            .unwrap_or(false))
    }

    fn info(&mut self, text: String) {
        println!("{text}");
    }

    fn warn(&mut self, text: String) {
        print_warning(text);
    }
}

#[derive(Serialize)]
struct TicketDetail<'a> {
    #[serde(flatten)]
    ticket: &'a Ticket,
    #[serde(skip_serializing_if = "Option::is_none")]
    attention: Option<Attention>,
    #[serde(skip_serializing_if = "Option::is_none")]
    related: Option<&'a Related>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<&'a [ActivityEntry]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_states: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum SortColumn {
    Number,
    ShortDescription,
    State,
    Priority,
    AssignmentGroup,
    AssignedTo,
}

impl From<SortColumn> for Column {
    fn from(column: SortColumn) -> Self {
        match column {
            SortColumn::Number => Column::Number,
            SortColumn::ShortDescription => Column::ShortDescription,
            SortColumn::State => Column::State,
            SortColumn::Priority => Column::Priority,
            SortColumn::AssignmentGroup => Column::AssignmentGroup,
            SortColumn::AssignedTo => Column::AssignedTo,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Args)]
#[command(after_long_help = FILTER_HELP)]
pub struct ListArgs {
    /// Maximum number of tickets to return
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: u32,
    /// Number of tickets to skip
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
    /// Filter query, e.g. 'assignee:me state:new,"in progress" vpn' (repeatable; see below)
    #[arg(
        short,
        long = "filter",
        value_name = "QUERY",
        allow_hyphen_values = true
    )]
    pub filters: Vec<String>,
    /// Full-text search
    #[arg(short, long, value_name = "TEXT")]
    pub search: Option<String>,
    /// Only tickets assigned to you
    #[arg(long)]
    pub assigned_to_me: bool,
    /// Only tickets assigned to one of your groups
    #[arg(long)]
    pub assigned_to_group: bool,
    /// Include inactive (resolved, closed, canceled) tickets
    #[arg(long)]
    pub all: bool,
    /// Column to sort by
    #[arg(long, value_enum, default_value_t = SortColumn::Number)]
    pub sort: SortColumn,
    /// Sort direction
    #[arg(long, value_enum, ignore_case = true, default_value_t = SortDirection::Desc)]
    pub sort_direction: SortDirection,
}

const FILTER_HELP: &str = "\
Filter query:
  Terms are separated by spaces and combined with AND. Commas separate
  alternatives (OR). Prefix a qualifier with '-' to exclude matches. Quote
  values containing spaces, commas, or colons. Words without a qualifier are
  added to the full-text search.

  assignee:<name>|me|none     assigned to (name or user name contains)
  group:<name>|mine|none      assignment group (name contains); mine = your groups
  state:<label>|<code>        state, e.g. new, \"in progress\", 2
  priority:<1-5>              priority
  number:<prefix>             ticket number starts with
  short:<text>                short description contains
  attention:reply|resolved-reply|new
                              customer replied and awaits an answer / commented
                              on a resolved ticket / still new

Examples:
  spc incident list -f 'assignee:me state:new,\"in progress\"'
  spc incident list -f 'group:mine -priority:4,5 vpn' --sort priority --sort-direction asc
  spc case list --assigned-to-group --all -s printer
  spc case list -f 'group:mine attention:reply'

The Attention column marks tickets that need you: reply (the customer answered
and no agent replied since), new (still in its initial state), resolved reply
(the customer commented on a resolved ticket; ServiceNow keeps this until an
agent comments or the ticket closes), or updated (changed by someone else since
you last opened it with show or the TUI). Comments on tickets where you are the
customer are never treated as replies.";

impl ListArgs {
    fn options(&self) -> ListOptions {
        ListOptions {
            filters: self.filters.clone(),
            search: self.search.clone(),
            assigned_to_me: self.assigned_to_me,
            assigned_to_group: self.assigned_to_group,
            include_inactive: self.all,
            sort: Sort {
                column: self.sort.into(),
                descending: self.sort_direction == SortDirection::Desc,
            },
        }
    }

    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        let request = ListRequest::new(self.limit, self.offset)?;
        let options = self.options();
        // Reject malformed filters before requiring a saved login.
        options.parse()?;
        let client = client().await?;
        let query = options.query(&client, kind).await?;
        let tickets = client.list(kind, &query, request).await?;
        let seen = Seen::load_or_warn(&mut print_warning);
        let trackings: Vec<_> = tickets.iter().map(|ticket| &ticket.tracking).collect();
        let user = attention_user(&client, kind, &seen, &trackings).await;
        let context = user.context(&seen);
        let rows: Vec<ListRow> = tickets
            .into_iter()
            .map(|summary| ListRow {
                attention: context.attention(kind, &summary.tracking),
                summary,
            })
            .collect();
        let output = match self.format {
            OutputFormat::Json => serde_json::to_string_pretty(&rows)?,
            OutputFormat::Text => format_list(kind, &rows),
        };
        println!("{output}");
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Open the ticket in the system browser without printing it
    #[arg(long)]
    pub open: bool,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
    /// Show the full timeline (field changes, attachments, and emails) instead of only the
    /// conversation (comments, work notes, and attachments)
    #[arg(long)]
    pub timeline: bool,
}

impl ShowArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        self.run_with_client(kind, &client().await?).await
    }

    pub(crate) async fn run_with_client(
        self,
        kind: TicketKind,
        client: &ServiceNowClient,
    ) -> anyhow::Result<()> {
        let number = normalize_number(kind, &self.number)?;
        let ticket = client.ticket(kind, number).await?;
        let tracking = ticket.tracking();
        let mut seen = Seen::load_or_warn(&mut print_warning);
        let attention = if self.open {
            None
        } else {
            attention_user(client, kind, &seen, &[&tracking])
                .await
                .context(&seen)
                .attention(kind, &tracking)
        };
        seen.mark_and_save(&tracking, &mut print_warning);
        if self.open {
            let url = ticket_browser_url(client.base_url(), kind, &ticket)?;
            open::that_detached(url.as_str()).with_context(|| {
                format!(
                    "failed to open {} {} in the browser",
                    kind.noun(),
                    ticket.number
                )
            })?;
            return Ok(());
        }
        let mut ticket = ticket;
        let mut related_warnings = Vec::new();
        let mut watcher_warnings = Vec::new();
        let mut warn_related = |text| related_warnings.push(text);
        let mut warn_watchers = |text| watcher_warnings.push(text);
        let (related, watchers) = tokio::join!(
            load_related(client, kind, &ticket, &mut warn_related),
            load_watchers(client, kind, &ticket, &mut warn_watchers),
        );
        related_warnings
            .into_iter()
            .chain(watcher_warnings)
            .for_each(print_warning);
        ticket.watchers = watchers;
        let view = if self.timeline {
            ActivityView::Full
        } else {
            ActivityView::Conversation
        };
        let activity =
            load_activity(client, kind, &ticket, self.timeline, &mut print_warning).await;
        let next_states = if kind.supports_change_process() {
            match client.next_states(&ticket.sys_id).await {
                Ok(states) => Some(states.lines()),
                Err(error) => {
                    print_warning(format!("could not load the next states: {error:#}"));
                    None
                }
            }
        } else {
            None
        };
        match self.format {
            OutputFormat::Json => {
                let activity: Vec<ActivityEntry> = activity
                    .into_iter()
                    .filter(|entry| view.includes(&entry.kind))
                    .collect();
                let detail = TicketDetail {
                    ticket: &ticket,
                    attention,
                    related: (!related.is_empty()).then_some(&related),
                    activity: Some(&activity),
                    next_states,
                };
                println!("{}", serde_json::to_string_pretty(&detail)?);
            }
            OutputFormat::Text => {
                let mut images = if kind.supports_images() {
                    load_images(client, kind, &ticket, &mut print_warning).await
                } else {
                    Vec::new()
                };
                if kind.supports_images() {
                    link_inline_images(&mut images, &activity, client.base_url());
                }
                let styled = std::io::stdout().is_terminal();
                println!("{}", format_metadata(kind, &ticket, attention));
                if !related.is_empty() {
                    println!();
                    print!("{}", render_markdown("## Related\n", styled));
                    println!("{}", related_table(&related, None));
                }
                println!();
                let hint = format!(
                    "Move on: `spc change transition {} [STATE]`\n",
                    ticket.number
                );
                let document = detail_document(
                    kind,
                    &ticket,
                    &images,
                    next_states.as_deref(),
                    &hint,
                    &activity,
                    view,
                );
                let rendered = styled.then(|| document.render(terminal_width()));
                match &rendered {
                    Some(rendered) => print!("{}", markdown::to_ansi(rendered, true)),
                    None => print!("{}", document.to_markdown()),
                }
                if !images.is_empty() {
                    println!();
                    print_images(client, kind, &ticket.number, &images, styled).await;
                }
                if let Some(rendered) = rendered.filter(|rendered| !rendered.links.is_empty()) {
                    println!();
                    print!("{}", format_links(&rendered));
                }
            }
        }
        Ok(())
    }
}

fn ticket_browser_url(base_url: &Url, kind: TicketKind, ticket: &Ticket) -> anyhow::Result<Url> {
    if !images::is_valid_sys_id(&ticket.sys_id) {
        bail!("{} sys_id is invalid", kind.noun());
    }

    let mut url = base_url.clone();
    url.set_path("/sp");
    url.set_query(None);
    url.set_fragment(None);
    url.query_pairs_mut()
        .append_pair("id", "ticket")
        .append_pair("table", kind.table())
        .append_pair("sys_id", &ticket.sys_id);
    Ok(url)
}

/// Prints the image list and, on terminals with graphics support, the images themselves.
async fn print_images(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    images: &[ImageRef],
    styled: bool,
) {
    let graphics = styled && terminal_graphics_supported();
    print!("{}", render_markdown("## Images\n", styled));
    for (index, image) in images.iter().enumerate() {
        println!("{}", image_label(index + 1, image));
        if graphics {
            let rendered = match images::fetch(client, image).await {
                Ok(download) => render_in_terminal(&download.bytes),
                Err(error) => Err(error),
            };
            if let Err(error) = rendered {
                println!("  could not display image: {error:#}");
            }
        }
    }
    println!();
    println!(
        "Open in browser: spc {} images {number} [--open <N>]",
        kind.command()
    );
}

#[derive(Debug, Args)]
pub struct ImagesArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Open image N (1-based) in the browser without prompting
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub open: Option<u32>,
}

impl ImagesArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        let number = normalize_number(kind, &self.number)?;
        let client = client().await?;
        let ticket = client.ticket(kind, number).await?;
        let images = load_images(&client, kind, &ticket, &mut print_warning).await;
        if images.is_empty() {
            println!("No images found.");
            return Ok(());
        }

        let index = match self.open {
            Some(open) => {
                let open = open as usize;
                if open > images.len() {
                    bail!(
                        "image {open} does not exist; choose between 1 and {}",
                        images.len()
                    );
                }
                open - 1
            }
            None if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => {
                let labels: Vec<String> = images
                    .iter()
                    .enumerate()
                    .map(|(index, image)| image_label(index + 1, image))
                    .collect();
                let selection = dialoguer::Select::new()
                    .with_prompt("Open image in browser (Esc to cancel)")
                    .items(&labels)
                    .default(0)
                    .interact_opt()?;
                match selection {
                    Some(index) => index,
                    None => return Ok(()),
                }
            }
            None => {
                println!("{}", format_image_list(&images));
                return Ok(());
            }
        };

        let path = actions::open_image(&client, &ticket.number, &images, index).await?;
        println!("Opened {}", path.display());
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct AttachmentsArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Download attachment N (1-based)
    #[arg(
        long,
        value_name = "N",
        conflicts_with = "open",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub download: Option<u32>,
    /// Open attachment N (1-based) with the default application
    #[arg(
        long,
        value_name = "N",
        conflicts_with = "download",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub open: Option<u32>,
    /// Download to PATH instead of the Downloads directory
    #[arg(long, value_name = "PATH", requires = "download")]
    pub output: Option<PathBuf>,
}

impl AttachmentsArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        let number = normalize_number(kind, &self.number)?;
        let client = client().await?;
        let ticket = client.ticket(kind, number).await?;
        let attachments = client.attachments(kind, &ticket.sys_id).await?;
        if attachments.is_empty() {
            println!("No attachments found.");
            return Ok(());
        }

        let Some((index, action)) = self
            .download
            .map(|index| (index, "download"))
            .or_else(|| self.open.map(|index| (index, "open")))
        else {
            println!("{}", format_attachment_list(&attachments));
            return Ok(());
        };
        let index = index as usize;
        let attachment = attachments.get(index - 1).with_context(|| {
            format!(
                "attachment {index} does not exist; choose between 1 and {}",
                attachments.len()
            )
        })?;

        let path = match action {
            "download" => {
                attachments::download(&client, attachment, self.output.as_deref()).await?
            }
            "open" => attachments::open(&client, attachment).await?,
            _ => unreachable!("known attachment action"),
        };
        println!(
            "{} {}",
            if action == "download" {
                "Downloaded"
            } else {
                "Opened"
            },
            path.display()
        );
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct AssignmentGroupArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Work note to add (default: editor prefilled with "Moving <ticket> to <group>")
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub work_note: Option<String>,
}

impl AssignmentGroupArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "choose an assignment group")?;
        actions::assignment_group(
            &client().await?,
            kind,
            &self.number,
            self.work_note,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct AssignedToArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Assign the ticket to yourself without opening the picker
    #[arg(long)]
    pub me: bool,
}

impl AssignedToArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "choose and confirm an assignee")?;
        actions::assigned_to(&client().await?, kind, &self.number, self.me, &mut Terminal).await
    }
}

/// Which watch lists `watch`/`unwatch` change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum WatchListArg {
    /// Notified about customer-visible comments
    Watch,
    /// Notified about work notes
    WorkNotes,
    Both,
}

impl WatchListArg {
    fn lists(self) -> Vec<WatcherList> {
        match self {
            Self::Watch => vec![WatcherList::Watch],
            Self::WorkNotes => vec![WatcherList::WorkNotes],
            Self::Both => WatcherList::ALL.to_vec(),
        }
    }
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Yourself instead of another user
    #[arg(long, conflicts_with = "user")]
    pub me: bool,
    /// User to search by name (watch) or to match among the list members (unwatch)
    #[arg(long, short = 'u', value_name = "NAME")]
    pub user: Option<String>,
    /// List to change (default: ask, or the only one the ticket has)
    #[arg(long, value_enum)]
    pub list: Option<WatchListArg>,
}

impl WatchArgs {
    pub async fn run(self, kind: TicketKind, op: WatchOp) -> anyhow::Result<()> {
        if !kind.supports_watchers() {
            bail!("{} have no watch lists spc can change", kind.plural());
        }
        require_terminal(interactive_terminal(), "confirm the watch list change")?;
        let request = WatchRequest {
            lists: self.list.map(WatchListArg::lists),
            me: self.me,
            user: self.user,
        };
        actions::watch(
            &client().await?,
            kind,
            &self.number,
            op,
            request,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct CategorizeArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Work note to add (default: editor prefilled with the list of changes)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub work_note: Option<String>,
}

impl CategorizeArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(
            interactive_terminal(),
            "choose a service and service offering",
        )?;
        actions::categorize(
            &client().await?,
            kind,
            &self.number,
            self.work_note,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct WorkNoteArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Work note text (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl WorkNoteArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        add_journal(kind, &self.number, JournalKind::WorkNote, self.message).await
    }
}

#[derive(Debug, Args)]
pub struct RemindMeArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Future local date/time (YYYY-MM-DD HH:MM; default: asked)
    #[arg(long, value_name = "TIME")]
    pub at: Option<String>,
}

impl RemindMeArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the reminder")?;
        actions::remind_me(
            &client().await?,
            kind,
            &self.number,
            self.at.as_deref(),
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct ReplyArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Comment text (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl ReplyArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        add_journal(kind, &self.number, JournalKind::Comment, self.message).await
    }
}

async fn add_journal(
    kind: TicketKind,
    number: &str,
    journal: JournalKind,
    message: Option<String>,
) -> anyhow::Result<()> {
    require_terminal(interactive_terminal(), "confirm the change")?;
    actions::add_journal(
        &client().await?,
        kind,
        number,
        journal,
        message,
        &mut Terminal,
    )
    .await
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Resolution code (closing state for incident tasks), value or label (skips the picker)
    #[arg(long, value_name = "CODE")]
    pub code: Option<String>,
    /// Resolution notes (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl ResolveArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the resolution")?;
        actions::resolve(
            &client().await?,
            kind,
            &self.number,
            self.code.as_deref(),
            self.message,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Affected user: name to search for (picker if several match)
    #[arg(long, value_name = "NAME")]
    pub affected_user: Option<String>,
    /// Channel the user contacted the service desk through (value or label)
    #[arg(long, value_name = "CHANNEL")]
    pub channel: Option<String>,
    /// Short description (single line)
    #[arg(long, short = 's', value_name = "TEXT")]
    pub short_description: Option<String>,
    /// Description (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub description: Option<String>,
    /// Competence center (name or sys_id); limits the services to its domain
    #[arg(long, value_name = "NAME")]
    pub competence_center: Option<String>,
    /// Business service of the competence center (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub service: Option<String>,
    /// Service offering (name or sys_id); without --service, its service is chosen too
    #[arg(long, value_name = "NAME")]
    pub offering: Option<String>,
    /// Assignment group (name or sys_id), or "automatic" to keep the group ServiceNow derives
    /// from the service; an explicit group is restored if ServiceNow routes the ticket elsewhere
    #[arg(long, value_name = "NAME")]
    pub group: Option<String>,
}

impl CreateArgs {
    fn input(self) -> actions::CreateInput {
        let values = [
            (CreateField::AffectedUser, self.affected_user),
            (CreateField::Channel, self.channel),
            (CreateField::CompetenceCenter, self.competence_center),
            (CreateField::Service, self.service),
            (CreateField::Offering, self.offering),
            (CreateField::AssignmentGroup, self.group),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.map(|value| (field, value)))
        .collect();
        actions::CreateInput {
            short_description: self.short_description,
            description: self.description,
            values,
            ..actions::CreateInput::default()
        }
    }

    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(
            interactive_terminal(),
            &format!("create the {}", kind.noun()),
        )?;
        actions::create(&client().await?, kind, self.input(), &mut Terminal).await?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ChangeCreateArgs {
    /// Change type: normal, emergency, or standard
    #[arg(long = "type", value_name = "TYPE")]
    pub change_type: Option<String>,
    /// Short description (single line)
    #[arg(long, short = 's', value_name = "TEXT")]
    pub short_description: Option<String>,
    /// Description (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub description: Option<String>,
    /// Competence center (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub competence_center: Option<String>,
    /// Configuration item: name to search for (picker if several match)
    #[arg(long, value_name = "NAME")]
    pub ci: Option<String>,
    /// Assignment group (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub group: Option<String>,
    /// Planned start (YYYY-MM-DD HH:MM local time, or "now")
    #[arg(long, value_name = "TIME")]
    pub start: Option<String>,
    /// Planned end (YYYY-MM-DD HH:MM local time)
    #[arg(long, value_name = "TIME")]
    pub end: Option<String>,
}

impl ChangeCreateArgs {
    fn input(self) -> actions::CreateInput {
        let values = [
            (CreateField::ChangeType, self.change_type),
            (CreateField::CompetenceCenter, self.competence_center),
            (CreateField::ConfigurationItem, self.ci),
            (CreateField::AssignmentGroup, self.group),
            (CreateField::PlannedStart, self.start),
            (CreateField::PlannedEnd, self.end),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.map(|value| (field, value)))
        .collect();
        actions::CreateInput {
            short_description: self.short_description,
            description: self.description,
            values,
            ..actions::CreateInput::default()
        }
    }
}

#[derive(Debug, Args)]
pub struct CreateChangeArgs {
    #[command(flatten)]
    pub create: ChangeCreateArgs,
}

impl CreateChangeArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "create the change")?;
        let input = self.create.input();
        actions::create(&client().await?, TicketKind::Change, input, &mut Terminal).await?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct CreateChangeFromArgs {
    /// Incident or UniBe case number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    #[command(flatten)]
    pub create: ChangeCreateArgs,
}

impl CreateChangeFromArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "create the change")?;
        actions::create_change_from(
            &client().await?,
            kind,
            &self.number,
            self.create.input(),
            &mut Terminal,
        )
        .await?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct TransitionArgs {
    /// Change number (e.g. CHG0012345)
    pub number: String,
    /// Target state, value or label (skips the picker)
    pub state: Option<String>,
    /// Close code when closing, value or label (skips the picker)
    #[arg(long, value_name = "CODE")]
    pub close_code: Option<String>,
    /// Close notes when closing (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl TransitionArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the transition")?;
        actions::transition_change(
            &client().await?,
            &self.number,
            self.state.as_deref(),
            self.close_code.as_deref(),
            self.message,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct WorkTimeArgs {
    /// Change number (e.g. CHG0012345)
    pub number: String,
    /// Time (YYYY-MM-DD HH:MM local time, or "now"; default: asked, prefilled with now)
    #[arg(long, value_name = "TIME")]
    pub at: Option<String>,
}

impl WorkTimeArgs {
    pub async fn run(self, which: WorkTime) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the time")?;
        actions::work_time(
            &client().await?,
            &self.number,
            which,
            self.at.as_deref(),
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct PlanArgs {
    /// Change number (e.g. CHG0012345)
    pub number: String,
    /// Plan to edit (default: all five plans in one editor)
    #[arg(value_enum)]
    pub field: Option<PlanField>,
    /// New text for the named plan (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT", requires = "field")]
    pub message: Option<String>,
}

impl PlanArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the plan")?;
        actions::edit_plan(
            &client().await?,
            &self.number,
            self.field,
            self.message,
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// Change number (e.g. CHG0012345)
    pub number: String,
    /// Planned start (YYYY-MM-DD HH:MM local time, or "now")
    #[arg(long, value_name = "TIME")]
    pub start: Option<String>,
    /// Planned end (YYYY-MM-DD HH:MM local time)
    #[arg(long, value_name = "TIME")]
    pub end: Option<String>,
}

impl ScheduleArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the schedule")?;
        actions::schedule(
            &client().await?,
            &self.number,
            self.start.as_deref(),
            self.end.as_deref(),
            &mut Terminal,
        )
        .await
    }
}

#[derive(Debug, Args)]
pub struct CreateTaskArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    #[command(flatten)]
    pub task: TaskFieldArgs,
}

#[derive(Debug, Args)]
pub struct CreateChangeTaskArgs {
    /// Change number (e.g. CHG0012345)
    pub number: String,
    /// Type of the task: planning, implementation, testing, or review (value or label)
    #[arg(long = "type", value_name = "TYPE")]
    pub task_type: Option<String>,
    #[command(flatten)]
    pub task: TaskFieldArgs,
}

impl CreateChangeTaskArgs {
    pub async fn run(mut self) -> anyhow::Result<()> {
        if let Some(task_type) = self.task_type {
            self.task
                .values
                .push((CreateField::ChangeTaskType, task_type));
        }
        self.task.run(TicketKind::Change, &self.number).await
    }
}

/// Values of a new task given on the command line.
#[derive(Debug, Args)]
pub struct TaskFieldArgs {
    /// Short description (single line)
    #[arg(long, short = 's', value_name = "TEXT")]
    pub short_description: Option<String>,
    /// Description (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub description: Option<String>,
    /// Assignment group of the task (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub group: Option<String>,
    /// Assignee, a member of the group (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub assigned_to: Option<String>,
    /// Further values set by the parent's command (e.g. the change task type).
    #[arg(skip)]
    pub values: Vec<(CreateField, String)>,
}

impl TaskFieldArgs {
    /// Creates a task of the `parent` record `number`.
    async fn run(self, parent: TicketKind, number: &str) -> anyhow::Result<()> {
        let noun = parent.task_kind().map_or("task", TicketKind::noun);
        require_terminal(interactive_terminal(), &format!("create the {noun}"))?;
        let mut values: Vec<_> = [
            (CreateField::AssignmentGroup, self.group),
            (CreateField::AssignedTo, self.assigned_to),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.map(|value| (field, value)))
        .collect();
        values.extend(self.values);
        let input = actions::CreateInput {
            short_description: self.short_description,
            description: self.description,
            values: values.into_iter().collect(),
            ..actions::CreateInput::default()
        };
        actions::create_task(&client().await?, parent, number, input, &mut Terminal).await?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct CreateIncidentArgs {
    /// UniBe case number (e.g. UniBe0003963)
    pub number: String,
    #[command(flatten)]
    pub create: CreateArgs,
}

impl CreateIncidentArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "create the incident")?;
        actions::create_incident_from_case(
            &client().await?,
            &self.number,
            self.create.input(),
            &mut Terminal,
        )
        .await?;
        Ok(())
    }
}

fn interactive_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn require_terminal(interactive: bool, action: &str) -> anyhow::Result<()> {
    if !interactive {
        bail!("an interactive terminal is required to {action}");
    }
    Ok(())
}

pub fn image_label(number: usize, image: &ImageRef) -> String {
    format!("[{number}] {} ({})", image.name, image.source.label())
}

pub fn format_image_list(images: &[ImageRef]) -> String {
    let mut table = new_table();
    table.set_header(["#", "Name", "Source", "Type"].map(header));
    for (index, image) in images.iter().enumerate() {
        table.add_row([
            (index + 1).to_string(),
            image.name.clone(),
            image.source.label().to_owned(),
            image.content_type.clone().unwrap_or_else(|| "-".to_owned()),
        ]);
    }
    table.to_string()
}

pub fn attachment_label(number: usize, attachment: &Attachment) -> String {
    format!(
        "[{number}] {} ({})",
        attachment.display_name(),
        attachment.display_type()
    )
}

pub fn format_attachment_list(attachments: &[Attachment]) -> String {
    let mut table = new_table();
    table.set_header(["#", "Name", "Type"].map(header));
    for (index, attachment) in attachments.iter().enumerate() {
        table.add_row([
            (index + 1).to_string(),
            attachment.display_name().to_owned(),
            attachment.display_type().to_owned(),
        ]);
    }
    table.to_string()
}

fn new_table() -> Table {
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic);
    table
}

fn header(label: &str) -> Cell {
    Cell::new(label).add_attribute(Attribute::Bold)
}

fn reference(reference: &Option<Reference>, missing: &str) -> String {
    reference
        .as_ref()
        .map_or_else(|| missing.to_owned(), |r| r.display_value.clone())
}

/// Colors an attention keyword; comfy-table drops styling when stdout is not a terminal.
fn attention_cell(attention: Option<Attention>) -> Cell {
    let Some(attention) = attention else {
        return Cell::new("");
    };
    let cell = Cell::new(attention.column());
    match attention {
        Attention::Reply => cell.fg(Color::Yellow).add_attribute(Attribute::Bold),
        Attention::New => cell.fg(Color::Cyan),
        Attention::ResolvedReply => cell.fg(Color::Yellow).add_attribute(Attribute::Dim),
        Attention::Updated => cell,
    }
}

pub fn format_list(kind: TicketKind, rows: &[ListRow]) -> String {
    if rows.is_empty() {
        return format!("No {} found.", kind.plural());
    }

    let mut table = new_table();
    if kind == TicketKind::Outage {
        table.set_header(
            [
                "Number",
                "Type",
                "Begin",
                "End",
                "Configuration item",
                "Attention",
                "Short description",
            ]
            .map(header),
        );
        for row in rows {
            let ticket = &row.summary;
            table.add_row([
                Cell::new(&ticket.number),
                Cell::new(&ticket.outage.outage_type),
                Cell::new(&ticket.outage.begin),
                Cell::new(&ticket.outage.end),
                Cell::new(reference(&ticket.cmdb_ci, "-")),
                attention_cell(row.attention),
                Cell::new(&ticket.short_description),
            ]);
        }
        return table.to_string();
    }

    table.set_header(
        [
            "Number",
            "Priority",
            "State",
            "Attention",
            "Assignment group",
            "Assigned to",
            "Short description",
        ]
        .map(header),
    );
    for row in rows {
        let ticket = &row.summary;
        table.add_row([
            Cell::new(&ticket.number),
            Cell::new(&ticket.priority),
            Cell::new(&ticket.state),
            attention_cell(row.attention),
            Cell::new(reference(&ticket.assignment_group, "Unassigned")),
            Cell::new(reference(&ticket.assigned_to, "-")),
            Cell::new(&ticket.short_description),
        ]);
    }
    table.to_string()
}

/// Labelled detail fields in display order (the caller is omitted for tables without one).
fn metadata_rows(
    kind: TicketKind,
    ticket: &Ticket,
    attention: Option<Attention>,
) -> Vec<(&'static str, String)> {
    let mut rows = if kind == TicketKind::Outage {
        outage_rows(ticket)
    } else if kind == TicketKind::Change {
        change_rows(ticket)
    } else {
        vec![
            ("Number", ticket.number.clone()),
            ("Short description", ticket.short_description.clone()),
            ("State", ticket.state.clone()),
            ("Priority", ticket.priority.clone()),
            ("Impact", text_or(&ticket.impact, "-")),
            ("Urgency", text_or(&ticket.urgency, "-")),
            ("Caller", reference(&ticket.caller_id, "-")),
            ("Affected user", reference(&ticket.u_affected_user, "-")),
            ("Opened by", reference(&ticket.opened_by, "-")),
            ("Company", reference(&ticket.company, "-")),
            ("Assigned to", reference(&ticket.assigned_to, "Unassigned")),
            (
                "Assignment group",
                reference(&ticket.assignment_group, "Unassigned"),
            ),
            (
                "Technical service",
                reference(&ticket.u_technical_service, "-"),
            ),
            ("Service offering", reference(&ticket.service_offering, "-")),
            ("Business service", reference(&ticket.business_service, "-")),
            ("Channel", text_or(&ticket.contact_type, "-")),
            (
                "Competence center",
                reference(&ticket.u_competence_center, "-"),
            ),
        ]
    };
    if kind != TicketKind::Change {
        if !kind.has_caller() {
            rows.retain(|(label, _)| *label != "Caller");
        }
        if kind.parent().is_some() {
            rows.retain(|(label, _)| TASK_ROWS.contains(label));
        }
        if kind == TicketKind::ChangeTask {
            rows.extend(change_task_rows(ticket));
        }
        if kind == TicketKind::Problem {
            rows.extend(problem_rows(ticket));
        }
    }
    for list in kind.readable_watcher_lists() {
        rows.push((list.label(), display_list(ticket.watchers.get(*list))));
    }
    if let Some(attention) = attention {
        let after_state = rows
            .iter()
            .position(|(label, _)| *label == "State")
            .map_or(0, |i| i + 1);
        rows.insert(after_state, ("Attention", attention.label().to_owned()));
    }
    rows
}

fn outage_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let outage = &ticket.outage;
    vec![
        ("Number", ticket.number.clone()),
        ("Short description", ticket.short_description.clone()),
        ("Type", text_or(&outage.outage_type, "-")),
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        ("Begin", text_or(&outage.begin, "-")),
        ("End", text_or(&outage.end, "-")),
        ("Duration", text_or(&outage.duration, "-")),
    ]
}

/// Detail fields of a change; the plans follow the description as sections.
fn change_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let change = &ticket.change_details;
    let mut rows = vec![
        ("Number", ticket.number.clone()),
        ("Short description", ticket.short_description.clone()),
        ("Type", text_or(&change.change_type, "-")),
        ("State", ticket.state.clone()),
        ("Phase", text_or(&change.phase, "-")),
        ("Approval", text_or(&change.approval, "-")),
        ("Risk", text_or(&change.risk, "-")),
        ("Priority", ticket.priority.clone()),
        ("Impact", text_or(&ticket.impact, "-")),
        ("Urgency", text_or(&ticket.urgency, "-")),
        ("Requested by", reference(&change.requested_by, "-")),
        ("Change manager", reference(&change.u_change_manager, "-")),
        ("Opened by", reference(&ticket.opened_by, "-")),
        ("Assigned to", reference(&ticket.assigned_to, "Unassigned")),
        (
            "Assignment group",
            reference(&ticket.assignment_group, "Unassigned"),
        ),
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        (
            "Competence center",
            reference(&ticket.u_competence_center, "-"),
        ),
        ("Planned start", text_or(&change.start_date, "-")),
        ("Planned end", text_or(&change.end_date, "-")),
        ("Actual start", text_or(&change.work_start, "-")),
        ("Actual end", text_or(&change.work_end, "-")),
        ("Conflict status", text_or(&change.conflict_status, "-")),
    ];
    if !change.close_code.is_empty() {
        rows.push(("Close code", change.close_code.clone()));
    }
    rows
}

/// Detail fields only change tasks have, appended to the task rows.
fn change_task_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let task = &ticket.change_task;
    let mut rows = vec![
        ("Type", text_or(&task.change_task_type, "-")),
        ("Planned start", text_or(&task.planned_start_date, "-")),
        ("Planned end", text_or(&task.planned_end_date, "-")),
    ];
    if task.on_hold {
        rows.push(("On hold", text_or(&task.on_hold_reason, "Yes")));
    }
    let close_code = &ticket.change_details.close_code;
    if !close_code.is_empty() {
        rows.push(("Close code", close_code.clone()));
    }
    rows
}

/// Detail fields only problems have, appended to the common rows.
fn problem_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let problem = &ticket.problem;
    let mut rows = vec![
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        (
            "Known error",
            if problem.known_error { "Yes" } else { "No" }.to_owned(),
        ),
    ];
    if !problem.resolution_code.is_empty() {
        rows.push(("Resolution code", problem.resolution_code.clone()));
    }
    rows
}

/// Kind-specific detail sections as Markdown (empty ones are left out).
pub fn close_sections(kind: TicketKind, ticket: &Ticket) -> String {
    let change = &ticket.change_details;
    let problem = &ticket.problem;
    let outage = &ticket.outage;
    let details = if kind == TicketKind::Outage {
        ""
    } else {
        outage.details.as_str()
    };
    let mut markdown = String::new();
    let plans = PlanField::ALL.map(|field| (field.label(), field.current(change)));
    for (label, text) in plans.into_iter().chain([
        ("Cause notes", problem.cause_notes.as_str()),
        ("Workaround", problem.workaround.as_str()),
        ("Fix notes", problem.fix_notes.as_str()),
        ("Close notes", change.close_notes.as_str()),
        ("Details", details),
        ("Message", outage.message.as_str()),
    ]) {
        if !text.trim().is_empty() {
            markdown.push_str(&format!("\n## {label}\n\n{}\n", text.trim()));
        }
    }
    markdown
}

/// The possible next states of a change as a Markdown section.
pub fn next_states_section(states: &[String]) -> String {
    let mut markdown = "\n## Next states\n\n".to_owned();
    if states.is_empty() {
        markdown.push_str("*None.*\n");
    }
    for state in states {
        markdown.push_str(&format!("* {state}\n"));
    }
    markdown
}

/// Detail fields incident and change tasks have; the parent is listed under "Related".
const TASK_ROWS: [&str; 7] = [
    "Number",
    "Short description",
    "State",
    "Priority",
    "Opened by",
    "Assigned to",
    "Assignment group",
];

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

pub fn format_metadata(kind: TicketKind, ticket: &Ticket, attention: Option<Attention>) -> String {
    metadata_table(kind, ticket, attention, None)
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

/// The description section as Markdown, with image markers numbered like the image list.
pub fn description_section(kind: TicketKind, ticket: &Ticket, images: &[ImageRef]) -> String {
    let markdown = description_markdown(
        ticket.description_html(kind),
        ticket.description_plain(kind),
        &description_markers(images),
    )
    .unwrap_or_else(|| "*No description available.*".to_owned());
    format!("## Description\n\n{markdown}\n")
}

/// Description, close sections, next states (followed by `transition_hint`), and the timeline.
pub fn detail_document(
    kind: TicketKind,
    ticket: &Ticket,
    images: &[ImageRef],
    next_states: Option<&[String]>,
    transition_hint: &str,
    activity: &[ActivityEntry],
    view: ActivityView,
) -> Document {
    let mut document = Document::default();
    document.markdown(description_section(kind, ticket, images));
    if kind.shows_close_sections() {
        document.markdown(close_sections(kind, ticket));
        if let Some(states) = next_states {
            document.markdown(format!(
                "{}\n{transition_hint}",
                next_states_section(states)
            ));
        }
    }
    document.append(activity_document(activity, view, images));
    document
}

fn text_or(value: &str, missing: &str) -> String {
    if value.is_empty() {
        missing.to_owned()
    } else {
        value.to_owned()
    }
}

/// The numbered link list printed after a styled `show`.
fn format_links(rendered: &Rendered) -> String {
    markdown::to_ansi(&markdown::links_section(&rendered.links), true)
}

fn terminal_width() -> usize {
    crossterm::terminal::size().map_or(100, |(width, _)| usize::from(width))
}

/// Renders Markdown with styles on a terminal, or returns it unchanged otherwise.
fn render_markdown(markdown: &str, styled: bool) -> String {
    if styled {
        let mut document = Document::default();
        document.markdown(markdown);
        markdown::to_ansi(&document.render(terminal_width()), true)
    } else {
        markdown.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        serde_json::from_str(
            r#"{"number":"INC001","short_description":"Cannot sign in","state":"In Progress","priority":"2 - High","impact":"3 - Low","urgency":"","caller_id":{"display_value":"Grace Hopper"},"u_affected_user":{"display_value":"Alan Turing"},"opened_by":"","company":{"display_value":"Uni Bern"},"assigned_to":{"display_value":"Ada Lovelace","link":"https://x.invalid/u/1"},"assignment_group":"","u_description_html":"<h1>Steps</h1><p>Reset <b>password</b></p>","description":"plain","business_service":{"display_value":"Email","link":"https://x.invalid/s/1"},"comments_and_work_notes":"journal"}"#,
        )
        .unwrap()
    }

    #[test]
    fn ticket_browser_url_uses_portal_ticket_view_for_each_kind() {
        let base = Url::parse("https://portal.example/base").unwrap();
        let mut ticket = ticket();
        ticket.sys_id = "0123456789abcdef0123456789abcdef".into();

        for (kind, table) in [
            (TicketKind::Incident, "incident"),
            (TicketKind::UniBeCase, "sn_customerservice_unibe_case"),
            (TicketKind::IncidentTask, "incident_task"),
            (TicketKind::ChangeTask, "change_task"),
        ] {
            let url = ticket_browser_url(&base, kind, &ticket).unwrap();
            assert_eq!(url.path(), "/sp");
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(query.get("id").map(String::as_str), Some("ticket"));
            assert_eq!(query.get("table").map(String::as_str), Some(table));
            assert_eq!(
                query.get("sys_id").map(String::as_str),
                Some(ticket.sys_id.as_str())
            );
        }
    }

    #[test]
    fn ticket_browser_url_rejects_invalid_sys_id() {
        let base = Url::parse("https://portal.example").unwrap();
        assert!(ticket_browser_url(&base, TicketKind::Incident, &ticket()).is_err());
    }

    #[test]
    fn list_renders_table_or_empty_message() {
        assert_eq!(
            format_list(TicketKind::Incident, &[]),
            "No incidents found."
        );

        let summary: TicketSummary = serde_json::from_str(
            r#"{"number":"INC001","short_description":"Broken","state":"New","priority":"3 - Moderate","assignment_group":{"display_value":"Service Desk"},"assigned_to":{"display_value":"Ada Lovelace"}}"#,
        )
        .unwrap();
        let rows = [
            ListRow {
                summary: summary.clone(),
                attention: Some(Attention::Reply),
            },
            ListRow {
                summary,
                attention: None,
            },
        ];
        let output = format_list(TicketKind::Incident, &rows);
        assert!(output.contains("Reply"), "{output}");
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(json[0]["attention"], "reply");
        assert_eq!(json[0]["number"], "INC001");
        assert!(json[1].get("attention").is_none());
        assert!(json[1].get("sys_updated_on").is_none());

        assert!(output.contains("Assignment group"));
        assert!(output.contains("Assigned to"));
        assert!(output.contains('│'));
        for value in [
            "INC001",
            "3 - Moderate",
            "New",
            "Service Desk",
            "Ada Lovelace",
            "Broken",
        ] {
            assert!(output.contains(value), "{value} missing in {output}");
        }
    }

    #[test]
    fn case_metadata_and_list_omit_incident_wording() {
        let metadata = format_metadata(TicketKind::UniBeCase, &ticket(), None);

        assert!(!metadata.contains("Caller"), "{metadata}");
        assert!(metadata.contains("Affected user"));
        assert_eq!(
            format_list(TicketKind::UniBeCase, &[]),
            "No UniBe cases found."
        );
    }

    #[test]
    fn metadata_table_shows_references_and_placeholders() {
        let output = format_metadata(TicketKind::Incident, &ticket(), None);

        assert!(output.contains("Ada Lovelace"));
        assert!(output.contains("Unassigned"));
        assert!(output.contains("Email"));
        assert!(!output.contains("https://x.invalid"));
        for value in [
            "Impact",
            "3 - Low",
            "Urgency",
            "Grace Hopper",
            "Affected user",
            "Alan Turing",
            "Opened by",
            "Uni Bern",
        ] {
            assert!(output.contains(value), "{value} missing in {output}");
        }
    }

    #[test]
    fn change_shows_change_metadata_and_plans() {
        let ticket: Ticket = serde_json::from_str(
            r#"{"number":"CHG001","short_description":"Patch","state":"Assess",
                "type":"Normal","phase":"Requested","risk":"Moderate",
                "cmdb_ci":{"display_value":"web01","link":"https://x/api/now/table/cmdb_ci/0123456789abcdef0123456789abcdef"},
                "start_date":"23.12.2026 09:00:00","backout_plan":"Roll back",
                "test_plan":"  ","close_notes":"Done"}"#,
        )
        .unwrap();
        let rows = metadata_rows(TicketKind::Change, &ticket, None);
        let row = |label| {
            rows.iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(row("Type"), Some("Normal"));
        assert_eq!(row("Configuration item"), Some("web01"));
        assert_eq!(row("Planned start"), Some("23.12.2026 09:00:00"));
        assert_eq!(row("Actual end"), Some("-"));
        assert_eq!(row("Caller"), None);
        assert_eq!(row("Close code"), None);

        let sections = close_sections(TicketKind::Change, &ticket);
        assert!(
            sections.contains("## Backout plan\n\nRoll back"),
            "{sections}"
        );
        assert!(sections.contains("## Close notes\n\nDone"), "{sections}");
        assert!(!sections.contains("Test plan"), "{sections}");
        assert!(!sections.contains("Justification"), "{sections}");
    }

    #[test]
    fn shows_readable_watch_lists_with_resolved_names() {
        let mut ticket: Ticket = serde_json::from_str(r#"{"number":"TASK001"}"#).unwrap();
        ticket.watchers = crate::watchers::Watchers::from_raw(
            ("0123456789abcdef0123456789abcdef,x@unibe.ch", ""),
            ("", ""),
            &std::collections::HashMap::from([(
                "0123456789abcdef0123456789abcdef".to_owned(),
                "Blaser, Michael (ID)".to_owned(),
            )]),
        );
        let rows = metadata_rows(TicketKind::IncidentTask, &ticket, None);
        let row = |label| {
            rows.iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(row("Watch list"), Some("Blaser, Michael (ID); x@unibe.ch"));
        // Incident tasks cannot read their work notes list.
        assert_eq!(row("Work notes list"), None);
        let outage = metadata_rows(TicketKind::Outage, &ticket, None);
        assert!(!outage.iter().any(|(label, _)| *label == "Watch list"));
    }

    #[test]
    fn change_task_shows_task_rows_type_hold_and_close_fields() {
        let ticket: Ticket = serde_json::from_str(
            r#"{"number":"CTASK001","short_description":"Swap","state":"Closed",
                "priority":"4 - Low","impact":"3 - Low","change_task_type":"Implementation",
                "planned_start_date":"23.12.2026 09:00:00","on_hold":"true",
                "on_hold_reason":"Awaiting vendor","close_code":"Successful",
                "close_notes":"Swapped","change_request":{"display_value":"CHG001",
                "link":"https://x/api/now/table/change_request/0123456789abcdef0123456789abcdef"}}"#,
        )
        .unwrap();
        let rows = metadata_rows(TicketKind::ChangeTask, &ticket, None);
        let labels: Vec<_> = rows.iter().map(|(label, _)| *label).collect();
        assert_eq!(
            labels,
            [
                "Number",
                "Short description",
                "State",
                "Priority",
                "Opened by",
                "Assigned to",
                "Assignment group",
                "Type",
                "Planned start",
                "Planned end",
                "On hold",
                "Close code",
                "Watch list",
                "Work notes list",
            ]
        );
        assert_eq!(rows[10].1, "Awaiting vendor");
        assert_eq!(
            ticket.change_request.as_ref().unwrap().display_value,
            "CHG001"
        );
        assert!(
            close_sections(TicketKind::ChangeTask, &ticket).contains("## Close notes\n\nSwapped")
        );
    }

    #[test]
    fn problem_shows_known_error_resolution_code_and_analysis_sections() {
        let ticket: Ticket = serde_json::from_str(
            r#"{"number":"PRB001","short_description":"Mail down","state":"Resolved",
                "known_error":"true","resolution_code":"Fix Applied",
                "cmdb_ci":{"display_value":"Exchange","link":""},
                "cause_notes":"Certificate expired","workaround":"Use webmail",
                "fix_notes":"Renewed","close_notes":"Done"}"#,
        )
        .unwrap();
        let rows = metadata_rows(TicketKind::Problem, &ticket, None);
        let find = |label| {
            rows.iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(find("Configuration item"), Some("Exchange"));
        assert_eq!(find("Known error"), Some("Yes"));
        assert_eq!(find("Resolution code"), Some("Fix Applied"));
        let sections = close_sections(TicketKind::Problem, &ticket);
        let order: Vec<_> = ["Cause notes", "Workaround", "Fix notes", "Close notes"]
            .iter()
            .map(|label| sections.find(&format!("## {label}\n\n")).unwrap())
            .collect();
        assert!(order.is_sorted(), "{sections}");
        assert!(
            sections.contains("## Workaround\n\nUse webmail"),
            "{sections}"
        );
    }

    #[test]
    fn outage_shows_public_details_and_images_without_duplicate_sections() {
        let body = br#"{"result":{"number":"OUT0001072","short_description":"Mail unavailable",
            "type":{"value":"unplanned","display_value":"Unplanned"},
            "details":{"value":"<p>Maintenance <b>window</b> <img src=\"https://x.invalid/outage.png\" alt=\"Status\"></p>",
                "display_value":"<p>Maintenance <b>window</b> <img src=\"https://x.invalid/outage.png\" alt=\"Status\"></p>"},
            "message":{"value":"Use webmail","display_value":"Use webmail"}}}"#;
        let ticket =
            crate::ticket::parse_lookup_response(body, TicketKind::Outage, "OUT0001072").unwrap();
        let base = reqwest::Url::parse("https://x.invalid/").unwrap();
        let images =
            crate::images::collect_images(ticket.description_html(TicketKind::Outage), &base, &[]);

        assert_eq!(images.len(), 1);
        let description = render_markdown(
            &description_section(TicketKind::Outage, &ticket, &images),
            false,
        );
        assert!(
            description.contains("Maintenance **window** [image 1: Status]"),
            "{description}"
        );
        let sections = close_sections(TicketKind::Outage, &ticket);
        assert!(!sections.contains("## Details"), "{sections}");
        assert!(sections.contains("## Message\n\nUse webmail"), "{sections}");
        let json = serde_json::to_value(&ticket).unwrap();
        assert_eq!(json["outage_type"], "Unplanned");
        assert!(json.get("type").is_none());
    }

    #[test]
    fn json_detail_includes_activity_only_when_requested() {
        let ticket = ticket();
        let activity =
            crate::activity::parse_journal("10.12.2026 15:57:13 - Tech (Work notes)\nchecked\n");
        let json = serde_json::to_value(TicketDetail {
            ticket: &ticket,
            attention: Some(Attention::New),
            related: None,
            activity: Some(&activity),
            next_states: None,
        })
        .unwrap();
        let without = serde_json::to_value(TicketDetail {
            ticket: &ticket,
            attention: None,
            related: None,
            activity: None,
            next_states: None,
        })
        .unwrap();

        assert!(without.get("activity").is_none());
        assert!(without.get("attention").is_none());
        assert!(without.get("sys_updated_by").is_none());
        assert!(without.get("related").is_none());
        assert!(without.get("incident").is_none());
        assert!(without.get("next_states").is_none());
        assert!(without.get("type").is_none());
        assert!(without.get("change").is_none());

        assert_eq!(json["number"], "INC001");
        assert_eq!(json["attention"], "new");
        assert_eq!(json["caller_id"]["display_value"], "Grace Hopper");
        assert_eq!(json["activity"][0]["type"], "work_note");
        assert_eq!(json["activity"][0]["text"], "checked");
        assert!(json.get("comments_and_work_notes").is_none());
    }

    #[test]
    fn detail_document_shows_conversation_with_links() {
        let mut ticket = ticket();
        ticket.u_description_html =
            r#"<p>Texte: <a href="https://x.invalid/doc">NL.docx</a></p>"#.into();
        let activity = crate::activity::parse_journal(
            "10.12.2026 15:57:13 - Tech (Additional comments)\nHallo *du* https://x.invalid/a\n",
        );

        let document = detail_document(
            TicketKind::Incident,
            &ticket,
            &[],
            None,
            "",
            &activity,
            ActivityView::Conversation,
        );
        let markdown = document.to_markdown();
        let rendered = document.render(80);
        let text: Vec<String> = rendered.lines.iter().map(|line| line.plain()).collect();

        assert!(markdown.contains("[NL.docx](https://x.invalid/doc)"));
        assert!(markdown.contains("## Conversation"));
        assert!(markdown.contains("> Hallo \\*du\\* https://x.invalid/a"));
        assert!(text.contains(&"Texte: NL.docx[1]".to_owned()), "{text:?}");
        assert!(
            text.contains(&"│ Hallo *du* https://x.invalid/a[2]".to_owned()),
            "{text:?}"
        );
        assert_eq!(rendered.sections, vec![0, 4]);
        assert_eq!(rendered.entries, vec![6]);
        let links = format_links(&rendered);
        assert!(links.contains("\x1b]8;;https://x.invalid/doc\x1b\\"));
        assert!(links.contains("[2] "));
        assert!(links.contains("https://x.invalid/a\x1b[0m"));
    }

    #[test]
    fn plain_description_is_markdown_without_ansi() {
        let output = render_markdown(
            &description_section(TicketKind::Incident, &ticket(), &[]),
            false,
        );

        assert!(output.contains("# Steps"));
        assert!(output.contains("**password**"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn description_marks_images_and_list_numbers_them() {
        let mut ticket = ticket();
        ticket.u_description_html =
            r#"<p>See <img src="https://x.invalid/a.png" alt="Error dialog"></p>"#.into();
        let base = reqwest::Url::parse("https://x.invalid/").unwrap();
        let images = crate::images::collect_images(&ticket.u_description_html, &base, &[]);

        let description = render_markdown(
            &description_section(TicketKind::Incident, &ticket, &images),
            false,
        );
        let list = format_image_list(&images);

        assert!(
            description.contains("See [image 1: Error dialog]"),
            "{description}"
        );
        assert!(
            list.contains("Error dialog") && list.contains("description"),
            "{list}"
        );
    }

    #[test]
    fn attachment_list_uses_display_fallbacks() {
        let attachments = vec![
            Attachment {
                sys_id: "abc123".into(),
                file_name: "report.pdf".into(),
                content_type: "application/pdf".into(),
            },
            Attachment {
                sys_id: "def456".into(),
                file_name: String::new(),
                content_type: String::new(),
            },
        ];

        let list = format_attachment_list(&attachments);

        assert!(list.contains("report.pdf"), "{list}");
        assert!(list.contains("application/pdf"), "{list}");
        assert!(list.contains("attachment"), "{list}");
    }

    #[test]
    fn styled_description_renders_markdown() {
        let output = render_markdown(
            &description_section(TicketKind::Incident, &ticket(), &[]),
            true,
        );

        assert!(output.contains("Steps"));
        assert!(output.contains("password"));
        assert!(!output.contains("**password**"));
    }

    #[test]
    fn assignment_commands_require_terminal() {
        assert!(require_terminal(true, "pick").is_ok());
        let error = require_terminal(false, "choose an assignee").unwrap_err();
        assert!(error.to_string().contains("interactive terminal"));
    }
}
