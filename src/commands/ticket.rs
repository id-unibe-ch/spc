use std::io::IsTerminal;

use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use comfy_table::{Attribute, Cell, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use serde::Serialize;
use termimad::MadSkin;
use url::Url;

use crate::actions::{self, Interaction, load_activity, load_images, load_related};
use crate::activity::{ActivityEntry, activity_markdown};
use crate::client::ServiceNowClient;
use crate::creation::CreateField;
use crate::credentials::KeyringCredentialStore;
use crate::description::description_markdown;
use crate::editor;
use crate::images::{
    self, ImageRef, description_markers, render_in_terminal, terminal_graphics_supported,
};
use crate::journal::JournalKind;
use crate::list_filter::ListOptions;
use crate::query::{Column, Sort};
use crate::ticket::{
    ListRequest, Reference, Related, Ticket, TicketKind, TicketSummary, normalize_number,
};

#[derive(Debug, Subcommand)]
pub enum TicketAction {
    /// List active tickets, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single ticket
    Show(ShowArgs),
    /// List images of a ticket and open one in the browser
    Images(ImagesArgs),
    /// Change the assignment group of a ticket
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person a ticket is assigned to
    AssignedTo(AssignedToArgs),
    /// Change service, service offering, and assignment group in one update
    Categorize(CategorizeArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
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
}

impl IncidentCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.action {
            IncidentAction::Ticket(action) => action.run(TicketKind::Incident).await,
            IncidentAction::CreateTask(args) => args.run().await,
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
}

impl CaseCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.action {
            CaseAction::Ticket(action) => action.run(TicketKind::UniBeCase).await,
            CaseAction::CreateIncident(args) => args.run().await,
        }
    }
}

/// `spc task`: the actions incident tasks support.
#[derive(Debug, Args)]
pub struct TaskCommand {
    #[command(subcommand)]
    pub action: TaskAction,
}

#[derive(Debug, Subcommand)]
pub enum TaskAction {
    /// List active incident tasks, newest first; filter, search, and sort with options
    List(ListArgs),
    /// Show a single incident task and its incident
    Show(ShowArgs),
    /// Change the assignment group of a task
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person a task is assigned to
    AssignedTo(AssignedToArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
    /// Close a task with a closing state and notes
    Resolve(ResolveArgs),
}

impl TaskCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let action = match self.action {
            TaskAction::List(args) => TicketAction::List(args),
            TaskAction::Show(args) => TicketAction::Show(args),
            TaskAction::AssignmentGroup(args) => TicketAction::AssignmentGroup(args),
            TaskAction::AssignedTo(args) => TicketAction::AssignedTo(args),
            TaskAction::WorkNote(args) => TicketAction::WorkNote(args),
            TaskAction::Resolve(args) => TicketAction::Resolve(args),
        };
        action.run(TicketKind::IncidentTask).await
    }
}

impl TicketAction {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        match self {
            TicketAction::List(args) => args.run(kind).await,
            TicketAction::Show(args) => args.run(kind).await,
            TicketAction::Images(args) => args.run(kind).await,
            TicketAction::AssignmentGroup(args) => args.run(kind).await,
            TicketAction::AssignedTo(args) => args.run(kind).await,
            TicketAction::Categorize(args) => args.run(kind).await,
            TicketAction::WorkNote(args) => args.run(kind).await,
            TicketAction::Reply(args) => args.run(kind).await,
            TicketAction::Resolve(args) => args.run(kind).await,
            TicketAction::Create(args) => args.run(kind).await,
        }
    }
}

fn client() -> anyhow::Result<ServiceNowClient> {
    ServiceNowClient::new(&KeyringCredentialStore::load()?)
}

fn print_warning(text: String) {
    eprintln!("warning: {text}");
}

/// Asks through dialoguer prompts and `$EDITOR`, printing results to stdout.
struct Terminal;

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
        help: Vec<String>,
        style: editor::CommentStyle,
    ) -> anyhow::Result<Option<String>> {
        editor::edit(initial, &help, style)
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
    related: Option<&'a Related>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<&'a [ActivityEntry]>,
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

Examples:
  spc incident list -f 'assignee:me state:new,\"in progress\"'
  spc incident list -f 'group:mine -priority:4,5 vpn' --sort priority --sort-direction asc
  spc case list --assigned-to-group --all -s printer";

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
        let client = client()?;
        let query = options.query(&client, kind).await?;
        let tickets = client.list(kind, &query, request).await?;
        let output = match self.format {
            OutputFormat::Json => serde_json::to_string_pretty(&tickets)?,
            OutputFormat::Text => format_list(kind, &tickets),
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
    /// Show the activity timeline (work notes, comments and field changes)
    #[arg(long)]
    pub timeline: bool,
}

impl ShowArgs {
    pub async fn run(self, kind: TicketKind) -> anyhow::Result<()> {
        let number = normalize_number(kind, &self.number)?;
        let client = client()?;
        let ticket = client.ticket(kind, number).await?;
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
        let related = load_related(&client, kind, &ticket, &mut print_warning).await;
        let activity = if self.timeline {
            Some(load_activity(&client, kind, &ticket, &mut print_warning).await)
        } else {
            None
        };
        match self.format {
            OutputFormat::Json => {
                let detail = TicketDetail {
                    ticket: &ticket,
                    related: (!related.is_empty()).then_some(&related),
                    activity: activity.as_deref(),
                };
                println!("{}", serde_json::to_string_pretty(&detail)?);
            }
            OutputFormat::Text => {
                let images = if kind.supports_images() {
                    load_images(&client, kind, &ticket, &mut print_warning).await
                } else {
                    Vec::new()
                };
                let styled = std::io::stdout().is_terminal();
                println!("{}", format_metadata(kind, &ticket));
                if !related.is_empty() {
                    println!();
                    print!("{}", render_markdown("## Related\n", styled));
                    println!("{}", related_table(&related, None));
                }
                println!();
                print!("{}", format_description(&ticket, &images, styled));
                if let Some(activity) = &activity {
                    println!();
                    print!("{}", format_activity(activity, styled));
                }
                if !images.is_empty() {
                    println!();
                    print_images(&client, kind, &ticket.number, &images, styled).await;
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
        let client = client()?;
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
            &client()?,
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
        actions::assigned_to(&client()?, kind, &self.number, self.me, &mut Terminal).await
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
            &client()?,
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
    actions::add_journal(&client()?, kind, number, journal, message, &mut Terminal).await
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    /// Ticket number (e.g. INC0012345 or UniBe0003963)
    pub number: String,
    /// Resolution code (closing state for tasks), value or label (skips the picker)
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
            &client()?,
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
    /// Service offering of the service (name or sys_id)
    #[arg(long, value_name = "NAME")]
    pub offering: Option<String>,
    /// Assignment group (name or sys_id)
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
        actions::create(&client()?, kind, self.input(), &mut Terminal).await?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct CreateTaskArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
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
}

impl CreateTaskArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "create the incident task")?;
        let values = [
            (CreateField::AssignmentGroup, self.group),
            (CreateField::AssignedTo, self.assigned_to),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.map(|value| (field, value)))
        .collect();
        let input = actions::CreateInput {
            short_description: self.short_description,
            description: self.description,
            values,
            ..actions::CreateInput::default()
        };
        actions::create_task(&client()?, &self.number, input, &mut Terminal).await?;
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
            &client()?,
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

pub fn format_list(kind: TicketKind, tickets: &[TicketSummary]) -> String {
    if tickets.is_empty() {
        return format!("No {} found.", kind.plural());
    }

    let mut table = new_table();
    table.set_header(
        [
            "Number",
            "Priority",
            "State",
            "Assignment group",
            "Assigned to",
            "Short description",
        ]
        .map(header),
    );
    for ticket in tickets {
        table.add_row([
            ticket.number.clone(),
            ticket.priority.clone(),
            ticket.state.clone(),
            reference(&ticket.assignment_group, "Unassigned"),
            reference(&ticket.assigned_to, "-"),
            ticket.short_description.clone(),
        ]);
    }
    table.to_string()
}

/// Labelled detail fields in display order (the caller is omitted for tables without one).
fn metadata_rows(kind: TicketKind, ticket: &Ticket) -> Vec<(&'static str, String)> {
    let mut rows = vec![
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
    ];
    if !kind.has_caller() {
        rows.retain(|(label, _)| *label != "Caller");
    }
    if kind == TicketKind::IncidentTask {
        rows.retain(|(label, _)| TASK_ROWS.contains(label));
    }
    rows
}

/// Detail fields an incident task has; the incident is listed under "Related".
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

pub fn format_metadata(kind: TicketKind, ticket: &Ticket) -> String {
    metadata_table(kind, ticket, None)
}

/// The metadata table, wrapped to `width` columns when given.
pub fn metadata_table(kind: TicketKind, ticket: &Ticket, width: Option<u16>) -> String {
    let mut table = new_table();
    if let Some(width) = width {
        table.set_width(width);
    }
    for (label, value) in metadata_rows(kind, ticket) {
        table.add_row([header(label), Cell::new(value)]);
    }
    table.to_string()
}

/// Renders the description as styled Markdown on a terminal, or as raw Markdown otherwise.
pub fn format_description(ticket: &Ticket, images: &[ImageRef], styled: bool) -> String {
    render_markdown(&description_section(ticket, images), styled)
}

/// The description section as Markdown, with image markers numbered like the image list.
pub fn description_section(ticket: &Ticket, images: &[ImageRef]) -> String {
    let markdown = description_markdown(
        &ticket.u_description_html,
        &ticket.description,
        &description_markers(images),
    )
    .unwrap_or_else(|| "*No description available.*".to_owned());
    format!("## Description\n\n{markdown}\n")
}

fn text_or(value: &str, missing: &str) -> String {
    if value.is_empty() {
        missing.to_owned()
    } else {
        value.to_owned()
    }
}

/// Renders the activity timeline as styled Markdown on a terminal, or as raw Markdown otherwise.
pub fn format_activity(entries: &[ActivityEntry], styled: bool) -> String {
    render_markdown(&activity_section(entries), styled)
}

pub fn activity_section(entries: &[ActivityEntry]) -> String {
    format!("## Activity\n\n{}", activity_markdown(entries))
}

fn render_markdown(markdown: &str, styled: bool) -> String {
    if styled {
        MadSkin::default().term_text(markdown).to_string()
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
        let output = format_list(TicketKind::Incident, &[summary]);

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
        let metadata = format_metadata(TicketKind::UniBeCase, &ticket());

        assert!(!metadata.contains("Caller"), "{metadata}");
        assert!(metadata.contains("Affected user"));
        assert_eq!(
            format_list(TicketKind::UniBeCase, &[]),
            "No UniBe cases found."
        );
    }

    #[test]
    fn metadata_table_shows_references_and_placeholders() {
        let output = format_metadata(TicketKind::Incident, &ticket());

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
    fn json_detail_includes_activity_only_when_requested() {
        let ticket = ticket();
        let activity =
            crate::activity::parse_journal("10.12.2026 15:57:13 - Tech (Work notes)\nchecked\n");
        let json = serde_json::to_value(TicketDetail {
            ticket: &ticket,
            related: None,
            activity: Some(&activity),
        })
        .unwrap();
        let without = serde_json::to_value(TicketDetail {
            ticket: &ticket,
            related: None,
            activity: None,
        })
        .unwrap();

        assert!(without.get("activity").is_none());
        assert!(without.get("related").is_none());
        assert!(without.get("incident").is_none());

        assert_eq!(json["number"], "INC001");
        assert_eq!(json["caller_id"]["display_value"], "Grace Hopper");
        assert_eq!(json["activity"][0]["type"], "work_note");
        assert_eq!(json["activity"][0]["text"], "checked");
        assert!(json.get("comments_and_work_notes").is_none());
    }

    #[test]
    fn plain_activity_has_heading_and_no_ansi() {
        let activity = crate::activity::parse_journal(
            "10.12.2026 15:57:13 - Tech (Additional comments)\nHallo\n",
        );

        let output = format_activity(&activity, false);

        assert!(output.starts_with("## Activity"));
        assert!(output.contains("> Hallo"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn plain_description_is_markdown_without_ansi() {
        let output = format_description(&ticket(), &[], false);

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

        let description = format_description(&ticket, &images, false);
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
    fn styled_description_renders_markdown() {
        let output = format_description(&ticket(), &[], true);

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
