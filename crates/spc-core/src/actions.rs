//! Ticket actions shared by the CLI and the TUI. User interaction goes through
//! [`Interaction`], so both front ends run the same flows and send the same updates.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;

use anyhow::{Context, bail};

use crate::activity::{ActivityEntry, complete_truncated, merge_emails, parse_journal};
use crate::assignment::{
    AUTOMATIC_GROUP_LABEL, AssignmentForm, AssignmentUpdate, Choice, FieldValue, Target,
    UpdatedAssignment, assignee_update, default_work_note, enforced_group_notice, find_me,
    group_update, normalize_work_note, picker_items, required_picker_items, rerouted_work_note,
    selected_target, with_current,
};
use crate::attachments::Attachment;
use crate::categorization::{
    self, CategorizationUpdate, ServiceOffering, find_service_offering, join_service_offerings,
    with_current_pair,
};
use crate::change::{
    CLOSE_CODE_FIELD, CLOSE_NOTES_FIELD, FALLBACK_CLOSE_CODES, PlanField, TIME_INPUT_HINT,
    Transition, WorkTime, ensure_order, local_display, parse_local_time, parse_plan_template,
    plan_template,
};
use crate::client::ServiceNowClient;
use crate::creation::{
    AUTOMATIC_GROUP, CreateDraft, CreateField, CreateForm, CreateRequest, CreatedTicket,
    automatic_group_choice, find_choice,
};
use crate::description::description_markdown;
use crate::editor::Header;
use crate::images::{self, ImageRef, collect_images, temp_file_name, write_temp_image};
use crate::journal::{JournalEntry, JournalKind, editor_context, quote};
use crate::reminder::Reminder;
use crate::resolution::{FieldChoice, Resolution, display};
use crate::ticket::{Reference, Related, Ticket, TicketKind, TicketSummary, normalize_number};
use crate::watchers::{
    WatchOp, Watcher, WatcherField, WatcherForm, WatcherList, WatcherUpdate, Watchers,
    display_list, user_ids,
};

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
        header: Header,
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
    let attachments = load_attachments(client, kind, ticket, warn).await;
    images_from_attachments(client, kind, ticket, &attachments)
}

pub async fn load_attachments(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    warn: &mut impl FnMut(String),
) -> Vec<Attachment> {
    if ticket.sys_id.is_empty() {
        Vec::new()
    } else {
        client
            .attachments(kind, &ticket.sys_id)
            .await
            .unwrap_or_else(|error| {
                warn(format!("could not load attachments: {error:#}"));
                Vec::new()
            })
    }
}

pub fn images_from_attachments(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    attachments: &[Attachment],
) -> Vec<ImageRef> {
    collect_images(
        ticket.description_html(kind),
        client.base_url(),
        attachments,
    )
}

/// Loads the portal activity stream; falls back to the journal fields with a warning.
/// Truncated journal values are completed from the journal field; with `emails` the record's
/// emails are merged in (a failure only warns).
pub async fn load_activity(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    emails: bool,
    warn: &mut impl FnMut(String),
) -> Vec<ActivityEntry> {
    let fallback = || parse_journal(&ticket.comments_and_work_notes);
    if ticket.sys_id.is_empty() {
        return fallback();
    }
    let (stream, mail) = tokio::join!(client.activity(kind, &ticket.sys_id), async {
        if emails {
            Some(client.emails(kind, &ticket.sys_id).await)
        } else {
            None
        }
    });
    let mut entries = match stream {
        Ok(Some(mut entries)) => {
            complete_truncated(&mut entries, &ticket.comments_and_work_notes);
            entries
        }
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
    };
    match mail {
        Some(Ok(mail)) => merge_emails(&mut entries, mail),
        Some(Err(error)) => warn(format!("could not load emails: {error:#}")),
        None => {}
    }
    entries
}

/// Loads records linked to the ticket; lookup errors only produce a warning.
pub async fn load_related(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    warn: &mut impl FnMut(String),
) -> Related {
    let mut related = Related::default();
    let valid = images::is_valid_sys_id(&ticket.sys_id);
    match kind {
        TicketKind::Incident => {
            if !valid {
                return related;
            }
            let problem = ticket.problem_id.as_ref();
            let (tasks, cases, changes, problem) = tokio::join!(
                client.tasks_of(TicketKind::IncidentTask, &ticket.sys_id),
                client.linked_to_incident(TicketKind::UniBeCase, &ticket.sys_id),
                client.linked_to_incident(TicketKind::Change, &ticket.sys_id),
                load_reference(client, TicketKind::Problem, problem, &mut *warn),
            );
            related.problem = problem;
            match tasks {
                Ok(tasks) => related.tasks = tasks,
                Err(error) => warn(format!("could not load incident tasks: {error:#}")),
            }
            match cases {
                Ok(mut cases) => {
                    if cases.len() > 1 {
                        warn(format!(
                            "{} UniBe cases are linked to {}; showing the first",
                            cases.len(),
                            ticket.number
                        ));
                    }
                    related.case = (!cases.is_empty()).then(|| cases.swap_remove(0));
                }
                Err(error) => warn(format!("could not load the linked UniBe case: {error:#}")),
            }
            match changes {
                Ok(changes) => related.changes = changes,
                Err(error) => warn(format!("could not load linked changes: {error:#}")),
            }
        }
        TicketKind::Change => {
            let incident = ticket.change_details.u_incident_chg.as_ref();
            related.incident =
                load_reference(client, TicketKind::Incident, incident, &mut *warn).await;
            if valid {
                let (cases, tasks) = tokio::join!(
                    client.linked_to_change(TicketKind::UniBeCase, &ticket.sys_id),
                    client.tasks_of(TicketKind::ChangeTask, &ticket.sys_id),
                );
                match cases {
                    Ok(cases) => related.cases = cases,
                    Err(error) => warn(format!("could not load linked UniBe cases: {error:#}")),
                }
                match tasks {
                    Ok(tasks) => related.change_tasks = tasks,
                    Err(error) => warn(format!("could not load change tasks: {error:#}")),
                }
            }
        }
        TicketKind::Problem => {
            if valid {
                match client
                    .linked_to_problem(TicketKind::Incident, &ticket.sys_id)
                    .await
                {
                    Ok(incidents) => related.incidents = incidents,
                    Err(error) => warn(format!("could not load linked incidents: {error:#}")),
                }
            }
        }
        TicketKind::Outage => {}
        TicketKind::ChangeTask => {
            let change = ticket.change_request.as_ref();
            related.change = load_reference(client, TicketKind::Change, change, &mut *warn).await;
        }
        TicketKind::UniBeCase | TicketKind::IncidentTask => {
            let incident = ticket.incident.as_ref();
            related.incident =
                load_reference(client, TicketKind::Incident, incident, &mut *warn).await;
            let change = ticket.change.as_ref();
            related.change = load_reference(client, TicketKind::Change, change, &mut *warn).await;
        }
    }
    related
}

/// Resolves the names of the ticket's readable watch lists; on errors the raw entries are
/// kept and a warning is produced.
pub async fn load_watchers(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    warn: &mut impl FnMut(String),
) -> Watchers {
    let readable = kind.readable_watcher_lists();
    let raw = |list: WatcherList| {
        if !readable.contains(&list) {
            return ("", "");
        }
        match list {
            WatcherList::Watch => (
                ticket.watch_list.as_str(),
                ticket.watch_list_display.as_str(),
            ),
            WatcherList::WorkNotes => (
                ticket.work_notes_list.as_str(),
                ticket.work_notes_list_display.as_str(),
            ),
        }
    };
    let (watch, work_notes) = (raw(WatcherList::Watch), raw(WatcherList::WorkNotes));
    let ids = user_ids([watch.0, work_notes.0]);
    let names = if ids.is_empty() {
        HashMap::new()
    } else {
        match client.users_by_ids(&ids).await {
            Ok(users) => users
                .into_iter()
                .map(|user| (user.sys_id, user.name))
                .collect(),
            Err(error) => {
                warn(format!("could not load the watch list names: {error:#}"));
                HashMap::new()
            }
        }
    };
    Watchers::from_raw(watch, work_notes, &names)
}

/// The list row of a referenced record; only the number if it cannot be loaded.
async fn load_reference(
    client: &ServiceNowClient,
    kind: TicketKind,
    reference: Option<&Reference>,
    warn: &mut impl FnMut(String),
) -> Option<TicketSummary> {
    let reference = reference?;
    let fallback = || TicketSummary {
        number: reference.display_value.clone(),
        ..TicketSummary::default()
    };
    Some(match reference.sys_id() {
        Some(sys_id) => client.summary(kind, sys_id).await.unwrap_or_else(|error| {
            warn(format!(
                "could not load the linked {}: {error:#}",
                kind.noun()
            ));
            fallback()
        }),
        None => fallback(),
    })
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
    client.ensure_supported()?;
    kind.ensure_writable()?;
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
        let help = editor_header(
            &form.number,
            "Work note (internal) explaining the assignment group change.",
            false,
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
    client.ensure_supported()?;
    kind.ensure_writable()?;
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

/// What `watch`/`unwatch` should do; missing values are asked.
#[derive(Clone, Debug, Default)]
pub struct WatchRequest {
    /// The lists to change; `None` asks (or takes the only editable one).
    pub lists: Option<Vec<WatcherList>>,
    /// Use the current user instead of asking.
    pub me: bool,
    /// Name to search for (add) or to match among the list members (remove).
    pub user: Option<String>,
}

const BOTH_LISTS: &str = "Both lists";

/// Adds a user to or removes one from watch lists of a record in one confirmed PATCH.
pub async fn watch(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    op: WatchOp,
    request: WatchRequest,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if !kind.supports_watchers() {
        bail!("{} have no watch lists spc can change", kind.plural());
    }
    if request.me && request.user.is_some() {
        bail!("choose either yourself or another user");
    }
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let mut form = client.watcher_form(kind, &ticket.sys_id).await?;
    if form.number.is_empty() {
        form.number = ticket.number.clone();
    }
    resolve_form_names(client, &mut form).await;
    let Some(fields) = choose_lists(kind, &form, request.lists.as_deref(), ui).await? else {
        return Ok(());
    };
    let user = if request.me {
        let me = client.current_user().await?;
        let sys_id = me
            .user_sys_id
            .clone()
            .filter(|id| !id.is_empty())
            .context("could not determine your user id")?;
        Watcher {
            name: me.name().to_owned(),
            value: sys_id,
        }
    } else {
        let chosen = match op {
            WatchOp::Add => choose_new_watcher(client, request.user.as_deref(), ui).await?,
            WatchOp::Remove => choose_member(&fields, request.user.as_deref(), ui).await?,
        };
        match chosen {
            Some(user) => user,
            None => return Ok(()),
        }
    };
    let update = WatcherUpdate::new(&fields, op, &user);
    let names = fields
        .iter()
        .map(|field| field.list.label().to_lowercase())
        .collect::<Vec<_>>()
        .join(" and ");
    if update.is_empty() {
        let state = match op {
            WatchOp::Add => "already on",
            WatchOp::Remove => "not on",
        };
        ui.info(format!(
            "{} is {state} the {names} of {}.",
            user.label(),
            form.number
        ));
        return Ok(());
    }
    let mut preview = format!("{}:", form.number);
    for line in update.describe() {
        preview.push_str(&format!("\n  {line}"));
    }
    if !ui.confirm(preview, "Apply this change?").await? {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    let updated = client.update_watchers(kind, &form.sys_id, &update).await?;
    let number = if updated.number.is_empty() {
        &form.number
    } else {
        &updated.number
    };
    let mut lines = vec![format!("Updated {number}:")];
    for change in &update.changes {
        lines.push(format!(
            "  {}: {}",
            change.list.label(),
            display_list(&change.after)
        ));
    }
    ui.info(lines.join("\n"));
    Ok(())
}

/// Fills names the form did not provide; entries stay labelled by value if that fails.
async fn resolve_form_names(client: &ServiceNowClient, form: &mut WatcherForm) {
    let missing = user_ids(
        form.fields
            .iter()
            .flat_map(|field| &field.entries)
            .filter(|entry| entry.name.is_empty())
            .map(|entry| entry.value.as_str()),
    );
    if missing.is_empty() {
        return;
    }
    let Ok(users) = client.users_by_ids(&missing).await else {
        return;
    };
    for entry in form.fields.iter_mut().flat_map(|field| &mut field.entries) {
        if let Some(user) = users.iter().find(|user| user.sys_id == entry.value) {
            entry.name = user.name.clone();
        }
    }
}

/// The TUI entry: asks whether to add or remove yourself or someone else, then runs [`watch`].
pub async fn manage_watchers(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    kind.ensure_writable()?;
    if !kind.supports_watchers() {
        bail!("{} have no watch lists spc can change", kind.plural());
    }
    let options = [
        ("Add me", WatchOp::Add, true),
        ("Add someone…", WatchOp::Add, false),
        ("Remove me", WatchOp::Remove, true),
        ("Remove someone…", WatchOp::Remove, false),
    ];
    let labels = options
        .iter()
        .map(|(label, ..)| (*label).to_owned())
        .collect();
    let Some(index) = ui.pick("Watch list", labels, 0).await? else {
        return Ok(());
    };
    let (_, op, me) = *options.get(index).context("invalid selection")?;
    let request = WatchRequest {
        me,
        ..WatchRequest::default()
    };
    watch(client, kind, number, op, request, ui).await
}

/// The editable form fields of the requested lists, or of the picked ones.
async fn choose_lists<'a>(
    kind: TicketKind,
    form: &'a WatcherForm,
    requested: Option<&[WatcherList]>,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<Vec<&'a WatcherField>>> {
    let available: Vec<&WatcherField> = kind
        .editable_watcher_lists()
        .iter()
        .filter_map(|list| form.field(*list))
        .filter(|field| !field.readonly)
        .collect();
    if let Some(requested) = requested {
        let mut fields = Vec::new();
        for list in requested {
            match available.iter().find(|field| field.list == *list) {
                Some(field) if !fields.contains(field) => fields.push(*field),
                Some(_) => {}
                None => bail!(
                    "the {} of {} cannot be changed",
                    list.label().to_lowercase(),
                    form.number
                ),
            }
        }
        return Ok(Some(fields));
    }
    match available.as_slice() {
        [] => bail!("the watch lists of {} cannot be changed", form.number),
        [field] => Ok(Some(vec![*field])),
        _ => {
            let mut labels: Vec<String> = available
                .iter()
                .map(|field| field.list.label().to_owned())
                .collect();
            labels.push(BOTH_LISTS.to_owned());
            let Some(index) = ui.pick("Which list", labels, 0).await? else {
                return Ok(None);
            };
            Ok(Some(match available.get(index) {
                Some(field) => vec![*field],
                None => available,
            }))
        }
    }
}

/// Searches an active user to add by name.
async fn choose_new_watcher(
    client: &ServiceNowClient,
    search: Option<&str>,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<Watcher>> {
    let chosen = choose_searched(
        client,
        ui,
        CreateField::AffectedUser,
        "User",
        true,
        search,
        None,
    )
    .await?;
    Ok(chosen.flatten().map(|choice| Watcher {
        name: choice.label().to_owned(),
        value: choice.value,
    }))
}

/// Picks a member of the lists to remove; `search` narrows them by name.
async fn choose_member(
    fields: &[&WatcherField],
    search: Option<&str>,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<Watcher>> {
    let mut members: Vec<&Watcher> = Vec::new();
    for entry in fields.iter().flat_map(|field| &field.entries) {
        if !members.iter().any(|member| member.value == entry.value) {
            members.push(entry);
        }
    }
    if let Some(search) = search.map(str::trim).filter(|text| !text.is_empty()) {
        let needle = search.to_lowercase();
        members.retain(|member| {
            member.value.eq_ignore_ascii_case(search)
                || member.label().to_lowercase().contains(&needle)
        });
        match members.as_slice() {
            [] => bail!("nobody on the list matches {search:?}"),
            [member] => return Ok(Some((*member).clone())),
            _ => {}
        }
    }
    if members.is_empty() {
        ui.info("Nobody is on the list.".to_owned());
        return Ok(None);
    }
    let labels = members
        .iter()
        .map(|member| member.label().to_owned())
        .collect();
    Ok(ui
        .pick("Remove", labels, 0)
        .await?
        .and_then(|index| members.get(index).map(|member| (*member).clone())))
}

pub async fn categorize(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    work_note: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if !kind.supports_categorize() {
        bail!("{} cannot be categorized", kind.plural());
    }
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

    let (services, offerings) = tokio::try_join!(
        async {
            client
                .business_services()
                .await
                .context("could not load services")
        },
        async {
            client
                .all_service_offerings()
                .await
                .context("could not load service offerings")
        },
    )?;
    let pairs = join_service_offerings(&services, offerings);
    let (pairs, default) = with_current_pair(pairs, &form);
    if pairs.is_empty() {
        bail!("there is no operational service offering to choose from");
    }
    let labels = pairs.iter().map(ServiceOffering::label).collect();
    let Some(index) = ui.pick(SERVICE_OFFERING_PROMPT, labels, default).await? else {
        return Ok(());
    };
    let pair = pairs.get(index).context("invalid selection")?;
    let service = Target::from_choice(&pair.service);
    let offering = Target::from_choice(&pair.offering);

    let group_field = &form.assignment.assignment_group;
    let groups = client
        .assignment_groups(&group_field.qualifier)
        .await
        .context("could not load assignment groups")?;
    let groups = with_current(groups, group_field);
    // A new service lets ServiceNow route the record; "Automatic" accepts that group.
    let automatic_offered = kind.routes_group_by_service()
        && (service.sys_id != form.service.value || offering.sys_id != form.offering.value);
    if groups.is_empty() && !automatic_offered {
        bail!("there is no assignment group to choose from");
    }
    let (mut labels, mut default) = required_picker_items(&groups, &group_field.value);
    if automatic_offered {
        labels.insert(0, AUTOMATIC_GROUP_LABEL.to_owned());
        default = 0;
    }
    let Some(index) = ui.pick("Assignment group", labels, default).await? else {
        return Ok(());
    };
    let group = match index.checked_sub(usize::from(automatic_offered)) {
        None => None,
        Some(index) => Some(
            groups
                .get(index)
                .map(Target::from_choice)
                .context("invalid selection")?,
        ),
    };
    let enforced_group = group.clone().filter(|_| automatic_offered);
    let assignment = match group {
        None => AssignmentUpdate::default(),
        Some(group) => {
            let valid_users = if group.sys_id == group_field.value
                || form.assignment.assigned_to.value.is_empty()
            {
                None
            } else {
                Some(
                    client
                        .assignable_users(&form.assignment.assigned_to.qualifier, &group.sys_id)
                        .await
                        .context("could not check the assignee against the new group")?,
                )
            };
            group_update(&form.assignment, group, valid_users.as_deref())
        }
    };
    if assignment.assigned_to.is_some() {
        ensure_editable(&number, form.assignment.assigned_to.readonly, "assignee")?;
    }

    let mut update = CategorizationUpdate::new(&form, service, offering, assignment);
    update.automatic_group = enforced_group.is_none() && automatic_offered;
    update.enforced_group = enforced_group;
    if update.is_empty() {
        ui.info("No change.".to_owned());
        return Ok(());
    }
    let help = editor_header(
        &ticket_title(&ticket),
        "Work note (internal) explaining the recategorization.",
        false,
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
    if update.enforced_group.is_some() {
        preview.push_str(&format!("\n  {}", enforced_group_notice(kind)));
    }
    if !ui.confirm(preview, "Apply this change?").await? {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }
    let mut updated = client
        .update_categorization(kind, &form.assignment.sys_id, &update)
        .await?;
    let number = if updated.number.is_empty() {
        number
    } else {
        updated.number.clone()
    };
    if let Some(group) = &update.enforced_group
        && updated.assignment_group.value != group.sys_id
    {
        let assignee = update.assignment.assigned_to.clone().unwrap_or(Target {
            sys_id: form.assignment.assigned_to.value.clone(),
            label: form.assignment.assigned_to.display().to_owned(),
        });
        let assignee = (assignee.sys_id != updated.assigned_to.value).then_some(assignee);
        if let Some(restored) = enforce_group(
            client,
            kind,
            &form.assignment.sys_id,
            &number,
            group,
            assignee,
            &updated.assignment_group,
            ui,
        )
        .await
        {
            updated.assignment_group = restored.assignment_group;
            updated.assigned_to = restored.assigned_to;
        }
    }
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

/// Moves a record back to `group` (and `assignee`) after ServiceNow routed it to `routed`
/// because of its service, with a generated work note. Failures only warn: the main change
/// already succeeded.
#[allow(clippy::too_many_arguments)]
async fn enforce_group(
    client: &ServiceNowClient,
    kind: TicketKind,
    sys_id: &str,
    number: &str,
    group: &Target,
    assignee: Option<Target>,
    routed: &FieldValue,
    ui: &mut impl Interaction,
) -> Option<UpdatedAssignment> {
    let update = AssignmentUpdate {
        assignment_group: Some(group.clone()),
        assigned_to: assignee,
        work_note: Some(rerouted_work_note(kind, routed, group)),
    };
    match client.update_assignment(kind, sys_id, &update).await {
        Ok(updated) => {
            ui.info(format!(
                "ServiceNow routed {number} to {}; moved it back to {} with a work note.",
                routed.display(),
                group.label
            ));
            Some(updated)
        }
        Err(error) => {
            ui.warn(format!(
                "ServiceNow routed {number} to {}; could not move it back to {}: {error:#}",
                routed.display(),
                group.label
            ));
            None
        }
    }
}

pub async fn add_journal(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    journal: JournalKind,
    message: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if journal == JournalKind::Comment && !kind.supports_reply() {
        bail!("{} have no customer-visible comments", kind.plural());
    }
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let purpose = match journal {
        JournalKind::WorkNote => "Work note (internal, only visible to agents).",
        JournalKind::Comment => "Additional comment: this text is SENT TO THE CUSTOMER.",
    };
    let mut help = editor_header(&ticket_title(&ticket), purpose, false);
    if message.is_none() {
        help = with_ticket_context(client, kind, &ticket, help, ui).await;
    }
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

pub async fn remind_me(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    at: Option<&str>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    remind_me_with_open(client, kind, number, at, ui, |path| {
        open::that_detached(path).context("failed to launch the calendar handler")
    })
    .await
}

async fn remind_me_with_open(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    at: Option<&str>,
    ui: &mut impl Interaction,
    open_file: impl Fn(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let reminder = if let Some(at) = at {
        Reminder::new(kind, &ticket.number, &ticket.short_description, at)?
    } else {
        loop {
            let Some(input) = ui
                .input("Remind me at (YYYY-MM-DD HH:MM, local time)", "")
                .await?
            else {
                ui.info("Cancelled.".to_owned());
                return Ok(());
            };
            match Reminder::new(kind, &ticket.number, &ticket.short_description, &input) {
                Ok(reminder) => break reminder,
                Err(error) => ui.warn(format!("{error:#}")),
            }
        }
    };
    let preview = format!(
        "{}:\n  Calendar event: {}\n  Start: {} (local time)\n  Duration: 30 minutes; alert at start\n  Work note (internal):\n{}",
        ticket_title(&ticket),
        reminder.title(),
        reminder.local_time,
        quote(&reminder.work_note)
    );
    if !ui
        .confirm(preview, "Write this work note and open the calendar event?")
        .await?
    {
        ui.info("Cancelled.".to_owned());
        return Ok(());
    }

    let path = reminder.write_ics()?;
    let entry = JournalEntry::new(JournalKind::WorkNote, &reminder.work_note)?;
    client
        .add_journal(kind, &ticket.sys_id, &entry)
        .await
        .with_context(|| {
            format!(
                "work note was not added; calendar file remains at {}",
                path.display()
            )
        })?;
    ui.info(format!(
        "Added work note to {}. Calendar file: {}",
        ticket.number,
        path.display()
    ));
    open_file(&path).with_context(|| {
        format!(
            "work note was added, but the calendar event could not be opened; open {} manually",
            path.display()
        )
    })?;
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
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if !kind.supports_resolve() {
        bail!(
            "{} are closed through their process (`spc {} transition`)",
            kind.plural(),
            kind.command()
        );
    }
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let mut form = client.resolution_form(kind, &ticket.sys_id).await?;
    if form.number.is_empty() {
        form.number = ticket.number.clone();
    }
    form.ensure_resolvable()?;

    let what = kind.resolution().choice_label();
    let code = match code {
        Some(code) => form.find_code(code)?.clone(),
        None => {
            let (labels, default) = form.code_picker();
            let selection = ui.pick(&capitalize(what), labels, default).await?;
            match selection.and_then(|index| form.code.choices.get(index)) {
                Some(code) => code.clone(),
                None => return Ok(()),
            }
        }
    };

    let title = ticket_title(&ticket);
    let mut help = editor_header(
        &title,
        &format!("Resolution notes for {what} \"{}\".", code.label()),
        false,
    );
    if message.is_none() {
        help = with_ticket_context(client, kind, &ticket, help, ui).await;
    }
    let Some(notes) = compose(ui, message, "", help).await? else {
        ui.info("Aborted: resolution notes are required.".to_owned());
        return Ok(());
    };
    let resolution = Resolution::new(kind, code, &notes)?;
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
    let mut lines = vec![
        format!("Resolved {number}:"),
        format!("  State: {}", display(&resolved.state)),
    ];
    if kind.resolution_code_field().is_some() {
        lines.push(format!("  Resolution code: {}", display(&resolved.code)));
    }
    ui.info(lines.join("\n"));
    Ok(())
}

/// Moves a change to one of its next states. Closing first sets the close code and notes.
pub async fn transition_change(
    client: &ServiceNowClient,
    number: &str,
    target: Option<&str>,
    code: Option<&str>,
    message: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    let kind = TicketKind::Change;
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let states = client.next_states(&ticket.sys_id).await?;
    let title = ticket_title(&ticket);
    let current = states.current_label().to_owned();
    let transition = match target {
        Some(target) => states.find(target)?.clone(),
        None => {
            if states.transitions.is_empty() {
                ui.info(format!("{} cannot move on from {current}.", ticket.number));
                return Ok(());
            }
            let default = states
                .transitions
                .iter()
                .position(|transition| transition.available)
                .unwrap_or(0);
            let prompt = format!("Next state (now {current})");
            match ui.pick(&prompt, states.lines(), default).await? {
                Some(index) => states.transitions[index].clone(),
                None => return cancelled(ui).map(|_: Option<()>| ()),
            }
        }
    };
    let label = transition.to.label().to_owned();
    if !transition.available && !transition.closes() {
        bail!(
            "{} cannot move to {label}: {}",
            ticket.number,
            unmet(&transition)
        );
    }
    if !transition.closes() && (code.is_some() || message.is_some()) {
        bail!("a close code and close notes are only set when closing the change");
    }

    let mut lines = vec![format!("State: {current} → {label}")];
    let mut close = Vec::new();
    let mut notes = String::new();
    if transition.closes() {
        let codes = close_codes(client, ui).await;
        let code = match code {
            Some(code) => find_choice(&codes, "Close code", code)?.clone(),
            None => {
                let labels = codes.iter().map(|code| code.label().to_owned()).collect();
                let default = codes
                    .iter()
                    .position(|code| code.label() == ticket.change_details.close_code)
                    .unwrap_or(0);
                match ui.pick("Close code", labels, default).await? {
                    Some(index) => codes[index].clone(),
                    None => return cancelled(ui).map(|_: Option<()>| ()),
                }
            }
        };
        let help = editor_header(
            &title,
            &format!("Close notes for close code \"{}\".", code.label()),
            false,
        );
        let initial = ticket.change_details.close_notes.clone();
        let Some(text) = compose(ui, message, &initial, help).await? else {
            ui.info("Aborted: close notes are required.".to_owned());
            return Ok(());
        };
        lines.push(format!("Close code: {}", code.label()));
        close = vec![
            (CLOSE_CODE_FIELD, code.value.clone()),
            (CLOSE_NOTES_FIELD, text.clone()),
        ];
        notes = text;
    }
    let preview = if close.is_empty() {
        let mut preview = format!("{title}:");
        for line in &lines {
            preview.push_str(&format!("\n  {line}"));
        }
        preview
    } else {
        format_preview(&title, &lines, "Close notes", &notes)
    };
    if !ui
        .confirm(preview, &format!("Move this change to {label}?"))
        .await?
    {
        return cancelled(ui).map(|_: Option<()>| ());
    }
    let mut transition = transition;
    if !close.is_empty() {
        client
            .update_fields(kind, &ticket.sys_id, &close)
            .await
            .context("could not set the close code and close notes")?;
        if !transition.available {
            let states = client.next_states(&ticket.sys_id).await?;
            transition = states.find(&transition.to.value)?.clone();
            if !transition.available {
                bail!(
                    "the close code and notes were saved, but {} still cannot move to {label}: {}",
                    ticket.number,
                    unmet(&transition)
                );
            }
        }
    }
    let state = client.transition(&ticket.sys_id, &transition).await?;
    ui.info(format!("Moved {} to {}.", ticket.number, state.display()));
    Ok(())
}

fn unmet(transition: &Transition) -> String {
    if transition.unmet.is_empty() {
        "the transition is not available".to_owned()
    } else {
        transition.unmet.join("; ")
    }
}

/// Close codes offered by the change form, or the standard ones.
async fn close_codes(client: &ServiceNowClient, ui: &mut impl Interaction) -> Vec<FieldChoice> {
    match client.create_form(TicketKind::Change).await {
        Ok(form) => {
            let codes = form.choices_named(CLOSE_CODE_FIELD);
            if !codes.is_empty() {
                return codes;
            }
        }
        Err(error) => ui.warn(format!(
            "could not load the close codes ({error:#}); offering the standard ones"
        )),
    }
    FALLBACK_CLOSE_CODES
        .iter()
        .map(|(value, label)| FieldChoice {
            value: (*value).to_owned(),
            label: (*label).to_owned(),
        })
        .collect()
}

/// Sets the actual start or end of a change (`at` or the time asked for, default now).
pub async fn work_time(
    client: &ServiceNowClient,
    number: &str,
    which: WorkTime,
    at: Option<&str>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    let kind = TicketKind::Change;
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let label = which.label();
    let time = match at {
        Some(at) => time_choice(at, None)?,
        None => loop {
            let prompt = format!("{label} ({TIME_INPUT_HINT})");
            let Some(text) = ui.input(&prompt, "now").await? else {
                return cancelled(ui).map(|_: Option<()>| ());
            };
            match time_choice(&text, None) {
                Ok(time) => break time,
                Err(error) => ui.warn(format!("{error:#}")),
            }
        },
    };
    let title = ticket_title(&ticket);
    let current = which.current(&ticket.change_details);
    let line = if current.is_empty() {
        format!("{label}: {}", time.label())
    } else {
        format!("{label}: {current} → {}", time.label())
    };
    if !ui
        .confirm(
            format!("{title}:\n  {line}"),
            &format!("Set the {}?", label.to_lowercase()),
        )
        .await?
    {
        return cancelled(ui).map(|_: Option<()>| ());
    }
    let stored = client
        .update_fields(kind, &ticket.sys_id, &[(which.field(), time.value.clone())])
        .await?;
    let stored = stored.get(which.field()).cloned().unwrap_or_default();
    if stored.value != time.value {
        ui.warn(format!(
            "ServiceNow stored a different {}: {}",
            label.to_lowercase(),
            stored.display()
        ));
    }
    ui.info(format!(
        "Set {} of {} to {}.",
        label.to_lowercase(),
        ticket.number,
        time.label()
    ));
    Ok(())
}

/// Edits one or all change plans in the editor, starting from their current text.
pub async fn edit_plan(
    client: &ServiceNowClient,
    number: &str,
    field: Option<PlanField>,
    message: Option<String>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    let kind = TicketKind::Change;
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let details = &ticket.change_details;
    let title = ticket_title(&ticket);
    let Some(field) = field else {
        if message.is_some() {
            bail!("--message requires a plan field");
        }
        let help = Header::new().entry("spc", title.clone()).entry(
            "help",
            "Write below each \"## <plan>\" heading; do not edit or reorder these headings.\n\
                 Empty sections clear their plans. Other Markdown headings are kept.\n\
                 This block between the --- lines is not sent.\n\
                 You will see a preview and confirm before anything is sent.",
        );
        let Some(text) = ui.compose(&plan_template(details), help).await? else {
            ui.info("Aborted: empty text.".to_owned());
            return Ok(());
        };
        let changed: Vec<_> = parse_plan_template(&text)?
            .into_iter()
            .filter(|(field, text)| text != field.current(details).trim())
            .collect();
        if changed.is_empty() {
            ui.info("No change.".to_owned());
            return Ok(());
        }
        let mut preview = vec![format!("{title}:")];
        for (field, text) in &changed {
            preview.push(format!("  {}:", field.label()));
            preview.push(if text.is_empty() {
                "    (clear)".to_owned()
            } else {
                quote(text)
            });
        }
        if !ui
            .confirm(preview.join("\n"), "Save the change plans?")
            .await?
        {
            return cancelled(ui).map(|_: Option<()>| ());
        }
        let values: Vec<_> = changed
            .iter()
            .map(|(field, text)| (field.field(), text.clone()))
            .collect();
        client.update_fields(kind, &ticket.sys_id, &values).await?;
        ui.info(format!("Updated the plans of {}.", ticket.number));
        return Ok(());
    };
    let current = field.current(details).trim().to_owned();
    let help = editor_header(&title, &format!("{} of the change.", field.label()), false);
    let Some(text) = compose(ui, message, &current, help).await? else {
        ui.info("Aborted: empty text.".to_owned());
        return Ok(());
    };
    if text.trim() == current {
        ui.info("No change.".to_owned());
        return Ok(());
    }
    let preview = format_preview(&title, &[], field.label(), &text);
    let prompt = format!("Save the {}?", field.label().to_lowercase());
    if !ui.confirm(preview, &prompt).await? {
        return cancelled(ui).map(|_: Option<()>| ());
    }
    client
        .update_fields(kind, &ticket.sys_id, &[(field.field(), text)])
        .await?;
    ui.info(format!(
        "Updated the {} of {}.",
        field.label().to_lowercase(),
        ticket.number
    ));
    Ok(())
}

/// Sets the planned start and end of a change; missing values are asked for.
pub async fn schedule(
    client: &ServiceNowClient,
    number: &str,
    start: Option<&str>,
    end: Option<&str>,
    ui: &mut impl Interaction,
) -> anyhow::Result<()> {
    client.ensure_supported()?;
    let kind = TicketKind::Change;
    let number = normalize_number(kind, number)?;
    let ticket = client.ticket(kind, number).await?;
    let stored = client
        .record_values(kind, &ticket.sys_id, "start_date,end_date")
        .await?;
    let current = |name: &str| {
        stored
            .get(name)
            .map(|value| value.value.clone())
            .filter(|value| !value.is_empty())
            .map(|value| local_display(&value))
            .unwrap_or_default()
    };
    let (old_start, old_end) = (current("start_date"), current("end_date"));
    let start_label = CreateField::PlannedStart.default_label();
    let end_label = CreateField::PlannedEnd.default_label();
    let Some(start) = ask_time(ui, start_label, start, &old_start, None).await? else {
        return cancelled(ui).map(|_: Option<()>| ());
    };
    let Some(end) = ask_time(ui, end_label, end, &old_end, Some(&start.value)).await? else {
        return cancelled(ui).map(|_: Option<()>| ());
    };
    let change = |old: &str, new: &FieldChoice| {
        if old.is_empty() {
            new.label().to_owned()
        } else {
            format!("{old} → {}", new.label())
        }
    };
    let preview = format!(
        "{}:\n  {start_label}: {}\n  {end_label}: {}",
        ticket_title(&ticket),
        change(&old_start, &start),
        change(&old_end, &end)
    );
    if !ui.confirm(preview, "Save this schedule?").await? {
        return cancelled(ui).map(|_: Option<()>| ());
    }
    client
        .update_fields(
            kind,
            &ticket.sys_id,
            &[
                ("start_date", start.value.clone()),
                ("end_date", end.value.clone()),
            ],
        )
        .await?;
    ui.info(format!(
        "Scheduled {} from {} to {}.",
        ticket.number,
        start.label(),
        end.label()
    ));
    Ok(())
}

/// A required date and time from `argument` or asked for (prefilled with `initial`).
async fn ask_time(
    ui: &mut impl Interaction,
    label: &str,
    argument: Option<&str>,
    initial: &str,
    after: Option<&str>,
) -> anyhow::Result<Option<FieldChoice>> {
    if let Some(argument) = argument {
        return time_choice(argument, after).map(Some);
    }
    loop {
        let prompt = format!("{label} ({TIME_INPUT_HINT})");
        let Some(text) = ui.input(&prompt, initial).await? else {
            return Ok(None);
        };
        match time_choice(&text, after) {
            Ok(time) => return Ok(Some(time)),
            Err(error) => ui.warn(format!("{error:#}")),
        }
    }
}

/// Creates a change prefilled from an incident or a UniBe case. The change is linked to the
/// incident (the case's incident for cases) through `u_incident_chg`; an incident may have
/// several changes. A case links to its one change afterwards through its `change` field.
pub async fn create_change_from(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
    mut input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if !kind.supports_create_change() {
        bail!("{} do not support creating a change", kind.plural());
    }
    let number = normalize_number(kind, number)?;
    let source = client.ticket(kind, number).await?;
    if let Some(change) = &source.change {
        bail!(
            "{} is already linked to change {}",
            source.number,
            change.display_value
        );
    }
    if !images::is_valid_sys_id(&source.sys_id) {
        bail!("{} sys_id is invalid", kind.noun());
    }
    input.prefill = Prefill::from_ticket(&source);
    let Some(mut request) = prepare_create(client, TicketKind::Change, input, ui).await? else {
        return Ok(None);
    };
    let incident = match kind {
        TicketKind::Incident => Some((source.sys_id.as_str(), source.number.as_str())),
        _ => source
            .incident
            .as_ref()
            .and_then(|incident| Some((incident.sys_id()?, incident.display_value.as_str()))),
    };
    if let (Some(field), Some((sys_id, label))) = (TicketKind::Change.incident_field(), incident) {
        request.link(field, "Incident", sys_id, label)?;
    }
    ui.info(format!(
        "The new change will be linked to {}.",
        ticket_title(&source)
    ));
    let Some(created) = submit_create(client, &request, ui).await? else {
        return Ok(None);
    };
    if kind == TicketKind::UniBeCase {
        match client
            .link_change(kind, &source.sys_id, &created.sys_id)
            .await
        {
            Ok(()) => ui.info(format!("Linked {} to {}.", source.number, created.number)),
            Err(error) => ui.warn(format!(
                "could not link {} to {} ({error:#}); link them in ServiceNow",
                source.number, created.number
            )),
        }
    }
    Ok(Some(created))
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Values given on the command line; anything missing is asked for.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CreateInput {
    pub short_description: Option<String>,
    pub description: Option<String>,
    /// Value, sys_id, or label per field; a name to search for the affected user.
    pub values: BTreeMap<CreateField, String>,
    /// Suggested values (e.g. copied from a case); still asked for, preselected.
    pub prefill: Prefill,
}

/// Initial values of the create prompts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Prefill {
    pub short_description: String,
    pub description: String,
    /// Value or sys_id (matched first) or label per choice/reference field.
    pub values: BTreeMap<CreateField, FieldChoice>,
}

impl Prefill {
    /// The prompt values of a new record created from `case` (or an incident).
    pub fn from_ticket(case: &Ticket) -> Self {
        let mut values = BTreeMap::new();
        let mut reference = |field, reference: &Option<Reference>| {
            if let Some(reference) = reference
                && let Some(sys_id) = reference.sys_id()
            {
                values.insert(
                    field,
                    FieldChoice {
                        value: sys_id.to_owned(),
                        label: reference.display_value.clone(),
                    },
                );
            }
        };
        reference(CreateField::AffectedUser, &case.u_affected_user);
        reference(CreateField::CompetenceCenter, &case.u_competence_center);
        reference(CreateField::Service, &case.business_service);
        reference(CreateField::Offering, &case.service_offering);
        reference(CreateField::AssignmentGroup, &case.assignment_group);
        if !case.contact_type.is_empty() {
            values.insert(
                CreateField::Channel,
                FieldChoice {
                    value: case.contact_type.clone(),
                    label: case.contact_type.clone(),
                },
            );
        }
        Self {
            short_description: case.short_description.clone(),
            description: description_markdown(
                &case.u_description_html,
                &case.description,
                &HashMap::new(),
            )
            .unwrap_or_default(),
            values,
        }
    }

    /// The value of the option matching the suggestion for `field`, if any.
    fn default_for(&self, field: CreateField, options: &[FieldChoice]) -> Option<String> {
        let wanted = self.values.get(&field)?;
        options
            .iter()
            .find(|option| option.value == wanted.value)
            .or_else(|| {
                options
                    .iter()
                    .find(|option| option.label().eq_ignore_ascii_case(wanted.label()))
            })
            .map(|option| option.value.clone())
    }
}

/// Picker entry for leaving an optional field empty.
pub const NONE_LABEL: &str = "(none)";
/// Prompt of the combined service and offering picker.
pub const SERVICE_OFFERING_PROMPT: &str = "Service › Service offering";
const SEARCH_AGAIN: &str = "Search again…";
const SEARCH_OTHER: &str = "Search another user…";

/// Asks for every field of the new-record form, then previews and creates the ticket.
pub async fn create(
    client: &ServiceNowClient,
    kind: TicketKind,
    input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    client.ensure_supported()?;
    kind.ensure_writable()?;
    if let Some((parent, _)) = kind.parent() {
        bail!(
            "{} are created from their {} (`spc {} create-task`)",
            kind.plural(),
            parent.noun(),
            parent.command()
        );
    }
    match prepare_create(client, kind, input, ui).await? {
        Some(request) => submit_create(client, &request, ui).await,
        None => Ok(None),
    }
}

/// Creates a task of the `parent` record `parent_number` (an incident or change).
pub async fn create_task(
    client: &ServiceNowClient,
    parent: TicketKind,
    parent_number: &str,
    input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    client.ensure_supported()?;
    parent.ensure_writable()?;
    let task_kind = parent
        .task_kind()
        .with_context(|| format!("{} have no tasks", parent.plural()))?;
    let (_, field) = task_kind
        .parent()
        .with_context(|| format!("{} have no parent record", task_kind.plural()))?;
    let number = normalize_number(parent, parent_number)?;
    let record = client.ticket(parent, number).await?;
    let Some(mut request) = prepare_create(client, task_kind, input, ui).await? else {
        return Ok(None);
    };
    request.link(
        field,
        &capitalize(parent.noun()),
        &record.sys_id,
        &ticket_title(&record),
    )?;
    submit_create(client, &request, ui).await
}

/// Creates an incident prefilled from the UniBe case `case_number` and links the case to it.
pub async fn create_incident_from_case(
    client: &ServiceNowClient,
    case_number: &str,
    mut input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreatedTicket>> {
    client.ensure_supported()?;
    let kind = TicketKind::UniBeCase;
    let number = normalize_number(kind, case_number)?;
    let case = client.ticket(kind, number).await?;
    if let Some(incident) = &case.incident {
        bail!(
            "{} is already linked to incident {}",
            case.number,
            incident.display_value
        );
    }
    if !images::is_valid_sys_id(&case.sys_id) {
        bail!("{} sys_id is invalid", kind.noun());
    }
    input.prefill = Prefill::from_ticket(&case);
    let Some(request) = prepare_create(client, TicketKind::Incident, input, ui).await? else {
        return Ok(None);
    };
    ui.info(format!(
        "The new incident will be linked to {}.",
        ticket_title(&case)
    ));
    let Some(created) = submit_create(client, &request, ui).await? else {
        return Ok(None);
    };
    match client
        .link_incident(kind, &case.sys_id, &created.sys_id)
        .await
    {
        Ok(()) => ui.info(format!("Linked {} to {}.", case.number, created.number)),
        Err(error) => ui.warn(format!(
            "could not link {} to {} ({error:#}); link them in ServiceNow",
            case.number, created.number
        )),
    }
    Ok(Some(created))
}

/// Asks for every field of the new-record form; `None` if cancelled.
async fn prepare_create(
    client: &ServiceNowClient,
    kind: TicketKind,
    mut input: CreateInput,
    ui: &mut impl Interaction,
) -> anyhow::Result<Option<CreateRequest>> {
    let form = client
        .create_form(kind)
        .await
        .with_context(|| format!("could not load the new {} form", kind.noun()))?;
    let mut draft = CreateDraft::default();
    let mut offering_chosen = false;
    for field in form.offered() {
        let label = form.label(field).to_owned();
        let required = form.required(field);
        let argument = input.values.remove(&field);
        let value = match field {
            CreateField::ShortDescription => {
                let text = match input.short_description.take() {
                    Some(text) => text,
                    None => match ui.input(&label, &input.prefill.short_description).await? {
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
                let help = editor_header(
                    &format!("New {}: {}", kind.noun(), draft.short_description),
                    "Description of the ticket.",
                    kind.supports_create(),
                );
                let initial = input.prefill.description.clone();
                draft.description = compose(ui, input.description.take(), &initial, help)
                    .await?
                    .unwrap_or_default();
                if required && draft.description.trim().is_empty() {
                    ui.info(format!(
                        "Aborted: the {} is required.",
                        label.to_lowercase()
                    ));
                    return Ok(None);
                }
                continue;
            }
            field if field.is_searched() => {
                let suggested = input.prefill.values.get(&field);
                choose_searched(
                    client,
                    ui,
                    field,
                    &label,
                    required,
                    argument.as_deref(),
                    suggested,
                )
                .await?
            }
            field if field.is_time() => {
                let start = (field == CreateField::PlannedEnd)
                    .then(|| draft.get(CreateField::PlannedStart))
                    .flatten()
                    .map(|start| start.value.clone());
                choose_time(ui, &label, required, argument.as_deref(), start.as_deref()).await?
            }
            CreateField::Service if argument.is_none() && form.offers(CreateField::Offering) => {
                let offering = input.values.remove(&CreateField::Offering);
                let required = required || form.required(CreateField::Offering);
                let pairs = service_offering_options(client, &draft).await?;
                let pair = match offering {
                    Some(offering) => Some(find_service_offering(&pairs, &offering)?.clone()),
                    None => {
                        match choose_service_offering(ui, &pairs, required, &input.prefill).await? {
                            Some(pair) => pair,
                            None => return cancelled(ui),
                        }
                    }
                };
                if let Some(pair) = pair {
                    draft.set(CreateField::Service, Some(field_choice(&pair.service)));
                    draft.set(CreateField::Offering, Some(field_choice(&pair.offering)));
                }
                offering_chosen = true;
                continue;
            }
            CreateField::Offering if offering_chosen => continue,
            CreateField::Offering if draft.get(CreateField::Service).is_none() => continue,
            CreateField::AssignedTo
                if draft
                    .get(CreateField::AssignmentGroup)
                    .is_none_or(|group| group.value == AUTOMATIC_GROUP) =>
            {
                continue;
            }
            _ => {
                let options = field_options(client, &form, field, &draft).await?;
                let default = input
                    .prefill
                    .default_for(field, &options)
                    .or_else(|| {
                        (field == CreateField::AssignmentGroup && kind.routes_group_by_service())
                            .then(|| AUTOMATIC_GROUP.to_owned())
                    })
                    .or_else(|| form.default_choice(field).map(|choice| choice.value));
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
    draft.request(&form).map(Some)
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
    client.ensure_supported()?;
    request.kind.ensure_writable()?;
    let prompt = format!("Create this {}?", request.kind.noun());
    if !ui.confirm(request.describe(), &prompt).await? {
        return cancelled(ui);
    }
    let mut created = client.create(request).await?;
    ui.info(format!(
        "Created {} {}.",
        request.kind.noun(),
        created.number
    ));
    if let Some(group) = request.enforced_group()
        && let Some(routed) = created.field(CreateField::AssignmentGroup.name()).cloned()
        && routed.value != group.sys_id
        && let Some(restored) = enforce_group(
            client,
            request.kind,
            &created.sys_id,
            &created.number,
            &group,
            None,
            &routed,
            ui,
        )
        .await
    {
        created.set_field(
            CreateField::AssignmentGroup.name(),
            restored.assignment_group,
        );
    }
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
        CreateField::Channel | CreateField::ChangeType | CreateField::ChangeTaskType => {
            return Ok(form.choices(field));
        }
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
        CreateField::AssignmentGroup => {
            let groups = client
                .assignment_groups(form.group_qualifier())
                .await
                .with_context(|| format!("could not load the {label} list"))?;
            let automatic = form
                .kind
                .routes_group_by_service()
                .then(automatic_group_choice);
            return Ok(automatic
                .into_iter()
                .chain(groups.iter().map(field_choice))
                .collect());
        }
        CreateField::AssignedTo => {
            let group = draft
                .get(CreateField::AssignmentGroup)
                .filter(|group| group.value != AUTOMATIC_GROUP)
                .context("choose an assignment group first")?;
            client
                .assignable_users(form.user_qualifier(), &group.value)
                .await
        }
        CreateField::ShortDescription
        | CreateField::Description
        | CreateField::AffectedUser
        | CreateField::ConfigurationItem
        | CreateField::PlannedStart
        | CreateField::PlannedEnd => {
            bail!("{label} is not chosen from a list")
        }
    }
    .with_context(|| format!("could not load the {label} list"))?;
    Ok(choices.iter().map(field_choice).collect())
}

/// Operational offerings with their business service, limited to the services of the
/// draft's competence center (all if none is chosen).
pub async fn service_offering_options(
    client: &ServiceNowClient,
    draft: &CreateDraft,
) -> anyhow::Result<Vec<ServiceOffering>> {
    let center = draft.get(CreateField::CompetenceCenter);
    let (services, offerings) = tokio::try_join!(
        async {
            client
                .create_services(center.map(|center| center.value.as_str()))
                .await
                .context("could not load the service list")
        },
        async {
            client
                .all_service_offerings()
                .await
                .context("could not load the service offering list")
        },
    )?;
    Ok(join_service_offerings(&services, offerings))
}

/// Picker values of the combined service and offering picker (the offering's sys_id).
pub fn service_offering_choices(pairs: &[ServiceOffering]) -> Vec<FieldChoice> {
    pairs
        .iter()
        .map(|pair| FieldChoice {
            value: pair.offering.sys_id.clone(),
            label: pair.label(),
        })
        .collect()
}

/// Lets the user pick a service and offering at once; the outer `None` means cancelled,
/// the inner one "(none)".
async fn choose_service_offering(
    ui: &mut impl Interaction,
    pairs: &[ServiceOffering],
    required: bool,
    prefill: &Prefill,
) -> anyhow::Result<Option<Option<ServiceOffering>>> {
    if pairs.is_empty() {
        if required {
            bail!("there is no operational service offering to choose from");
        }
        return Ok(Some(None));
    }
    let suggested = prefill.values.get(&CreateField::Offering);
    let default = suggested.and_then(|suggested| {
        pairs
            .iter()
            .find(|pair| pair.offering.sys_id == suggested.value)
            .or_else(|| {
                pairs.iter().find(|pair| {
                    pair.offering
                        .label()
                        .eq_ignore_ascii_case(suggested.label())
                })
            })
            .map(|pair| pair.offering.sys_id.as_str())
    });
    let options = service_offering_choices(pairs);
    let (labels, default) = choice_labels(&options, required, default);
    Ok(ui
        .pick(SERVICE_OFFERING_PROMPT, labels, default)
        .await?
        .map(|index| {
            chosen(&options, required, index).and_then(|choice| {
                pairs
                    .iter()
                    .find(|pair| pair.offering.sys_id == choice.value)
                    .cloned()
            })
        }))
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

/// Records of a searched field (affected user, configuration item) whose name contains `text`.
pub async fn search_options(
    client: &ServiceNowClient,
    field: CreateField,
    text: &str,
) -> anyhow::Result<Vec<FieldChoice>> {
    let choices = match field {
        CreateField::AffectedUser => client
            .search_users(text)
            .await
            .context("could not search users")?,
        CreateField::ConfigurationItem => client
            .search_configuration_items(text)
            .await
            .context("could not search configuration items")?,
        _ => bail!("{} is not searched by name", field.name()),
    };
    Ok(choices.iter().map(field_choice).collect())
}

/// What the search of `field` finds, for messages ("active user").
pub fn searched_noun(field: CreateField) -> &'static str {
    match field {
        CreateField::ConfigurationItem => "operational configuration item",
        _ => "active user",
    }
}

/// Searches records by name and lets the user pick one.
async fn choose_searched(
    client: &ServiceNowClient,
    ui: &mut impl Interaction,
    field: CreateField,
    label: &str,
    required: bool,
    argument: Option<&str>,
    suggested: Option<&FieldChoice>,
) -> anyhow::Result<Option<Option<FieldChoice>>> {
    let mut search = argument.map(str::to_owned);
    let from_argument = search.is_some();
    if let Some(suggested) = suggested.filter(|_| !from_argument) {
        let other = if field == CreateField::AffectedUser {
            SEARCH_OTHER.to_owned()
        } else {
            format!("Search another {}…", label.to_lowercase())
        };
        let labels = vec![suggested.label().to_owned(), other];
        match ui.pick(label, labels, 0).await? {
            Some(0) => return Ok(Some(Some(suggested.clone()))),
            Some(_) => {}
            None => return Ok(None),
        }
    }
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
        let found = search_options(client, field, text).await?;
        match found.as_slice() {
            [] => ui.warn(format!("no {} matches {text:?}", searched_noun(field))),
            [record] if from_argument => return Ok(Some(Some(record.clone()))),
            _ => {
                let mut labels: Vec<String> = found.iter().map(|r| r.label().to_owned()).collect();
                labels.push(SEARCH_AGAIN.to_owned());
                match ui.pick(label, labels, 0).await? {
                    Some(index) if index < found.len() => {
                        return Ok(Some(Some(found[index].clone())));
                    }
                    Some(_) => {}
                    None => return Ok(None),
                }
            }
        }
    }
}

/// A typed local date and time as API value (label: local time); `after` is a value the
/// time must follow (the planned start for the planned end).
pub fn time_choice(input: &str, after: Option<&str>) -> anyhow::Result<FieldChoice> {
    let value = parse_local_time(input)?;
    if let Some(after) = after {
        ensure_order(after, &value)?;
    }
    Ok(FieldChoice {
        label: local_display(&value),
        value,
    })
}

/// Asks for a date and time until it is valid; the outer `None` means cancelled.
async fn choose_time(
    ui: &mut impl Interaction,
    label: &str,
    required: bool,
    argument: Option<&str>,
    after: Option<&str>,
) -> anyhow::Result<Option<Option<FieldChoice>>> {
    if let Some(argument) = argument {
        return Ok(Some(Some(time_choice(argument, after)?)));
    }
    loop {
        let prompt = if required {
            format!("{label} ({TIME_INPUT_HINT})")
        } else {
            format!("{label} ({TIME_INPUT_HINT}, empty to skip)")
        };
        let Some(text) = ui.input(&prompt, "").await? else {
            return Ok(None);
        };
        if text.trim().is_empty() {
            if required {
                ui.warn(format!("the {} is required", label.to_lowercase()));
                continue;
            }
            return Ok(Some(None));
        }
        match time_choice(&text, after) {
            Ok(choice) => return Ok(Some(Some(choice))),
            Err(error) => ui.warn(format!("{error:#}")),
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

/// Frontmatter shown above the text in the editor.
pub fn editor_header(title: &str, purpose: &str, markdown: bool) -> Header {
    let mut help = Vec::new();
    if markdown {
        help.push("Write Markdown; headings starting with '#' are kept.");
    }
    help.extend([
        "This block between the --- lines is not sent; an empty text aborts.",
        "You will see a preview and confirm before anything is sent.",
    ]);
    Header::new()
        .entry("spc", title)
        .entry("purpose", purpose)
        .entry("help", help.join("\n"))
}

/// Adds the ticket's metadata, description, and conversation to the editor header.
async fn with_ticket_context(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    mut header: Header,
    ui: &mut impl Interaction,
) -> Header {
    let mut warnings = Vec::new();
    let entries = load_activity(client, kind, ticket, false, &mut |warning| {
        warnings.push(warning)
    })
    .await;
    for warning in warnings {
        ui.warn(warning);
    }
    for (key, value) in editor_context(kind, ticket, &entries) {
        header.push(key, value);
    }
    header
}

/// Returns `--message` text, or asks for it in the editor; `None` if the text is empty.
async fn compose(
    ui: &mut impl Interaction,
    message: Option<String>,
    initial: &str,
    header: Header,
) -> anyhow::Result<Option<String>> {
    match message {
        Some(message) => {
            let message = message.trim();
            Ok((!message.is_empty()).then(|| message.to_owned()))
        }
        None => ui.compose(initial, header).await,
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
    use crate::ticket::ChangeDetails;

    /// Answers prompts from a script and records everything shown.
    #[derive(Default)]
    struct Scripted {
        picks: VecDeque<Option<usize>>,
        inputs: VecDeque<Option<String>>,
        texts: VecDeque<Option<String>>,
        confirms: VecDeque<bool>,
        shown: Vec<String>,
        composed: Vec<(String, Header)>,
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
            initial: &str,
            header: Header,
        ) -> anyhow::Result<Option<String>> {
            self.composed.push((initial.to_owned(), header));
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
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[{"sys_id":"abc123","number":"INC001","short_description":"Broken"}]}"#)
            .create_async()
            .await
    }

    #[tokio::test]
    async fn combined_plan_updates_changed_sections_in_one_patch() {
        use crate::creation::tests::id;

        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let _ticket = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{sys_id}","number":"CHG001","short_description":"Upgrade","justification":"Old reason","backout_plan":"Old backout"}}]}}"#
            ))
            .create_async()
            .await;
        let patch = server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/change_request/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "justification": "New reason\n\n# Markdown heading",
                "backout_plan": ""
            })))
            .with_body(
                r#"{"result":{"number":"CHG001","justification":"New reason\n\n# Markdown heading","backout_plan":""}}"#,
            )
            .expect(1)
            .create_async()
            .await;
        let details = ChangeDetails {
            justification: "Old reason".into(),
            backout_plan: "Old backout".into(),
            ..ChangeDetails::default()
        };
        let edited = plan_template(&details)
            .replace("Old reason", "New reason\n\n# Markdown heading")
            .replace("Old backout", "");
        let mut ui = Scripted {
            texts: [Some(edited)].into(),
            confirms: [true].into(),
            ..Scripted::default()
        };
        edit_plan(&client(&server), "CHG001", None, None, &mut ui)
            .await
            .unwrap();
        patch.assert_async().await;
        assert_eq!(ui.composed.len(), 1);
        assert_eq!(ui.composed[0].0, plan_template(&details));
        assert!(ui.composed[0].1.get("help").unwrap().contains("## <plan>"));
        assert!(ui.shown[0].contains("Justification:\n    │ New reason"));
        assert!(ui.shown[0].contains("Backout plan:\n    (clear)"));
        assert!(!ui.shown[0].contains("Implementation plan:"));
    }

    #[tokio::test]
    async fn combined_plan_skips_unchanged_cancelled_and_malformed_edits() {
        use crate::creation::tests::id;

        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let ticket = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{sys_id}","number":"CHG001","justification":"Old reason"}}]}}"#
            ))
            .expect(4)
            .create_async()
            .await;
        let template = plan_template(&ChangeDetails {
            justification: "Old reason".into(),
            ..ChangeDetails::default()
        });
        for (text, confirm, invalid) in [
            (None, None, false),
            (Some(template.clone()), None, false),
            (Some(template.replace("## Test plan", "")), None, true),
            (
                Some(plan_template(&ChangeDetails::default())),
                Some(false),
                false,
            ),
        ] {
            let mut ui = Scripted {
                texts: [text].into(),
                confirms: confirm.into_iter().collect(),
                ..Scripted::default()
            };
            let result = edit_plan(&client(&server), "CHG001", None, None, &mut ui).await;
            if invalid {
                assert!(result.is_err());
            } else {
                result.unwrap();
            }
        }
        ticket.assert_async().await;
    }

    #[tokio::test]
    async fn closing_a_change_sets_close_fields_rechecks_and_transitions() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::creation::tests::{CHANGE_FORM, id};
        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let lookup = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{sys_id}","number":"CHG001","short_description":"Patch"}}]}}"#
            ))
            .create_async()
            .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let states = server
            .mock(
                "GET",
                format!("/api/sn_chg_rest/v1/change/{sys_id}/nextstates").as_str(),
            )
            .with_body_from_request(move |_| {
                let passed = counter.fetch_add(1, Ordering::SeqCst) > 0;
                format!(
                    r#"{{"result":{{"state_label":{{"0":"Review","3":"Closed"}},
                    "state_transitions":[[{{"from_state":"0","to_state":"3",
                    "transition_available":{passed},"conditions":[{{"passed":{passed},
                    "condition":{{"name":"Mandatory Close Code and Close Notes"}}}}]}}]]}}}}"#
                )
                .into_bytes()
            })
            .expect(2)
            .create_async()
            .await;
        let form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(CHANGE_FORM)
            .create_async()
            .await;
        let close = server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/change_request/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "close_code": "unsuccessful",
                "close_notes": "Rolled back",
            })))
            .with_body(r#"{"result":{}}"#)
            .create_async()
            .await;
        let transition = server
            .mock(
                "PATCH",
                format!("/api/sn_chg_rest/v1/change/{sys_id}").as_str(),
            )
            .match_body(Matcher::Json(serde_json::json!({"state": "closed"})))
            .with_body(r#"{"result":{}}"#)
            .create_async()
            .await;
        let read_back = server
            .mock(
                "GET",
                format!("/api/now/v2/table/change_request/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"state":{"value":"3","display_value":"Closed"}}}"#)
            .create_async()
            .await;
        let mut ui = Scripted {
            picks: VecDeque::from([Some(1)]),
            texts: VecDeque::from([Some("Rolled back".to_owned())]),
            confirms: VecDeque::from([true]),
            ..Scripted::default()
        };

        transition_change(
            &client(&server),
            "CHG001",
            Some("closed"),
            None,
            None,
            &mut ui,
        )
        .await
        .unwrap();

        assert!(
            ui.shown.iter().any(|s| s.contains("State: Review → Closed")
                && s.contains("Close code: Unsuccessful")
                && s.contains("Rolled back")),
            "{:?}",
            ui.shown
        );
        assert_eq!(ui.shown.last().unwrap(), "Moved CHG001 to Closed.");
        for mock in [lookup, states, form, close, transition, read_back] {
            mock.assert_async().await;
        }

        let mut ui = Scripted::default();
        let error = transition_change(
            &client(&server),
            "CHG001",
            Some("closed"),
            Some("nope"),
            Some("x".into()),
            &mut ui,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("nope"), "{error:#}");
    }

    #[tokio::test]
    async fn journal_flow_composes_previews_and_sends_after_confirmation() {
        let mut server = Server::new_async().await;
        let lookup = mock_ticket(&mut server).await;
        let _activity = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"stream":{"sys_id":"abc123","entries":[]}}}"#)
            .create_async()
            .await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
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
    async fn journal_editor_shows_ticket_context_newest_first() {
        use crate::creation::tests::id;

        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let _ticket = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{sys_id}","number":"INC001","short_description":"Broken","state":"In Progress","u_description_html":"<p>Printer is down</p>"}}]}}"#
            ))
            .create_async()
            .await;
        let page = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::UrlEncoded("id".into(), "ticket".into()))
            .with_body(format!(
                r#"{{"result":{{"stream":{{"sys_id":"{sys_id}","entries":[
                    {{"element":"comments","sys_created_on":"2026-12-10 10:00:00","sys_created_on_adjusted":"10.12.2026 11:00","name":"Caller","value":"First\n---\nreply"}},
                    {{"element":"$$field_changes$$","sys_created_on":"2026-12-10 10:30:00","name":"Tech","change_entries":[{{"field_label":"State","old_value":"New","value":"In Progress","show_in_ui":true}}]}},
                    {{"element":"work_notes","sys_created_on":"2026-12-10 11:00:00","sys_created_on_adjusted":"10.12.2026 12:00","name":"Tech","value":"Checked"}}
                ]}}}}}}"#
            ))
            .expect(1)
            .create_async()
            .await;
        let mut ui = Scripted {
            texts: [None].into(),
            confirms: [false].into(),
            ..Scripted::default()
        };
        let client = client(&server);

        add_journal(
            &client,
            TicketKind::Incident,
            "INC001",
            JournalKind::WorkNote,
            None,
            &mut ui,
        )
        .await
        .unwrap();
        add_journal(
            &client,
            TicketKind::Incident,
            "INC001",
            JournalKind::WorkNote,
            Some("checked".into()),
            &mut ui,
        )
        .await
        .unwrap();

        page.assert_async().await;
        assert_eq!(ui.composed.len(), 1);
        let header = &ui.composed[0].1;
        assert_eq!(header.get("state"), Some("In Progress"));
        assert_eq!(header.get("description"), Some("Printer is down"));
        assert_eq!(
            header.get("timeline"),
            Some(
                "10.12.2026 12:00 · Tech · Work note\n  Checked\n\n\
                 10.12.2026 11:00 · Caller · Comment\n  First\n  ---\n  reply"
            )
        );
        let (text, _) = crate::editor::template("", header);
        assert_eq!(text.lines().filter(|line| *line == "---").count(), 2);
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

    #[tokio::test]
    async fn reminder_writes_work_note_and_retained_calendar_file() {
        let mut server = Server::new_async().await;
        let lookup = mock_ticket(&mut server).await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "work_notes": "Personal calendar reminder requested for 2099-01-15 10:30 (local time) for incident INC001."
            })))
            .with_body(r#"{"result":{"number":"INC001"}}"#)
            .create_async()
            .await;
        let mut ui = Scripted {
            confirms: VecDeque::from([true]),
            ..Scripted::default()
        };
        let opened = std::cell::RefCell::new(None);
        remind_me_with_open(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            Some("2099-01-15 10:30"),
            &mut ui,
            |path| {
                *opened.borrow_mut() = Some(path.to_path_buf());
                Ok(())
            },
        )
        .await
        .unwrap();
        let path = opened.into_inner().unwrap();
        let event = std::fs::read_to_string(&path).unwrap();
        assert!(event.starts_with("BEGIN:VCALENDAR\r\n"));
        assert!(event.contains("SUMMARY:INC001 — Broken\r\n"));
        assert!(event.contains("DESCRIPTION:incident INC001\r\n"));
        assert!(event.contains("TRIGGER:PT0S\r\n"));
        assert!(ui.shown[0].contains("Work note (internal):"));
        assert!(ui.shown[0].contains("Duration: 30 minutes; alert at start"));
        assert!(ui.shown[1].contains(&path.display().to_string()));
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
        lookup.assert_async().await;
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn reminder_cancellation_and_invalid_time_do_not_write() {
        let mut server = Server::new_async().await;
        let _lookup = mock_ticket(&mut server).await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let mut ui = Scripted {
            inputs: VecDeque::from([
                Some("2000-01-01 10:00".into()),
                Some("2099-01-15 10:30".into()),
            ]),
            confirms: VecDeque::from([false]),
            ..Scripted::default()
        };
        remind_me_with_open(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            None,
            &mut ui,
            |_| panic!("cancelled reminder must not open"),
        )
        .await
        .unwrap();
        assert!(
            ui.shown
                .iter()
                .any(|text| text.contains("must be in the future"))
        );
        assert_eq!(ui.shown.last().unwrap(), "Cancelled.");
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn reminder_reports_open_failure_after_note_is_written() {
        let mut server = Server::new_async().await;
        let _lookup = mock_ticket(&mut server).await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"number":"INC001"}}"#)
            .create_async()
            .await;
        let mut ui = Scripted {
            confirms: VecDeque::from([true]),
            ..Scripted::default()
        };
        let error = remind_me_with_open(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            Some("2099-01-15 10:30"),
            &mut ui,
            |_| bail!("no calendar handler"),
        )
        .await
        .unwrap_err();
        let message = format!("{error:#}");
        let path = PathBuf::from(
            ui.shown
                .last()
                .unwrap()
                .split("Calendar file: ")
                .nth(1)
                .unwrap(),
        );
        assert!(message.contains("work note was added"), "{message}");
        assert!(
            message.contains(&format!("open {}", path.display())),
            "{message}"
        );
        assert!(message.contains("no calendar handler"), "{message}");
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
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
            compose(&mut ui, Some("  Hello \n".into()), "", Header::new(),)
                .await
                .unwrap()
                .as_deref(),
            Some("Hello")
        );
        assert_eq!(
            compose(&mut ui, Some(" \n".into()), "", Header::new(),)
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

    #[test]
    fn case_prefill_prefers_rich_description_and_falls_back_to_plain_text() {
        let mut case: Ticket = serde_json::from_value(serde_json::json!({
            "number": "UniBe001",
            "u_description_html": "<p>Use <strong>this</strong>.</p>",
            "description": "Older text",
        }))
        .unwrap();
        assert_eq!(Prefill::from_ticket(&case).description, "Use **this**.");
        case.u_description_html.clear();
        assert_eq!(Prefill::from_ticket(&case).description, "Older text");
    }

    fn table(server: &mut Server, path: &str, body: String) -> mockito::Mock {
        server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_body(format!(r#"{{"result":[{body}]}}"#))
    }

    #[tokio::test]
    async fn categorize_picks_service_and_offering_in_one_list() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let _ticket = mock_ticket(&mut server).await;
        let _form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":{{"f":{{"table":"incident","sys_id":"abc123","display_value":"INC001","_fields":{{
                "business_service":{{"value":"{}","displayValue":"Cloud"}},
                "service_offering":{{"value":"{}","displayValue":"Azure"}},
                "assignment_group":{{"value":"{}","displayValue":"Git"}},
                "assigned_to":{{"value":""}}}}}}}}}}"#,
                id(1),
                id(2),
                id(9)
            ))
            .create_async()
            .await;
        let services = format!(
            r#"{{"sys_id":"{}","name":"Cloud"}},{{"sys_id":"{}","name":"Mail"}}"#,
            id(1),
            id(3)
        );
        let _services = table(
            &mut server,
            "/api/now/v2/table/cmdb_ci_service_business",
            services,
        )
        .create_async()
        .await;
        let offerings = format!(
            r#"{{"sys_id":"{}","name":"Azure","parent":{{"value":"{}"}}}},{{"sys_id":"{}","name":"Exchange","parent":{{"value":"{}"}}}}"#,
            id(2),
            id(1),
            id(4),
            id(3)
        );
        let _offerings = table(&mut server, "/api/now/v2/table/service_offering", offerings)
            .create_async()
            .await;
        let group = format!(r#"{{"sys_id":"{}","name":"Git"}}"#, id(9));
        let _groups = table(&mut server, "/api/now/v2/table/sys_user_group", group)
            .create_async()
            .await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "business_service": id(3),
                "service_offering": id(4),
                "work_notes": "moved",
            })))
            .with_body(format!(
                r#"{{"result":{{"number":"INC001","business_service":{{"value":"{}","display_value":"Mail"}},"service_offering":{{"value":"{}","display_value":"Exchange"}},"assignment_group":{{"value":"{}","display_value":"Mail"}},"assigned_to":""}}}}"#,
                id(3),
                id(4),
                id(5)
            ))
            .expect(1)
            .create_async()
            .await;

        // The current pair is preselected; "Mail › Exchange" sets both, the group is automatic.
        let mut ui = Scripted {
            picks: [Some(1), Some(0)].into(),
            confirms: [true].into(),
            ..Scripted::default()
        };
        categorize(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            Some("moved".into()),
            &mut ui,
        )
        .await
        .unwrap();
        assert!(
            ui.shown[0].contains(
                r#"pick Service › Service offering: ["Cloud › Azure", "Mail › Exchange"] default 0"#
            ),
            "{:?}",
            ui.shown
        );
        patch.assert_async().await;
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
        let _users = table(&mut server, "/api/now/v2/table/sys_user", user)
            .create_async()
            .await;
        let center = format!(r#"{{"sys_id":"{}","name":"ID"}}"#, id(2));
        let _centers = table(&mut server, "/api/now/v2/table/u_competence_center", center)
            .create_async()
            .await;
        let _domain = server
            .mock(
                "GET",
                format!("/api/now/v2/table/u_competence_center/{}", id(2)).as_str(),
            )
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"u_domain":"id"}}"#)
            .create_async()
            .await;
        let _services = server
            .mock("GET", "/api/now/v2/table/cmdb_ci_service")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "service_classification=Business Service^u_domain=id^operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Workplace"}}]}}"#,
                id(4)
            ))
            .expect(3)
            .create_async()
            .await;
        let _offerings = server
            .mock("GET", "/api/now/v2/table/service_offering")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
                ),
                Matcher::UrlEncoded("sysparm_fields".into(), "sys_id,name,parent".into()),
            ]))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Printing","parent":{{"value":"{}"}}}},{{"sys_id":"{}","name":"Mail","parent":{{"value":"{}"}}}}]}}"#,
                id(5),
                id(4),
                id(7),
                id(8)
            ))
            .expect(3)
            .create_async()
            .await;
        let group = format!(r#"{{"sys_id":"{}","name":"Desk"}}"#, id(6));
        let _groups = table(&mut server, "/api/now/v2/table/sys_user_group", group)
            .create_async()
            .await;
        let post = server
            .mock("POST", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Printer jam",
                "u_description_html": "<p>Tray 2</p>\n",
                "u_affected_user": id(1),
                "contact_type": "phone",
                "u_competence_center": id(2),
                "business_service": id(4),
                "service_offering": id(5),
                "assignment_group": id(6),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"UniBe0000042","assignment_group":{{"value":"{}","display_value":"Desk"}}}}}}"#,
                id(9),
                id(6)
            ))
            .expect(2)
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
            ..CreateInput::default()
        };

        // Short description typed, service left empty, group picked, preview declined.
        let mut ui = Scripted {
            inputs: [Some("Printer jam".to_owned())].into(),
            picks: [Some(0), Some(1)].into(),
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
            ui.shown.iter().any(|s| s.contains(
                r#"pick Service › Service offering: ["(none)", "Workplace › Printing"]"#
            )),
            "{:?}",
            ui.shown
        );

        // Service and offering picked at once.
        let mut ui = Scripted {
            inputs: [Some("Printer jam".to_owned())].into(),
            picks: [Some(1), Some(1)].into(),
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

        // An offering argument alone also chooses its service.
        let mut with_offering = input();
        with_offering
            .values
            .insert(CreateField::Offering, "printing".to_owned());
        let mut ui = Scripted {
            inputs: [Some("Printer jam".to_owned())].into(),
            picks: [Some(1)].into(),
            confirms: [true].into(),
            ..Scripted::default()
        };
        create(&client, TicketKind::UniBeCase, with_offering, &mut ui)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !ui.shown.iter().any(|s| s.contains("pick Service")),
            "{:?}",
            ui.shown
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
            ..CreateInput::default()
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

    const TASK_FORM: &str = r#"{"result":{"form":{"table":"incident_task","_fields":{
        "short_description":{"label":"Short description","mandatory":true,"value":""},
        "assignment_group":{"label":"Assignment group","mandatory":false,"value":"",
            "ed":{"qualifier":"javascript:'active=true'"}},
        "assigned_to":{"label":"Assigned to","mandatory":false,"value":"",
            "ed":{"qualifier":"javascript:'active=true'"}}}}}}"#;

    #[tokio::test]
    async fn create_task_links_the_incident_and_sends_group_and_assignee() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let _incident = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","number":"INC001","short_description":"Broken"}}]}}"#,
                id(7)
            ))
            .create_async()
            .await;
        let _form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("table".into(), "incident_task".into()),
                Matcher::UrlEncoded("sys_id".into(), "-1".into()),
            ]))
            .with_body(TASK_FORM)
            .create_async()
            .await;
        let _groups = server
            .mock("GET", "/api/now/v2/table/sys_user_group")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "active=true^ORDERBYname".into(),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Desk"}}]}}"#,
                id(6)
            ))
            .create_async()
            .await;
        let _members = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::Any)
            .with_body(format!(r#"{{"result":[{{"user":"{}"}}]}}"#, id(3)))
            .create_async()
            .await;
        let _users = server
            .mock("GET", "/api/now/v2/table/sys_user")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("active=true^sys_idIN{}^ORDERBYname", id(3)),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Bob"}}]}}"#,
                id(3)
            ))
            .create_async()
            .await;
        let post = server
            .mock("POST", "/api/now/v2/table/incident_task")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Check switch",
                "description": "Port 4",
                "assignment_group": id(6),
                "assigned_to": id(3),
                "incident": id(7),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"TASK0000042"}}}}"#,
                id(9)
            ))
            .expect(1)
            .create_async()
            .await;
        let input = CreateInput {
            short_description: Some("Check switch".into()),
            description: Some("Port 4".into()),
            values: [
                (CreateField::AssignmentGroup, "Desk".to_owned()),
                (CreateField::AssignedTo, "Bob".to_owned()),
            ]
            .into_iter()
            .collect(),
            ..CreateInput::default()
        };
        let mut ui = Scripted {
            confirms: [true].into(),
            ..Scripted::default()
        };
        let created = create_task(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            input,
            &mut ui,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(created.number, "TASK0000042");
        let preview = &ui.shown[0];
        for expected in [
            "Incident: INC001",
            "Assignment group: Desk",
            "Assigned to: Bob",
            "Create this incident task?",
        ] {
            assert!(
                preview.contains(expected),
                "{expected} missing in\n{preview}"
            );
        }
        post.assert_async().await;
    }

    #[tokio::test]
    async fn create_change_task_links_the_change_and_sends_the_type() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let _change = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","number":"CHG001","short_description":"Upgrade"}}]}}"#,
                id(8)
            ))
            .create_async()
            .await;
        let _form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("table".into(), "change_task".into()),
                Matcher::UrlEncoded("sys_id".into(), "-1".into()),
            ]))
            .with_body(
                r#"{"result":{"form":{"table":"change_task","_fields":{
                "short_description":{"label":"Short description","mandatory":false,"value":""},
                "change_task_type":{"label":"Change task type","mandatory":false,"value":"planning",
                    "choices":[{"label":"Planning","value":"planning"},
                    {"label":"Implementation","value":"implementation"}]},
                "assignment_group":{"label":"Assignment group","mandatory":true,"value":"",
                    "ed":{"qualifier":"active=true"}}}}}}"#,
            )
            .create_async()
            .await;
        let _groups = server
            .mock("GET", "/api/now/v2/table/sys_user_group")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"Network"}}]}}"#,
                id(6)
            ))
            .create_async()
            .await;
        let post = server
            .mock("POST", "/api/now/v2/table/change_task")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Swap switch",
                "description": "Rack 3",
                "change_task_type": "implementation",
                "assignment_group": id(6),
                "change_request": id(8),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"CTASK0000042"}}}}"#,
                id(9)
            ))
            .expect(1)
            .create_async()
            .await;
        let input = CreateInput {
            short_description: Some("Swap switch".into()),
            description: Some("Rack 3".into()),
            values: [
                (CreateField::ChangeTaskType, "Implementation".to_owned()),
                (CreateField::AssignmentGroup, "Network".to_owned()),
            ]
            .into_iter()
            .collect(),
            ..CreateInput::default()
        };
        let mut ui = Scripted {
            confirms: [true].into(),
            ..Scripted::default()
        };
        let created = create_task(
            &client(&server),
            TicketKind::Change,
            "CHG001",
            input,
            &mut ui,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(created.number, "CTASK0000042");
        let preview = &ui.shown[0];
        for expected in [
            "Change: CHG001",
            "Change task type: Implementation",
            "Assignment group: Network",
            "Create this change task?",
        ] {
            assert!(
                preview.contains(expected),
                "{expected} missing in\n{preview}"
            );
        }
        post.assert_async().await;
    }

    #[tokio::test]
    async fn tasks_require_a_description_and_cannot_be_created_standalone() {
        let server = Server::new_async().await;
        for (kind, hint) in [
            (TicketKind::IncidentTask, "spc incident create-task"),
            (TicketKind::ChangeTask, "spc change create-task"),
        ] {
            let error = create(
                &client(&server),
                kind,
                CreateInput::default(),
                &mut Scripted::default(),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains(hint), "{error}");
        }
        let error = create_task(
            &client(&server),
            TicketKind::UniBeCase,
            "UniBe001",
            CreateInput::default(),
            &mut Scripted::default(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("have no tasks"), "{error}");
    }

    const MINIMAL_INCIDENT_FORM: &str = r#"{"result":{"form":{"table":"incident","_fields":{
        "short_description":{"label":"Short description","mandatory":true,"value":""},
        "assignment_group":{"label":"Assignment group","mandatory":true,"value":""}}}}}"#;

    async fn case_server(link_status: usize) -> (mockito::ServerGuard, Vec<mockito::Mock>) {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let case = format!(
            r#"{{"result":[{{"sys_id":"{}","number":"UniBe001","short_description":"Printer",
            "description":"Tray 2","assignment_group":{{"display_value":"Desk",
            "link":"https://x/api/now/table/sys_user_group/{}"}},
            "u_affected_user":{{"display_value":"Ann","link":"https://x/api/now/table/sys_user/{}"}}}}]}}"#,
            id(8),
            id(6),
            id(1)
        );
        let mut mocks = vec![
            server
                .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
                .match_query(Matcher::Any)
                .with_body(case)
                .create_async()
                .await,
            server
                .mock("GET", "/api/now/sp/page")
                .match_query(Matcher::Any)
                .with_body(MINIMAL_INCIDENT_FORM)
                .create_async()
                .await,
            // Without options the competence center prompt is skipped.
            table(
                &mut server,
                "/api/now/v2/table/u_competence_center",
                String::new(),
            )
            .create_async()
            .await,
            table(
                &mut server,
                "/api/now/v2/table/sys_user_group",
                format!(
                    r#"{{"sys_id":"{}","name":"Alpha"}},{{"sys_id":"{}","name":"Desk"}}"#,
                    id(5),
                    id(6)
                ),
            )
            .create_async()
            .await,
            server
                .mock("POST", "/api/now/v2/table/incident")
                .match_query(Matcher::Any)
                .match_body(Matcher::Json(serde_json::json!({
                    "short_description": "Printer",
                    "u_description_html": "<p>Tray 2</p>\n",
                    "u_affected_user": id(1),
                    "caller_id": id(1),
                    "assignment_group": id(6),
                })))
                .with_body(format!(
                    r#"{{"result":{{"sys_id":"{}","number":"INC0000042"}}}}"#,
                    id(9)
                ))
                .expect(1)
                .create_async()
                .await,
        ];
        let link_body = if link_status == 200 {
            format!(
                r#"{{"result":{{"number":"UniBe001","incident":"{}"}}}}"#,
                id(9)
            )
        } else {
            r#"{"error":{"message":"denied"}}"#.to_owned()
        };
        mocks.push(
            server
                .mock(
                    "PATCH",
                    format!("/api/now/v2/table/sn_customerservice_unibe_case/{}", id(8)).as_str(),
                )
                .match_query(Matcher::Any)
                .match_body(Matcher::Json(serde_json::json!({ "incident": id(9) })))
                .with_status(link_status)
                .with_body(link_body)
                .expect(1)
                .create_async()
                .await,
        );
        (server, mocks)
    }

    #[tokio::test]
    async fn submit_create_moves_a_rerouted_ticket_back_with_a_work_note() {
        use crate::creation::parse_create_form;
        use crate::creation::tests::{INCIDENT_FORM, id, incident_draft};
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        let request = incident_draft().request(&form).unwrap();
        for status in [200, 403] {
            let mut server = Server::new_async().await;
            let _post = server
                .mock("POST", "/api/now/v2/table/incident")
                .match_query(Matcher::Any)
                .with_body(format!(
                    r#"{{"result":{{"sys_id":"{}","number":"INC0000042","assignment_group":{{"value":"{}","display_value":"Workplace Support"}}}}}}"#,
                    id(9),
                    id(7)
                ))
                .create_async()
                .await;
            let patch_body = if status == 200 {
                format!(
                    r#"{{"result":{{"number":"INC0000042","assignment_group":{{"value":"{}","display_value":"Desk"}}}}}}"#,
                    id(6)
                )
            } else {
                r#"{"error":{"message":"denied"}}"#.to_owned()
            };
            let patch = server
                .mock("PATCH", format!("/api/now/v2/table/incident/{}", id(9)).as_str())
                .match_query(Matcher::Any)
                .match_body(Matcher::Json(serde_json::json!({
                    "assignment_group": id(6),
                    "work_notes": "ServiceNow routed this incident to Workplace Support based on its service; moving it to Desk as requested.",
                })))
                .with_status(status)
                .with_body(patch_body)
                .expect(1)
                .create_async()
                .await;
            let mut ui = Scripted {
                confirms: [true].into(),
                ..Scripted::default()
            };

            let created = submit_create(&client(&server), &request, &mut ui)
                .await
                .unwrap()
                .unwrap();

            patch.assert_async().await;
            let stored = created.field("assignment_group").unwrap();
            let changed = ui
                .shown
                .iter()
                .any(|s| s.contains("ServiceNow changed the requested value"));
            if status == 200 {
                assert_eq!(stored.value, id(6));
                assert!(!changed, "{:?}", ui.shown);
                assert!(
                    ui.shown.iter().any(|s| s
                        .contains("routed INC0000042 to Workplace Support; moved it back to Desk")),
                    "{:?}",
                    ui.shown
                );
            } else {
                assert_eq!(stored.value, id(7));
                assert!(changed, "{:?}", ui.shown);
                assert!(
                    ui.shown
                        .iter()
                        .any(|s| s.contains("could not move it back to Desk")),
                    "{:?}",
                    ui.shown
                );
            }
        }
    }

    #[tokio::test]
    async fn create_incident_from_case_prefills_posts_and_links_the_case() {
        for status in [200, 403] {
            let (server, mocks) = case_server(status).await;
            // Suggested user, prefilled texts, and the case's group are accepted.
            let mut ui = Scripted {
                inputs: [Some("Printer".to_owned())].into(),
                texts: [Some("Tray 2".to_owned())].into(),
                picks: [Some(0), Some(2)].into(),
                confirms: [true].into(),
                ..Scripted::default()
            };
            let created = create_incident_from_case(
                &client(&server),
                "UniBe001",
                CreateInput::default(),
                &mut ui,
            )
            .await
            .unwrap_or_else(|error| panic!("{error:#}: {:#?}", ui.shown))
            .unwrap();
            assert_eq!(created.number, "INC0000042");
            assert!(
                ui.shown
                    .iter()
                    .any(|s| s
                        .contains(r#"["Automatic (from service)", "Alpha", "Desk"] default 2"#)),
                "{:?}",
                ui.shown
            );
            let linked = "Linked UniBe001 to INC0000042.".to_owned();
            if status == 200 {
                assert!(ui.shown.contains(&linked), "{:?}", ui.shown);
            } else {
                assert!(!ui.shown.contains(&linked));
                assert!(
                    ui.shown
                        .iter()
                        .any(|s| s.starts_with("warning: could not link UniBe001 to INC0000042"))
                );
            }
            for mock in mocks {
                mock.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn create_change_from_incident_links_the_incident_in_the_post_only() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let incident = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","number":"INC001","short_description":"VPN down",
                "description":"Tunnel drops"}}]}}"#,
                id(7)
            ))
            .create_async()
            .await;
        let form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::Any)
            .with_body(
                r#"{"result":{"form":{"table":"change_request","_fields":{
                "short_description":{"label":"Short description","mandatory":true,"value":""}}}}}"#,
            )
            .create_async()
            .await;
        let created = server
            .mock("POST", "/api/sn_chg_rest/v1/change")
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "type": "normal",
                "short_description": "VPN down",
                "u_description_html": "<p>Tunnel drops</p>\n",
                "u_incident_chg": id(7),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":{{"value":"{}"}},"number":{{"value":"CHG0030042"}}}}}}"#,
                id(9)
            ))
            .expect(1)
            .create_async()
            .await;
        // Without options the competence center prompt is skipped.
        let _centers = table(
            &mut server,
            "/api/now/v2/table/u_competence_center",
            String::new(),
        )
        .create_async()
        .await;
        let no_patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let mut ui = Scripted {
            inputs: [Some("VPN down".to_owned())].into(),
            texts: [Some("Tunnel drops".to_owned())].into(),
            picks: [Some(0)].into(),
            confirms: [true].into(),
            ..Scripted::default()
        };
        let change = create_change_from(
            &client(&server),
            TicketKind::Incident,
            "INC001",
            CreateInput::default(),
            &mut ui,
        )
        .await
        .unwrap_or_else(|error| panic!("{error:#}: {:#?}", ui.shown))
        .unwrap();
        assert_eq!(change.number, "CHG0030042");
        assert!(
            ui.shown
                .iter()
                .any(|s| s.contains("will be linked to INC001")),
            "{:?}",
            ui.shown
        );
        for mock in [incident, form, created, no_patch] {
            mock.assert_async().await;
        }
        assert!(
            create_change_from(
                &client(&server),
                TicketKind::IncidentTask,
                "TASK001",
                CreateInput::default(),
                &mut Scripted::default(),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn links_incidents_and_problems_both_ways() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let client = client(&server);
        let mut warnings = Vec::new();
        let incidents = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("problem_id={}^ORDERBYnumber", id(5)),
            ))
            .with_body(r#"{"result":[{"number":"INC001"},{"number":"INC002"}]}"#)
            .create_async()
            .await;
        let problem: Ticket =
            serde_json::from_str(&format!(r#"{{"sys_id":"{}","number":"PRB001"}}"#, id(5)))
                .unwrap();
        let related = load_related(&client, TicketKind::Problem, &problem, &mut |w| {
            warnings.push(w)
        })
        .await;
        let rows: Vec<_> = related
            .rows()
            .into_iter()
            .map(|(kind, row)| (kind, row.number.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (TicketKind::Incident, "INC001".to_owned()),
                (TicketKind::Incident, "INC002".to_owned())
            ]
        );
        assert!(warnings.is_empty(), "{warnings:?}");

        let empty = r#"{"result":[]}"#;
        let mut others = Vec::new();
        for table in [
            "incident_task",
            "sn_customerservice_unibe_case",
            "change_request",
        ] {
            others.push(
                server
                    .mock("GET", format!("/api/now/v2/table/{table}").as_str())
                    .match_query(Matcher::Any)
                    .with_body(empty)
                    .create_async()
                    .await,
            );
        }
        let parent = server
            .mock("GET", "/api/now/v2/table/problem")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("sys_id={}", id(5)),
            ))
            .with_body(r#"{"result":[{"number":"PRB001","state":"Assess"}]}"#)
            .create_async()
            .await;
        let incident: Ticket = serde_json::from_str(&format!(
            r#"{{"sys_id":"{}","number":"INC001","problem_id":{{"display_value":"PRB001",
            "link":"https://x/api/now/table/problem/{}"}}}}"#,
            id(7),
            id(5)
        ))
        .unwrap();
        let related = load_related(&client, TicketKind::Incident, &incident, &mut |w| {
            warnings.push(w)
        })
        .await;
        let rows = related.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].0,
                rows[0].1.number.as_str(),
                rows[0].1.state.as_str()
            ),
            (TicketKind::Problem, "PRB001", "Assess")
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        incidents.assert_async().await;
        parent.assert_async().await;
        for mock in others {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn loads_related_tasks_case_and_parent_incident() {
        use crate::creation::tests::id;
        let mut server = Server::new_async().await;
        let query = format!("incident={}^ORDERBYnumber", id(7));
        let tasks = server
            .mock("GET", "/api/now/v2/table/incident_task")
            .match_query(Matcher::UrlEncoded("sysparm_query".into(), query.clone()))
            .with_body(r#"{"result":[{"number":"TASK001"},{"number":"TASK002"}]}"#)
            .create_async()
            .await;
        let cases = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::UrlEncoded("sysparm_query".into(), query))
            .with_body(r#"{"result":[{"number":"UniBe001"},{"number":"UniBe002"}]}"#)
            .create_async()
            .await;
        let changes = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("u_incident_chg={}^ORDERBYnumber", id(7)),
            ))
            .with_body(r#"{"result":[{"number":"CHG001"}]}"#)
            .create_async()
            .await;
        let parent = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("sys_id={}", id(7)),
            ))
            .with_body(r#"{"result":[{"number":"INC001","state":"New"}]}"#)
            .expect(2)
            .create_async()
            .await;
        let client = client(&server);
        let mut warnings = Vec::new();

        let incident: Ticket =
            serde_json::from_str(&format!(r#"{{"sys_id":"{}","number":"INC001"}}"#, id(7)))
                .unwrap();
        let related = load_related(&client, TicketKind::Incident, &incident, &mut |w| {
            warnings.push(w)
        })
        .await;
        let numbers: Vec<_> = related.rows().iter().map(|(_, row)| &row.number).collect();
        assert_eq!(numbers, ["UniBe001", "TASK001", "TASK002", "CHG001"]);
        assert_eq!(
            warnings,
            ["2 UniBe cases are linked to INC001; showing the first"]
        );

        let task: Ticket = serde_json::from_str(&format!(
            r#"{{"number":"TASK001","incident":{{"display_value":"INC001",
            "link":"https://x/api/now/table/incident/{}"}}}}"#,
            id(7)
        ))
        .unwrap();
        let related = load_related(&client, TicketKind::IncidentTask, &task, &mut |w| {
            warnings.push(w)
        })
        .await;
        let incident = related.incident.unwrap();
        assert_eq!(
            (incident.number.as_str(), incident.state.as_str()),
            ("INC001", "New")
        );
        assert_eq!(warnings.len(), 1);

        let change_cases = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("change={}^ORDERBYnumber", id(8)),
            ))
            .with_body(r#"{"result":[{"number":"UniBe003"}]}"#)
            .create_async()
            .await;
        let change_tasks = server
            .mock("GET", "/api/now/v2/table/change_task")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("change_request={}^ORDERBYnumber", id(8)),
            ))
            .with_body(r#"{"result":[{"number":"CTASK001"}]}"#)
            .create_async()
            .await;
        let change: Ticket = serde_json::from_str(&format!(
            r#"{{"sys_id":"{}","number":"CHG001","u_incident_chg":{{"display_value":"INC001",
            "link":"https://x/api/now/table/incident/{}"}}}}"#,
            id(8),
            id(7)
        ))
        .unwrap();
        let related = load_related(&client, TicketKind::Change, &change, &mut |w| {
            warnings.push(w)
        })
        .await;
        let numbers: Vec<_> = related.rows().iter().map(|(_, row)| &row.number).collect();
        assert_eq!(numbers, ["INC001", "UniBe003", "CTASK001"]);
        assert_eq!(warnings.len(), 1);

        let parent_change = server
            .mock("GET", "/api/now/v2/table/change_request")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("sys_id={}", id(8)),
            ))
            .with_body(r#"{"result":[{"number":"CHG001","state":"Implement"}]}"#)
            .create_async()
            .await;
        let change_task: Ticket = serde_json::from_str(&format!(
            r#"{{"number":"CTASK001","change_request":{{"display_value":"CHG001",
            "link":"https://x/api/now/table/change_request/{}"}}}}"#,
            id(8)
        ))
        .unwrap();
        let related = load_related(&client, TicketKind::ChangeTask, &change_task, &mut |w| {
            warnings.push(w)
        })
        .await;
        let rows = related.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].0, rows[0].1.number.as_str()),
            (TicketKind::Change, "CHG001")
        );
        assert_eq!(warnings.len(), 1);
        for mock in [
            tasks,
            cases,
            changes,
            change_cases,
            change_tasks,
            parent,
            parent_change,
        ] {
            mock.assert_async().await;
        }
    }

    mod watchers {
        use super::*;
        use crate::creation::tests::id;

        async fn mock_record(server: &mut Server, watch: &str, notes: &str) -> Vec<mockito::Mock> {
            let sys_id = id(1);
            let ticket = server
                .mock("GET", "/api/now/v2/table/incident")
                .match_query(Matcher::Any)
                .with_body(format!(
                    r#"{{"result":[{{"sys_id":"{sys_id}","number":"INC001"}}]}}"#
                ))
                .create_async()
                .await;
            let form = server
                .mock("GET", "/api/now/sp/page")
                .match_query(Matcher::Any)
                .with_body(
                    serde_json::json!({"result": {"form": {
                        "table": "incident", "sys_id": sys_id, "display_value": "INC001",
                        "_fields": {
                            "watch_list": {"value": watch, "readonly": false},
                            "work_notes_list": {"value": notes, "readonly": false}
                        }
                    }}})
                    .to_string(),
                )
                .create_async()
                .await;
            let users = server
                .mock("GET", "/api/now/v2/table/sys_user")
                .match_query(Matcher::Any)
                .with_body(format!(
                    r#"{{"result":[{{"sys_id":"{}","name":"Blaser, Michael (ID)"}},{{"sys_id":"{}","name":"Me"}}]}}"#,
                    id(2),
                    id(3)
                ))
                .create_async()
                .await;
            let me = server
                .mock("GET", "/api/now/ui/user/current_user")
                .with_body(format!(
                    r#"{{"result":{{"user_name":"me","user_display_name":"Me","user_sys_id":"{}"}}}}"#,
                    id(3)
                ))
                .create_async()
                .await;
            vec![ticket, form, users, me]
        }

        async fn mock_patch(
            server: &mut Server,
            body: serde_json::Value,
            stored: &str,
        ) -> mockito::Mock {
            server
                .mock(
                    "PATCH",
                    format!("/api/now/v2/table/incident/{}", id(1)).as_str(),
                )
                .match_query(Matcher::Any)
                .match_body(Matcher::Json(body))
                .with_body(stored)
                .expect(1)
                .create_async()
                .await
        }

        #[tokio::test]
        async fn adds_me_to_the_picked_list_only() {
            let mut server = Server::new_async().await;
            let _record = mock_record(&mut server, &id(2), "").await;
            let patch = mock_patch(
                &mut server,
                serde_json::json!({"work_notes_list": id(3)}),
                &format!(
                    r#"{{"result":{{"number":"INC001","work_notes_list":"{}"}}}}"#,
                    id(3)
                ),
            )
            .await;
            let mut ui = Scripted {
                picks: [Some(1)].into(),
                confirms: [true].into(),
                ..Scripted::default()
            };
            let request = WatchRequest {
                me: true,
                ..WatchRequest::default()
            };
            watch(
                &client(&server),
                TicketKind::Incident,
                "INC001",
                WatchOp::Add,
                request,
                &mut ui,
            )
            .await
            .unwrap();
            patch.assert_async().await;
            assert!(ui.shown[0].contains(r#"["Watch list", "Work notes list", "Both lists"]"#));
            assert!(
                ui.shown[1].contains("Work notes list: - → Me"),
                "{:?}",
                ui.shown
            );
            assert!(ui.shown[2].contains("Work notes list: Me"));
        }

        #[tokio::test]
        async fn adding_someone_already_watching_sends_nothing() {
            let mut server = Server::new_async().await;
            let _record = mock_record(&mut server, &id(3), "").await;
            let patch = server
                .mock("PATCH", Matcher::Any)
                .expect(0)
                .create_async()
                .await;
            let mut ui = Scripted::default();
            let request = WatchRequest {
                me: true,
                lists: Some(vec![WatcherList::Watch]),
                ..WatchRequest::default()
            };
            watch(
                &client(&server),
                TicketKind::Incident,
                "INC001",
                WatchOp::Add,
                request,
                &mut ui,
            )
            .await
            .unwrap();
            patch.assert_async().await;
            assert_eq!(ui.shown, ["Me is already on the watch list of INC001."]);
        }

        #[tokio::test]
        async fn removes_a_matched_member_from_both_lists() {
            let mut server = Server::new_async().await;
            let watch_list = format!("{},{}", id(2), id(3));
            let _record = mock_record(&mut server, &watch_list, &id(2)).await;
            let patch = mock_patch(
                &mut server,
                serde_json::json!({"watch_list": id(3), "work_notes_list": ""}),
                &format!(
                    r#"{{"result":{{"number":"INC001","watch_list":"{}","work_notes_list":""}}}}"#,
                    id(3)
                ),
            )
            .await;
            let mut ui = Scripted {
                confirms: [true].into(),
                ..Scripted::default()
            };
            let request = WatchRequest {
                lists: Some(WatcherList::ALL.to_vec()),
                user: Some("blaser".into()),
                ..WatchRequest::default()
            };
            watch(
                &client(&server),
                TicketKind::Incident,
                "INC001",
                WatchOp::Remove,
                request,
                &mut ui,
            )
            .await
            .unwrap();
            patch.assert_async().await;
            assert!(
                ui.shown[0].contains("Watch list: Blaser, Michael (ID); Me → Me"),
                "{:?}",
                ui.shown
            );
            assert!(ui.shown[0].contains("Work notes list: Blaser, Michael (ID) → -"));
        }

        #[tokio::test]
        async fn refuses_kinds_without_editable_lists_before_any_request() {
            let server = Server::new_async().await;
            for kind in [
                TicketKind::IncidentTask,
                TicketKind::Problem,
                TicketKind::Outage,
            ] {
                let mut ui = Scripted::default();
                let result = watch(
                    &client(&server),
                    kind,
                    "X1",
                    WatchOp::Add,
                    WatchRequest::default(),
                    &mut ui,
                )
                .await;
                assert!(result.is_err(), "{kind:?}");
            }
        }
    }
}
