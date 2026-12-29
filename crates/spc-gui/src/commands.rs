//! `#[tauri::command]`s called by the frontend.

use std::sync::Arc;

use anyhow::Context;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use url::Url;

use spc_core::actions::{self, CreateInput};
use spc_core::activity::ActivityView;
use spc_core::attachments;
use spc_core::change::WorkTime;
use spc_core::client::ServiceNowClient;
use spc_core::columns::{ColumnSet, Columns};
use spc_core::credentials::{KeyringCredentialStore, LoginProfile};
use spc_core::detail::fetch_detail;
use spc_core::journal::JournalKind;
use spc_core::list_filter::ListOptions;
use spc_core::presentation::{detail_document, metadata_rows};
use spc_core::saved_lists::{ListEntry, Source, SourceKind};
use spc_core::session::build_label;
use spc_core::ticket::{ListRequest, ListedTicket, TicketKind, TicketSummary};

use crate::bridge::{Emit, GuiBridge, PromptEvent};
use crate::dto::{
    ActionDone, AttachmentInfo, ColumnSetInfo, ColumnSettings, DetailInfo, ImageInfo, KindInfo,
    ListParams, Page, Row, SessionInfo, SourceInfo, kind_id, parse_kind,
};
use crate::state::{AppState, Loaded, Session, lock};

pub const PAGE_SIZE: u32 = 50;

type Result<T> = std::result::Result<T, String>;

fn error(error: anyhow::Error) -> String {
    format!("{error:#}")
}

/// Emits questions to the main window.
pub struct WindowEmitter(pub AppHandle);

impl Emit for WindowEmitter {
    fn prompt(&self, event: PromptEvent) -> anyhow::Result<()> {
        self.0
            .emit_to("main", "prompt", event)
            .context("the window is gone")
    }
}

fn kinds() -> Vec<KindInfo> {
    TicketKind::ALL.into_iter().map(KindInfo::new).collect()
}

fn session_info(state: &AppState, warnings: Vec<String>) -> SessionInfo {
    let session = state.session().ok();
    SessionInfo {
        logged_in: session.is_some(),
        user: session
            .as_ref()
            .map(|session| session.user.name().to_owned()),
        portal: session.as_ref().map(|session| session.portal.clone()),
        build: session
            .as_ref()
            .and_then(|session| session.client.compatibility())
            .map(build_label),
        warnings,
        kinds: kinds(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

/// Connects with `profile` and checks it through the current-user endpoint.
pub async fn sign_in(profile: &LoginProfile) -> anyhow::Result<(Session, Vec<String>)> {
    let client = spc_core::session::connect(profile).await?;
    let user = client
        .current_user()
        .await
        .context("the portal did not accept the saved session; sign in again")?;
    let warnings = client
        .compatibility()
        .and_then(|compatibility| compatibility.message(spc_core::instance::ignore_version()))
        .into_iter()
        .collect();
    Ok((
        Session {
            client: Arc::new(client),
            user,
            portal: profile.service_endpoint().to_owned(),
        },
        warnings,
    ))
}

#[tauri::command]
pub async fn bootstrap(state: State<'_, AppState>) -> Result<SessionInfo> {
    if state.session().is_ok() {
        return Ok(session_info(&state, Vec::new()));
    }
    let mut warnings = Vec::new();
    if let Ok(profile) = KeyringCredentialStore::load() {
        match sign_in(&profile).await {
            Ok((session, more)) => {
                state.set_session(Some(session));
                warnings.extend(more);
            }
            Err(error) => warnings.push(format!("{error:#}")),
        }
    }
    let (_, seen_warning) = state.with_seen(|_| ());
    warnings.extend(seen_warning);
    Ok(session_info(&state, warnings))
}

fn portal_url(url: &str) -> anyhow::Result<Url> {
    let url = Url::parse(url.trim()).context("invalid service portal URL")?;
    if url.scheme() != "https" || url.host_str().is_none() {
        anyhow::bail!("service portal URL must use HTTPS");
    }
    Ok(url)
}

/// Saves `profile` after the portal accepted it and makes it the active session.
pub async fn activate(state: &AppState, profile: LoginProfile) -> anyhow::Result<SessionInfo> {
    let (session, warnings) = sign_in(&profile)
        .await
        .context("the portal did not accept the sign-in; nothing was saved")?;
    KeyringCredentialStore::save(&profile)?;
    state.set_session(Some(session));
    Ok(session_info(state, warnings))
}

#[tauri::command]
pub async fn login_portal(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> Result<SessionInfo> {
    let portal = portal_url(&url).map_err(error)?;
    let (token, cookie) = crate::login::capture(&app, &portal).await.map_err(error)?;
    let profile = LoginProfile::new(url.trim().to_owned(), token, cookie);
    activate(&state, profile).await.map_err(error)
}

#[tauri::command]
pub async fn logout(state: State<'_, AppState>) -> Result<SessionInfo> {
    state.prompts.cancel_all();
    KeyringCredentialStore::delete().map_err(error)?;
    state.set_session(None);
    Ok(session_info(&state, Vec::new()))
}

#[derive(serde::Serialize)]
pub struct Sources {
    sources: Vec<SourceInfo>,
    warning: Option<String>,
}

#[tauri::command]
pub async fn sources(state: State<'_, AppState>) -> Result<Sources> {
    let session = state.session()?;
    let mut sources: Vec<Source> = TicketKind::ALL.into_iter().map(Source::default).collect();
    sources.push(Source::queue());
    let mut warning = None;
    match session.user_name() {
        Some(user_name) => match session.client.my_lists(user_name).await {
            Ok(lists) => sources.extend(lists.into_iter().map(Source::from_saved)),
            Err(error) => warning = Some(format!("could not load My lists: {error:#}")),
        },
        None => warning = Some("My lists unavailable: current user name is missing".to_owned()),
    }
    let infos = sources
        .iter()
        .enumerate()
        .map(|(index, source)| SourceInfo::new(index, source))
        .collect();
    state.set_sources(sources);
    Ok(Sources {
        sources: infos,
        warning,
    })
}

#[tauri::command]
pub async fn columns() -> ColumnSettings {
    let (columns, warning) = match Columns::load() {
        Ok(columns) => (columns, None),
        Err(error) => (
            Columns::default(),
            Some(format!("{error:#}; showing the default columns")),
        ),
    };
    ColumnSettings {
        tickets: ColumnSetInfo::new(ColumnSet::Tickets, &columns),
        outages: ColumnSetInfo::new(ColumnSet::Outages, &columns),
        warning,
    }
}

/// Keeps the shown columns of `set` (`tickets` or `outages`) in `config.toml`.
#[tauri::command]
pub async fn save_columns(set: String, columns: Vec<String>) -> Result<()> {
    let set = [ColumnSet::Tickets, ColumnSet::Outages]
        .into_iter()
        .find(|candidate| candidate.key() == set)
        .ok_or_else(|| format!("unknown column set `{set}`"))?;
    let mut settings = Columns::default();
    settings.set(set, set.parse(&columns).map_err(error)?);
    settings.save(set).map_err(error)
}

#[tauri::command]
pub async fn list_page(
    state: State<'_, AppState>,
    source: usize,
    params: ListParams,
    offset: u32,
) -> Result<Page> {
    let session = state.session()?;
    let source = state.source(source)?;
    let client = &session.client;
    if source.kind == SourceKind::Queue {
        return queue_page(&state, &session).await;
    }
    let ticket_type = params
        .ticket_type
        .as_deref()
        .filter(|kind| !kind.is_empty())
        .map(parse_kind)
        .transpose()?;
    let query_kind = match source.kind {
        SourceKind::Single(kind) => kind,
        SourceKind::Mixed | SourceKind::Generic => ticket_type.unwrap_or(TicketKind::Incident),
        SourceKind::Unsupported => return Err("this list's table is not supported".into()),
        SourceKind::Queue => unreachable!("handled above"),
    };
    let options = ListOptions {
        filters: vec![params.filter.clone()],
        search: Some(params.search.clone()),
        include_inactive: params.include_inactive,
        sort: params
            .sort
            .as_ref()
            .map(|sort| sort.to_sort())
            .transpose()?
            .unwrap_or_default(),
        ..ListOptions::default()
    };
    let mut query = if source.kind == SourceKind::Generic {
        options
            .query_for_table(
                client,
                &source
                    .saved
                    .as_ref()
                    .expect("generic source is saved")
                    .table,
            )
            .await
    } else {
        options.query(client, query_kind).await
    }
    .map_err(error)?;
    if source.kind == SourceKind::Mixed {
        query.ticket_type = ticket_type;
    }
    let request = ListRequest::new(PAGE_SIZE, offset).map_err(error)?;
    let rows: Vec<ListEntry> = match &source.saved {
        Some(saved) => client
            .saved_entries(saved, source.kind, &query, params.sort_overridden, request)
            .await
            .map_err(error)?,
        None => client
            .list(query_kind, &query, request)
            .await
            .map_err(error)?
            .into_iter()
            .map(|summary| ListEntry::from(ListedTicket::from_summary(query_kind, summary)))
            .collect(),
    };
    let exhausted = rows.len() < PAGE_SIZE as usize;
    let rows = rows
        .iter()
        .map(|row| match row {
            ListEntry::Ticket(row) => {
                let attention = state.attention(&session, row.kind, &row.summary.tracking);
                Row::new(row, attention)
            }
            ListEntry::Generic(row) => Row::generic(row),
        })
        .collect();
    Ok(Page { rows, exhausted })
}

#[tauri::command]
pub async fn load_generic_detail(
    state: State<'_, AppState>,
    table: String,
    sys_id: String,
) -> Result<Vec<(String, String)>> {
    let session = state.session()?;
    let record = session
        .client
        .generic_detail(&table, &sys_id)
        .await
        .map_err(error)?;
    Ok(record.values.into_iter().collect())
}

async fn queue_page(state: &AppState, session: &Session) -> Result<Page> {
    let user_sys_id = session
        .user_sys_id()
        .ok_or("cannot load Queue: current user id is missing")?;
    let user_name = session
        .user_name()
        .ok_or("cannot load Queue: current user name is missing")?;
    let seen = state.seen_snapshot()?;
    let entries = spc_core::queue::load(&session.client, user_sys_id, user_name, &seen)
        .await
        .map_err(error)?;
    Ok(Page {
        rows: entries
            .iter()
            .map(|entry| Row::new(&entry.ticket, Some(entry.attention)))
            .collect(),
        exhausted: true,
    })
}

fn activity_view(view: &str) -> ActivityView {
    if view == "full" {
        ActivityView::Full
    } else {
        ActivityView::Conversation
    }
}

fn render(loaded: &Loaded, view: ActivityView) -> DetailInfo {
    let content = &loaded.detail;
    let ticket = &content.ticket;
    let document = detail_document(
        content.kind,
        ticket,
        &content.images,
        content.next_states.as_deref(),
        "*Use **Transition** to move the change on.*\n",
        &content.activity,
        view,
    );
    let html = document.to_html();
    let related = content.related.rows();
    DetailInfo {
        generation: loaded.generation,
        kind: kind_id(content.kind),
        number: ticket.number.clone(),
        title: format!("{} · {}", ticket.number, ticket.short_description),
        metadata: metadata_rows(content.kind, ticket, content.attention)
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
        related_labels: related
            .iter()
            .map(|(kind, _)| {
                let noun = kind.noun();
                let mut chars = noun.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            })
            .collect(),
        related: related
            .iter()
            .map(|(kind, row)| Row::from_summary(*kind, row, None))
            .collect(),
        html: html.html,
        sections: html.sections,
        entries: html.entries,
        attachments: content
            .attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| AttachmentInfo::new(index, attachment))
            .collect(),
        images: content
            .images
            .iter()
            .enumerate()
            .map(|(index, image)| ImageInfo::new(index, image))
            .collect(),
        warnings: content.warnings.clone(),
        attention: content.attention.map(Into::into),
        row: Row::from_summary(content.kind, &TicketSummary::from_ticket(ticket), None),
    }
}

/// Loads a ticket, remembers why it was flagged, then marks it seen.
#[tauri::command]
pub async fn load_detail(
    state: State<'_, AppState>,
    kind: String,
    number: String,
    view: String,
) -> Result<DetailInfo> {
    let session = state.session()?;
    let kind = parse_kind(&kind)?;
    let mut detail = fetch_detail(&session.client, kind, &number)
        .await
        .map_err(error)?;
    let tracking = detail.ticket.tracking();
    detail.attention = state.attention(&session, kind, &tracking);
    let (warning, load_warning) = state.with_seen(|seen| {
        let mut warning = None;
        seen.mark_and_save(&tracking, &mut |text| warning = Some(text));
        warning
    });
    detail.warnings.extend(warning);
    detail.warnings.extend(load_warning);
    let loaded = state.store_detail(detail);
    Ok(render(&loaded, activity_view(&view)))
}

/// Renders a loaded ticket again, e.g. for the other timeline view.
#[tauri::command]
pub fn render_detail(
    state: State<'_, AppState>,
    generation: u64,
    view: String,
) -> Result<DetailInfo> {
    let loaded = state.detail(generation)?;
    Ok(render(&loaded, activity_view(&view)))
}

#[tauri::command]
pub async fn open_image(state: State<'_, AppState>, generation: u64, index: usize) -> Result<()> {
    let session = state.session()?;
    let loaded = state.detail(generation)?;
    actions::open_image(
        &session.client,
        &loaded.detail.ticket.number,
        &loaded.detail.images,
        index,
    )
    .await
    .map(drop)
    .map_err(error)
}

fn attachment(loaded: &Loaded, index: usize) -> Result<&attachments::Attachment> {
    loaded
        .detail
        .attachments
        .get(index)
        .ok_or_else(|| format!("attachment {} does not exist", index + 1))
}

#[tauri::command]
pub async fn open_attachment(
    state: State<'_, AppState>,
    generation: u64,
    index: usize,
) -> Result<String> {
    let session = state.session()?;
    let loaded = state.detail(generation)?;
    let attachment = attachment(&loaded, index)?;
    attachments::open(&session.client, attachment)
        .await
        .map(|path| path.display().to_string())
        .map_err(error)
}

/// Asks where to save the attachment (default: the Downloads directory); never overwrites.
#[tauri::command]
pub async fn download_attachment(
    app: AppHandle,
    state: State<'_, AppState>,
    generation: u64,
    index: usize,
) -> Result<Option<String>> {
    use tauri_plugin_dialog::DialogExt;

    let session = state.session()?;
    let loaded = state.detail(generation)?;
    let attachment = attachment(&loaded, index)?.clone();
    let default = attachments::default_download_path(&attachment).map_err(error)?;
    let mut dialog = app
        .dialog()
        .file()
        .set_file_name(attachments::safe_file_name(attachment.display_name()));
    if let Some(dir) = default.parent() {
        dialog = dialog.set_directory(dir);
    }
    let (reply, answer) = tokio::sync::oneshot::channel();
    dialog.save_file(move |path| {
        let _ = reply.send(path);
    });
    let Some(path) = answer.await.ok().flatten() else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|error| error.to_string())?;
    attachments::download(&session.client, &attachment, Some(&path))
        .await
        .map(|path| Some(path.display().to_string()))
        .map_err(error)
}

/// Opens a link of the detail in the browser; only web and mail links are allowed.
#[tauri::command]
pub fn open_link(url: String) -> Result<()> {
    let parsed = Url::parse(&url).map_err(|error| format!("invalid link: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err(format!("refusing to open {} links", parsed.scheme()));
    }
    open::that_detached(parsed.as_str()).map_err(|error| format!("could not open link: {error}"))
}

/// Sanitized HTML of composed Markdown, rendered like the detail view.
#[tauri::command]
pub fn preview_markdown(text: String) -> String {
    let mut document = spc_core::markdown::Document::default();
    document.markdown(text);
    document.to_html().html
}

#[tauri::command]
pub fn answer_prompt(state: State<'_, AppState>, id: u64, answer: Option<Value>) -> bool {
    state.prompts.answer(id, answer)
}

#[tauri::command]
pub fn cancel_prompts(state: State<'_, AppState>) {
    state.prompts.cancel_all();
}

/// Runs an action flow (or creation) in the background; questions arrive as `prompt` events
/// and the outcome as an `action-done` event.
#[tauri::command]
pub fn start_action(
    app: AppHandle,
    state: State<'_, AppState>,
    action: String,
    kind: String,
    number: Option<String>,
) -> Result<()> {
    let session = state.session()?;
    let kind = parse_kind(&kind)?;
    let number = number.unwrap_or_default();
    check_action(&action, kind, &session)?;
    {
        let mut running = lock(&state.action);
        if let Some(running) = running.as_ref() {
            return Err(format!("wait until “{running}” has finished"));
        }
        *running = Some(format!("{action} {number}").trim().to_owned());
    }
    tauri::async_runtime::spawn(async move {
        let emitter = WindowEmitter(app.clone());
        let state = app.state::<AppState>();
        let mut ui = GuiBridge::new(&state.prompts, &emitter);
        let result = run_action(&session.client, &action, kind, &number, &mut ui).await;
        let (error, created) = match result {
            Ok(created) => (None, created),
            Err(error) => (Some(format!("{error:#}")), None),
        };
        let done = ActionDone {
            action,
            kind: kind_id(kind),
            number,
            error,
            notes: ui.notes,
            created,
        };
        *lock(&state.action) = None;
        let _ = app.emit_to("main", "action-done", done);
    });
    Ok(())
}

/// Refuses actions a kind does not support, with the TUI's wording.
fn check_action(action: &str, kind: TicketKind, session: &Session) -> Result<()> {
    if kind.read_only() {
        return Err(format!("{} are read-only in spc", kind.plural()));
    }
    if action == "assign-to-me" && session.user_sys_id().is_none() {
        return Err("could not determine your user id".into());
    }
    let unsupported = match action {
        "reply" => (!kind.supports_reply()).then_some("replies"),
        "categorize" => (!kind.supports_categorize()).then_some("categorization"),
        "watch" => (!kind.supports_watchers()).then_some("changing watch lists"),
        "create" => (!kind.supports_create()).then_some("creating records directly"),
        "create-task" => kind.task_kind().is_none().then_some("creating tasks"),
        "create-incident" => (kind != TicketKind::UniBeCase).then_some("creating an incident"),
        "create-change" => (!kind.supports_create_change()).then_some("creating a change"),
        "resolve" => (!kind.supports_resolve()).then_some("resolving (use Transition)"),
        "transition" => (!kind.supports_change_process()).then_some("state transitions"),
        "plan" => (!kind.supports_change_process()).then_some("plans"),
        "schedule" => (!kind.supports_change_process()).then_some("schedules"),
        "work-start" | "work-finish" => {
            (!kind.supports_change_process()).then_some("actual start and end times")
        }
        "work-note" | "remind-me" | "assigned-to" | "assign-to-me" | "assignment-group" => None,
        other => return Err(format!("unknown action `{other}`")),
    };
    match unsupported {
        Some(what) => Err(format!("{} do not support {what}", kind.plural())),
        None => Ok(()),
    }
}

async fn run_action<E: Emit>(
    client: &ServiceNowClient,
    action: &str,
    kind: TicketKind,
    number: &str,
    ui: &mut GuiBridge<'_, E>,
) -> anyhow::Result<Option<(String, &'static str)>> {
    let created = |result: anyhow::Result<Option<spc_core::creation::CreatedTicket>>,
                   kind: TicketKind| {
        result.map(|created| created.map(|created| (created.number, kind_id(kind))))
    };
    let none = |result: anyhow::Result<()>| result.map(|()| None);
    match action {
        "work-note" => {
            none(actions::add_journal(client, kind, number, JournalKind::WorkNote, None, ui).await)
        }
        "reply" => {
            none(actions::add_journal(client, kind, number, JournalKind::Comment, None, ui).await)
        }
        "remind-me" => none(actions::remind_me(client, kind, number, None, ui).await),
        "resolve" => none(actions::resolve(client, kind, number, None, None, ui).await),
        "categorize" => none(actions::categorize(client, kind, number, None, ui).await),
        "assigned-to" => none(actions::assigned_to(client, kind, number, false, ui).await),
        "assign-to-me" => none(actions::assigned_to(client, kind, number, true, ui).await),
        "assignment-group" => none(actions::assignment_group(client, kind, number, None, ui).await),
        "watch" => none(actions::manage_watchers(client, kind, number, ui).await),
        "create" => created(
            actions::create(client, kind, CreateInput::default(), ui).await,
            kind,
        ),
        "create-task" => created(
            actions::create_task(client, kind, number, CreateInput::default(), ui).await,
            kind.task_kind().unwrap_or(kind),
        ),
        "create-incident" => created(
            actions::create_incident_from_case(client, number, CreateInput::default(), ui).await,
            TicketKind::Incident,
        ),
        "create-change" => created(
            actions::create_change_from(client, kind, number, CreateInput::default(), ui).await,
            TicketKind::Change,
        ),
        "transition" => {
            none(actions::transition_change(client, number, None, None, None, ui).await)
        }
        "plan" => none(actions::edit_plan(client, number, None, None, ui).await),
        "schedule" => none(actions::schedule(client, number, None, None, ui).await),
        "work-start" => none(actions::work_time(client, number, WorkTime::Start, None, ui).await),
        "work-finish" => none(actions::work_time(client, number, WorkTime::Finish, None, ui).await),
        other => anyhow::bail!("unknown action `{other}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spc_core::client::CurrentUser;

    fn session() -> Session {
        let profile = LoginProfile::new(
            "https://portal.example".into(),
            "token".into(),
            "cookie".into(),
        );
        Session {
            client: Arc::new(ServiceNowClient::new(&profile).unwrap()),
            user: CurrentUser {
                user_name: Some("me".into()),
                user_display_name: None,
                user_sys_id: Some("0123456789abcdef0123456789abcdef".into()),
            },
            portal: profile.service_endpoint().to_owned(),
        }
    }

    #[test]
    fn actions_are_gated_per_kind() {
        let session = session();
        assert!(check_action("reply", TicketKind::Incident, &session).is_ok());
        assert_eq!(
            check_action("work-note", TicketKind::Problem, &session).unwrap_err(),
            "problems are read-only in spc"
        );
        assert!(check_action("reply", TicketKind::Change, &session).is_err());
        assert!(check_action("transition", TicketKind::Incident, &session).is_err());
        assert!(check_action("create", TicketKind::IncidentTask, &session).is_err());
        assert!(check_action("create-incident", TicketKind::UniBeCase, &session).is_ok());
        assert!(check_action("rm -rf", TicketKind::Incident, &session).is_err());
    }

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(open_link("file:///etc/passwd".into()).is_err());
        assert!(open_link("javascript:alert(1)".into()).is_err());
    }

    #[test]
    fn markdown_preview_is_sanitized() {
        let html = preview_markdown(
            "# Hi\n<script>x</script>\n\n[a](javascript:alert(1)) [b](https://b.example)".into(),
        );
        assert!(html.contains("<h1"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("href=\"javascript"), "{html}");
        assert!(html.contains("href=\"https://b.example/\""), "{html}");
    }

    #[test]
    fn portal_url_must_be_https() {
        assert!(portal_url("http://portal.example").is_err());
        assert!(portal_url(" https://portal.example ").is_ok());
    }
}
