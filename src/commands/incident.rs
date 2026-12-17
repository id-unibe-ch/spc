use std::io::IsTerminal;

use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use comfy_table::{Attribute, Cell, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use serde::Serialize;
use termimad::MadSkin;

use crate::activity::{ActivityEntry, activity_markdown, parse_journal};
use crate::assignment::{
    AssignmentForm, AssignmentUpdate, Choice, Target, assignee_update, default_work_note, find_me,
    group_update, normalize_work_note, picker_items, selected_target,
};
use crate::cli::GlobalArgs;
use crate::client::ServiceNowClient;
use crate::credentials::KeyringCredentialStore;
use crate::description::description_markdown;
use crate::editor;
use crate::images::{
    self, ImageRef, collect_images, description_markers, render_in_terminal, temp_file_name,
    terminal_graphics_supported, write_temp_image,
};
use crate::incident::{
    Incident, IncidentListRequest, IncidentSummary, Reference, normalize_incident_number,
};
use crate::journal::{JournalEntry, JournalKind, quote};
use crate::resolution::{Resolution, display};

#[derive(Debug, Args)]
pub struct IncidentCommand {
    #[command(subcommand)]
    pub action: IncidentAction,
}

#[derive(Debug, Subcommand)]
pub enum IncidentAction {
    /// List incidents
    List(ListArgs),
    /// Show a single incident
    Show(ShowArgs),
    /// List images of an incident and open one in the browser
    Images(ImagesArgs),
    /// Change the assignment group of an incident
    AssignmentGroup(AssignmentGroupArgs),
    /// Change the person an incident is assigned to
    AssignedTo(AssignedToArgs),
    /// Add an internal work note (opens $VISUAL/$EDITOR)
    WorkNote(WorkNoteArgs),
    /// Add an additional comment that is sent to the customer (opens $VISUAL/$EDITOR)
    Reply(ReplyArgs),
    /// Resolve an incident with a resolution code and notes
    Resolve(ResolveArgs),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

impl IncidentCommand {
    pub async fn run(self, global: &GlobalArgs) -> anyhow::Result<()> {
        match self.action {
            IncidentAction::List(args) => args.run(global).await,
            IncidentAction::Show(args) => args.run(global).await,
            IncidentAction::Images(args) => args.run(global).await,
            IncidentAction::AssignmentGroup(args) => args.run(global).await,
            IncidentAction::AssignedTo(args) => args.run(global).await,
            IncidentAction::WorkNote(args) => args.run(global).await,
            IncidentAction::Reply(args) => args.run(global).await,
            IncidentAction::Resolve(args) => args.run(global).await,
        }
    }
}

fn client() -> anyhow::Result<ServiceNowClient> {
    ServiceNowClient::new(&KeyringCredentialStore::load()?)
}

/// Collects description images and image attachments; attachment errors only produce a warning.
async fn load_images(client: &ServiceNowClient, incident: &Incident) -> Vec<ImageRef> {
    let attachments = if incident.sys_id.is_empty() {
        Vec::new()
    } else {
        client
            .image_attachments(&incident.sys_id)
            .await
            .unwrap_or_else(|error| {
                eprintln!("warning: could not load attachments: {error:#}");
                Vec::new()
            })
    };
    collect_images(
        &incident.u_description_html,
        client.base_url(),
        &attachments,
    )
}

#[derive(Serialize)]
struct IncidentDetail<'a> {
    #[serde(flatten)]
    incident: &'a Incident,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<&'a [ActivityEntry]>,
}

/// Loads the portal activity stream; falls back to the journal fields with a warning.
async fn load_activity(client: &ServiceNowClient, incident: &Incident) -> Vec<ActivityEntry> {
    let fallback = || parse_journal(&incident.comments_and_work_notes);
    if incident.sys_id.is_empty() {
        return fallback();
    }
    match client.incident_activity(&incident.sys_id).await {
        Ok(Some(entries)) => entries,
        Ok(None) => {
            eprintln!("warning: activity stream not found; showing notes and comments only");
            fallback()
        }
        Err(error) => {
            eprintln!(
                "warning: could not load activity stream ({error:#}); showing notes and comments only"
            );
            fallback()
        }
    }
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum number of incidents to return
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: u32,
    /// Number of incidents to skip
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
}

impl ListArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let request = IncidentListRequest::new(self.limit, self.offset)?;
        let incidents = client()?.list_incidents(request).await?;
        let output = match self.format {
            OutputFormat::Json => serde_json::to_string_pretty(&incidents)?,
            OutputFormat::Text => format_incident_list(&incidents),
        };
        println!("{output}");
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
    /// Show the activity timeline (work notes, comments and field changes)
    #[arg(long)]
    pub timeline: bool,
}

impl ShowArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let number = normalize_incident_number(&self.number)?;
        let client = client()?;
        let incident = client.incident(number).await?;
        let activity = if self.timeline {
            Some(load_activity(&client, &incident).await)
        } else {
            None
        };
        match self.format {
            OutputFormat::Json => {
                let detail = IncidentDetail {
                    incident: &incident,
                    activity: activity.as_deref(),
                };
                println!("{}", serde_json::to_string_pretty(&detail)?);
            }
            OutputFormat::Text => {
                let images = load_images(&client, &incident).await;
                let styled = std::io::stdout().is_terminal();
                println!("{}", format_incident_metadata(&incident));
                println!();
                print!("{}", format_description(&incident, &images, styled));
                if let Some(activity) = &activity {
                    println!();
                    print!("{}", format_activity(activity, styled));
                }
                if !images.is_empty() {
                    println!();
                    print_images(&client, &incident.number, &images, styled).await;
                }
            }
        }
        Ok(())
    }
}

/// Prints the image list and, on terminals with graphics support, the images themselves.
async fn print_images(client: &ServiceNowClient, number: &str, images: &[ImageRef], styled: bool) {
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
    println!("Open in browser: spc incident images {number} [--open <N>]");
}

#[derive(Debug, Args)]
pub struct ImagesArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Open image N (1-based) in the browser without prompting
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub open: Option<u32>,
}

impl ImagesArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let number = normalize_incident_number(&self.number)?;
        let client = client()?;
        let incident = client.incident(number).await?;
        let images = load_images(&client, &incident).await;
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

        let image = &images[index];
        let download = images::fetch(&client, image).await?;
        let content_type = download.content_type.as_deref().unwrap_or_default();
        let file_name = temp_file_name(&incident.number, index + 1, &image.name, content_type);
        let path = write_temp_image(&file_name, &download.bytes)?;
        open::that_detached(&path)
            .with_context(|| format!("failed to open {} in the browser", path.display()))?;
        println!("Opened {}", path.display());
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct AssignmentGroupArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Work note to add (default: editor prefilled with "Moving incident to <group>")
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub work_note: Option<String>,
}

impl AssignmentGroupArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "choose an assignment group")?;
        let (client, form) = load_assignment_form(&self.number).await?;
        ensure_editable(form.assignment_group.readonly, "assignment group")?;

        let groups = client
            .assignment_groups(&form.assignment_group.qualifier)
            .await
            .context("could not load assignment groups")?;
        let Some(group) = pick("Assignment group", &groups, &form.assignment_group.value)? else {
            return Ok(());
        };
        let valid_users = if group.sys_id.is_empty() || form.assigned_to.value.is_empty() {
            None
        } else {
            Some(
                client
                    .assignable_users(&form.assigned_to.qualifier, &group.sys_id)
                    .await
                    .context("could not check the assignee against the new group")?,
            )
        };
        let mut update = group_update(&form, group.clone(), valid_users.as_deref());
        if update.assigned_to.is_some() {
            ensure_editable(form.assigned_to.readonly, "assignee")?;
        }
        if !update.is_empty() {
            let help = editor_help(
                &form.number,
                "Work note (internal) explaining the assignment group change.",
            );
            let note = compose(self.work_note, &default_work_note(&group), &help)?;
            update.work_note = Some(normalize_work_note(&note.unwrap_or_default())?);
        }
        confirm_and_apply(&client, &form, update).await
    }
}

#[derive(Debug, Args)]
pub struct AssignedToArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Assign the incident to yourself without opening the picker
    #[arg(long)]
    pub me: bool,
}

impl AssignedToArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "choose and confirm an assignee")?;
        let (client, form) = load_assignment_form(&self.number).await?;
        ensure_editable(form.assigned_to.readonly, "assignee")?;
        if form.assignment_group.value.is_empty() {
            bail!(
                "incident {} has no assignment group; set one with `spc incident assignment-group {}`",
                form.number,
                form.number
            );
        }

        let users = client
            .assignable_users(&form.assigned_to.qualifier, &form.assignment_group.value)
            .await
            .context("could not load assignable users")?;
        let user = if self.me {
            let me = client.current_user().await?;
            let sys_id = me
                .user_sys_id
                .filter(|id| !id.is_empty())
                .context("could not determine your user id")?;
            Target::from_choice(find_me(&users, &sys_id, form.assignment_group.display())?)
        } else {
            match pick("Assigned to", &users, &form.assigned_to.value)? {
                Some(user) => user,
                None => return Ok(()),
            }
        };
        confirm_and_apply(&client, &form, assignee_update(&form, user)).await
    }
}

#[derive(Debug, Args)]
pub struct WorkNoteArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Work note text (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl WorkNoteArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        add_journal(&self.number, JournalKind::WorkNote, self.message).await
    }
}

#[derive(Debug, Args)]
pub struct ReplyArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Comment text (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl ReplyArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        add_journal(&self.number, JournalKind::Comment, self.message).await
    }
}

async fn add_journal(
    number: &str,
    kind: JournalKind,
    message: Option<String>,
) -> anyhow::Result<()> {
    require_terminal(interactive_terminal(), "confirm the change")?;
    let number = normalize_incident_number(number)?;
    let client = client()?;
    let incident = client.incident(number).await?;
    let purpose = match kind {
        JournalKind::WorkNote => "Work note (internal, only visible to agents).",
        JournalKind::Comment => "Additional comment: this text is SENT TO THE CUSTOMER.",
    };
    let help = editor_help(&incident_title(&incident), purpose);
    let Some(text) = compose(message, "", &help)? else {
        println!("Aborted: empty message.");
        return Ok(());
    };
    let entry = JournalEntry::new(kind, &text)?;
    eprintln!(
        "{}",
        format_preview(&incident_title(&incident), &[], kind.label(), &entry.text)
    );
    if !confirm(match kind {
        JournalKind::WorkNote => "Add this work note?",
        JournalKind::Comment => "Send this comment to the customer?",
    })? {
        println!("Cancelled.");
        return Ok(());
    }
    client.add_journal(&incident.sys_id, &entry).await?;
    let action = match kind {
        JournalKind::WorkNote => "Added work note to",
        JournalKind::Comment => "Sent comment on",
    };
    println!("{action} {}.", incident.number);
    Ok(())
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Resolution code value or label (skips the picker)
    #[arg(long, value_name = "CODE")]
    pub code: Option<String>,
    /// Resolution notes (skips the editor; a preview is still shown)
    #[arg(long, short = 'm', value_name = "TEXT")]
    pub message: Option<String>,
}

impl ResolveArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        require_terminal(interactive_terminal(), "confirm the resolution")?;
        let number = normalize_incident_number(&self.number)?;
        let client = client()?;
        let incident = client.incident(number).await?;
        let mut form = client.resolution_form(&incident.sys_id).await?;
        if form.number.is_empty() {
            form.number = incident.number.clone();
        }
        form.ensure_resolvable()?;

        let code = match &self.code {
            Some(code) => form.find_code(code)?.clone(),
            None => {
                let (labels, default) = form.code_picker();
                let selection = dialoguer::FuzzySelect::new()
                    .with_prompt("Resolution code (type to filter, Esc to cancel)")
                    .items(&labels)
                    .default(default)
                    .interact_opt()?;
                match selection.and_then(|index| form.close_code.choices.get(index)) {
                    Some(code) => code.clone(),
                    None => return Ok(()),
                }
            }
        };

        let title = incident_title(&incident);
        let help = editor_help(
            &title,
            &format!("Resolution notes for resolution code \"{}\".", code.label()),
        );
        let Some(notes) = compose(self.message, "", &help)? else {
            println!("Aborted: resolution notes are required.");
            return Ok(());
        };
        let resolution = Resolution::new(code, &notes)?;
        eprintln!(
            "{}",
            format_preview(
                &title,
                &resolution.describe(&form),
                "Resolution notes",
                &resolution.notes
            )
        );
        if !confirm("Resolve this incident?")? {
            println!("Cancelled.");
            return Ok(());
        }
        let resolved = client.resolve_incident(&form.sys_id, &resolution).await?;
        let number = if resolved.number.is_empty() {
            &form.number
        } else {
            &resolved.number
        };
        println!("Resolved {number}:");
        println!("  State: {}", display(&resolved.state));
        println!("  Resolution code: {}", display(&resolved.close_code));
        Ok(())
    }
}

fn incident_title(incident: &Incident) -> String {
    if incident.short_description.is_empty() {
        incident.number.clone()
    } else {
        format!("{} — {}", incident.number, incident.short_description)
    }
}

/// `#` lines shown below the text in the editor.
fn editor_help(title: &str, purpose: &str) -> Vec<String> {
    vec![
        title.to_owned(),
        purpose.to_owned(),
        String::new(),
        "Lines starting with '#' are ignored; an empty message aborts.".to_owned(),
        "You will see a preview and confirm before anything is sent.".to_owned(),
    ]
}

/// Returns `--message` text, or opens the editor; `None` if the text is empty.
fn compose(
    message: Option<String>,
    initial: &str,
    help: &[String],
) -> anyhow::Result<Option<String>> {
    match message {
        Some(message) => {
            let message = message.trim();
            Ok((!message.is_empty()).then(|| message.to_owned()))
        }
        None => editor::edit(initial, help),
    }
}

fn format_preview(title: &str, fields: &[String], label: &str, text: &str) -> String {
    let mut lines = vec![format!("{title}:")];
    lines.extend(fields.iter().map(|field| format!("  {field}")));
    lines.push(format!("  {label}:"));
    lines.push(quote(text));
    lines.join("\n")
}

fn confirm(prompt: &str) -> anyhow::Result<bool> {
    Ok(dialoguer::Confirm::new()
        .with_prompt(prompt)
        .default(false)
        .interact_opt()?
        .unwrap_or(false))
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

fn ensure_editable(readonly: bool, field: &str) -> anyhow::Result<()> {
    if readonly {
        bail!("the {field} of this incident cannot be changed");
    }
    Ok(())
}

async fn load_assignment_form(number: &str) -> anyhow::Result<(ServiceNowClient, AssignmentForm)> {
    let number = normalize_incident_number(number)?;
    let client = client()?;
    let incident = client.incident(number).await?;
    let mut form = client.assignment_form(&incident.sys_id).await?;
    if form.number.is_empty() {
        form.number = incident.number;
    }
    Ok((client, form))
}

/// Opens a picker with "Unassigned" first; `None` means the user cancelled.
fn pick(prompt: &str, choices: &[Choice], current: &str) -> anyhow::Result<Option<Target>> {
    let (labels, default) = picker_items(choices, current);
    let selection = dialoguer::FuzzySelect::new()
        .with_prompt(format!("{prompt} (type to filter, Esc to cancel)"))
        .items(&labels)
        .default(default)
        .interact_opt()?;
    selection
        .map(|index| selected_target(choices, index))
        .transpose()
}

async fn confirm_and_apply(
    client: &ServiceNowClient,
    form: &AssignmentForm,
    update: AssignmentUpdate,
) -> anyhow::Result<()> {
    if update.is_empty() {
        println!("No change.");
        return Ok(());
    }
    eprintln!("{}:", form.number);
    for line in update.describe(form) {
        eprintln!("  {line}");
    }
    let confirmed = dialoguer::Confirm::new()
        .with_prompt("Apply this change?")
        .default(false)
        .interact_opt()?
        .unwrap_or(false);
    if !confirmed {
        println!("Cancelled.");
        return Ok(());
    }
    let updated = client.update_assignment(&form.sys_id, &update).await?;
    let number = if updated.number.is_empty() {
        &form.number
    } else {
        &updated.number
    };
    println!("Updated {number}:");
    println!("  Assignment group: {}", updated.assignment_group.display());
    println!("  Assigned to: {}", updated.assigned_to.display());
    Ok(())
}

fn image_label(number: usize, image: &ImageRef) -> String {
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

pub fn format_incident_list(incidents: &[IncidentSummary]) -> String {
    if incidents.is_empty() {
        return "No incidents found.".to_owned();
    }

    let mut table = new_table();
    table.set_header(
        [
            "Number",
            "Priority",
            "State",
            "Assignment group",
            "Short description",
        ]
        .map(header),
    );
    for incident in incidents {
        table.add_row([
            incident.number.clone(),
            incident.priority.clone(),
            incident.state.clone(),
            reference(&incident.assignment_group, "Unassigned"),
            incident.short_description.clone(),
        ]);
    }
    table.to_string()
}

pub fn format_incident_metadata(incident: &Incident) -> String {
    let rows = [
        ("Number", incident.number.clone()),
        ("Short description", incident.short_description.clone()),
        ("State", incident.state.clone()),
        ("Priority", incident.priority.clone()),
        ("Impact", text_or(&incident.impact, "-")),
        ("Urgency", text_or(&incident.urgency, "-")),
        ("Caller", reference(&incident.caller_id, "-")),
        ("Affected user", reference(&incident.u_affected_user, "-")),
        ("Opened by", reference(&incident.opened_by, "-")),
        ("Company", reference(&incident.company, "-")),
        (
            "Assigned to",
            reference(&incident.assigned_to, "Unassigned"),
        ),
        (
            "Assignment group",
            reference(&incident.assignment_group, "Unassigned"),
        ),
        (
            "Technical service",
            reference(&incident.u_technical_service, "-"),
        ),
        (
            "Service offering",
            reference(&incident.service_offering, "-"),
        ),
        (
            "Business service",
            reference(&incident.business_service, "-"),
        ),
    ];

    let mut table = new_table();
    for (label, value) in rows {
        table.add_row([header(label), Cell::new(value)]);
    }
    table.to_string()
}

/// Renders the description as styled Markdown on a terminal, or as raw Markdown otherwise.
pub fn format_description(incident: &Incident, images: &[ImageRef], styled: bool) -> String {
    let markdown = description_markdown(
        &incident.u_description_html,
        &incident.description,
        &description_markers(images),
    )
    .unwrap_or_else(|| "*No description available.*".to_owned());
    render_markdown(&format!("## Description\n\n{markdown}\n"), styled)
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
    render_markdown(
        &format!("## Activity\n\n{}", activity_markdown(entries)),
        styled,
    )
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

    fn incident() -> Incident {
        serde_json::from_str(
            r#"{"number":"INC001","short_description":"Cannot sign in","state":"In Progress","priority":"2 - High","impact":"3 - Low","urgency":"","caller_id":{"display_value":"Grace Hopper"},"u_affected_user":{"display_value":"Alan Turing"},"opened_by":"","company":{"display_value":"Uni Bern"},"assigned_to":{"display_value":"Ada Lovelace","link":"https://x.invalid/u/1"},"assignment_group":"","u_description_html":"<h1>Steps</h1><p>Reset <b>password</b></p>","description":"plain","business_service":{"display_value":"Email","link":"https://x.invalid/s/1"},"comments_and_work_notes":"journal"}"#,
        )
        .unwrap()
    }

    #[test]
    fn list_renders_table_or_empty_message() {
        assert_eq!(format_incident_list(&[]), "No incidents found.");

        let summary: IncidentSummary = serde_json::from_str(
            r#"{"number":"INC001","short_description":"Broken","state":"New","priority":"3 - Moderate","assignment_group":{"display_value":"Service Desk"}}"#,
        )
        .unwrap();
        let output = format_incident_list(&[summary]);

        assert!(output.contains("Assignment group"));
        assert!(output.contains('│'));
        for value in ["INC001", "3 - Moderate", "New", "Service Desk", "Broken"] {
            assert!(output.contains(value), "{value} missing in {output}");
        }
    }

    #[test]
    fn metadata_table_shows_references_and_placeholders() {
        let output = format_incident_metadata(&incident());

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
        let incident = incident();
        let activity = parse_journal("10.12.2026 15:57:13 - Tech (Work notes)\nchecked\n");
        let json = serde_json::to_value(IncidentDetail {
            incident: &incident,
            activity: Some(&activity),
        })
        .unwrap();
        let without = serde_json::to_value(IncidentDetail {
            incident: &incident,
            activity: None,
        })
        .unwrap();

        assert!(without.get("activity").is_none());

        assert_eq!(json["number"], "INC001");
        assert_eq!(json["caller_id"]["display_value"], "Grace Hopper");
        assert_eq!(json["activity"][0]["type"], "work_note");
        assert_eq!(json["activity"][0]["text"], "checked");
        assert!(json.get("comments_and_work_notes").is_none());
    }

    #[test]
    fn plain_activity_has_heading_and_no_ansi() {
        let activity = parse_journal("10.12.2026 15:57:13 - Tech (Additional comments)\nHallo\n");

        let output = format_activity(&activity, false);

        assert!(output.starts_with("## Activity"));
        assert!(output.contains("> Hallo"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn plain_description_is_markdown_without_ansi() {
        let output = format_description(&incident(), &[], false);

        assert!(output.contains("# Steps"));
        assert!(output.contains("**password**"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn description_marks_images_and_list_numbers_them() {
        let mut incident = incident();
        incident.u_description_html =
            r#"<p>See <img src="https://x.invalid/a.png" alt="Error dialog"></p>"#.into();
        let base = reqwest::Url::parse("https://x.invalid/").unwrap();
        let images = collect_images(&incident.u_description_html, &base, &[]);

        let description = format_description(&incident, &images, false);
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
        let output = format_description(&incident(), &[], true);

        assert!(output.contains("Steps"));
        assert!(output.contains("password"));
        assert!(!output.contains("**password**"));
    }

    #[test]
    fn assignment_commands_require_terminal_and_editable_fields() {
        assert!(require_terminal(true, "pick").is_ok());
        let error = require_terminal(false, "choose an assignee").unwrap_err();
        assert!(error.to_string().contains("interactive terminal"));
        assert!(ensure_editable(false, "assignee").is_ok());
        assert!(ensure_editable(true, "assignee").is_err());
    }

    #[test]
    fn message_flag_skips_editor_and_empty_text_aborts() {
        assert_eq!(
            compose(Some("  Hello \n".into()), "", &[])
                .unwrap()
                .as_deref(),
            Some("Hello")
        );
        assert_eq!(compose(Some(" \n".into()), "", &[]).unwrap(), None);
    }

    #[test]
    fn preview_lists_fields_and_quotes_text() {
        let preview = format_preview(
            "INC001 — Broken",
            &["Resolution code: Known Error".into()],
            "Resolution notes",
            "line 1\nline 2",
        );

        assert_eq!(
            preview,
            "INC001 — Broken:\n  Resolution code: Known Error\n  Resolution notes:\n    │ line 1\n    │ line 2"
        );
    }
}
