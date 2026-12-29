use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, bail};
use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode, Url,
    cookie::{CookieStore, Jar},
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;

use crate::activity::{ActivityEntry, parse_emails, parse_portal_stream};
use crate::assignment::{
    AssignmentForm, AssignmentUpdate, Choice, FieldValue, UpdatedAssignment, encoded_query,
    field_value, parse_assignment_form, parse_choices, parse_member_ids, parse_reference_ids,
    parse_update_response, split_user_qualifier,
};
use crate::attachments::Attachment;
use crate::attention::Attention;
use crate::categorization::{
    CategorizationForm, CategorizationUpdate, OfferingRow, UpdatedCategorization,
    parse_categorization_form, parse_categorization_response, parse_offering_rows,
};
use crate::change::{NextStates, Transition, parse_next_states};
use crate::creation::{
    CreateForm, CreateRequest, CreatedTicket, parse_create_form, parse_create_response,
};
use crate::credentials::LoginProfile;
use crate::http_debug::{self, Channel, HttpDebug};
use crate::images::is_valid_sys_id;
use crate::instance::{self, Compatibility, parse_build_date};
use crate::journal::JournalEntry;
use crate::query::ListQuery;
use crate::resolution::{
    FieldChoice, Resolution, ResolutionForm, ResolvedTicket, parse_resolution_form,
    parse_resolve_response, parse_state_choices,
};
use crate::saved_lists::{
    GenericRecord, ListEntry, SavedList, SourceKind, apply_groups, generic_record,
    parse as parse_saved_lists, parse_task_rows, record_groups, sort_by_title, valid_identifier,
};
use crate::ticket::TicketKind;
use crate::ticket::{
    ListRequest, ListedTicket, Ticket, TicketSummary, parse_list_response, parse_lookup_response,
};
use crate::watchers::{
    UpdatedWatchers, WatcherForm, WatcherUpdate, parse_update_response as parse_watchers_update,
    parse_watcher_form,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CURRENT_USER_PATH: &str = "/api/now/ui/user/current_user";
const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";
// REST APIs are pinned to explicit versions so a portal upgrade cannot silently switch spc to
// a newer contract; the UI/portal APIs (`/api/now/ui`, `/api/now/sp`) have no versioned paths.
const TABLE_PATH: &str = "/api/now/v2/table";
const TASK_PATH: &str = "/api/now/v2/table/task";
const AMB_PATH: &str = "/amb";
const AMB_SESSION_SETUP_PATH: &str = "/amb_session_setup.do";
/// Longer than the bus's long-poll timeout (30 s) so `/meta/connect` can wait for events.
const AMB_TIMEOUT: Duration = Duration::from_secs(90);
/// ServiceNow rejected the request's session (401/403), even after a fresh session.
#[derive(Debug)]
pub struct SessionRejected {
    pub status: StatusCode,
    pub path: String,
}

impl std::fmt::Display for SessionRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session was rejected ({} for {})",
            self.status, self.path
        )
    }
}

impl std::error::Error for SessionRejected {}

pub fn is_session_rejected(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<SessionRejected>())
}
const ATTACHMENT_PATH: &str = "/api/now/v1/attachment";
const MAX_DOWNLOAD_BYTES: usize = 25 * 1024 * 1024;
const TICKET_FIELDS: &str = "sys_id,number,short_description,state,priority,impact,urgency,caller_id,u_affected_user,opened_by,sys_created_by,u_affected_user_email,u_affected_user_name,company,assigned_to,assignment_group,u_description_html,description,u_technical_service,service_offering,business_service,contact_type,u_competence_center,incident,watch_list,work_notes_list,comments_and_work_notes,u_customer_reply_pending,sys_updated_on,sys_updated_by";
const OUTAGE_FIELDS: &str = "sys_id,number,short_description,cmdb_ci,begin,end,duration,type,details,message,sys_updated_on,sys_updated_by";
/// The Change Management API (`sn_chg_rest`): process states, transitions, and creation.
const CHANGE_API_PATH: &str = "/api/sn_chg_rest/v1/change";
const CI_PATH: &str = "/api/now/v2/table/cmdb_ci";
const EMAIL_PATH: &str = "/api/now/v2/table/sys_email";
/// Upper bound of emails shown in a timeline.
const EMAIL_LIMIT: &str = "200";
/// Upper bound of configuration items returned by the search.
const CI_SEARCH_LIMIT: &str = "50";
const PORTAL_PAGE_PATH: &str = "/api/now/sp/page";
/// Carries `g_builddate` for anonymous and authenticated users alike.
const BUILD_PAGE_PATH: &str = "/login.do";
const MAX_BUILD_PAGE_BYTES: usize = 4 * 1024 * 1024;
const TICKET_PAGE_ID: &str = "ticket";
const TICKET_LIST_FIELDS: &str = "number,short_description,state,priority,assignment_group,assigned_to,sys_id,u_customer_reply_pending,caller_id,u_affected_user,opened_by,sys_created_by,u_affected_user_email,u_affected_user_name,sys_updated_on,sys_updated_by";
/// Mixed `task` lists: the customer fields dot-walked ([`TicketKind::customer_query_field`]).
const TASK_CUSTOMER_FIELDS: &str = "ref_incident.caller_id,ref_incident.u_affected_user,\
    ref_incident.u_affected_user_email,ref_incident.u_affected_user_name,\
    ref_sn_customerservice_unibe_case.u_affected_user,\
    ref_sn_customerservice_unibe_case.u_affected_user_email,\
    ref_sn_customerservice_unibe_case.u_affected_user_name";
const OUTAGE_LIST_FIELDS: &str =
    "number,short_description,cmdb_ci,begin,end,duration,type,sys_id,sys_updated_on,sys_updated_by";
/// The new-record form; opening it does not create anything.
const NEW_RECORD_ID: &str = "-1";
/// Upper bound of users returned by the type-ahead search.
const USER_SEARCH_LIMIT: &str = "50";
const FORM_PAGE_ID: &str = "form";
const GROUP_PATH: &str = "/api/now/v2/table/sys_user_group";
const GROUP_MEMBER_PATH: &str = "/api/now/v2/table/sys_user_grmember";
const USER_PATH: &str = "/api/now/v2/table/sys_user";
const USER_ROLE_PATH: &str = "/api/now/v2/table/sys_user_has_role";
const SERVICE_PATH: &str = "/api/now/v2/table/cmdb_ci_service_business";
const OFFERING_PATH: &str = "/api/now/v2/table/service_offering";
const COMPETENCE_CENTER_PATH: &str = "/api/now/v2/table/u_competence_center";
/// All services; business services are those classified as such.
const CI_SERVICE_PATH: &str = "/api/now/v2/table/cmdb_ci_service";
const BUSINESS_SERVICES: &str = "service_classification=Business Service";
/// Operational services and offerings only, like the portal's service filters.
const OPERATIONAL: &str = "operational_status=1^nameISNOTEMPTY^ORDERBYname";
const CHOICE_LIMIT: &str = "10000";
const RELATED_LIMIT: &str = "100";
/// Keeps `sys_idIN` queries well below common URL length limits.
const USER_ID_CHUNK: usize = 100;
const MY_LISTS_PATH: &str = "/api/now/v2/table/sys_ux_my_list";
const MY_LISTS_PAGE_SIZE: usize = 100;
const GROUP_MEMBERSHIP_PAGE_SIZE: usize = 100;
const GROUP_ID_CHUNK: usize = 100;

#[derive(Debug, Deserialize)]
pub struct CurrentUser {
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub user_display_name: Option<String>,
    #[serde(default)]
    pub user_sys_id: Option<String>,
}

impl CurrentUser {
    pub fn name(&self) -> &str {
        self.user_display_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(self.user_name.as_deref())
            .unwrap_or("unknown user")
    }
}

#[derive(Deserialize)]
struct ResultEnvelope<T> {
    result: T,
}

pub struct Download {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

/// Cookie jar seeded with the saved `glide_user_activity` cookie; ServiceNow adds the
/// session cookies (`JSESSIONID`, load balancer route) on the first request.
///
/// A long-running process (`spc daemon`, `spc ui`) can outlive its glide session: requests
/// with the stale session cookies are rejected (401) although the saved login is still valid.
/// [`SessionJar::reset`] drops them, so the next request starts a new session.
struct SessionJar {
    url: Url,
    cookie: String,
    jar: RwLock<Jar>,
}

impl SessionJar {
    fn new(url: &Url, user_activity: &str) -> Self {
        let cookie = format!("{COOKIE_NAME}={user_activity}");
        Self {
            jar: RwLock::new(seeded_jar(&cookie, url)),
            url: url.clone(),
            cookie,
        }
    }

    fn reset(&self) {
        let fresh = seeded_jar(&self.cookie, &self.url);
        match self.jar.write() {
            Ok(mut jar) => *jar = fresh,
            Err(poisoned) => *poisoned.into_inner() = fresh,
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Jar> {
        self.jar
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn seeded_jar(cookie: &str, url: &Url) -> Jar {
    let jar = Jar::default();
    jar.add_cookie_str(cookie, url);
    jar
}

impl CookieStore for SessionJar {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        self.read().set_cookies(cookie_headers, url);
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        self.read().cookies(url)
    }
}

pub struct ServiceNowClient {
    base_url: Url,
    client: Client,
    session: Arc<SessionJar>,
    /// Message bus requests only (separate cookie jar).
    bus: Client,
    bus_session: Arc<SessionJar>,
    /// Used for URLs outside the portal so credentials never leave its origin.
    anonymous: Client,
    debug: Option<Arc<HttpDebug>>,
    /// Result of `check_instance`; writes are refused unless it is supported (or
    /// `--ignore-version`). Unchecked clients allow writes.
    instance: Option<Compatibility>,
}

impl ServiceNowClient {
    pub fn new(profile: &LoginProfile) -> anyhow::Result<Self> {
        let base_url = Url::parse(profile.service_endpoint())
            .context("saved service endpoint is not a valid URL")?;

        let mut headers = HeaderMap::new();
        let mut token = HeaderValue::from_str(profile.token())
            .context("saved token is not a valid header value")?;
        token.set_sensitive(true);
        headers.insert(TOKEN_HEADER, token);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let authenticated = || {
            let session = Arc::new(SessionJar::new(&base_url, profile.user_activity()));
            Client::builder()
                .default_headers(headers.clone())
                .cookie_provider(Arc::clone(&session))
                .redirect(Policy::none())
                .timeout(REQUEST_TIMEOUT)
                .build()
                .context("failed to build HTTP client")
                .map(|client| (client, session))
        };
        let (client, session) = authenticated()?;
        // The message bus sets load balancer and Bayeux cookies that make REST requests fail
        // with 401, so it gets its own cookie jar.
        let (bus, bus_session) = authenticated()?;
        let anonymous = Client::builder()
            .redirect(Policy::limited(5))
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build HTTP client")?;

        Ok(Self {
            base_url,
            client,
            session,
            bus,
            bus_session,
            anonymous,
            debug: http_debug::configured(),
            instance: None,
        })
    }

    /// Reads the portal build and remembers whether spc supports it.
    pub async fn check_instance(&mut self) -> &Compatibility {
        let compatibility = match self.portal_build().await {
            Ok(Some(build)) => Compatibility::from_build(build),
            Ok(None) => Compatibility::Unknown("no build date on the portal login page".to_owned()),
            Err(error) => Compatibility::Unknown(format!("{error:#}")),
        };
        self.instance.insert(compatibility)
    }

    pub fn compatibility(&self) -> Option<&Compatibility> {
        self.instance.as_ref()
    }

    /// Fails when the checked portal build is not supported and not overridden.
    pub fn ensure_supported(&self) -> anyhow::Result<()> {
        if instance::ignore_version() {
            return Ok(());
        }
        match self
            .instance
            .as_ref()
            .and_then(|instance| instance.message(false))
        {
            Some(message) => bail!(message),
            None => Ok(()),
        }
    }

    /// Anonymous on purpose: the login page resets session cookies, which would make the
    /// authenticated client's REST requests fail with 401.
    async fn portal_build(&self) -> anyhow::Result<Option<String>> {
        let url = self.endpoint(BUILD_PAGE_PATH, &[]);
        let response = self
            .send_logged(
                Channel::Anonymous,
                self.anonymous.get(url.clone()).header(ACCEPT, "text/html"),
                Method::GET,
                &url,
            )
            .await
            .context("request to service portal failed")?;
        if response.url().origin() != self.base_url.origin() {
            bail!("the portal login page redirected to another site");
        }
        let mut response = check_status(response).await?;
        let mut page = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .context("failed to read the portal login page")?
        {
            page.extend_from_slice(&chunk);
            if let Some(build) = parse_build_date(&String::from_utf8_lossy(&page)) {
                return Ok(Some(build));
            }
            if page.len() > MAX_BUILD_PAGE_BYTES {
                break;
            }
        }
        Ok(None)
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub async fn current_user(&self) -> anyhow::Result<CurrentUser> {
        let body = self.get(CURRENT_USER_PATH, &[]).await?;
        let envelope: ResultEnvelope<CurrentUser> =
            serde_json::from_slice(&body).context("unexpected current user response")?;
        Ok(envelope.result)
    }

    pub async fn list(
        &self,
        kind: TicketKind,
        query: &ListQuery,
        request: ListRequest,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let body = self
            .get(
                &table_path(kind),
                &[
                    ("sysparm_query", query.encode_for(kind)?),
                    ("sysparm_limit", request.limit.to_string()),
                    ("sysparm_offset", request.offset.to_string()),
                    // Long queries (e.g. many group ids) otherwise fail with 400 because
                    // ServiceNow cannot fit them into its unused pagination `Link` header.
                    ("sysparm_suppress_pagination_header", "true".to_owned()),
                    ("sysparm_fields", list_fields(kind).to_owned()),
                    ("sysparm_display_value", "all".to_owned()),
                ],
            )
            .await?;
        parse_list_response(&body, kind)
    }

    /// Returns every active group the current user belongs to.
    pub async fn user_groups(&self, user_sys_id: &str) -> anyhow::Result<Vec<String>> {
        if !is_valid_sys_id(user_sys_id) {
            bail!("current user sys_id is invalid");
        }
        let mut groups = BTreeSet::new();
        let mut offset = 0usize;
        loop {
            let body = self
                .get(
                    GROUP_MEMBER_PATH,
                    &[
                        (
                            "sysparm_query",
                            format!("user={user_sys_id}^group.active=true^ORDERBYsys_id"),
                        ),
                        ("sysparm_fields", "group".to_owned()),
                        ("sysparm_limit", GROUP_MEMBERSHIP_PAGE_SIZE.to_string()),
                        ("sysparm_offset", offset.to_string()),
                        ("sysparm_display_value", "false".to_owned()),
                    ],
                )
                .await?;
            let page = parse_user_groups(&body)?;
            let count = page.len();
            groups.extend(page);
            if count < GROUP_MEMBERSHIP_PAGE_SIZE {
                return Ok(groups.into_iter().collect());
            }
            offset += count;
        }
    }

    /// The newest active tickets in a user's groups, excluding their personal assignments.
    pub async fn group_assignments(
        &self,
        kind: TicketKind,
        group_ids: &[String],
        user_sys_id: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        if !is_valid_sys_id(user_sys_id) || group_ids.iter().any(|id| !is_valid_sys_id(id)) {
            bail!("group assignment query contains an invalid sys_id");
        }
        let request = ListRequest::new(limit, 0)?;
        let mut tickets = Vec::new();
        for chunk in group_ids.chunks(GROUP_ID_CHUNK) {
            let body = self
                .get(
                    &table_path(kind),
                    &[
                        (
                            "sysparm_query",
                            format!(
                                "active=true^assignment_groupIN{}^assigned_to!={user_sys_id}^ORassigned_toISEMPTY^ORDERBYDESCnumber",
                                chunk.join(",")
                            ),
                        ),
                        ("sysparm_fields", TICKET_LIST_FIELDS.to_owned()),
                        ("sysparm_limit", request.limit.to_string()),
                        ("sysparm_offset", "0".to_owned()),
                        ("sysparm_display_value", "all".to_owned()),
                    ],
                )
                .await?;
            tickets.extend(parse_list_response(&body, kind)?);
        }
        tickets.sort_by(|left, right| right.number.cmp(&left.number));
        tickets.dedup_by(|left, right| left.number == right.number);
        tickets.truncate(request.limit as usize);
        Ok(tickets)
    }

    /// All active tickets assigned to the user or their groups, including every page.
    pub async fn queue_candidates(
        &self,
        kind: TicketKind,
        group_ids: &[String],
        user_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        if !is_valid_sys_id(user_sys_id) || group_ids.iter().any(|id| !is_valid_sys_id(id)) {
            bail!("queue assignment query contains an invalid sys_id");
        }
        const PAGE_SIZE: u32 = 100;
        let mut chunks: Vec<&[String]> = group_ids.chunks(GROUP_ID_CHUNK).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        let mut tickets = Vec::new();
        for (index, chunk) in chunks.into_iter().enumerate() {
            let query = format!(
                "active=true^{}^ORDERBYsys_updated_on^ORDERBYsys_id",
                assignee_clause(user_sys_id, chunk, index == 0, &[])
            );
            let mut offset: u32 = 0;
            loop {
                let body = self
                    .get(
                        &table_path(kind),
                        &[
                            ("sysparm_query", query.clone()),
                            ("sysparm_fields", TICKET_LIST_FIELDS.to_owned()),
                            ("sysparm_limit", PAGE_SIZE.to_string()),
                            ("sysparm_offset", offset.to_string()),
                            ("sysparm_suppress_pagination_header", "true".to_owned()),
                            ("sysparm_display_value", "all".to_owned()),
                        ],
                    )
                    .await?;
                let page = parse_list_response(&body, kind)?;
                let count = page.len();
                tickets.extend(page);
                if count < PAGE_SIZE as usize {
                    break;
                }
                offset = offset
                    .checked_add(PAGE_SIZE)
                    .context("queue pagination offset overflowed")?;
            }
        }
        Ok(tickets)
    }

    /// Active, unresolved tickets of `kind` with an unanswered customer reply
    /// ([`Attention::Reply`], so not the user's own tickets), assigned to the user or to one of
    /// their groups, most recently updated first.
    pub async fn reply_pending(
        &self,
        kind: TicketKind,
        group_ids: &[String],
        user_sys_id: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let mut extra = String::new();
        for condition in Attention::Reply.conditions().unwrap_or_default() {
            extra.push_str(&condition.encode()?);
            extra.push('^');
        }
        self.assigned_or_group(kind, group_ids, user_sys_id, &extra, false, limit)
            .await
    }

    /// Active tickets of `kind` assigned to the user or to one of their groups (and, with
    /// `include_watched`, those listing the user as watcher or work notes watcher), most recently
    /// updated first (watched by `spc daemon`).
    pub async fn watched(
        &self,
        kind: TicketKind,
        group_ids: &[String],
        user_sys_id: &str,
        include_watched: bool,
        limit: u32,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        if kind == TicketKind::Outage {
            return self
                .list(kind, &ListQuery::active(), ListRequest::new(limit, 0)?)
                .await;
        }
        self.assigned_or_group(kind, group_ids, user_sys_id, "", include_watched, limit)
            .await
    }

    /// `active=true^<extra>` tickets matching [`assignee_clause`] (group ids queried in chunks),
    /// deduplicated and most recently updated first.
    async fn assigned_or_group(
        &self,
        kind: TicketKind,
        group_ids: &[String],
        user_sys_id: &str,
        extra: &str,
        include_watched: bool,
        limit: u32,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        if !is_valid_sys_id(user_sys_id) || group_ids.iter().any(|id| !is_valid_sys_id(id)) {
            bail!("assignment query contains an invalid sys_id");
        }
        let request = ListRequest::new(limit, 0)?;
        let mut chunks: Vec<&[String]> = group_ids.chunks(GROUP_ID_CHUNK).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        let mut tickets = Vec::new();
        for (index, chunk) in chunks.into_iter().enumerate() {
            let body = self
                .get(
                    &table_path(kind),
                    &[
                        (
                            "sysparm_query",
                            format!(
                                "active=true^{extra}{}^ORDERBYDESCsys_updated_on",
                                assignee_clause(
                                    user_sys_id,
                                    chunk,
                                    index == 0,
                                    if include_watched {
                                        kind.watcher_fields()
                                    } else {
                                        &[]
                                    }
                                )
                            ),
                        ),
                        ("sysparm_fields", TICKET_LIST_FIELDS.to_owned()),
                        ("sysparm_limit", request.limit.to_string()),
                        ("sysparm_offset", "0".to_owned()),
                        ("sysparm_suppress_pagination_header", "true".to_owned()),
                        ("sysparm_display_value", "all".to_owned()),
                    ],
                )
                .await?;
            tickets.extend(parse_list_response(&body, kind)?);
        }
        let mut numbers = BTreeSet::new();
        tickets.retain(|ticket| numbers.insert(ticket.number.clone()));
        tickets.sort_by(|left, right| right.tracking.updated_on.cmp(&left.tracking.updated_on));
        tickets.truncate(request.limit as usize);
        Ok(tickets)
    }

    /// Sends a batch of Bayeux messages to the portal's Asynchronous Message Bus (long-polling
    /// transport) and returns the reply messages. Only meta messages (handshake, subscribe,
    /// connect, disconnect) are sent; nothing is published.
    pub async fn amb_exchange(
        &self,
        messages: &serde_json::Value,
    ) -> anyhow::Result<Vec<serde_json::Value>> {
        let url = self.endpoint(AMB_PATH, &[]);
        let response = self
            .send_renewing(Channel::Bus, Method::POST, &url, || {
                self.bus
                    .post(url.clone())
                    .header(ACCEPT, "application/json")
                    .timeout(AMB_TIMEOUT)
                    .json(messages)
            })
            .await
            .context("request to the message bus failed")?;
        let response = check_status(response)
            .await
            .context("message bus request failed")?;
        let body = response
            .bytes()
            .await
            .context("failed to read message bus response")?;
        serde_json::from_slice(&body).context("message bus returned malformed JSON")
    }

    /// Binds a message bus client to the glide session (as the portal does after the
    /// handshake) and returns the reported `glide.session.status`.
    pub async fn amb_session_setup(&self, client_id: &str) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Setup {
            #[serde(rename = "glide.session.status", default)]
            status: String,
        }
        let id = HeaderValue::from_str(client_id).context("invalid message bus client id")?;
        let url = self.endpoint(AMB_SESSION_SETUP_PATH, &[]);
        let response = self
            .send_renewing(Channel::Bus, Method::POST, &url, || {
                self.bus
                    .post(url.clone())
                    .header(ACCEPT, "application/json")
                    .header(CONTENT_TYPE, "application/json;charset=UTF-8")
                    .header("X-CometD-SessionID", id.clone())
            })
            .await
            .context("message bus session setup failed")?;
        let body = check_status(response)
            .await
            .context("message bus session setup failed")?
            .bytes()
            .await
            .context("failed to read message bus session setup response")?;
        let setup: Setup = serde_json::from_slice(&body)
            .context("message bus session setup returned malformed JSON")?;
        Ok(setup.status)
    }

    pub async fn my_lists(&self, user_name: &str) -> anyhow::Result<Vec<SavedList>> {
        if user_name.is_empty()
            || user_name.contains('^')
            || user_name.chars().any(char::is_control)
        {
            bail!("invalid user name for My lists");
        }
        let mut lists = Vec::new();
        let mut offset = 0usize;
        loop {
            let body = self
                .get(
                    MY_LISTS_PATH,
                    &[
                        (
                            "sysparm_query",
                            format!("sys_created_by={user_name}^ORDERBYsys_id"),
                        ),
                        ("sysparm_limit", MY_LISTS_PAGE_SIZE.to_string()),
                        ("sysparm_offset", offset.to_string()),
                        (
                            "sysparm_fields",
                            "sys_id,title,table,condition,fixed_query,active".into(),
                        ),
                        ("sysparm_display_value", "all".into()),
                    ],
                )
                .await?;
            let value: serde_json::Value =
                serde_json::from_slice(&body).context("invalid My lists response")?;
            let count = value["result"]
                .as_array()
                .context("My lists response has no result array")?
                .len();
            lists.extend(parse_saved_lists(&body)?);
            if count < MY_LISTS_PAGE_SIZE {
                sort_by_title(&mut lists);
                return Ok(lists);
            }
            offset += count;
        }
    }

    pub async fn saved_list(
        &self,
        saved: &SavedList,
        source_kind: SourceKind,
        query: &ListQuery,
        override_sort: bool,
        request: ListRequest,
    ) -> anyhow::Result<Vec<ListedTicket>> {
        let (path, kind) = match source_kind {
            SourceKind::Mixed => (TASK_PATH.to_owned(), query.ticket_type),
            SourceKind::Single(kind) => (table_path(kind), Some(kind)),
            SourceKind::Queue => bail!("Queue is not a saved list"),
            SourceKind::Generic => bail!("generic lists require generic record handling"),
            SourceKind::Unsupported => bail!("unsupported saved list table"),
        };
        let mixed = source_kind == SourceKind::Mixed;
        let group_fields = saved.group_fields()?;
        let mut fields = if mixed {
            format!("{TICKET_LIST_FIELDS},{TASK_CUSTOMER_FIELDS},sys_class_name")
        } else {
            list_fields(kind.expect("single-table source has a kind")).to_owned()
        };
        for field in &group_fields {
            if !fields.split(',').any(|existing| existing == field) {
                fields.push(',');
                fields.push_str(field);
            }
        }
        let body = self
            .get(
                &path,
                &[
                    ("sysparm_query", saved.encode(kind, query, override_sort)?),
                    ("sysparm_limit", request.limit.to_string()),
                    ("sysparm_offset", request.offset.to_string()),
                    // Long queries (e.g. many group ids) otherwise fail with 400 because
                    // ServiceNow cannot fit them into its unused pagination `Link` header.
                    ("sysparm_suppress_pagination_header", "true".to_owned()),
                    ("sysparm_fields", fields),
                    ("sysparm_display_value", "all".into()),
                ],
            )
            .await?;
        let mut rows = if mixed {
            let rows = parse_task_rows(&body)?;
            if let Some(kind) = query.ticket_type
                && rows.iter().any(|row| row.kind != kind)
            {
                bail!("saved list returned tickets outside the selected type");
            }
            rows
        } else {
            let kind = kind.expect("single-table source has a kind");
            parse_list_response(&body, kind)?
                .into_iter()
                .map(|summary| ListedTicket::from_summary(kind, summary))
                .collect()
        };
        apply_groups(&body, &mut rows, &group_fields)?;
        Ok(rows)
    }

    pub async fn saved_entries(
        &self,
        saved: &SavedList,
        source_kind: SourceKind,
        query: &ListQuery,
        override_sort: bool,
        request: ListRequest,
    ) -> anyhow::Result<Vec<ListEntry>> {
        if matches!(source_kind, SourceKind::Single(_)) {
            return Ok(self
                .saved_list(saved, source_kind, query, override_sort, request)
                .await?
                .into_iter()
                .map(ListEntry::from)
                .collect());
        }
        if !matches!(source_kind, SourceKind::Mixed | SourceKind::Generic)
            || !valid_identifier(&saved.table)
        {
            bail!("invalid saved list table");
        }
        let groups = saved.group_fields()?;
        let mut encoded = saved.encode(query.ticket_type, query, override_sort)?;
        let fields = if source_kind == SourceKind::Mixed {
            let mut fields = format!("{TICKET_LIST_FIELDS},{TASK_CUSTOMER_FIELDS},sys_class_name");
            for group in &groups {
                if !fields.split(',').any(|field| field == group) {
                    fields.push(',');
                    fields.push_str(group);
                }
            }
            fields
        } else {
            let metadata = self
                .get(&format!("/api/now/ui/meta/{}", saved.table), &[])
                .await?;
            let metadata: serde_json::Value =
                serde_json::from_slice(&metadata).context("invalid table metadata")?;
            let columns = metadata["result"]["columns"]
                .as_object()
                .context("table metadata has no columns")?;
            let usable = |field: &str, capability: &str| {
                columns
                    .get(field.split('.').next().unwrap_or(field))
                    .and_then(|column| column.get(capability))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            };
            if !usable("sys_id", "cansort") {
                bail!("this table cannot be paged safely by record identifier");
            }
            if query.active_only && !usable("active", "filterable") {
                bail!("this table does not support filtering by active status");
            }
            if query.attention.is_some() {
                bail!("this table does not support attention filtering");
            }
            for column in query.filters.keys() {
                if !usable(column.field(), "filterable") {
                    bail!(
                        "this table does not support filtering by {}",
                        column.label()
                    );
                }
            }
            for condition in &query.conditions {
                for atom in &condition.any_of {
                    if !usable(atom.field, "filterable") {
                        bail!("this table does not support filtering by {}", atom.field);
                    }
                }
            }
            if override_sort && !usable(query.sort.column.field(), "cansort") {
                bail!(
                    "this table does not support sorting by {}",
                    query.sort.column.label()
                );
            }
            if !override_sort {
                for field in saved.sort_fields()? {
                    if !usable(&field, "cansort") {
                        bail!("this table does not support sorting by {field}");
                    }
                }
            }
            if !override_sort && !saved.has_any_sort() && !usable("number", "cansort") {
                let grouped_suffix = "^ORDERBYDESCnumber^ORDERBYsys_id";
                if let Some(prefix) = encoded.strip_suffix(grouped_suffix) {
                    encoded = format!("{prefix}^ORDERBYsys_id");
                } else if let Some(prefix) = encoded.strip_suffix("ORDERBYDESCnumber") {
                    encoded = format!("{prefix}ORDERBYsys_id");
                }
            }
            let mut selected: Vec<String> = [
                "sys_id",
                "number",
                "short_description",
                "name",
                "title",
                "state",
                "priority",
                "assignment_group",
                "assigned_to",
                "sysapproval",
                "approver",
                "sys_created_on",
            ]
            .into_iter()
            .filter(|field| columns.contains_key(*field))
            .map(str::to_owned)
            .collect();
            if !selected.iter().any(|field| field == "sys_id") {
                bail!("this table does not expose record identifiers");
            }
            for group in &groups {
                if !usable(group, "cangroup") {
                    bail!("this table does not support grouping by {group}");
                }
                if !selected.contains(group) {
                    selected.push(group.clone());
                }
            }
            selected.join(",")
        };
        if groups.is_empty()
            && !encoded
                .split('^')
                .any(|term| term == "ORDERBYsys_id" || term == "ORDERBYDESCsys_id")
        {
            encoded.push_str("^ORDERBYsys_id");
        }
        let body = self
            .get(
                &format!("{TABLE_PATH}/{}", saved.table),
                &[
                    ("sysparm_query", encoded),
                    ("sysparm_limit", request.limit.to_string()),
                    ("sysparm_offset", request.offset.to_string()),
                    ("sysparm_suppress_pagination_header", "true".to_owned()),
                    ("sysparm_fields", fields),
                    ("sysparm_display_value", "all".into()),
                ],
            )
            .await?;
        let response: serde_json::Value =
            serde_json::from_slice(&body).context("invalid saved list response")?;
        let records = response["result"]
            .as_array()
            .context("saved list has no result array")?;
        let mut entries = Vec::with_capacity(records.len());
        for record in records {
            let table = if source_kind == SourceKind::Mixed {
                record
                    .get("sys_class_name")
                    .and_then(|value| value.get("value").unwrap_or(value).as_str())
                    .context("task row has no class")?
            } else {
                saved.table.as_str()
            };
            if source_kind == SourceKind::Mixed
                && query.ticket_type.is_some_and(|kind| table != kind.table())
            {
                bail!("saved list returned tickets outside the selected type");
            }
            if let Some(kind) =
                TicketKind::from_table(table).filter(|kind| TicketKind::TASK_KINDS.contains(kind))
            {
                let mut normalized = record.clone();
                crate::ticket::normalize_record_for_kind(&mut normalized, kind);
                let summary =
                    serde_json::from_value(normalized).context("invalid task list row")?;
                let mut ticket = ListedTicket::from_summary(kind, summary);
                ticket.groups = record_groups(record, &groups)?;
                entries.push(ListEntry::from(ticket));
            } else {
                entries.push(ListEntry::Generic(generic_record(table, record, &groups)?));
            }
        }
        Ok(entries)
    }

    pub async fn generic_detail(&self, table: &str, sys_id: &str) -> anyhow::Result<GenericRecord> {
        if !valid_identifier(table) || !crate::images::is_valid_sys_id(sys_id) {
            bail!("invalid record identifier");
        }
        let body = self
            .get(
                &format!("{TABLE_PATH}/{table}/{sys_id}"),
                &[("sysparm_display_value", "all".into())],
            )
            .await?;
        let response: serde_json::Value =
            serde_json::from_slice(&body).context("invalid record response")?;
        let record = generic_record(table, &response["result"], &[])?;
        if record.sys_id != sys_id {
            bail!("returned record identifier did not match");
        }
        Ok(record)
    }

    pub async fn table_state_choices(&self, table: &str) -> anyhow::Result<Vec<FieldChoice>> {
        if !valid_identifier(table) {
            bail!("invalid saved list table");
        }
        let body = self.get(&format!("/api/now/ui/meta/{table}"), &[]).await?;
        let metadata: serde_json::Value =
            serde_json::from_slice(&body).context("invalid table metadata")?;
        let column = &metadata["result"]["columns"]["state"];
        if column["filterable"].as_bool() != Some(true) {
            bail!("this table does not support filtering by state");
        }
        let choices = column["choices"]
            .as_array()
            .context("this table has no selectable state choices")?;
        Ok(choices
            .iter()
            .filter_map(|choice| {
                let value = choice["value"].as_str()?.to_owned();
                if value.is_empty() {
                    return None;
                }
                Some(FieldChoice {
                    value,
                    label: choice["label"].as_str().unwrap_or("").to_owned(),
                })
            })
            .collect())
    }

    pub async fn ticket(&self, kind: TicketKind, number: &str) -> anyhow::Result<Ticket> {
        let fields = match kind {
            TicketKind::Outage => OUTAGE_FIELDS.to_owned(),
            _ => match kind.detail_fields() {
                "" => TICKET_FIELDS.to_owned(),
                extra => format!("{TICKET_FIELDS},{extra}"),
            },
        };
        let body = self
            .get(
                &table_path(kind),
                &[
                    ("sysparm_query", format!("number={number}")),
                    ("sysparm_limit", "2".to_owned()),
                    ("sysparm_fields", fields),
                    ("sysparm_display_value", "all".to_owned()),
                ],
            )
            .await?;
        parse_lookup_response(&body, kind, number)
    }

    /// Loads the activity stream from the Service Portal ticket page.
    /// Returns `None` if the page does not contain a stream for this record.
    pub async fn activity(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<Option<Vec<ActivityEntry>>> {
        let body = self.portal_page(TICKET_PAGE_ID, kind, sys_id).await?;
        parse_portal_stream(&body, sys_id)
    }

    /// Loads the emails sent or received for a record (`sys_email`, rows filtered by ACLs).
    pub async fn emails(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<Vec<ActivityEntry>> {
        ensure_sys_id(kind, sys_id)?;
        let body = self
            .get(
                EMAIL_PATH,
                &[
                    (
                        "sysparm_query",
                        format!("instance={sys_id}^ORDERBYsys_created_on"),
                    ),
                    (
                        "sysparm_fields",
                        "type,subject,recipients,copied,sys_created_on".to_owned(),
                    ),
                    ("sysparm_display_value", "all".to_owned()),
                    ("sysparm_limit", EMAIL_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_emails(&body)
    }

    /// Loads current assignment values and evaluated reference qualifiers from the portal form.
    pub async fn assignment_form(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<AssignmentForm> {
        let body = self.portal_page(FORM_PAGE_ID, kind, sys_id).await?;
        parse_assignment_form(&body, kind, sys_id)
    }

    /// Loads the watch lists the portal form exposes for a record.
    pub async fn watcher_form(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<WatcherForm> {
        let body = self.portal_page(FORM_PAGE_ID, kind, sys_id).await?;
        parse_watcher_form(&body, kind, sys_id)
    }

    /// Loads the current state and the selectable resolution codes from the portal form.
    pub async fn resolution_form(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<ResolutionForm> {
        let body = self.portal_page(FORM_PAGE_ID, kind, sys_id).await?;
        parse_resolution_form(&body, kind, sys_id)
    }

    async fn portal_page(
        &self,
        page_id: &str,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<Vec<u8>> {
        ensure_sys_id(kind, sys_id)?;
        self.get(
            PORTAL_PAGE_PATH,
            &[
                ("id", page_id.to_owned()),
                ("table", kind.table().to_owned()),
                ("sys_id", sys_id.to_owned()),
            ],
        )
        .await
    }

    /// Loads service, service offering, and assignment fields from the portal form.
    pub async fn categorization_form(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<CategorizationForm> {
        let body = self.portal_page(FORM_PAGE_ID, kind, sys_id).await?;
        parse_categorization_form(&body, kind, sys_id)
    }

    /// Loads the selectable states from the new-record portal form (`sys_choice` is not readable).
    pub async fn state_choices(&self, kind: TicketKind) -> anyhow::Result<Vec<FieldChoice>> {
        let body = self
            .get(
                PORTAL_PAGE_PATH,
                &[
                    ("id", FORM_PAGE_ID.to_owned()),
                    ("table", kind.table().to_owned()),
                    ("sys_id", NEW_RECORD_ID.to_owned()),
                ],
            )
            .await?;
        parse_state_choices(&body, kind)
    }

    /// Loads the new-record portal form; opening it does not create anything.
    pub async fn create_form(&self, kind: TicketKind) -> anyhow::Result<CreateForm> {
        let body = self
            .get(
                PORTAL_PAGE_PATH,
                &[
                    ("id", FORM_PAGE_ID.to_owned()),
                    ("table", kind.table().to_owned()),
                    ("sys_id", NEW_RECORD_ID.to_owned()),
                ],
            )
            .await?;
        parse_create_form(&body, kind)
    }

    /// Lists operational competence centers.
    pub async fn competence_centers(&self) -> anyhow::Result<Vec<Choice>> {
        self.choices(COMPETENCE_CENTER_PATH, OPERATIONAL.to_owned())
            .await
    }

    /// Lists the operational business services a new ticket can use: those in the domain of
    /// the competence center `competence_center_sys_id`, or all without a competence center.
    pub async fn create_services(
        &self,
        competence_center_sys_id: Option<&str>,
    ) -> anyhow::Result<Vec<Choice>> {
        let domain = match competence_center_sys_id {
            Some(sys_id) => self.competence_center_domain(sys_id).await?,
            None => String::new(),
        };
        let query = if domain.is_empty() {
            format!("{BUSINESS_SERVICES}^{OPERATIONAL}")
        } else {
            format!("{BUSINESS_SERVICES}^u_domain={domain}^{OPERATIONAL}")
        };
        self.choices(CI_SERVICE_PATH, query).await
    }

    /// The `u_domain` of a competence center, which its business services share.
    async fn competence_center_domain(&self, sys_id: &str) -> anyhow::Result<String> {
        if !is_valid_sys_id(sys_id) {
            bail!("competence center sys_id is invalid");
        }
        let body = self
            .get(
                &format!("{COMPETENCE_CENTER_PATH}/{sys_id}"),
                &[("sysparm_fields", "u_domain".to_owned())],
            )
            .await?;
        parse_domain(&body)
    }

    /// Creates a record and returns its number and the stored reference values. Changes are
    /// created through the Change Management API, which applies the change model.
    pub async fn create(&self, request: &CreateRequest) -> anyhow::Result<CreatedTicket> {
        request.kind.ensure_writable()?;
        let path = if request.kind == TicketKind::Change {
            CHANGE_API_PATH.to_owned()
        } else {
            table_path(request.kind)
        };
        let url = self.endpoint(
            &path,
            &[
                ("sysparm_fields", request.response_fields()),
                ("sysparm_display_value", "all".to_owned()),
            ],
        );
        let response = self
            .request(Method::POST, url, "application/json", Some(request.body()))
            .await?;
        let body = response
            .bytes()
            .await
            .context("failed to read service portal response")?;
        parse_create_response(&body, request.kind)
    }

    /// Lists all active assignment groups.
    pub async fn active_groups(&self) -> anyhow::Result<Vec<Choice>> {
        self.choices(GROUP_PATH, "active=true^ORDERBYname".to_owned())
            .await
    }

    /// Finds active users whose name contains `text`.
    pub async fn search_users(&self, text: &str) -> anyhow::Result<Vec<Choice>> {
        let text = text.trim();
        if text.is_empty() || text.contains('^') || text.chars().any(char::is_control) {
            bail!("invalid user search {text:?}");
        }
        let body = self
            .get(
                USER_PATH,
                &[
                    (
                        "sysparm_query",
                        format!("active=true^nameLIKE{text}^ORDERBYname"),
                    ),
                    ("sysparm_fields", "sys_id,name,email".to_owned()),
                    ("sysparm_limit", USER_SEARCH_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_choices(&body)
    }

    /// Loads users (also inactive ones) by sys_id; unknown or unreadable ids are left out.
    pub async fn users_by_ids(&self, ids: &[String]) -> anyhow::Result<Vec<Choice>> {
        if let Some(invalid) = ids.iter().find(|id| !is_valid_sys_id(id)) {
            bail!("user sys_id {invalid:?} is invalid");
        }
        let mut users = Vec::new();
        for chunk in ids.chunks(USER_ID_CHUNK) {
            let body = self
                .get(
                    USER_PATH,
                    &[
                        ("sysparm_query", format!("sys_idIN{}", chunk.join(","))),
                        ("sysparm_fields", "sys_id,name,email".to_owned()),
                        ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                    ],
                )
                .await?;
            users.extend(
                parse_choices(&body)?
                    .into_iter()
                    .filter(|user| chunk.contains(&user.sys_id)),
            );
        }
        Ok(users)
    }

    /// Finds operational configuration items whose name contains `text`.
    pub async fn search_configuration_items(&self, text: &str) -> anyhow::Result<Vec<Choice>> {
        let text = text.trim();
        if text.is_empty() || text.contains('^') || text.chars().any(char::is_control) {
            bail!("invalid configuration item search {text:?}");
        }
        let body = self
            .get(
                CI_PATH,
                &[
                    (
                        "sysparm_query",
                        format!("nameLIKE{text}^operational_status=1^ORDERBYname"),
                    ),
                    ("sysparm_fields", "sys_id,name".to_owned()),
                    ("sysparm_limit", CI_SEARCH_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_choices(&body)
    }

    /// The states a change can move to next, with the conditions of each transition.
    pub async fn next_states(&self, sys_id: &str) -> anyhow::Result<NextStates> {
        ensure_sys_id(TicketKind::Change, sys_id)?;
        let body = self
            .get(&format!("{CHANGE_API_PATH}/{sys_id}/nextstates"), &[])
            .await?;
        parse_next_states(&body)
    }

    /// Moves a change into the transition's target state and checks the stored state.
    pub async fn transition(
        &self,
        sys_id: &str,
        transition: &Transition,
    ) -> anyhow::Result<FieldValue> {
        ensure_sys_id(TicketKind::Change, sys_id)?;
        let url = self.endpoint(&format!("{CHANGE_API_PATH}/{sys_id}"), &[]);
        self.request(
            Method::PATCH,
            url,
            "application/json",
            Some(transition.body()),
        )
        .await?;
        let mut stored = self
            .record_values(TicketKind::Change, sys_id, "state")
            .await?;
        let state = stored.remove("state").unwrap_or_default();
        if state.value != transition.to.value {
            bail!(
                "ServiceNow did not move the change to {} (state is {})",
                transition.to.label(),
                state.display()
            );
        }
        Ok(state)
    }

    /// Sets plain fields (times, plans, close code and notes) in one minimal PATCH and returns
    /// the stored values of these fields.
    pub async fn update_fields(
        &self,
        kind: TicketKind,
        sys_id: &str,
        values: &[(&str, String)],
    ) -> anyhow::Result<BTreeMap<String, FieldValue>> {
        ensure_sys_id(kind, sys_id)?;
        if values.is_empty() {
            bail!("nothing to update");
        }
        let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
        let body: serde_json::Map<String, serde_json::Value> = values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone().into()))
            .collect();
        let body = self
            .patch_record(
                kind,
                sys_id,
                &format!("number,{}", names.join(",")),
                serde_json::Value::Object(body),
            )
            .await?;
        parse_field_values(&body)
    }

    /// Values (`value` and `display_value`) of `fields` of the record `sys_id`.
    pub async fn record_values(
        &self,
        kind: TicketKind,
        sys_id: &str,
        fields: &str,
    ) -> anyhow::Result<BTreeMap<String, FieldValue>> {
        ensure_sys_id(kind, sys_id)?;
        let body = self
            .get(
                &format!("{}/{sys_id}", table_path(kind)),
                &[
                    ("sysparm_fields", fields.to_owned()),
                    ("sysparm_display_value", "all".to_owned()),
                ],
            )
            .await?;
        parse_field_values(&body)
    }

    /// Lists the sys_ids of the groups `user_sys_id` belongs to, sorted.
    pub async fn user_group_ids(&self, user_sys_id: &str) -> anyhow::Result<Vec<String>> {
        if !is_valid_sys_id(user_sys_id) {
            bail!("user sys_id is invalid");
        }
        let body = self
            .get(
                GROUP_MEMBER_PATH,
                &[
                    ("sysparm_query", format!("user={user_sys_id}")),
                    ("sysparm_fields", "group".to_owned()),
                    ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                ],
            )
            .await?;
        let mut groups: Vec<String> = parse_reference_ids(&body, "group")?.into_iter().collect();
        groups.sort();
        Ok(groups)
    }

    /// Lists operational business services.
    pub async fn business_services(&self) -> anyhow::Result<Vec<Choice>> {
        self.choices(SERVICE_PATH, OPERATIONAL.to_owned()).await
    }

    /// Lists operational offerings of the business service `service_sys_id`.
    pub async fn service_offerings(&self, service_sys_id: &str) -> anyhow::Result<Vec<Choice>> {
        if !is_valid_sys_id(service_sys_id) {
            bail!("service sys_id is invalid");
        }
        self.choices(
            OFFERING_PATH,
            format!("parent={service_sys_id}^{OPERATIONAL}"),
        )
        .await
    }

    /// Lists all operational offerings with the sys_id of their parent service.
    pub async fn all_service_offerings(&self) -> anyhow::Result<Vec<OfferingRow>> {
        let body = self
            .get(
                OFFERING_PATH,
                &[
                    ("sysparm_query", OPERATIONAL.to_owned()),
                    ("sysparm_fields", "sys_id,name,parent".to_owned()),
                    ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_offering_rows(&body)
    }

    async fn choices(&self, path: &str, query: String) -> anyhow::Result<Vec<Choice>> {
        let body = self
            .get(
                path,
                &[
                    ("sysparm_query", query),
                    ("sysparm_fields", "sys_id,name".to_owned()),
                    ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_choices(&body)
    }

    /// Lists assignment groups permitted by the field's reference qualifier.
    pub async fn assignment_groups(&self, qualifier: &str) -> anyhow::Result<Vec<Choice>> {
        let body = self
            .get(
                GROUP_PATH,
                &[
                    ("sysparm_query", encoded_query(qualifier, "ORDERBYname")),
                    ("sysparm_fields", "sys_id,name".to_owned()),
                    ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                ],
            )
            .await?;
        parse_choices(&body)
    }

    /// Lists active members of `group_sys_id` permitted by the assignee reference qualifier.
    pub async fn assignable_users(
        &self,
        qualifier: &str,
        group_sys_id: &str,
    ) -> anyhow::Result<Vec<Choice>> {
        if !is_valid_sys_id(group_sys_id) {
            bail!("assignment group sys_id is invalid");
        }
        let body = self
            .get(
                GROUP_MEMBER_PATH,
                &[
                    (
                        "sysparm_query",
                        format!("group={group_sys_id}^user.active=true"),
                    ),
                    ("sysparm_fields", "user".to_owned()),
                    ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                ],
            )
            .await?;
        let mut members: Vec<String> = parse_member_ids(&body)?.into_iter().collect();
        members.sort();
        let qualifier = split_user_qualifier(qualifier);
        for roles in &qualifier.role_clauses {
            members = self.members_with_roles(&members, roles).await?;
        }
        let qualifier = qualifier.rest.as_str();

        let mut users = Vec::new();
        for chunk in members.chunks(USER_ID_CHUNK) {
            let body = self
                .get(
                    USER_PATH,
                    &[
                        (
                            "sysparm_query",
                            encoded_query(
                                qualifier,
                                &format!("sys_idIN{}^ORDERBYname", chunk.join(",")),
                            ),
                        ),
                        ("sysparm_fields", "sys_id,name,email".to_owned()),
                        ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                    ],
                )
                .await?;
            users.extend(
                parse_choices(&body)?
                    .into_iter()
                    .filter(|user| chunk.contains(&user.sys_id)),
            );
        }
        users.sort_by_key(|user| user.name.to_lowercase());
        Ok(users)
    }

    /// Keeps the users of `members` holding at least one of `roles`.
    async fn members_with_roles(
        &self,
        members: &[String],
        roles: &[String],
    ) -> anyhow::Result<Vec<String>> {
        let mut holders = Vec::new();
        for chunk in members.chunks(USER_ID_CHUNK) {
            let body = self
                .get(
                    USER_ROLE_PATH,
                    &[
                        (
                            "sysparm_query",
                            format!(
                                "role.nameIN{}^userIN{}^state=active",
                                roles.join(","),
                                chunk.join(",")
                            ),
                        ),
                        ("sysparm_fields", "user".to_owned()),
                        ("sysparm_limit", CHOICE_LIMIT.to_owned()),
                    ],
                )
                .await?;
            let ids = parse_member_ids(&body)?;
            holders.extend(chunk.iter().filter(|id| ids.contains(*id)).cloned());
        }
        Ok(holders)
    }

    /// Updates only the assignment fields of a record and returns the stored values.
    pub async fn update_assignment(
        &self,
        kind: TicketKind,
        sys_id: &str,
        update: &AssignmentUpdate,
    ) -> anyhow::Result<UpdatedAssignment> {
        ensure_sys_id(kind, sys_id)?;
        if update.is_empty() {
            bail!("no assignment change to apply");
        }
        for target in [&update.assignment_group, &update.assigned_to]
            .into_iter()
            .flatten()
        {
            if !target.sys_id.is_empty() && !is_valid_sys_id(&target.sys_id) {
                bail!("assignment target sys_id is invalid");
            }
        }
        let body = self
            .patch_record(
                kind,
                sys_id,
                "number,assignment_group,assigned_to",
                update.body(),
            )
            .await?;
        let updated = parse_update_response(&body)?;
        updated.verify(update)?;
        Ok(updated)
    }

    /// Updates only the changed watch lists of a record and returns the stored values.
    pub async fn update_watchers(
        &self,
        kind: TicketKind,
        sys_id: &str,
        update: &WatcherUpdate,
    ) -> anyhow::Result<UpdatedWatchers> {
        ensure_sys_id(kind, sys_id)?;
        if update.is_empty() {
            bail!("no watch list change to apply");
        }
        if let Some(change) = update
            .changes
            .iter()
            .find(|change| !kind.editable_watcher_lists().contains(&change.list))
        {
            bail!(
                "the {} of {} cannot be changed",
                change.list.label().to_lowercase(),
                kind.plural()
            );
        }
        let body = self
            .patch_record(
                kind,
                sys_id,
                "number,watch_list,work_notes_list",
                update.body()?,
            )
            .await?;
        let updated = parse_watchers_update(&body)?;
        updated.verify(update)?;
        Ok(updated)
    }

    /// Updates service, offering, and assignment fields in one request and returns the stored values.
    pub async fn update_categorization(
        &self,
        kind: TicketKind,
        sys_id: &str,
        update: &CategorizationUpdate,
    ) -> anyhow::Result<UpdatedCategorization> {
        ensure_sys_id(kind, sys_id)?;
        if update.is_empty() {
            bail!("no categorization change to apply");
        }
        for (field, target) in [
            ("service", &update.service),
            ("service offering", &update.offering),
            ("assignment group", &update.assignment.assignment_group),
        ] {
            if let Some(target) = target
                && !is_valid_sys_id(&target.sys_id)
            {
                bail!("{field} sys_id is invalid");
            }
        }
        if let Some(user) = &update.assignment.assigned_to
            && !user.sys_id.is_empty()
            && !is_valid_sys_id(&user.sys_id)
        {
            bail!("assignee sys_id is invalid");
        }
        if update
            .assignment
            .work_note
            .as_deref()
            .is_none_or(|note| note.trim().is_empty())
        {
            bail!("a work note is required when recategorizing");
        }
        let body = self
            .patch_record(
                kind,
                sys_id,
                "number,business_service,service_offering,assignment_group,assigned_to",
                update.body(),
            )
            .await?;
        parse_categorization_response(&body)
    }

    /// Adds a work note or customer-visible comment to a record.
    pub async fn add_journal(
        &self,
        kind: TicketKind,
        sys_id: &str,
        entry: &JournalEntry,
    ) -> anyhow::Result<()> {
        ensure_sys_id(kind, sys_id)?;
        if entry.text.trim().is_empty() {
            bail!(
                "refusing to send an empty {}",
                entry.kind.label().to_lowercase()
            );
        }
        self.patch_record(kind, sys_id, "number", entry.body())
            .await?;
        Ok(())
    }

    /// Sets the record to Resolved with a resolution code and notes and returns the stored values.
    pub async fn resolve(
        &self,
        kind: TicketKind,
        sys_id: &str,
        resolution: &Resolution,
    ) -> anyhow::Result<ResolvedTicket> {
        ensure_sys_id(kind, sys_id)?;
        if resolution.kind != kind {
            bail!("resolution does not belong to this {}", kind.noun());
        }
        let resolution = Resolution::new(kind, resolution.code.clone(), &resolution.notes)?;
        let fields = match kind.resolution_code_field() {
            Some(field) => format!("number,state,{field}"),
            None => "number,state".to_owned(),
        };
        let body = self
            .patch_record(kind, sys_id, &fields, resolution.body())
            .await?;
        let resolved = parse_resolve_response(&body, kind)?;
        resolved.verify(&resolution)?;
        Ok(resolved)
    }

    /// Links a record to an incident (`TicketKind::incident_field`) and checks the stored value.
    pub async fn link_incident(
        &self,
        kind: TicketKind,
        sys_id: &str,
        incident_sys_id: &str,
    ) -> anyhow::Result<()> {
        let field = kind
            .incident_field()
            .with_context(|| format!("{} records cannot be linked to an incident", kind.noun()))?;
        self.link(kind, sys_id, field, TicketKind::Incident, incident_sys_id)
            .await
    }

    /// Links a UniBe case to a change (`TicketKind::change_field`) and checks the stored value.
    pub async fn link_change(
        &self,
        kind: TicketKind,
        sys_id: &str,
        change_sys_id: &str,
    ) -> anyhow::Result<()> {
        let field = kind
            .change_field()
            .with_context(|| format!("{} records cannot be linked to a change", kind.noun()))?;
        self.link(kind, sys_id, field, TicketKind::Change, change_sys_id)
            .await
    }

    /// Sets the reference `field` of a record to `target_sys_id` and checks the stored value.
    async fn link(
        &self,
        kind: TicketKind,
        sys_id: &str,
        field: &str,
        target: TicketKind,
        target_sys_id: &str,
    ) -> anyhow::Result<()> {
        ensure_sys_id(kind, sys_id)?;
        ensure_sys_id(target, target_sys_id)?;
        let body = self
            .patch_record(
                kind,
                sys_id,
                &format!("number,{field}"),
                serde_json::json!({ field: target_sys_id }),
            )
            .await?;
        let mut result = serde_json::from_slice::<
            ResultEnvelope<serde_json::Map<String, serde_json::Value>>,
        >(&body)
        .context("service portal returned a malformed update response")?
        .result;
        let stored = match result.remove(field) {
            Some(value) => {
                field_value(value).context("service portal returned a malformed update response")?
            }
            None => Default::default(),
        };
        if stored.value != target_sys_id {
            bail!("ServiceNow did not store the {} link", target.noun());
        }
        Ok(())
    }

    /// Records of `kind` linked to the incident `incident_sys_id` (tasks, the case, changes).
    pub async fn linked_to_incident(
        &self,
        kind: TicketKind,
        incident_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let field = kind
            .incident_field()
            .with_context(|| format!("{} records are not linked to incidents", kind.noun()))?;
        self.linked_to(kind, field, TicketKind::Incident, incident_sys_id)
            .await
    }

    /// UniBe cases linked to the change `change_sys_id`.
    pub async fn linked_to_change(
        &self,
        kind: TicketKind,
        change_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let field = kind
            .change_field()
            .with_context(|| format!("{} records are not linked to changes", kind.noun()))?;
        self.linked_to(kind, field, TicketKind::Change, change_sys_id)
            .await
    }

    /// Incidents linked to the problem `problem_sys_id`.
    pub async fn linked_to_problem(
        &self,
        kind: TicketKind,
        problem_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let field = kind
            .problem_field()
            .with_context(|| format!("{} records are not linked to problems", kind.noun()))?;
        self.linked_to(kind, field, TicketKind::Problem, problem_sys_id)
            .await
    }

    /// Tasks of `task_kind` (incident or change tasks) of the parent record `parent_sys_id`.
    pub async fn tasks_of(
        &self,
        task_kind: TicketKind,
        parent_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        let (parent, field) = task_kind
            .parent()
            .with_context(|| format!("{} have no parent record", task_kind.plural()))?;
        self.linked_to(task_kind, field, parent, parent_sys_id)
            .await
    }

    /// Records of `kind` whose reference `field` points to the `target` record `target_sys_id`.
    async fn linked_to(
        &self,
        kind: TicketKind,
        field: &str,
        target: TicketKind,
        target_sys_id: &str,
    ) -> anyhow::Result<Vec<TicketSummary>> {
        ensure_sys_id(target, target_sys_id)?;
        let body = self
            .get(
                &table_path(kind),
                &[
                    (
                        "sysparm_query",
                        format!("{field}={target_sys_id}^ORDERBYnumber"),
                    ),
                    ("sysparm_fields", TICKET_LIST_FIELDS.to_owned()),
                    ("sysparm_limit", RELATED_LIMIT.to_owned()),
                    ("sysparm_display_value", "all".to_owned()),
                ],
            )
            .await?;
        parse_list_response(&body, kind)
    }

    /// The list row of the record `sys_id`.
    pub async fn summary(&self, kind: TicketKind, sys_id: &str) -> anyhow::Result<TicketSummary> {
        ensure_sys_id(kind, sys_id)?;
        let body = self
            .get(
                &table_path(kind),
                &[
                    ("sysparm_query", format!("sys_id={sys_id}")),
                    ("sysparm_fields", TICKET_LIST_FIELDS.to_owned()),
                    ("sysparm_limit", "1".to_owned()),
                    ("sysparm_display_value", "all".to_owned()),
                ],
            )
            .await?;
        parse_list_response(&body, kind)?
            .pop()
            .with_context(|| format!("{} was not found", kind.noun()))
    }

    async fn patch_record(
        &self,
        kind: TicketKind,
        sys_id: &str,
        fields: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<Vec<u8>> {
        kind.ensure_writable()?;
        let url = self.endpoint(
            &format!("{}/{sys_id}", table_path(kind)),
            &[
                ("sysparm_fields", fields.to_owned()),
                ("sysparm_display_value", "all".to_owned()),
            ],
        );
        let response = self
            .request(Method::PATCH, url, "application/json", Some(body))
            .await?;
        let body = response
            .bytes()
            .await
            .context("failed to read service portal response")?;
        Ok(body.to_vec())
    }

    /// Lists attachments of a record.
    pub async fn attachments(
        &self,
        kind: TicketKind,
        sys_id: &str,
    ) -> anyhow::Result<Vec<Attachment>> {
        ensure_sys_id(kind, sys_id)?;
        let body = self
            .get(
                ATTACHMENT_PATH,
                &[
                    (
                        "sysparm_query",
                        format!("table_name={}^table_sys_id={sys_id}", kind.table()),
                    ),
                    ("sysparm_fields", "sys_id,file_name,content_type".to_owned()),
                ],
            )
            .await?;
        let envelope: ResultEnvelope<Vec<Attachment>> = serde_json::from_slice(&body)
            .context("service portal returned a malformed attachment list")?;
        Ok(envelope.result)
    }

    pub async fn attachment_file(&self, sys_id: &str) -> anyhow::Result<Download> {
        if !is_valid_sys_id(sys_id) {
            bail!("attachment sys_id is invalid");
        }
        let response = self
            .send(
                self.endpoint(&format!("{ATTACHMENT_PATH}/{sys_id}/file"), &[]),
                "*/*",
            )
            .await?;
        read_download(response).await
    }

    /// Downloads a URL; portal credentials are only sent to the portal's own origin.
    pub async fn download(&self, url: &Url) -> anyhow::Result<Download> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("unsupported URL scheme {}", url.scheme());
        }
        let response = if url.origin() == self.base_url.origin() {
            self.send(url.clone(), "*/*").await?
        } else {
            let response = self
                .send_logged(
                    Channel::Anonymous,
                    self.anonymous.get(url.clone()),
                    Method::GET,
                    url,
                )
                .await
                .with_context(|| {
                    format!("request to {} failed", url.host_str().unwrap_or("host"))
                })?;
            if !response.status().is_success() {
                bail!(
                    "{} returned {}",
                    url.host_str().unwrap_or("host"),
                    response.status()
                );
            }
            response
        };
        read_download(response).await
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> anyhow::Result<Vec<u8>> {
        let response = self
            .send(self.endpoint(path, query), "application/json")
            .await?;
        let body = response
            .bytes()
            .await
            .context("failed to read service portal response")?;
        Ok(body.to_vec())
    }

    fn endpoint(&self, path: &str, query: &[(&str, String)]) -> Url {
        let mut endpoint = self.base_url.clone();
        endpoint.set_path(path);
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        if !query.is_empty() {
            endpoint.query_pairs_mut().extend_pairs(query);
        }
        endpoint
    }

    async fn send(&self, url: Url, accept: &'static str) -> anyhow::Result<Response> {
        self.request(Method::GET, url, accept, None).await
    }

    async fn send_logged(
        &self,
        channel: Channel,
        request: RequestBuilder,
        method: Method,
        url: &Url,
    ) -> reqwest::Result<Response> {
        match &self.debug {
            Some(debug) => {
                debug
                    .send(
                        channel,
                        request,
                        &method,
                        url,
                        url.origin() != self.base_url.origin(),
                    )
                    .await
            }
            None => request.send().await,
        }
    }

    /// Sends a request that may safely be repeated; when it is rejected, drops the session
    /// cookies of its channel (see [`SessionJar`]) and sends it once more.
    async fn send_renewing(
        &self,
        channel: Channel,
        method: Method,
        url: &Url,
        build: impl Fn() -> RequestBuilder,
    ) -> reqwest::Result<Response> {
        let response = self
            .send_logged(channel, build(), method.clone(), url)
            .await?;
        if !is_rejection(response.status()) {
            return Ok(response);
        }
        match channel {
            Channel::Rest => self.session.reset(),
            Channel::Bus => self.bus_session.reset(),
            Channel::Anonymous => return Ok(response),
        }
        self.send_logged(channel, build(), method, url).await
    }

    async fn request(
        &self,
        method: Method,
        url: Url,
        accept: &'static str,
        json: Option<serde_json::Value>,
    ) -> anyhow::Result<Response> {
        let is_write = method != Method::GET;
        if is_write {
            self.ensure_supported()?;
        }
        let refused = if method == Method::POST {
            "the new record"
        } else {
            "the update"
        };
        let build = || {
            let request = self
                .client
                .request(method.clone(), url.clone())
                .header(ACCEPT, accept);
            match &json {
                Some(json) => request.json(json),
                None => request,
            }
        };
        // Writes are never sent twice.
        let response = if is_write {
            self.send_logged(Channel::Rest, build(), method.clone(), &url)
                .await
        } else {
            self.send_renewing(Channel::Rest, method.clone(), &url, build)
                .await
        }
        .context("request to service portal failed")?;

        let status = response.status();
        if is_write && (status.is_client_error() || status.is_server_error()) {
            let body = response.bytes().await.unwrap_or_default();
            match error_message(&body) {
                Some(message) => bail!("ServiceNow refused {refused} ({status}): {message}"),
                None => bail!("ServiceNow refused {refused} ({status})"),
            }
        }
        check_status(response).await
    }
}

fn is_rejection(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

/// Turns rejected sessions, redirects, and other non-success statuses into errors.
async fn check_status(response: Response) -> anyhow::Result<Response> {
    match response.status() {
        status if is_rejection(status) => Err(SessionRejected {
            status,
            path: response.url().path().to_owned(),
        }
        .into()),
        status if status.is_redirection() => bail!("session was redirected (expired?)"),
        status if !status.is_success() => {
            let path = response.url().path().to_owned();
            let body = response.bytes().await.unwrap_or_default();
            match error_message(&body) {
                Some(message) => {
                    bail!("service portal returned {status} for {path}: {message}")
                }
                None => bail!("service portal returned {status} for {path}"),
            }
        }
        _ => Ok(response),
    }
}

/// `assigned_to=<user>^ORassignment_groupIN<groups>`, plus each of `watch_fields` containing
/// the user; the user terms are only included when asked (once across group chunks). Watchers
/// added by e-mail address are not matched.
pub fn assignee_clause(
    user_sys_id: &str,
    group_ids: &[String],
    include_user: bool,
    watch_fields: &[&str],
) -> String {
    let mut assignee = Vec::new();
    if include_user {
        assignee.push(format!("assigned_to={user_sys_id}"));
    }
    if !group_ids.is_empty() {
        assignee.push(format!("assignment_groupIN{}", group_ids.join(",")));
    }
    if include_user {
        assignee.extend(
            watch_fields
                .iter()
                .map(|field| format!("{field}LIKE{user_sys_id}")),
        );
    }
    assignee.join("^OR")
}

fn table_path(kind: TicketKind) -> String {
    format!("{TABLE_PATH}/{}", kind.table())
}

fn list_fields(kind: TicketKind) -> &'static str {
    match kind {
        TicketKind::Outage => OUTAGE_LIST_FIELDS,
        _ => TICKET_LIST_FIELDS,
    }
}

fn parse_user_groups(body: &[u8]) -> anyhow::Result<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum GroupId {
        Id(String),
        Reference { value: String },
    }

    #[derive(Deserialize)]
    struct Membership {
        group: GroupId,
    }

    let response: ResultEnvelope<Vec<Membership>> = serde_json::from_slice(body)
        .context("service portal returned malformed group memberships")?;
    response
        .result
        .into_iter()
        .map(|membership| {
            let id = match membership.group {
                GroupId::Id(id) | GroupId::Reference { value: id } => id,
            };
            if !is_valid_sys_id(&id) {
                bail!("group membership contains an invalid group sys_id");
            }
            Ok(id)
        })
        .collect()
}

/// Reads `result` as field values (`sysparm_display_value=all` objects or plain strings).
fn parse_field_values(body: &[u8]) -> anyhow::Result<BTreeMap<String, FieldValue>> {
    let result =
        serde_json::from_slice::<ResultEnvelope<serde_json::Map<String, serde_json::Value>>>(body)
            .context("service portal returned a malformed record")?
            .result;
    result
        .into_iter()
        .map(|(name, value)| Ok((name, field_value(value)?)))
        .collect::<Result<_, serde_json::Error>>()
        .context("service portal returned malformed field values")
}

fn ensure_sys_id(kind: TicketKind, sys_id: &str) -> anyhow::Result<()> {
    if !is_valid_sys_id(sys_id) {
        bail!("{} sys_id is invalid", kind.noun());
    }
    Ok(())
}

/// Reads `result.u_domain` (a choice value such as `id`) of a competence center.
fn parse_domain(body: &[u8]) -> anyhow::Result<String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).context("failed to parse competence center")?;
    let domain = value
        .pointer("/result/u_domain")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim();
    if domain.contains('^') || domain.chars().any(char::is_control) {
        bail!("competence center domain {domain:?} is invalid");
    }
    Ok(domain.to_owned())
}

/// Extracts `error.message` and `error.detail` from a ServiceNow error response.
fn error_message(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    let parts: Vec<&str> = ["message", "detail"]
        .iter()
        .filter_map(|key| error.get(*key)?.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect();
    (!parts.is_empty()).then(|| {
        parts
            .join(": ")
            .chars()
            .filter(|c| !c.is_control())
            .collect()
    })
}

async fn read_download(mut response: Response) -> anyhow::Result<Download> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES as u64)
    {
        bail!(
            "file is larger than {} MB",
            MAX_DOWNLOAD_BYTES / 1024 / 1024
        );
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("failed to download file")? {
        if bytes.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
            bail!(
                "file is larger than {} MB",
                MAX_DOWNLOAD_BYTES / 1024 / 1024
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Download {
        bytes,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mockito::{Matcher, Server};

    use reqwest::Url;

    use super::{CURRENT_USER_PATH, CurrentUser, ServiceNowClient, SourceKind};
    use crate::assignment::{AssignmentUpdate, Target};
    use crate::categorization::CategorizationUpdate;
    use crate::creation::parse_create_form;
    use crate::creation::tests::{CHANGE_FORM, INCIDENT_FORM, change_draft, id, incident_draft};
    use crate::credentials::LoginProfile;
    use crate::http_debug::HttpDebug;
    use crate::instance::{self, Compatibility};
    use crate::journal::{JournalEntry, JournalKind};
    use crate::query::ListQuery;
    use crate::resolution::{FieldChoice, Resolution};
    use crate::saved_lists::{ListEntry, SavedList};
    use crate::ticket::{ListRequest, TicketKind};

    fn client(server: &Server) -> ServiceNowClient {
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        ServiceNowClient::new(&profile).unwrap()
    }

    #[tokio::test]
    async fn queue_candidates_page_through_personal_and_group_tickets() {
        const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const GROUP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let mut server = Server::new_async().await;
        let page: Vec<_> = (0..100)
            .map(|number| serde_json::json!({"number": format!("INC{number:03}")}))
            .collect();
        let first = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    format!(
                        "active=true^assigned_to={ME}^ORassignment_groupIN{GROUP}^ORDERBYsys_updated_on^ORDERBYsys_id"
                    ),
                ),
                Matcher::UrlEncoded("sysparm_limit".into(), "100".into()),
                Matcher::UrlEncoded("sysparm_offset".into(), "0".into()),
            ]))
            .with_body(serde_json::json!({"result":page}).to_string())
            .create_async()
            .await;
        let second = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "100".into()))
            .with_body(r#"{"result":[{"number":"INC100"}]}"#)
            .create_async()
            .await;
        let tickets = client(&server)
            .queue_candidates(TicketKind::Incident, &[GROUP.to_owned()], ME)
            .await
            .unwrap();
        assert_eq!(tickets.len(), 101);
        assert_eq!(tickets.last().unwrap().number, "INC100");
        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn queue_candidates_include_personal_tickets_without_groups() {
        const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut server = Server::new_async().await;
        let personal = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                format!("active=true^assigned_to={ME}^ORDERBYsys_updated_on^ORDERBYsys_id"),
            ))
            .with_body(r#"{"result":[{"number":"INC1"}]}"#)
            .create_async()
            .await;
        assert_eq!(
            client(&server)
                .queue_candidates(TicketKind::Incident, &[], ME)
                .await
                .unwrap()
                .len(),
            1
        );
        personal.assert_async().await;
    }

    #[tokio::test]
    async fn queue_candidates_refuse_incomplete_pages() {
        const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut server = Server::new_async().await;
        let page: Vec<_> = (0..100)
            .map(|number| serde_json::json!({"number": format!("INC{number:03}")}))
            .collect();
        let first = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "0".into()))
            .with_body(serde_json::json!({"result":page}).to_string())
            .create_async()
            .await;
        let failed = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "100".into()))
            .with_status(500)
            .create_async()
            .await;
        assert!(
            client(&server)
                .queue_candidates(TicketKind::Incident, &[], ME)
                .await
                .is_err()
        );
        first.assert_async().await;
        failed.assert_async().await;
    }

    #[tokio::test]
    async fn refuses_to_change_problems_without_sending_a_request() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let client = client(&server);
        let sys_id = "0123456789abcdef0123456789abcdef";
        let error = client
            .update_fields(TicketKind::Problem, sys_id, &[("work_notes", "x".into())])
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("problems are read-only"),
            "{error}"
        );
        patch.assert_async().await;
    }

    async fn checked_client(server: &mut Server, page: &str) -> ServiceNowClient {
        server
            .mock("GET", "/login.do")
            .with_header("content-type", "text/html")
            .with_body(page)
            .create_async()
            .await;
        let mut client = client(server);
        client.check_instance().await;
        client
    }

    #[tokio::test]
    async fn refuses_writes_on_unsupported_portal_builds_but_still_reads() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let user = server
            .mock("GET", CURRENT_USER_PATH)
            .with_body(r#"{"result":{"user_name":"ann"}}"#)
            .create_async()
            .await;
        let client = checked_client(
            &mut server,
            r#"<script>var g_builddate = "01-01-2030_0000";</script>"#,
        )
        .await;
        assert_eq!(
            client.compatibility(),
            Some(&Compatibility::Unsupported("01-01-2030_0000".to_owned()))
        );
        let error = client
            .update_fields(TicketKind::Incident, &id(1), &[("work_notes", "x".into())])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("01-01-2030_0000"), "{error}");
        assert!(client.ensure_supported().is_err());
        assert_eq!(client.current_user().await.unwrap().name(), "ann");
        patch.assert_async().await;
        user.assert_async().await;
    }

    #[tokio::test]
    async fn supported_builds_allow_writes_and_missing_builds_do_not() {
        let mut server = Server::new_async().await;
        let page = format!(
            "<script>var g_builddate = \"{}\";</script>",
            instance::SUPPORTED_BUILDS[0]
        );
        let client = checked_client(&mut server, &page).await;
        assert!(client.compatibility().unwrap().is_supported());
        client.ensure_supported().unwrap();

        let mut server = Server::new_async().await;
        let client = checked_client(&mut server, "<html></html>").await;
        assert!(matches!(
            client.compatibility(),
            Some(Compatibility::Unknown(_))
        ));
        assert!(client.ensure_supported().is_err());
    }

    #[tokio::test]
    async fn loads_all_active_user_groups_without_truncating_memberships() {
        let mut server = Server::new_async().await;
        let page: Vec<_> = (0..100)
            .map(|index| serde_json::json!({"group": format!("group{index:03}")}))
            .collect();
        let first = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "user=user1^group.active=true^ORDERBYsys_id".into(),
                ),
                Matcher::UrlEncoded("sysparm_limit".into(), "100".into()),
                Matcher::UrlEncoded("sysparm_offset".into(), "0".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "false".into()),
            ]))
            .with_body(serde_json::json!({"result": page}).to_string())
            .create_async()
            .await;
        let second = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "100".into()))
            .with_body(r#"{"result":[{"group":{"value":"group099","display_value":"Desk"}},{"group":"group100"}]}"#)
            .create_async()
            .await;
        let groups = client(&server).user_groups("user1").await.unwrap();
        assert_eq!(groups.len(), 101);
        assert_eq!(groups.first().unwrap(), "group000");
        assert_eq!(groups.last().unwrap(), "group100");
        first.assert_async().await;
        second.assert_async().await;
    }

    #[test]
    fn rejects_malformed_or_unsafe_group_memberships() {
        for body in [
            &br#"{"result":{}}"#[..],
            &br#"{"result":[{"group":{}}]}"#[..],
            &br#"{"result":[{"group":"bad^ORsys_id!=x"}]}"#[..],
        ] {
            assert!(super::parse_user_groups(body).is_err());
        }
    }

    #[tokio::test]
    async fn merges_newest_group_tickets_across_id_chunks() {
        let mut server = Server::new_async().await;
        let groups: Vec<_> = (0..101).map(|index| format!("group{index:03}")).collect();
        let mut requests = Vec::new();
        for (chunk, response) in [
            (
                &groups[..100],
                r#"{"result":[{"number":"INC009"},{"number":"INC007"}]}"#,
            ),
            (
                &groups[100..],
                r#"{"result":[{"number":"INC010"},{"number":"INC009"}]}"#,
            ),
        ] {
            requests.push(
                server
                    .mock("GET", "/api/now/v2/table/incident")
                    .match_query(Matcher::AllOf(vec![
                        Matcher::UrlEncoded(
                            "sysparm_query".into(),
                            format!(
                                "active=true^assignment_groupIN{}^assigned_to!=user1^ORassigned_toISEMPTY^ORDERBYDESCnumber",
                                chunk.join(",")
                            ),
                        ),
                        Matcher::UrlEncoded("sysparm_limit".into(), "2".into()),
                    ]))
                    .with_body(response)
                    .create_async()
                    .await,
            );
        }
        let client = client(&server);
        let tickets = client
            .group_assignments(TicketKind::Incident, &groups, "user1", 2)
            .await
            .unwrap();
        assert_eq!(
            tickets
                .iter()
                .map(|ticket| ticket.number.as_str())
                .collect::<Vec<_>>(),
            ["INC010", "INC009"]
        );
        assert!(
            client
                .group_assignments(TicketKind::Incident, &[], "user1", 20)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .group_assignments(TicketKind::Incident, &groups, "bad^id", 20)
                .await
                .is_err()
        );
        assert!(
            client
                .group_assignments(TicketKind::Incident, &["bad^id".into()], "user1", 20)
                .await
                .is_err()
        );
        for request in requests {
            request.assert_async().await;
        }
    }

    #[tokio::test]
    async fn watches_tickets_of_user_and_groups() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/incident_task")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "active=true^assigned_to=user1^ORassignment_groupINgroup1,group2^ORwatch_listLIKEuser1^ORDERBYDESCsys_updated_on".into(),
                ),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .with_body(r#"{"result":[{"number":"TASK1"}]}"#)
            .create_async()
            .await;
        let tickets = client(&server)
            .watched(
                TicketKind::IncidentTask,
                &["group1".into(), "group2".into()],
                "user1",
                true,
                100,
            )
            .await
            .unwrap();
        assert_eq!(tickets[0].number, "TASK1");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn exchanges_message_bus_batches_and_binds_session() {
        let mut server = Server::new_async().await;
        let bus = server
            .mock("POST", "/amb")
            .match_header("x-usertoken", "token")
            .match_body(Matcher::Json(
                serde_json::json!([{"channel": "/meta/connect"}]),
            ))
            .with_header("set-cookie", "BAYEUX_BROWSER=bus; Path=/")
            .with_body(r#"[{"channel":"/meta/connect","successful":true}]"#)
            .create_async()
            .await;
        let rest = server
            .mock("GET", "/api/now/ui/user/current_user")
            .match_header("cookie", "glide_user_activity=activity")
            .with_body(r#"{"result":{"user_name":"me"}}"#)
            .create_async()
            .await;
        let setup = server
            .mock("POST", "/amb_session_setup.do")
            .match_header("x-cometd-sessionid", "c1")
            .with_body(r#"{"bind":true,"glide.session.status":"session.logged.in"}"#)
            .create_async()
            .await;
        // A rejected bus request is repeated once without the bus session cookies.
        let rejected = server
            .mock("POST", "/amb")
            .match_header("cookie", Matcher::Regex("BAYEUX_BROWSER=bus".into()))
            .match_body(Matcher::Json(serde_json::json!([])))
            .with_status(401)
            .create_async()
            .await;
        let rejected_fresh = server
            .mock("POST", "/amb")
            .match_header("cookie", "glide_user_activity=activity")
            .match_body(Matcher::Json(serde_json::json!([])))
            .with_status(401)
            .create_async()
            .await;
        let client = client(&server);
        let replies = client
            .amb_exchange(&serde_json::json!([{"channel": "/meta/connect"}]))
            .await
            .unwrap();
        assert_eq!(replies[0]["successful"], true);
        // Bus cookies must not leak into REST requests (ServiceNow answers those with 401).
        client.current_user().await.unwrap();
        rest.assert_async().await;
        assert_eq!(
            client.amb_session_setup("c1").await.unwrap(),
            "session.logged.in"
        );
        let error = client
            .amb_exchange(&serde_json::json!([]))
            .await
            .unwrap_err();
        assert!(super::is_session_rejected(&error));
        bus.assert_async().await;
        setup.assert_async().await;
        rejected.assert_async().await;
        rejected_fresh.assert_async().await;
    }

    #[tokio::test]
    async fn renews_a_rejected_session_once_for_reads_but_not_for_writes() {
        let mut server = Server::new_async().await;
        let sys_id = "0123456789abcdef0123456789abcdef";
        server
            .mock("GET", "/api/now/ui/user/current_user")
            .with_header("set-cookie", "JSESSIONID=stale; Path=/")
            .with_body(r#"{"result":{"user_name":"me"}}"#)
            .create_async()
            .await;
        let stale = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .match_header("cookie", Matcher::Regex("JSESSIONID=stale".into()))
            .with_status(401)
            .expect(1)
            .create_async()
            .await;
        let fresh = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .match_header("cookie", "glide_user_activity=activity")
            .with_header("set-cookie", "JSESSIONID=new; Path=/")
            .with_body(r#"{"result":[]}"#)
            .expect(1)
            .create_async()
            .await;
        let client = client(&server);
        client.current_user().await.unwrap();
        client.get("/api/now/v2/table/incident", &[]).await.unwrap();
        stale.assert_async().await;
        fresh.assert_async().await;

        let patch = server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/incident/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .with_status(401)
            .expect(1)
            .create_async()
            .await;
        assert!(
            client
                .update_fields(TicketKind::Incident, sys_id, &[("work_notes", "x".into())])
                .await
                .is_err()
        );
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn reports_sessions_rejected_again_after_renewal() {
        let mut server = Server::new_async().await;
        let rejected = server
            .mock("GET", "/api/now/v2/table/incident")
            .with_status(403)
            .expect(2)
            .create_async()
            .await;
        let error = client(&server)
            .get("/api/now/v2/table/incident", &[])
            .await
            .unwrap_err();
        assert!(super::is_session_rejected(&error));
        assert!(format!("{error:#}").contains("403 Forbidden for /api/now/v2/table/incident"));
        rejected.assert_async().await;
    }

    #[tokio::test]
    async fn lists_incidents_with_reference_query_and_credentials() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_header("x-usertoken", "token")
            .match_header("cookie", "glide_user_activity=activity")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "ORDERBYDESCnumber".into()),
                Matcher::UrlEncoded("sysparm_limit".into(), "5".into()),
                Matcher::UrlEncoded("sysparm_offset".into(), "10".into()),
                Matcher::UrlEncoded(
                    "sysparm_fields".into(),
                    "number,short_description,state,priority,assignment_group,assigned_to,sys_id,u_customer_reply_pending,caller_id,u_affected_user,opened_by,sys_created_by,u_affected_user_email,u_affected_user_name,sys_updated_on,sys_updated_by".into(),
                ),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .with_body(r#"{"result":[{"number":{"display_value":"INC002","value":"INC002"},"short_description":{"display_value":"Second","value":"Second"},"state":{"display_value":"New","value":"1"},"priority":{"display_value":"2 - High","value":"2"},"assignment_group":{"display_value":"","value":""},"assigned_to":{"display_value":"Jane Doe","value":"0123456789abcdef0123456789abcdef","link":"https://x/api/now/table/sys_user/0123456789abcdef0123456789abcdef"},"sys_id":{"display_value":"abc","value":"abc"},"u_customer_reply_pending":{"display_value":"true","value":"true"},"sys_updated_on":{"display_value":"01.02.2026 09:00:00","value":"2026-02-01 08:00:00"},"sys_updated_by":{"display_value":"jane","value":"jane"}}]}"#)
            .create_async()
            .await;

        let incidents = client(&server)
            .list(
                TicketKind::Incident,
                &ListQuery::default(),
                ListRequest::new(5, 10).unwrap(),
            )
            .await
            .unwrap();

        let incident = &incidents[0];
        assert_eq!(incident.number, "INC002");
        assert_eq!(incident.state, "New");
        assert_eq!(
            incident.assigned_to.as_ref().unwrap().display_value,
            "Jane Doe"
        );
        assert!(incident.assignment_group.is_none());
        assert_eq!(incident.tracking.state_value, "1");
        assert!(incident.tracking.reply_pending);
        assert_eq!(incident.tracking.sys_id, "abc");
        assert_eq!(incident.tracking.updated_on, "2026-02-01 08:00:00");
        assert_eq!(incident.tracking.updated_by, "jane");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn watches_current_and_open_ended_outages_without_assignment_fields() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/cmdb_ci_outage")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "end>=javascript:gs.nowDateTime()^ORendISEMPTY^ORDERBYDESCnumber".into(),
                ),
                Matcher::UrlEncoded(
                    "sysparm_fields".into(),
                    "number,short_description,cmdb_ci,begin,end,duration,type,sys_id,sys_updated_on,sys_updated_by".into(),
                ),
                Matcher::UrlEncoded("sysparm_limit".into(), "5".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .with_body(
                r#"{"result":[{"number":{"value":"OUT0001072","display_value":"OUT0001072"},
                    "short_description":{"value":"Mail unavailable","display_value":"Mail unavailable"},
                    "cmdb_ci":{"value":"0123456789abcdef0123456789abcdef","display_value":"Exchange",
                    "link":"https://x/api/now/table/cmdb_ci/0123456789abcdef0123456789abcdef"},
                    "begin":{"value":"2026-12-04 12:27:57","display_value":"04.12.2026 13:27:57"},
                    "end":{"value":"","display_value":""},
                    "duration":{"value":"1970-01-02 00:00:04","display_value":"4 Seconds"},
                    "type":{"value":"unplanned","display_value":"Unplanned"},
                    "sys_id":{"value":"0123456789abcdef0123456789abcdef","display_value":"0123456789abcdef0123456789abcdef"},
                    "sys_updated_on":{"value":"2026-12-04 12:27:57","display_value":"04.12.2026 13:27:57"},
                    "sys_updated_by":{"value":"portal.user","display_value":"portal.user"}}]}"#,
            )
            .create_async()
            .await;

        let outages = client(&server)
            .watched(
                TicketKind::Outage,
                &[],
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                true,
                5,
            )
            .await
            .unwrap();

        assert_eq!(outages[0].number, "OUT0001072");
        assert_eq!(outages[0].outage.outage_type, "Unplanned");
        assert_eq!(outages[0].outage.begin, "04.12.2026 13:27:57");
        assert_eq!(
            outages[0].cmdb_ci.as_ref().unwrap().display_value,
            "Exchange"
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn loads_my_lists_and_filters_shared_task_by_kind() {
        let mut server = Server::new_async().await;
        let lists = server
            .mock("GET", "/api/now/v2/table/sys_ux_my_list")
            .match_header("x-usertoken", "token")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "sys_created_by=test.user^ORDERBYsys_id".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .with_body(r#"{"result":[{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"title":{"value":"Assigned"},"table":{"value":"task"},"condition":{"value":"active=true^assigned_toDYNAMICabc^GROUPBYsys_class_name"},"fixed_query":{"value":""},"active":{"value":"true"}}]}"#)
            .create_async()
            .await;
        let page = server
            .mock("GET", "/api/now/v2/table/task")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "active=true^assigned_toDYNAMICabc^ORDERBYsys_class_name^ORDERBYDESCnumber^ORDERBYsys_id"
                        .into(),
                ),
                Matcher::UrlEncoded("sysparm_offset".into(), "50".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .with_body(r#"{"result":[{"sys_class_name":{"value":"incident","display_value":"Incident"},"number":{"value":"INC0001","display_value":"INC0001"},"short_description":{"value":"Assigned","display_value":"Assigned"}},{"sys_class_name":{"value":"sn_customerservice_unibe_case","display_value":"UniBe Case"},"number":{"value":"UniBe0001","display_value":"UniBe0001"},"short_description":{"value":"Case","display_value":"Case"}}]}"#)
            .create_async()
            .await;

        let client = client(&server);
        let saved = client.my_lists("test.user").await.unwrap();
        assert_eq!(saved.len(), 1);
        let rows = client
            .saved_list(
                &saved[0],
                SourceKind::Mixed,
                &ListQuery::default(),
                false,
                ListRequest::new(50, 50).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rows[0].summary.number, "INC0001");
        assert_eq!(rows[0].kind, TicketKind::Incident);
        assert_eq!(rows[1].kind, TicketKind::UniBeCase);
        lists.assert_async().await;
        page.assert_async().await;
    }

    #[tokio::test]
    async fn my_lists_are_sorted_by_title_after_loading() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/sys_ux_my_list")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[{"sys_id":"00000000000000000000000000000001","title":"zebra","table":"incident","condition":""},{"sys_id":"00000000000000000000000000000002","title":"Alpha","table":"incident","condition":""}]}"#)
            .create_async()
            .await;
        let lists = client(&server).my_lists("test.user").await.unwrap();
        assert_eq!(
            lists
                .iter()
                .map(|list| list.title.as_str())
                .collect::<Vec<_>>(),
            ["Alpha", "zebra"]
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn generic_saved_list_uses_metadata_and_reads_details() {
        let mut server = Server::new_async().await;
        let metadata = server.mock("GET", "/api/now/ui/meta/sysapproval_approver")
            .with_body(r#"{"result":{"columns":{"sys_id":{"cansort":true,"filterable":true},"state":{"cansort":true,"filterable":true,"cangroup":true},"sysapproval":{"cansort":true,"filterable":true}}}}"#)
            .expect(2)
            .create_async().await;
        let page = server.mock("GET", "/api/now/v2/table/sysapproval_approver")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "state=requested^ORDERBYstate^ORDERBYsys_id".into()),
                Matcher::UrlEncoded("sysparm_fields".into(), "sys_id,state,sysapproval".into()),
            ]))
            .with_body(r#"{"result":[{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"state":{"value":"requested","display_value":"Requested"},"sysapproval":{"value":"12345678901234567890123456789012","display_value":"CHG001"}}]}"#)
            .create_async().await;
        let detail = server.mock("GET", "/api/now/v2/table/sysapproval_approver/0123456789abcdef0123456789abcdef")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"sys_id":{"value":"0123456789abcdef0123456789abcdef"},"state":{"value":"requested","display_value":"Requested"},"comments":{"value":"Details","display_value":"Details"}}}"#)
            .create_async().await;
        let client = client(&server);
        let saved = SavedList {
            sys_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            title: "Approvals".into(),
            table: "sysapproval_approver".into(),
            condition: "state=requested^GROUPBYstate".into(),
            fixed_query: String::new(),
        };
        let entries = client
            .saved_entries(
                &saved,
                SourceKind::Generic,
                &ListQuery::default(),
                false,
                ListRequest::new(50, 0).unwrap(),
            )
            .await
            .unwrap();
        let ListEntry::Generic(record) = &entries[0] else {
            panic!("expected generic record")
        };
        assert_eq!(record.description(), "CHG001");
        assert_eq!(record.groups[0].display, "Requested");
        assert_eq!(
            client
                .generic_detail(&record.table, &record.sys_id)
                .await
                .unwrap()
                .values["comments"],
            "Details"
        );
        assert!(
            client
                .generic_detail("../incident", &record.sys_id)
                .await
                .is_err()
        );
        assert!(
            client
                .saved_entries(
                    &saved,
                    SourceKind::Generic,
                    &ListQuery::active(),
                    false,
                    ListRequest::new(50, 0).unwrap()
                )
                .await
                .is_err()
        );
        metadata.assert_async().await;
        page.assert_async().await;
        detail.assert_async().await;
    }

    #[tokio::test]
    async fn mixed_saved_list_includes_unknown_task_classes() {
        let mut server = Server::new_async().await;
        let page = server.mock("GET", "/api/now/v2/table/task")
            .match_query(Matcher::UrlEncoded("sysparm_query".into(), "active=true^ORDERBYDESCnumber^ORDERBYsys_id".into()))
            .with_body(r#"{"result":[{"sys_class_name":"incident","sys_id":"0123456789abcdef0123456789abcdef","number":"INC001"},{"sys_class_name":"u_id_task","sys_id":"1234567890abcdef1234567890abcdef","number":"IDTASK001"}]}"#)
            .create_async().await;
        let saved = SavedList {
            sys_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            title: "All tasks".into(),
            table: "task".into(),
            condition: "active=true".into(),
            fixed_query: String::new(),
        };
        let rows = client(&server)
            .saved_entries(
                &saved,
                SourceKind::Mixed,
                &ListQuery::default(),
                false,
                ListRequest::new(50, 0).unwrap(),
            )
            .await
            .unwrap();
        assert!(matches!(&rows[0], ListEntry::Ticket(row) if row.kind == TicketKind::Incident));
        assert!(
            matches!(&rows[1], ListEntry::Generic(row) if row.table == "u_id_task" && row.label() == "IDTASK001")
        );
        page.assert_async().await;
    }

    #[tokio::test]
    async fn grouped_generic_lists_keep_group_identity_across_pages() {
        let mut server = Server::new_async().await;
        let metadata = server.mock("GET", "/api/now/ui/meta/sysapproval_approver")
            .with_body(r#"{"result":{"columns":{"sys_id":{"cansort":true},"state":{"cansort":true,"cangroup":true}}}}"#)
            .expect(2).create_async().await;
        let first = server.mock("GET", "/api/now/v2/table/sysapproval_approver")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "0".into()))
            .with_body(r#"{"result":[{"sys_id":"0123456789abcdef0123456789abcdef","state":{"value":"requested","display_value":"Requested"}}]}"#)
            .create_async().await;
        let second = server.mock("GET", "/api/now/v2/table/sysapproval_approver")
            .match_query(Matcher::UrlEncoded("sysparm_offset".into(), "1".into()))
            .with_body(r#"{"result":[{"sys_id":"1234567890abcdef1234567890abcdef","state":{"value":"requested","display_value":"Requested"}}]}"#)
            .create_async().await;
        let saved = SavedList {
            sys_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            title: "Grouped".into(),
            table: "sysapproval_approver".into(),
            condition: "GROUPBYstate".into(),
            fixed_query: String::new(),
        };
        let client = client(&server);
        let first_page = client
            .saved_entries(
                &saved,
                SourceKind::Generic,
                &ListQuery::default(),
                false,
                ListRequest::new(1, 0).unwrap(),
            )
            .await
            .unwrap();
        let second_page = client
            .saved_entries(
                &saved,
                SourceKind::Generic,
                &ListQuery::default(),
                false,
                ListRequest::new(1, 1).unwrap(),
            )
            .await
            .unwrap();
        assert!(
            crate::ticket::group_heading(second_page[0].groups(), Some(first_page[0].groups()))
                .is_none()
        );
        metadata.assert_async().await;
        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn generic_saved_list_refuses_unstable_paging() {
        let mut server = Server::new_async().await;
        let metadata = server
            .mock("GET", "/api/now/ui/meta/sysapproval_approver")
            .with_body(r#"{"result":{"columns":{"sys_id":{"cansort":false}}}}"#)
            .create_async()
            .await;
        let page = server
            .mock("GET", "/api/now/v2/table/sysapproval_approver")
            .expect(0)
            .create_async()
            .await;
        let saved = SavedList {
            sys_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            title: "Approvals".into(),
            table: "sysapproval_approver".into(),
            condition: String::new(),
            fixed_query: String::new(),
        };
        let error = client(&server)
            .saved_entries(
                &saved,
                SourceKind::Generic,
                &ListQuery::default(),
                false,
                ListRequest::new(50, 0).unwrap(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cannot be paged safely"));
        metadata.assert_async().await;
        page.assert_async().await;
    }

    #[tokio::test]
    async fn shows_exact_incident_with_detail_fields() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "number=INC001".into()),
                Matcher::UrlEncoded("sysparm_limit".into(), "2".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
                Matcher::Regex("u_description_html".into()),
            ]))
            .with_body(r#"{"result":[{"number":"INC001","short_description":"Broken","state":"New","priority":"1 - Critical","u_description_html":"<p>Hi</p>"}]}"#)
            .create_async()
            .await;

        let incident = client(&server)
            .ticket(TicketKind::Incident, "INC001")
            .await
            .unwrap();

        assert_eq!(incident.u_description_html, "<p>Hi</p>");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn loads_activity_from_portal_ticket_page() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/sp/page")
            .match_header("x-usertoken", "token")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("id".into(), "ticket".into()),
                Matcher::UrlEncoded("table".into(), "incident".into()),
                Matcher::UrlEncoded("sys_id".into(), "abc123".into()),
            ]))
            .with_body(r#"{"result":{"widgets":[{"stream":{"sys_id":"abc123","entries":[{"element":"comments","sys_created_on":"2026-12-10 14:25:32","name":"Caller","value":"Hi"}]}}]}}"#)
            .create_async()
            .await;
        let client = client(&server);

        let activity = client
            .activity(TicketKind::Incident, "abc123")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].author, "Caller");
        assert!(
            client
                .activity(TicketKind::Incident, "a^ORx")
                .await
                .is_err()
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn reports_rejected_redirected_and_failed_requests() {
        for (status, expected) in [
            (401, "rejected"),
            (403, "rejected"),
            (302, "redirected"),
            (503, "503"),
        ] {
            let mut server = Server::new_async().await;
            server
                .mock("GET", "/api/now/v2/table/incident")
                .match_query(Matcher::Any)
                .with_status(status)
                .with_header("location", "https://example.invalid/")
                .create_async()
                .await;

            let error = client(&server)
                .ticket(TicketKind::Incident, "INC001")
                .await
                .unwrap_err();

            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn lists_attachments_and_downloads_files() {
        let mut server = Server::new_async().await;
        let list = server
            .mock("GET", "/api/now/v1/attachment")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "table_name=incident^table_sys_id=abc123".into(),
            ))
            .with_body(
                r#"{"result":[
                    {"sys_id":"def456","file_name":"shot.png","content_type":"image/png"},
                    {"sys_id":"ghi789","file_name":"report.pdf","content_type":"application/pdf"}
                ]}"#,
            )
            .create_async()
            .await;
        let file = server
            .mock("GET", "/api/now/v1/attachment/def456/file")
            .match_header("x-usertoken", "token")
            .with_header("content-type", "image/png")
            .with_body("png-bytes")
            .create_async()
            .await;
        let client = client(&server);

        let attachments = client
            .attachments(TicketKind::Incident, "abc123")
            .await
            .unwrap();
        let download = client
            .attachment_file(&attachments[0].sys_id)
            .await
            .unwrap();

        assert_eq!(attachments[0].file_name, "shot.png");
        assert_eq!(attachments[1].file_name, "report.pdf");
        assert_eq!(download.bytes, b"png-bytes");
        assert_eq!(download.content_type.as_deref(), Some("image/png"));
        assert!(
            client
                .attachments(TicketKind::Incident, "a^ORx")
                .await
                .is_err()
        );
        list.assert_async().await;
        file.assert_async().await;
    }

    #[tokio::test]
    async fn sends_credentials_only_to_portal_origin() {
        let mut portal = Server::new_async().await;
        let mut other = Server::new_async().await;
        let portal_mock = portal
            .mock("GET", "/img.png")
            .match_header("x-usertoken", "token")
            .with_body("a")
            .create_async()
            .await;
        let other_mock = other
            .mock("GET", "/img.png")
            .match_header("x-usertoken", Matcher::Missing)
            .match_header("cookie", Matcher::Missing)
            .with_body("b")
            .create_async()
            .await;
        let client = client(&portal);

        let url = |server: &Server| Url::parse(&format!("{}/img.png", server.url())).unwrap();
        assert_eq!(client.download(&url(&portal)).await.unwrap().bytes, b"a");
        assert_eq!(client.download(&url(&other)).await.unwrap().bytes, b"b");
        portal_mock.assert_async().await;
        other_mock.assert_async().await;
    }

    #[tokio::test]
    async fn rejects_oversized_downloads() {
        let mut server = Server::new_async().await;
        server
            .mock("GET", "/big.png")
            .with_body(vec![0u8; super::MAX_DOWNLOAD_BYTES + 1])
            .create_async()
            .await;

        let url = Url::parse(&format!("{}/big.png", server.url())).unwrap();
        let error = client(&server).download(&url).await.err().unwrap();

        assert!(error.to_string().contains("larger than"), "{error}");
    }

    #[test]
    fn name_prefers_display_name_and_falls_back_to_user_name() {
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_name":"jdoe","user_display_name":"Jane Doe"}"#).unwrap();
        assert_eq!(user.name(), "Jane Doe");

        let user: CurrentUser = serde_json::from_str(r#"{"user_name":"jdoe"}"#).unwrap();
        assert_eq!(user.name(), "jdoe");
    }

    #[tokio::test]
    async fn loads_assignment_form_and_qualified_groups() {
        let mut server = Server::new_async().await;
        let form = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("id".into(), "form".into()),
                Matcher::UrlEncoded("table".into(), "incident".into()),
                Matcher::UrlEncoded("sys_id".into(), "abc123".into()),
            ]))
            .with_body(r#"{"result":{"f":{"table":"incident","sys_id":"abc123","display_value":"INC001","_fields":{"assignment_group":{"value":"grp1","displayValue":"Desk","ed":{"qualifier":"active=true"}},"assigned_to":{"value":""}}}}}"#)
            .create_async()
            .await;
        let groups = server
            .mock("GET", "/api/now/v2/table/sys_user_group")
            .match_header("x-usertoken", "token")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "active=true^ORDERBYname".into()),
                Matcher::UrlEncoded("sysparm_fields".into(), "sys_id,name".into()),
            ]))
            .with_body(r#"{"result":[{"sys_id":"grp1","name":"Desk"}]}"#)
            .create_async()
            .await;
        let client = client(&server);

        let form_data = client
            .assignment_form(TicketKind::Incident, "abc123")
            .await
            .unwrap();
        let choices = client
            .assignment_groups(&form_data.assignment_group.qualifier)
            .await
            .unwrap();

        assert_eq!(form_data.assignment_group.display(), "Desk");
        assert_eq!(choices[0].name, "Desk");
        assert!(
            client
                .assignment_form(TicketKind::Incident, "a^ORb")
                .await
                .is_err()
        );
        form.assert_async().await;
        groups.assert_async().await;
    }

    #[tokio::test]
    async fn lists_qualified_members_of_group_only() {
        let mut server = Server::new_async().await;
        let members = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "group=grp1^user.active=true".into(),
            ))
            .with_body(
                r#"{"result":[{"user":{"value":"u2"}},{"user":{"value":"u1"}},{"user":{"value":"u3"}}]}"#,
            )
            .create_async()
            .await;
        let roles = server
            .mock("GET", "/api/now/v2/table/sys_user_has_role")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "role.nameINitil,agent^userINu1,u2,u3^state=active".into(),
            ))
            .with_body(r#"{"result":[{"user":{"value":"u1"}},{"user":{"value":"u2"}},{"user":{"value":"u1"}}]}"#)
            .create_async()
            .await;
        let users = server
            .mock("GET", "/api/now/v2/table/sys_user")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "active=true^sys_idINu1,u2^ORDERBYname".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"u2","name":"bob"},{"sys_id":"u9","name":"Intruder"},{"sys_id":"u1","name":"Ada","email":"ada@x.invalid"}]}"#)
            .create_async()
            .await;
        let client = client(&server);

        let result = client
            .assignable_users("roles=itil^ORroles=agent^active=true", "grp1")
            .await
            .unwrap();

        let ids: Vec<_> = result.iter().map(|user| user.sys_id.as_str()).collect();
        assert_eq!(ids, ["u1", "u2"]);
        assert!(client.assignable_users("", "x^y").await.is_err());
        members.assert_async().await;
        roles.assert_async().await;
        users.assert_async().await;
    }

    #[tokio::test]
    async fn failed_reads_report_path_and_servicenow_message() {
        let mut server = Server::new_async().await;
        server
            .mock("GET", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_status(400)
            .with_body(r#"{"error":{"message":"Pagination not supported","detail":"too long"}}"#)
            .create_async()
            .await;

        let error = client(&server)
            .list(
                TicketKind::Incident,
                &ListQuery::default(),
                ListRequest::new(5, 0).unwrap(),
            )
            .await
            .unwrap_err()
            .to_string();

        assert!(
            error.contains("400 Bad Request for /api/now/v2/table/incident"),
            "{error}"
        );
        assert!(error.contains("Pagination not supported"), "{error}");
    }

    #[tokio::test]
    async fn lists_groups_of_user() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "user=u1".into()),
                Matcher::UrlEncoded("sysparm_fields".into(), "group".into()),
            ]))
            .with_body(
                r#"{"result":[{"group":{"value":"g2"}},{"group":"g1"},{"group":{"value":"x^y"}}]}"#,
            )
            .create_async()
            .await;
        let client = client(&server);

        assert_eq!(client.user_group_ids("u1").await.unwrap(), ["g1", "g2"]);
        assert!(client.user_group_ids("u1^ORx").await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn lists_operational_services_and_offerings_of_service() {
        let mut server = Server::new_async().await;
        let services = server
            .mock("GET", "/api/now/v2/table/cmdb_ci_service_business")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
                ),
                Matcher::UrlEncoded("sysparm_fields".into(), "sys_id,name".into()),
            ]))
            .with_body(r#"{"result":[{"sys_id":"svc1","name":"Cloud platforms"}]}"#)
            .create_async()
            .await;
        let offerings = server
            .mock("GET", "/api/now/v2/table/service_offering")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "parent=svc1^operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"so1","name":"Microsoft Azure"}]}"#)
            .create_async()
            .await;
        let client = client(&server);

        assert_eq!(
            client.business_services().await.unwrap()[0].name,
            "Cloud platforms"
        );
        assert_eq!(
            client.service_offerings("svc1").await.unwrap()[0].sys_id,
            "so1"
        );
        assert!(client.service_offerings("svc1^ORx").await.is_err());
        services.assert_async().await;
        offerings.assert_async().await;
    }

    #[tokio::test]
    async fn patches_categorization_fields_with_work_note_in_one_request() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/sn_customerservice_unibe_case/abc123")
            .match_query(Matcher::UrlEncoded(
                "sysparm_fields".into(),
                "number,business_service,service_offering,assignment_group,assigned_to".into(),
            ))
            .match_body(Matcher::Json(serde_json::json!({
                "business_service": "svc2",
                "service_offering": "so2",
                "assignment_group": "grp1",
                "work_notes": "Recategorized"
            })))
            .with_body(r#"{"result":{"number":"UniBe001","business_service":{"value":"svc2","display_value":"Cloud"},"service_offering":{"value":"so2","display_value":"Azure"},"assignment_group":{"value":"grp9","display_value":"Reset"},"assigned_to":""}}"#)
            .expect(1)
            .create_async()
            .await;
        let target = |sys_id: &str| Target {
            sys_id: sys_id.into(),
            label: sys_id.into(),
        };
        let update = CategorizationUpdate {
            service: Some(target("svc2")),
            offering: Some(target("so2")),
            assignment: AssignmentUpdate {
                assignment_group: Some(target("grp1")),
                work_note: Some("Recategorized".into()),
                ..AssignmentUpdate::default()
            },
            ..CategorizationUpdate::default()
        };
        let client = client(&server);

        let updated = client
            .update_categorization(TicketKind::UniBeCase, "abc123", &update)
            .await
            .unwrap();

        assert_eq!(updated.service_offering.display(), "Azure");
        assert_eq!(updated.differences(&update).len(), 1);
        for invalid in [
            CategorizationUpdate {
                assignment: AssignmentUpdate {
                    work_note: None,
                    ..update.assignment.clone()
                },
                ..update.clone()
            },
            CategorizationUpdate {
                offering: Some(Target::unassigned()),
                ..update.clone()
            },
            CategorizationUpdate::default(),
        ] {
            assert!(
                client
                    .update_categorization(TicketKind::UniBeCase, "abc123", &invalid)
                    .await
                    .is_err()
            );
        }
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn patches_only_assignment_fields_and_verifies_result() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_header("x-usertoken", "token")
            .match_header("cookie", "glide_user_activity=activity")
            .match_header("content-type", "application/json")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
                Matcher::UrlEncoded(
                    "sysparm_fields".into(),
                    "number,assignment_group,assigned_to".into(),
                ),
            ]))
            .match_body(Matcher::Json(
                serde_json::json!({"assignment_group": "grp2", "assigned_to": "", "work_notes": "Moving incident to Systeme"}),
            ))
            .with_body(r#"{"result":{"number":"INC001","assignment_group":{"value":"grp2","display_value":"Systeme"},"assigned_to":{"value":"","display_value":""}}}"#)
            .create_async()
            .await;
        let update = AssignmentUpdate {
            assignment_group: Some(Target {
                sys_id: "grp2".into(),
                label: "Systeme".into(),
            }),
            assigned_to: Some(Target::unassigned()),
            work_note: Some("Moving incident to Systeme".into()),
        };
        let client = client(&server);

        let updated = client
            .update_assignment(TicketKind::Incident, "abc123", &update)
            .await
            .unwrap();

        assert_eq!(updated.assignment_group.display(), "Systeme");
        assert_eq!(updated.assigned_to.display(), "Unassigned");
        assert!(
            client
                .update_assignment(TicketKind::Incident, "a^b", &update)
                .await
                .is_err()
        );
        assert!(
            client
                .update_assignment(TicketKind::Incident, "abc123", &AssignmentUpdate::default())
                .await
                .is_err()
        );
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn reports_rejected_and_unapplied_updates() {
        let update = AssignmentUpdate {
            assigned_to: Some(Target {
                sys_id: "u1".into(),
                label: "Ada".into(),
            }),
            ..AssignmentUpdate::default()
        };
        for (status, body, expected) in [
            (
                403,
                r#"{"error":{"message":"Operation Failed","detail":"ACL denied"},"status":"failure"}"#,
                "refused the update (403 Forbidden): Operation Failed: ACL denied",
            ),
            (400, "{}", "refused the update (400"),
            (200, r#"{"result":{"assigned_to":""}}"#, "did not apply"),
        ] {
            let mut server = Server::new_async().await;
            server
                .mock("PATCH", "/api/now/v2/table/incident/abc123")
                .match_query(Matcher::Any)
                .with_status(status)
                .with_body(body)
                .create_async()
                .await;

            let error = client(&server)
                .update_assignment(TicketKind::Incident, "abc123", &update)
                .await
                .unwrap_err();

            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn current_user_exposes_sys_id() {
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_sys_id":"abc123","user_name":"jdoe"}"#).unwrap();
        assert_eq!(user.user_sys_id.as_deref(), Some("abc123"));
    }

    #[tokio::test]
    async fn patches_only_the_journal_field() {
        let mut server = Server::new_async().await;
        let mut mocks = Vec::new();
        for (field, kind) in [
            ("work_notes", JournalKind::WorkNote),
            ("comments", JournalKind::Comment),
        ] {
            mocks.push(
                server
                    .mock("PATCH", "/api/now/v2/table/incident/abc123")
                    .match_header("x-usertoken", "token")
                    .match_query(Matcher::UrlEncoded(
                        "sysparm_fields".into(),
                        "number".into(),
                    ))
                    .match_body(Matcher::Json(
                        serde_json::json!({ field: "Line 1\nLine 2" }),
                    ))
                    .with_body(r#"{"result":{"number":"INC001"}}"#)
                    .create_async()
                    .await,
            );
            let entry = JournalEntry::new(kind, "Line 1\nLine 2\n").unwrap();
            client(&server)
                .add_journal(TicketKind::Incident, "abc123", &entry)
                .await
                .unwrap();
            assert!(
                client(&server)
                    .add_journal(TicketKind::Incident, "a^b", &entry)
                    .await
                    .is_err()
            );
        }
        for mock in mocks {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn logs_reply_status_without_credentials_or_text() {
        let mut server = Server::new_async().await;
        let sys_id = "0123456789abcdef0123456789abcdef";
        server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::Any)
            .with_status(401)
            .create_async()
            .await;
        server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/sn_customerservice_unibe_case/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(
                serde_json::json!({"comments":"private reply"}),
            ))
            .with_status(403)
            .with_body(r#"{"error":{"message":"ACL denied"}}"#)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let log_file = dir.path().join("http.log");
        let mut client = client(&server);
        client.debug = Some(Arc::new(HttpDebug::open(&log_file).unwrap()));
        assert!(
            client
                .get(
                    "/api/now/v2/table/sn_customerservice_unibe_case",
                    &[("sysparm_query", "private query".into())]
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("session was rejected")
        );
        let reply = JournalEntry::new(JournalKind::Comment, "private reply").unwrap();
        assert!(
            client
                .add_journal(TicketKind::UniBeCase, sys_id, &reply)
                .await
                .unwrap_err()
                .to_string()
                .contains("403 Forbidden")
        );
        let log = std::fs::read_to_string(log_file).unwrap();
        assert_eq!(
            crate::http_debug::without_prefix(&log),
            "rest GET /api/now/v2/table/sn_customerservice_unibe_case request\n\
                 rest GET /api/now/v2/table/sn_customerservice_unibe_case 401 Unauthorized\n\
                 rest GET /api/now/v2/table/sn_customerservice_unibe_case request\n\
                 rest GET /api/now/v2/table/sn_customerservice_unibe_case 401 Unauthorized\n\
                 rest PATCH /api/now/v2/table/sn_customerservice_unibe_case/{sys_id} request\n\
                 rest PATCH /api/now/v2/table/sn_customerservice_unibe_case/{sys_id} 403 Forbidden\n"
        );
        for secret in ["token", "activity", "private", sys_id] {
            assert!(!log.contains(secret), "{secret} appeared in debug log");
        }
    }

    #[tokio::test]
    async fn resolves_with_code_and_notes_and_verifies_result() {
        let resolution = Resolution::new(
            TicketKind::Incident,
            FieldChoice {
                value: "Known error".into(),
                label: "Known Error".into(),
            },
            "Restarted the service",
        )
        .unwrap();
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_fields".into(), "number,state,close_code".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .match_body(Matcher::Json(serde_json::json!({
                "state": "6",
                "close_code": "Known error",
                "close_notes": "Restarted the service"
            })))
            .with_body(r#"{"result":{"number":"INC001","state":{"value":"6","display_value":"Resolved"},"close_code":{"value":"Known error","display_value":"Known Error"}}}"#)
            .create_async()
            .await;

        let resolved = client(&server)
            .resolve(TicketKind::Incident, "abc123", &resolution)
            .await
            .unwrap();

        assert_eq!(resolved.number, "INC001");
        patch.assert_async().await;

        let mut server = Server::new_async().await;
        server
            .mock("PATCH", "/api/now/v2/table/incident/abc123")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"state":{"value":"2","display_value":"In Progress"}}}"#)
            .create_async()
            .await;
        let error = client(&server)
            .resolve(TicketKind::Incident, "abc123", &resolution)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("In Progress"), "{error}");
    }

    #[tokio::test]
    async fn loads_resolution_codes_from_form_page() {
        let mut server = Server::new_async().await;
        server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::UrlEncoded("id".into(), "form".into()))
            .with_body(r#"{"result":{"f":{"table":"incident","sys_id":"abc123","display_value":"INC001","_fields":{"state":{"value":"2","choices":[{"label":"Resolved","value":"6"}]},"close_code":{"value":"","choices":[{"label":"-- None --","value":""},{"label":"Duplicate","value":"Duplicate"}]}}}}}"#)
            .create_async()
            .await;

        let form = client(&server)
            .resolution_form(TicketKind::Incident, "abc123")
            .await
            .unwrap();

        assert_eq!(form.code.choices.len(), 1);
        assert!(form.ensure_resolvable().is_ok());
    }

    #[tokio::test]
    async fn resolves_unibe_case_on_its_table_with_resolution_code() {
        const CASE_FORM: &str = r#"{"result":{"f":{"table":"sn_customerservice_unibe_case","sys_id":"abc123","display_value":"UniBe001","_fields":{"state":{"value":"10","choices":[{"label":"Resolved","value":"6"}]},"resolution_code":{"value":"","choices":[{"label":"Solved","value":"Solved"}]}}}}}"#;
        let mut server = Server::new_async().await;
        let form_page = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("id".into(), "form".into()),
                Matcher::UrlEncoded("table".into(), "sn_customerservice_unibe_case".into()),
            ]))
            .with_body(CASE_FORM)
            .create_async()
            .await;
        let patch = server
            .mock("PATCH", "/api/now/v2/table/sn_customerservice_unibe_case/abc123")
            .match_query(Matcher::UrlEncoded(
                "sysparm_fields".into(),
                "number,state,resolution_code".into(),
            ))
            .match_body(Matcher::Json(serde_json::json!({
                "state": "6",
                "resolution_code": "Solved",
                "close_notes": "Done"
            })))
            .with_body(r#"{"result":{"number":"UniBe001","state":{"value":"6","display_value":"Resolved"},"resolution_code":{"value":"Solved","display_value":"Solved"}}}"#)
            .create_async()
            .await;
        let client = client(&server);

        let form = client
            .resolution_form(TicketKind::UniBeCase, "abc123")
            .await
            .unwrap();
        let resolution = Resolution::new(
            TicketKind::UniBeCase,
            form.find_code("solved").unwrap().clone(),
            "Done",
        )
        .unwrap();
        let resolved = client
            .resolve(TicketKind::UniBeCase, "abc123", &resolution)
            .await
            .unwrap();

        assert_eq!(form.number, "UniBe001");
        assert_eq!(resolved.code.display_value, "Solved");
        form_page.assert_async().await;
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn shows_unibe_case_from_its_table() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "number=UniBe001".into(),
            ))
            .with_body(r#"{"result":[]}"#)
            .create_async()
            .await;

        let error = client(&server)
            .ticket(TicketKind::UniBeCase, "UniBe001")
            .await
            .unwrap_err();

        assert_eq!(error.to_string(), "UniBe case UniBe001 was not found");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn lists_with_encoded_filter_query() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/v2/table/sn_customerservice_unibe_case")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "active=true^123TEXTQUERY321=printer^ORDERBYstate".into(),
                ),
                Matcher::UrlEncoded("sysparm_limit".into(), "50".into()),
                Matcher::UrlEncoded("sysparm_offset".into(), "0".into()),
                Matcher::UrlEncoded("sysparm_suppress_pagination_header".into(), "true".into()),
            ]))
            .with_body(
                r#"{"result":[{"number":"UniBe001","assigned_to":{"display_value":"Ada"}}]}"#,
            )
            .create_async()
            .await;
        let query = crate::query::ListQuery {
            search: Some("printer".into()),
            sort: crate::query::Sort {
                column: crate::query::Column::State,
                descending: false,
            },
            ..ListQuery::active()
        };

        let cases = client(&server)
            .list(
                TicketKind::UniBeCase,
                &query,
                ListRequest::new(50, 0).unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(cases[0].assigned_to.as_ref().unwrap().display_value, "Ada");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn loads_state_choices_from_the_new_record_form() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/sp/page")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("id".into(), "form".into()),
                Matcher::UrlEncoded("table".into(), "sn_customerservice_unibe_case".into()),
                Matcher::UrlEncoded("sys_id".into(), "-1".into()),
            ]))
            .with_body(r#"{"result":{"containers":[{"widget":{"data":{"f":{"table":"sn_customerservice_unibe_case","_fields":{"state":{"value":"1","choices":[{"label":"New","value":"1"},{"label":"Open","value":"10"},{"label":"-- None --","value":""}]}}}}}}]}}"#)
            .create_async()
            .await;

        let states = client(&server)
            .state_choices(TicketKind::UniBeCase)
            .await
            .unwrap();

        let values: Vec<&str> = states.iter().map(|state| state.value.as_str()).collect();
        assert_eq!(&values[..2], ["1", "10"]);
        assert!(
            values.contains(&"20"),
            "known states are appended: {values:?}"
        );
        assert_eq!(values.iter().filter(|value| **value == "1").count(), 1);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn loads_active_groups_and_searches_users() {
        let mut server = Server::new_async().await;
        let groups = server
            .mock("GET", "/api/now/v2/table/sys_user_group")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "active=true^ORDERBYname".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"g1","name":"Desk"}]}"#)
            .create_async()
            .await;
        let users = server
            .mock("GET", "/api/now/v2/table/sys_user")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded(
                    "sysparm_query".into(),
                    "active=true^nameLIKEada^ORDERBYname".into(),
                ),
                Matcher::UrlEncoded("sysparm_limit".into(), "50".into()),
            ]))
            .with_body(r#"{"result":[{"sys_id":"u1","name":"Ada","email":"ada@x.invalid"}]}"#)
            .create_async()
            .await;
        let client = client(&server);

        assert_eq!(client.active_groups().await.unwrap()[0].name, "Desk");
        assert_eq!(client.search_users(" ada ").await.unwrap()[0].sys_id, "u1");
        assert!(client.search_users("a^ORactive=false").await.is_err());
        groups.assert_async().await;
        users.assert_async().await;
    }

    #[tokio::test]
    async fn create_services_are_filtered_by_the_competence_center_domain() {
        let mut server = Server::new_async().await;
        let center = server
            .mock(
                "GET",
                format!("/api/now/v2/table/u_competence_center/{}", id(2)).as_str(),
            )
            .match_query(Matcher::UrlEncoded(
                "sysparm_fields".into(),
                "u_domain".into(),
            ))
            .with_body(r#"{"result":{"u_domain":"pers"}}"#)
            .create_async()
            .await;
        let filtered = server
            .mock("GET", "/api/now/v2/table/cmdb_ci_service")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "service_classification=Business Service^u_domain=pers^operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"svc1","name":"Services PERS"}]}"#)
            .create_async()
            .await;
        let all = server
            .mock("GET", "/api/now/v2/table/cmdb_ci_service")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "service_classification=Business Service^operational_status=1^nameISNOTEMPTY^ORDERBYname".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"svc2","name":"Arbeitsplatz"}]}"#)
            .create_async()
            .await;
        let client = client(&server);

        let services = client.create_services(Some(&id(2))).await.unwrap();
        assert_eq!(services[0].name, "Services PERS");
        let services = client.create_services(None).await.unwrap();
        assert_eq!(services[0].name, "Arbeitsplatz");
        assert!(client.create_services(Some("x'")).await.is_err());
        center.assert_async().await;
        filtered.assert_async().await;
        all.assert_async().await;
    }

    const NEXT_STATES: &str = r#"{"result":{"available_states":["0","3"],
        "state_label":{"0":"Review","3":"Closed","4":"Canceled"},
        "state_transitions":[[{"from_state":"0","to_state":"3","transition_available":false,
            "conditions":[{"passed":false,"condition":{"name":"Mandatory Close Code and Close Notes"}}]}],
            [{"from_state":"0","to_state":"4","transition_available":true,"conditions":[]}]]}}"#;

    #[tokio::test]
    async fn loads_next_states_and_transitions_with_read_back() {
        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let states = server
            .mock(
                "GET",
                format!("/api/sn_chg_rest/v1/change/{sys_id}/nextstates").as_str(),
            )
            .match_header("x-usertoken", "token")
            .with_body(NEXT_STATES)
            .create_async()
            .await;
        let client = client(&server);
        let next = client.next_states(&sys_id).await.unwrap();
        states.assert_async().await;
        assert_eq!(next.current_label(), "Review");
        let cancel = next.find("canceled").unwrap().clone();
        assert!(cancel.available);
        assert!(!next.find("3").unwrap().available);

        let patch = server
            .mock(
                "PATCH",
                format!("/api/sn_chg_rest/v1/change/{sys_id}").as_str(),
            )
            .match_body(Matcher::Json(serde_json::json!({"state": "canceled"})))
            .with_body(r#"{"result":{}}"#)
            .create_async()
            .await;
        let read_back = server
            .mock(
                "GET",
                format!("/api/now/v2/table/change_request/{sys_id}").as_str(),
            )
            .match_query(Matcher::UrlEncoded("sysparm_fields".into(), "state".into()))
            .with_body(r#"{"result":{"state":{"value":"4","display_value":"Canceled"}}}"#)
            .create_async()
            .await;
        let state = client.transition(&sys_id, &cancel).await.unwrap();
        patch.assert_async().await;
        read_back.assert_async().await;
        assert_eq!(state.display(), "Canceled");

        server.reset();
        let _patch = server
            .mock(
                "PATCH",
                format!("/api/sn_chg_rest/v1/change/{sys_id}").as_str(),
            )
            .with_body(r#"{"result":{}}"#)
            .create_async()
            .await;
        let _read_back = server
            .mock(
                "GET",
                format!("/api/now/v2/table/change_request/{sys_id}").as_str(),
            )
            .match_query(Matcher::Any)
            .with_body(r#"{"result":{"state":{"value":"0","display_value":"Review"}}}"#)
            .create_async()
            .await;
        let error = client.transition(&sys_id, &cancel).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("state is Review"),
            "{error:#}"
        );
        assert!(client.next_states("not-an-id").await.is_err());
    }

    #[tokio::test]
    async fn updates_only_the_given_change_fields() {
        let mut server = Server::new_async().await;
        let sys_id = id(1);
        let patch = server
            .mock("PATCH", format!("/api/now/v2/table/change_request/{sys_id}").as_str())
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_fields".into(), "number,work_start".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
            ]))
            .match_body(Matcher::Json(
                serde_json::json!({"work_start": "2026-12-23 08:00:00"}),
            ))
            .with_body(
                r#"{"result":{"number":{"value":"CHG1","display_value":"CHG1"},
                "work_start":{"value":"2026-12-23 08:00:00","display_value":"23.12.2026 09:00:00"}}}"#,
            )
            .create_async()
            .await;
        let stored = client(&server)
            .update_fields(
                TicketKind::Change,
                &sys_id,
                &[("work_start", "2026-12-23 08:00:00".to_owned())],
            )
            .await
            .unwrap();
        patch.assert_async().await;
        assert_eq!(stored["work_start"].value, "2026-12-23 08:00:00");
        assert_eq!(stored["work_start"].display(), "23.12.2026 09:00:00");
    }

    #[tokio::test]
    async fn searches_operational_configuration_items() {
        let mut server = Server::new_async().await;
        let search = server
            .mock("GET", "/api/now/v2/table/cmdb_ci")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "nameLIKEweb^operational_status=1^ORDERBYname".into(),
            ))
            .with_body(format!(
                r#"{{"result":[{{"sys_id":"{}","name":"web01"}}]}}"#,
                id(3)
            ))
            .create_async()
            .await;
        let client = client(&server);
        let items = client.search_configuration_items(" web ").await.unwrap();
        search.assert_async().await;
        assert_eq!(items.len(), 1);
        assert!(client.search_configuration_items("a^b").await.is_err());
    }

    #[tokio::test]
    async fn creates_changes_through_the_change_api_and_links_cases() {
        let mut server = Server::new_async().await;
        let form = parse_create_form(CHANGE_FORM.as_bytes(), TicketKind::Change).unwrap();
        let request = change_draft().request(&form).unwrap();
        let created = server
            .mock("POST", "/api/sn_chg_rest/v1/change")
            .match_query(Matcher::UrlEncoded(
                "sysparm_display_value".into(),
                "all".into(),
            ))
            .match_body(Matcher::PartialJson(serde_json::json!({
                "type": "emergency",
                "cmdb_ci": id(3),
            })))
            .with_body(format!(
                r#"{{"result":{{"sys_id":{{"value":"{}","display_value":"{}"}},
                "number":{{"value":"CHG0030042","display_value":"CHG0030042"}},
                "type":{{"value":"emergency","display_value":"Emergency"}}}}}}"#,
                id(9),
                id(9)
            ))
            .create_async()
            .await;
        let client = client(&server);
        let ticket = client.create(&request).await.unwrap();
        created.assert_async().await;
        assert_eq!(ticket.number, "CHG0030042");
        assert_eq!(ticket.sys_id, id(9));

        let case = id(2);
        let link = server
            .mock(
                "PATCH",
                format!("/api/now/v2/table/sn_customerservice_unibe_case/{case}").as_str(),
            )
            .match_query(Matcher::UrlEncoded(
                "sysparm_fields".into(),
                "number,change".into(),
            ))
            .match_body(Matcher::Json(serde_json::json!({"change": id(9)})))
            .with_body(format!(
                r#"{{"result":{{"change":{{"value":"{}","display_value":"CHG0030042"}}}}}}"#,
                id(9)
            ))
            .create_async()
            .await;
        client
            .link_change(TicketKind::UniBeCase, &case, &id(9))
            .await
            .unwrap();
        link.assert_async().await;
        assert!(
            client
                .link_change(TicketKind::Incident, &case, &id(9))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn create_posts_fields_defaults_and_caller_and_reports_refusals() {
        let mut server = Server::new_async().await;
        let form = parse_create_form(INCIDENT_FORM.as_bytes(), TicketKind::Incident).unwrap();
        let request = incident_draft().request(&form).unwrap();
        let created = server
            .mock("POST", "/api/now/v2/table/incident")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_display_value".into(), "all".into()),
                Matcher::UrlEncoded(
                    "sysparm_fields".into(),
                    "sys_id,number,u_affected_user,contact_type,u_competence_center,business_service,service_offering,assignment_group".into(),
                ),
            ]))
            .match_header("x-usertoken", "token")
            .match_header("content-type", "application/json")
            .match_body(Matcher::Json(serde_json::json!({
                "short_description": "Printer broken",
                "u_description_html": "<p>It jams.</p>\n",
                "u_affected_user": id(1),
                "caller_id": id(1),
                "contact_type": "phone",
                "u_competence_center": id(2),
                "business_service": id(4),
                "service_offering": id(5),
                "assignment_group": id(6),
                "impact": "3",
            })))
            .with_status(201)
            .with_body(format!(
                r#"{{"result":{{"sys_id":"{}","number":"INC0000042","assignment_group":{{"value":"{}","display_value":"Other"}}}}}}"#,
                id(9),
                id(7)
            ))
            .create_async()
            .await;
        let ticket = client(&server).create(&request).await.unwrap();
        created.assert_async().await;
        assert_eq!(ticket.number, "INC0000042");
        assert_eq!(
            ticket.differences(&request),
            vec!["Assignment group: requested Desk, stored Other".to_owned()]
        );

        server.reset();
        let _refused = server
            .mock("POST", "/api/now/v2/table/incident")
            .match_query(Matcher::Any)
            .with_status(403)
            .with_body(r#"{"error":{"message":"Operation Failed","detail":"ACL denied"}}"#)
            .create_async()
            .await;
        let error = client(&server).create(&request).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("refused the new record (403 Forbidden)"),
            "{error:#}"
        );
    }
}
