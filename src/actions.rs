//! Ticket actions shared by the CLI and the TUI. User interaction goes through
//! [`Interaction`], so both front ends run the same flows and send the same updates.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;

use anyhow::{Context, bail};

use crate::activity::{ActivityEntry, parse_journal};
use crate::assignment::{
    AssignmentForm, AssignmentUpdate, Choice, Target, assignee_update, default_work_note, find_me,
    group_update, normalize_work_note, picker_items, required_picker_items, selected_target,
    with_current,
};
use crate::categorization::{self, CategorizationUpdate};
use crate::client::ServiceNowClient;
use crate::creation::{
    CreateDraft, CreateField, CreateForm, CreateRequest, CreatedTicket, find_choice,
};
use crate::images::{self, ImageRef, collect_images, temp_file_name, write_temp_image};
use crate::journal::{JournalEntry, JournalKind, quote};
use crate::resolution::{FieldChoice, Resolution, display};
use crate::ticket::{Ticket, TicketKind, normalize_number};

/// How a flow asks the user for decisions and reports results.
pub trait Interaction: Send {
    /// Lets the user choose one of `labels`; `None` means cancelled.
    fn pick(
        &mut self,
        prompt: &str,
        labels: Vec<String>,
        default: usize,
    ) -> impl Future<Output = anyhow::Result<Option<usize>>> + Send;

    /// Asks for a single line of text; `None` means cancelled.
    fn input(
        &mut self,
        prompt: &str,
        initial: &str,
    ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;

    /// Lets the user write text in the editor; `None` means the text was empty.
    fn compose(
        &mut self,
        initial: &str,
        help: Vec<String>,
    ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;

    /// Shows `preview` and asks `prompt`; anything but an explicit yes is a no.
    fn confirm(
        &mut self,
        preview: String,
        prompt: &str,
    ) -> impl Future<Output = anyhow::Result<bool>> + Send;

    fn info(&mut self, text: String);

    fn warn(&mut self, text: String);
}

/// Collects description images and image attachments; attachment errors only produce a warning.
pub async fn load_images(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    warn: &mut impl FnMut(String),
) -> Vec<ImageRef> {
    let attachments = if ticket.sys_id.is_empty() {
        Vec::new()
    } else {
        client
            .image_attachments(kind, &ticket.sys_id)
            .await
            .unwrap_or_else(|error| {
                warn(format!("could not load attachments: {error:#}"));
                Vec::new()
            })
    };
    collect_images(&ticket.u_description_html, client.base_url(), &attachments)
}

/// Loads the portal activity stream; falls back to the journal fields with a warning.
pub async fn load_activity(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    warn: &mut impl FnMut(String),
) -> Vec<ActivityEntry> {
    let fallback = || parse_journal(&ticket.comments_and_work_notes);
    if ticket.sys_id.is_empty() {
        return fallback();
    }
    match client.activity(kind, &ticket.sys_id).await {
        Ok(Some(entries)) => entries,
        Ok(None) => {
            warn("activity stream not found; showing notes and comments only".to_owned());
            fallback()
        }
        Err(error) => {
            warn(format!(
                "could not load activity stream ({error:#}); showing notes and comments only"
            ));
            fallback()
        }
    }
}

/// Downloads image `index` (0-based) into a private temp file and opens it in the browser.
pub async fn open_image(
    client: &ServiceNowClient,
    number: &str,
    images: &[ImageRef],
    index: usize,
) -> anyhow::Result<PathBuf> {
    let image = images.get(index).with_context(|| {
        format!(
            "image {} does not exist; choose between 1 and {}",
            index + 1,
            images.len()
        )
    })?;
    let download = images::fetch(client, image).await?;
    let content_type = download.content_type.as_deref().unwrap_or_default();
    let file_name = temp_file_name(number, index + 1, &image.name, content_type);
    let path = write_temp_image(&file_name, &download.bytes)?;
    open::that_detached(&path)
        .with_context(|| format!("failed to open {} in the browser", path.display()))?;
    Ok(path)
}

pub async fn assignment_group(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    work_note: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    let form = load_assignment_form(client, kind, number).await?;
    ensure_editable(
        &form.number,
        form.assignment_group.readonly,
        "assignment group",
    )?;

    let groups = client
        .assignment_groups(&form.assignment_group.qualifier)
        .await
        .context("could not load assignment groups")?;
    let Some(group) = pick(
        ui,
        "Assignment group",
        &groups,
        &form.assignment_group.value,
    )
    .await?
    else {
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
        ensure_editable(&form.number, form.assigned_to.readonly, "assignee")?;
    }
    if !update.is_empty() {
        let help = editor_help(
            &form.number,
            "Work note (internal) explaining the assignment group change.",
        );
        let note = compose(ui, work_note, &default_work_note(kind, &group), help).await?;
        update.work_note = Some(normalize_work_note(&note.unwrap_or_default())?);
    }
    confirm_and_apply(client, kind, &form, update, ui).await
}

pub async fn assigned_to(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    me: bool,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    let form = load_assignment_form(client, kind, number).await?;
    ensure_editable(&form.number, form.assigned_to.readonly, "assignee")?;
    if form.assignment_group.value.is_empty() {
        bail!(
            "{} has no assignment group; set one with `spc {} assignment-group {}`",
            form.number,
            kind.command(),
            form.number
        );
    }

    let users = client
        .assignable_users(&form.assigned_to.qualifier, &form.assignment_group.value)
        .await
        .context("could not load assignable users")?;
    let user = if me {
        let me = client.current_user().await?;
        let sys_id = me
            .user_sys_id
            .filter(|id| !id.is_empty())
            .context("could not determine your user id")?;
        Target::from_choice(find_me(
            kind,
            &users,
            &sys_id,
            form.assignment_group.display(),
        )?)
    } else {
        match pick(ui, "Assigned to", &users, &form.assigned_to.value).await? {
            Some(user) => user,
            None => return Ok(()),
        }
    };
    confirm_and_apply(client, kind, &form, assignee_update(&form, user), ui).await
}

pub async fn categorize(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    work_note: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let mut form = client.categorization_form(kind, &ticket.sys_id).await?;
    if form.assignment.number.is_empty() {
        form.assignment.number = ticket.number.clone();
    }
    let number = form.assignment.number.clone();
    ensure_editable(&number, form.service.readonly, "service")?;
    ensure_editable(&number, form.offering.readonly, "service offering")?;
    ensure_editable(
        &number,
        form.assignment.assignment_group.readonly,
        "assignment group",
    )?;

    let services = client
        .business_services()
        .await
        .context("could not load services")?;
    let services = with_current(services, &form.service);
    let Some(service) = pick_required(ui, "Service", &services, &form.service.value).await? else {
        return Ok(());
    };

    let offerings = client
        .service_offerings(&service.sys_id)
        .await
        .context("could not load service offerings")?;
    let offerings = if service.sys_id == form.service.value {
        with_current(offerings, &form.offering)
    } else {
        offerings
    };
    if offerings.is_empty() {
        bail!(
            "service {} has no operational service offerings",
            service.label
        );
    }
    let Some(offering) =
        pick_required(ui, "Service offering", &offerings, &form.offering.value).await?
    else {
        return Ok(());
    };

    let group_field = &form.assignment.assignment_group;
    let groups = client
        .assignment_groups(&group_field.qualifier)
        .await
        .context("could not load assignment groups")?;
    let groups = with_current(groups, group_field);
    let Some(group) = pick_required(ui, "Assignment group", &groups, &group_field.value).await?
    else {
        return Ok(());
    };
    let valid_users =
        if group.sys_id == group_field.value || form.assignment.assigned_to.value.is_empty() {
            None
        } else {
            Some(
                client
                    .assignable_users(&form.assignment.assigned_to.qualifier, &group.sys_id)
                    .await
                    .context("could not check the assignee against the new group")?,
            )
        };
    let assignment = group_update(&form.assignment, group, valid_users.as_deref());
    if assignment.assigned_to.is_some() {
        ensure_editable(&number, form.assignment.assigned_to.readonly, "assignee")?;
    }

    let mut update = CategorizationUpdate::new(&form, service, offering, assignment);
    if update.is_empty() {
        ui.info("No change.".to_owned());
        return Ok(());
    }
    let help = editor_help(
        &ticket_title(&ticket),
        "Work note (internal) explaining the recategorization.",
    );
    let Some(note) = compose(ui, work_note, &update.default_work_note(kind, &form), help).await?
    else {
        ui.info("Aborted: a work note is required.".to_owned());
        return Ok(());
    };
    update.assignment.work_note = Some(categorization::normalize_work_note(&note)?);

    let mut preview = format!("{number}:");
    for line in update.describe(&form) {
        preview.push_str(&format!("\n  {line}"));
    }
    if !ui.confirm(preview, "Apply this change?").await? {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    let updated = client
        .update_categorization(kind, &form.assignment.sys_id, &update)
        .await?;
    let number = if updated.number.is_empty() {
        &number
    } else {
        &updated.number
    };
    ui.info(
        [
            format!("Updated {number}:"),
            format!("  Service: {}", display(&updated.business_service)),
            format!("  Service offering: {}", display(&updated.service_offering)),
            format!("  Assignment group: {}", updated.assignment_group.display()),
            format!("  Assigned to: {}", updated.assigned_to.display()),
        ]
        .join("\n"),
    );
    for difference in updated.differences(&update) {
        ui.warn(format!(
            "ServiceNow changed the requested value. {difference}"
        ));
    }
    Ok(())
}

pub async fn add_journal(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    journal: JournalKind,
    message: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let purpose = match journal {
        JournalKind::WorkNote => "Work note (internal, only visible to agents).",
        JournalKind::Comment => "Additional comment: this text is SENT TO THE CUSTOMER.",
    };
    let help = editor_help(&ticket_title(&ticket), purpose);
    let Some(text) = compose(ui, message, "", help).await? else {
        ui.info("Aborted: empty message.".to_owned());
        return Ok(());
    };
    let entry = JournalEntry::new(journal, &text)?;
    let preview = format_preview(&ticket_title(&ticket), &[], journal.label(), &entry.text);
    let prompt = match journal {
        JournalKind::WorkNote => "Add this work note?",
        JournalKind::Comment => "Send this comment to the customer?",
    };
    if !ui.confirm(preview, prompt).await? {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    client.add_journal(kind, &ticket.sys_id, &entry).await?;
    let action = match journal {
        JournalKind::WorkNote => "Added work note to",
        JournalKind::Comment => "Sent comment on",
    };
    ui.info(format!("{action} {}.", ticket.number));
    Ok(())
}

pub async fn resolve(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    code: Option<&str>,
    message: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let mut form = client.resolution_form(kind, &ticket.sys_id).await?;
    if form.number.is_empty() {
        form.number = ticket.number.clone();
    }
    form.ensure_resolvable()?;

    let code = match code {
        Some(code) => form.find_code(code)?.clone(),
        None => {
            let (labels, default) = form.code_picker();
            let selection = ui.pick("Resolution code", labels, default).await?;
            match selection.and_then(|index| form.code.choices.get(index)) {
                Some(code) => code.clone(),
                None => return Ok(()),
            }
        }
    };

    let title = ticket_title(&ticket);
    let help = editor_help(
        &title,
        &format!("Resolution notes for resolution code \"{}\".", code.label()),
    );
    let Some(notes) = compose(ui, message, "", help).await? else {
        ui.info("Aborted: resolution notes are required.".to_owned());
        return Ok(());
    };
    let resolution = Resolution::new(code, &notes)?;
    let preview = format_preview(
        &title,
        &resolution.describe(&form),
        "Resolution notes",
        &resolution.notes,
    );
    if !ui
        .confirm(preview, &format!("Resolve this {}?", kind.noun()))
        .await?
    {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    let resolved = client.resolve(kind, &form.sys_id, &resolution).await?;
    let number = if resolved.number.is_empty() {
        &form.number
    } else {
        &resolved.number
    };
    ui.info(
        [
            format!("Resolved {number}:"),
            format!("  State: {}", display(&resolved.state)),
            format!("  Resolution code: {}", display(&resolved.code)),
        ]
        .join("\n"),
    );
    Ok(())
}

/// Values given on the command line; anything missing is asked for.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CreateInput {
    pub short_description: Option<String>,
    pub description: Option<String>,
    /// Value, sys_id, or label per field; a name to search for the affected user.
    pub values: BTreeMap<CreateField, String>,
}

/// Picker entry for leaving an optional field empty.
pub const NONE_LABEL: &str = "(none)";
const SEARCH_AGAIN: &str = "Search again…";

/// Asks for every field of the new-record form, then previews and creates the ticket.
pub async fn create(
    client: &ServiceNowClient,
    kind: TicketKind,
    mut input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    let form = client
        .create_form(kind)
        .await
        .with_context(|| format!("could not load the new {} form", kind.noun()))?;
    let mut draft = CreateDraft::default();
    for field in form.offered() {
        let label = form.label(field).to_owned();
        let required = form.required(field);
        let argument = input.values.remove(&field);
        let value = match field {
            CreateField::ShortDescription => {
                let text = match input.short_description.take() {
                    Some(text) => text,
                    None => match ui.input(&label, "").await? {
                        Some(text) => text,
                        None => return cancelled(ui),
                    },
                };
                draft.short_description = text.trim().to_owned();
                if draft.short_description.is_empty() {
                    ui.info(format!(
                        "Aborted: the {} is required.",
                        label.to_lowercase()
                    ));
                    return Ok(None);
                }
                continue;
            }
            CreateField::Description => {
                let help = editor_help(
                    &format!("New {}: {}", kind.noun(), draft.short_description),
                    "Description of the ticket.",
                );
                draft.description = compose(ui, input.description.take(), "", help)
                    .await?
                    .unwrap_or_default();
                continue;
            }
            CreateField::AffectedUser => {
                choose_user(client, ui, &label, required, argument.as_deref()).await?
            }
            CreateField::Offering if draft.get(CreateField::Service).is_none() => continue,
            _ => {
                let options = field_options(client, &form, field, &draft).await?;
                let default = form.default_choice(field).map(|choice| choice.value);
                choose(
                    ui,
                    &label,
                    &options,
                    required,
                    default.as_deref(),
                    argument.as_deref(),
                )
                .await?
            }
        };
        match value {
            Some(value) => draft.set(field, value),
            None => return cancelled(ui),
        }
    }
    if let Some(field) = input.values.keys().next() {
        bail!(
            "the new {} form does not offer {}",
            kind.noun(),
            form.label(*field).to_lowercase()
        );
    }
    let request = draft.request(&form)?;
    submit_create(client, &request, ui).await
}

fn cancelled<T>(ui: &mut impl Interaction) -> anyhow::Result<Option<T>> {
    ui.info("Cancelled.".to_owned());
    Ok(None)
}

/// Shows the record to be created and creates it after confirmation; `None` if declined.
pub async fn submit_create(
    client: &ServiceNowClient,
    request: &CreateRequest,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    let prompt = format!("Create this {}?", request.kind.noun());
    if !ui.confirm(request.describe(), &prompt).await? {
        return cancelled(ui);
    }
    let created = client.create(request).await?;
    ui.info(format!(
        "Created {} {}.",
        request.kind.noun(),
        created.number
    ));
    for difference in created.differences(request) {
        ui.warn(format!(
            "ServiceNow changed the requested value. {difference}"
        ));
    }
    Ok(Some(created))
}

/// Selectable values of a choice or reference field (the affected user is searched instead).
pub async fn field_options(
    client: &ServiceNowClient,
    form: &CreateForm,
    field: CreateField,
    draft: &CreateDraft,
) -> anyhow::Result<Vec<FieldChoice>> {
    let label = form.label(field).to_lowercase();
    let choices = match field {
        CreateField::Channel => return Ok(form.channels()),
        CreateField::CompetenceCenter => client.competence_centers().await,
        CreateField::Service => {
            let center = draft.get(CreateField::CompetenceCenter);
            client
                .create_services(center.map(|center| center.value.as_str()))
                .await
        }
        CreateField::Offering => {
            let service = draft
                .get(CreateField::Service)
                .context("choose a service first")?;
            client.service_offerings(&service.value).await
        }
        CreateField::AssignmentGroup => client.assignment_groups(form.group_qualifier()).await,
        CreateField::ShortDescription | CreateField::Description | CreateField::AffectedUser => {
            bail!("{label} is not chosen from a list")
        }
    }
    .with_context(|| format!("could not load the {label} list"))?;
    Ok(choices.iter().map(field_choice).collect())
}

pub fn field_choice(choice: &Choice) -> FieldChoice {
    FieldChoice {
        value: choice.sys_id.clone(),
        label: choice.label(),
    }
}

/// Picker labels, with "(none)" first for optional fields, and the default's index.
pub fn choice_labels(
    options: &[FieldChoice],
    required: bool,
    default: Option<&str>,
) -> (Vec<String>, usize) {
    let offset = usize::from(!required);
    let mut labels: Vec<String> = (!required)
        .then(|| NONE_LABEL.to_owned())
        .into_iter()
        .collect();
    labels.extend(options.iter().map(|option| option.label().to_owned()));
    let default = default
        .and_then(|value| options.iter().position(|option| option.value == value))
        .map_or(0, |index| index + offset);
    (labels, default)
}

/// Maps a picker index from [`choice_labels`] back to the value; `None` is "(none)".
pub fn chosen(options: &[FieldChoice], required: bool, index: usize) -> Option<FieldChoice> {
    let index = if required {
        index
    } else {
        index.checked_sub(1)?
    };
    options.get(index).cloned()
}

/// Picks a value; the outer `None` means cancelled, the inner one "(none)".
async fn choose(
    ui: &mut impl Interaction,
    label: &str,
    options: &[FieldChoice],
    required: bool,
    default: Option<&str>,
    argument: Option<&str>,
) -> anyhow::Result<Option<Option<FieldChoice>>> {
    if let Some(argument) = argument {
        return Ok(Some(Some(find_choice(options, label, argument)?.clone())));
    }
    if options.is_empty() {
        if required {
            bail!("there is no {} to choose from", label.to_lowercase());
        }
        return Ok(Some(None));
    }
    let (labels, default) = choice_labels(options, required, default);
    Ok(ui
        .pick(label, labels, default)
        .await?
        .map(|index| chosen(options, required, index)))
}

/// Searches active users by name and lets the user pick one.
async fn choose_user(
    client: &ServiceNowClient,
    ui: &mut impl Interaction,
    label: &str,
    required: bool,
    argument: Option<&str>,
) -> anyhow::Result<Option<Option<FieldChoice>>> {
    let mut search = argument.map(str::to_owned);
    let from_argument = search.is_some();
    loop {
        let text = match search.take() {
            Some(text) => text,
            None => {
                let prompt = if required {
                    format!("{label} (search by name)")
                } else {
                    format!("{label} (search by name, empty to skip)")
                };
                match ui.input(&prompt, "").await? {
                    Some(text) => text,
                    None => return Ok(None),
                }
            }
        };
        let text = text.trim();
        if text.is_empty() {
            if required {
                ui.warn(format!("the {} is required", label.to_lowercase()));
                continue;
            }
            return Ok(Some(None));
        }
        let users: Vec<FieldChoice> = client
            .search_users(text)
            .await
            .context("could not search users")?
            .iter()
            .map(field_choice)
            .collect();
        match users.as_slice() {
            [] => ui.warn(format!("no active user matches {text:?}")),
            [user] if from_argument => return Ok(Some(Some(user.clone()))),
            _ => {
                let mut labels: Vec<String> = users.iter().map(|u| u.label().to_owned()).collect();
                labels.push(SEARCH_AGAIN.to_owned());
                match ui.pick(label, labels, 0).await? {
                    Some(index) if index < users.len() => {
                        return Ok(Some(Some(users[index].clone())));
                    }
                    Some(_) => {}
                    None => return Ok(None),
                }
            }
        }
    }
}

pub fn ticket_title(ticket: &Ticket) -> String {
    if ticket.short_description.is_empty() {
        ticket.number.clone()
    } else {
        format!("{} — {}", ticket.number, ticket.short_description)
    }
}

/// `#` lines shown below the text in the editor.
pub fn editor_help(title: &str, purpose: &str) -> Vec<String> {
    vec![
        title.to_owned(),
        purpose.to_owned(),
        String::new(),
        "Lines starting with '#' are ignored; an empty message aborts.".to_owned(),
        "You will see a preview and confirm before anything is sent.".to_owned(),
    ]
}

/// Returns `--message` text, or asks for it in the editor; `None` if the text is empty.
async fn compose(
    ui: &mut impl Interaction,
    message: Option<String>,
    initial: &str,
    help: Vec<String>,
) -> anyhow::Result<Option<String>> {
    match message {
        Some(message) => {
            let message = message.trim();
            Ok((!message.is_empty()).then(|| message.to_owned()))
        }
        None => ui.compose(initial, help).await,
    }
}

fn format_preview(title: &str, fields: &[String], label: &str, text: &str) -> String {
    let mut lines = vec![format!("{title}:")];
    lines.extend(fields.iter().map(|field| format!("  {field}")));
    lines.push(format!("  {label}:"));
    lines.push(quote(text));
    lines.join("\n")
}

fn ensure_editable(number: &str, readonly: bool, field: &str) -> anyhow::Result<()> {
    if readonly {
        bail!("the {field} of {number} cannot be changed");
    }
    Ok(())
}

async fn load_assignment_form(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
) -> anyhow::Result<AssignmentForm> {
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let mut form = client.assignment_form(kind, &ticket.sys_id).await?;
    if form.number.is_empty() {
        form.number = ticket.number;
    }
    Ok(form)
}

/// Opens a picker with "Unassigned" first; `None` means the user cancelled.
async fn pick(
    ui: &mut impl Interaction,
    prompt: &str,
    choices: &[Choice],
    current: &str,
) -> anyhow::Result<Option<Target>> {
    let (labels, default) = picker_items(choices, current);
    ui.pick(prompt, labels, default)
        .await?
        .map(|index| selected_target(choices, index))
        .transpose()
}

/// Opens a picker for a mandatory field (no "Unassigned"); `None` means the user cancelled.
async fn pick_required(
    ui: &mut impl Interaction,
    prompt: &str,
    choices: &[Choice],
    current: &str,
) -> anyhow::Result<Option<Target>> {
    if choices.is_empty() {
        bail!("there is no {} to choose from", prompt.to_lowercase());
    }
    let (labels, default) = required_picker_items(choices, current);
    Ok(ui
        .pick(prompt, labels, default)
        .await?
        .and_then(|index| choices.get(index))
        .map(Target::from_choice))
}

async fn confirm_and_apply(
    client: &ServiceNowClient,
    kind: TicketKind,
    form: &AssignmentForm,
    update: AssignmentUpdate,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    if update.is_empty() {
        ui.info("No change.".to_owned());
        return Ok(());
    }
    let mut preview = format!("{}:", form.number);
    for line in update.describe(form) {
        preview.push_str(&format!("\n  {line}"));
    }
    if !ui.confirm(preview, "Apply this change?").await? {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    let updated = client
        .update_assignment(kind, &form.sys_id, &update)
        .await?;
    let number = if updated.number.is_empty() {
        &form.number
    } else {
        &updated.number
    };
    ui.info(
        [
            format!("Updated {number}:"),
            format!("  Assignment group: {}", updated.assignment_group.display()),
            format!("  Assigned to: {}", updated.assigned_to.display()),
        ]
        .join("\n"),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use mockito::{Matcher, Server};

    use super::*;
    use crate::credentials::LoginProfile;

    /// Answers prompts from a script and records everything shown.
    #[derive(Default)]
    struct Scripted {
        picks: VecDeque<Option<usize>>,
        inputs: VecDeque<Option<String>>,
        texts: VecDeque<Option<String>>,
        confirms: VecDeque<bool>,
        shown: Vec<String>,
    }

    impl Interaction for Scripted {
        async fn pick(
            &mut self,
            prompt: &str,
            labels: Vec<String>,
            default: usize,
        ) -> anyhow::Result<Option<usize>> {
            self.shown
                .push(format!("pick {prompt}: {labels:?} default {default}"));
            Ok(self.picks.pop_front().expect("unexpected pick"))
        }

        async fn input(&mut self, prompt: &str, _initial: &str) -> anyhow::Result<Option<String>> {
            self.shown.push(format!("input {prompt}"));
            Ok(self.inputs.pop_front().expect("unexpected input"))
        }

        async fn compose(
            &mut self,
            _initial: &str,
            _help: Vec<String>,
        ) -> anyhow::Result<Option<String>> {
            Ok(self.texts.pop_front().expect("unexpected compose"))
        }

        async fn confirm(&mut self, preview: String, prompt: &str) -> anyhow::Result<bool> {
            self.shown.push(format!("{preview}\n{prompt}"));
            Ok(self.confirms.pop_front().expect("unexpected confirm"))
        }

        fn info(&mut self, text: String) {
            self.shown.push(text);
        }

        fn warn(&mut self, text: String) {
            self.shown.push(format!("warning: {text}"));
        }
    }

    fn client(server: &Server) -> ServiceNowClient {
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        ServiceNowClient::new(&profile).unwrap()
    }

    async fn mock_ticket(server: &mut Server) -> mockito::Mock {
        server
            .mock("GET", "/api/now/table/incident")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[{"sys_id":"abc123","number":"INC001","short_description":"Broken"}]}"#)
            .create_async()
            .await
    }

    #[tokio::test]
    async fn journal_flow_composes_previews_and_sends_after_confirmation() {
        let mut server = Server::new_async().await;
        let lookup = mock_ticket(&mut server).await;
        let patch = server
            .mock("PATCH", "/api/now/table/incident/abc123")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({"comments": "Hello"})))
            .with_body(r#"{"result":{"number":"INC001"}}"#)
            .create_async()
            .await;
        let mut ui = Scripted {
            texts: VecDeque::from([Some("Hello".to_owned())]),
            confirms: VecDeque::from([true]),
            ..Scripted::default()
        };

        add_journal(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            JournalKind::Comment,
            None,
            &mut ui,
        )
        .await
        .unwrap();

        assert!(ui.shown[0].contains("INC001 — Broken:"), "{:?}", ui.shown);
        assert!(ui.shown[0].ends_with("Send this comment to the customer?"));
        assert_eq!(ui.shown[1], "Sent comment on INC001.");
        lookup.assert_async().await;
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn declined_confirmation_sends_nothing() {
        let mut server = Server::new_async().await;
        let _lookup = mock_ticket(&mut server).await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let mut ui = Scripted {
            confirms: VecDeque::from([false]),
            ..Scripted::default()
        };

        add_journal(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            JournalKind::WorkNote,
            Some("checked".into()),
            &mut ui,
        )
        .await
        .unwrap();

        assert_eq!(ui.shown.last().unwrap(), "Cancelled.");
        patch.assert_async().await;
    }

    #[test]
    fn editable_check_rejects_readonly_fields() {
        assert!(ensure_editable("INC001", false, "assignee").is_ok());
        assert!(ensure_editable("INC001", true, "assignee").is_err());
    }

    #[tokio::test]
    async fn message_flag_skips_editor_and_empty_text_aborts() {
        let mut ui = Scripted::default();
        assert_eq!(
            compose(&mut ui, Some("  Hello \n".into()), "", Vec::new())
                .await
                .unwrap()
                .as_deref(),
            Some("Hello")
        );
        assert_eq!(
            compose(&mut ui, Some(" \n".into()), "", Vec::new())
                .await
                .unwrap(),
            None
        );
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

    fn table(server: &mut Server, path: &str, body: String) -> mockito::Mock {
        server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_body(format!(r#"{{"result":[{body}]}}"#))
    }

    #[tokio::test]
    async fn create_wizard_uses_arguments_asks_the_rest_and_posts_after_confirmation() {
        use crate::creation::tests::{CASE_FORM, id};
        let mut server = Server::new_async().await;
        let _form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::UrlEncoded("sys_id".into(), "-1".into()))
            .with_body(CASE_FORM)
            .create_async()
            .await;
        let user = format!(r#"{{"sys_id":"{}","name":"Ann Muster"}}"#, id(1));
        let _users = table(&mut server, "/api/now/table/sys_user", user)
            .create_async()
            .await;
        let center = format!(r#"{{"sys_id":"{}","name":"ID"}}"#, id(2));
        let _centers = table(&mut server, "/api/now/table/u_competence_center", center)
            .create_async()
            .await;
        let _domain = server
            .mock(
                "GET",
                format!("/api/now/table/u_competence_center/{}", id(2)).as_str(),
            )
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"u_domain":"id"}}"#)
            .create_async()
            .await;
        let _services = server
            .mock("GET", "/api/now/table/cmdb_ci_service")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "service_classification=Business Service^u_domain=id^operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Workplace"}}]}}"#,
                id(4)
            ))
            .expect(2)
            .create_async()
            .await;
        let group = format!(r#"{{"sys_id":"{}","name":"Desk"}}"#, id(6));
        let _groups = table(&mut server, "/api/now/table/sys_user_group", group)
            .create_async()
            .await;
        let post = server
            .mock("POST", "/api/now/table/sn_customerservice_unibe_case")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Printer jam",
                "description": "Tray 2",
                "u_affected_user": id(1),
                "contact_type": "phone",
                "u_competence_center": id(2),
                "assignment_group": id(6),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"UniBe0000042","assignment_group":{{"value":"{}","display_value":"Desk"}}}}}}"#,
                id(9),
                id(6)
            ))
            .expect(1)
            .create_async()
            .await;
        let client = client(&server);
        let input = || CreateInput {
            short_description: None,
            description: Some("Tray 2".into()),
            values: [
                (CreateField::AffectedUser, "Ann".to_owned()),
                (CreateField::Channel, "PHONE".to_owned()),
                (CreateField::CompetenceCenter, "id".to_owned()),
            ]
            .into_iter()
            .collect(),
        };

        // Short description typed, service left empty, group picked, preview declined.
        let mut ui = Scripted {
            inputs: [Some("Printer jam".to_owned())].into(),
            picks: [Some(0), Some(0)].into(),
            confirms: [false].into(),
            ..Scripted::default()
        };
        let created = create(&client, TicketKind::UniBeCase, input(), &mut ui)
            .await
            .unwrap();
        assert_eq!(created, None);
        assert!(
            ui.shown.contains(&"Cancelled.".to_owned()),
            "{:?}",
            ui.shown
        );
        let preview = ui
            .shown
            .iter()
            .find(|s| s.starts_with("New UniBe case:"))
            .unwrap();
        for expected in [
            "Short description: Printer jam",
            "Affected user: Ann Muster",
            "Channel: Phone",
            "Competence center: ID",
            "Assignment group: Desk",
            "│ Tray 2",
            "Create this UniBe case?",
        ] {
            assert!(
                preview.contains(expected),
                "{expected} missing in\n{preview}"
            );
        }
        assert!(!preview.contains("Service:"));
        assert!(
            ui.shown
                .iter()
                .any(|s| s.contains(r#"pick Service: ["(none)", "Workplace"]"#))
        );

        let mut ui = Scripted {
            inputs: [Some("Printer jam".to_owned())].into(),
            picks: [Some(0), Some(0)].into(),
            confirms: [true].into(),
            ..Scripted::default()
        };
        let created = create(&client, TicketKind::UniBeCase, input(), &mut ui)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(created.number, "UniBe0000042");
        assert!(
            ui.shown
                .contains(&"Created UniBe case UniBe0000042.".to_owned())
        );
        post.assert_async().await;
    }

    #[tokio::test]
    async fn create_rejects_unknown_channel_argument_before_posting() {
        use crate::creation::tests::CASE_FORM;
        let mut server = Server::new_async().await;
        let _form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(CASE_FORM)
            .create_async()
            .await;
        let input = CreateInput {
            short_description: Some("Printer".into()),
            description: Some("x".into()),
            values: [
                (CreateField::AffectedUser, String::new()),
                (CreateField::Channel, "fax".to_owned()),
            ]
            .into_iter()
            .collect(),
        };
        let error = create(
            &client(&server),
            TicketKind::UniBeCase,
            input,
            &mut Scripted::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), r#"no channel matches "fax""#);
    }
}
