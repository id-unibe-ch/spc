//! Ticket actions shared by the CLI and the TUI. User interaction goes through
//! [`Interaction`], so both front ends run the same flows and send the same updates.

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
use crate::images::{self, ImageRef, collect_images, temp_file_name, write_temp_image};
use crate::journal::{JournalEntry, JournalKind, quote};
use crate::resolution::{Resolution, display};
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

pub fn ticket_title(ticket: &Ticket) -> String {
    if ticket.short_description.is_empty() {
        ticket.number.clone()
    } else {
        format!("{} — {}", ticket.number, ticket.short_description)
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
}
