use std::io::{IsTerminal, Write, stdout};
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Args;
use crossterm::{
    cursor::MoveTo,
    execute,
    terminal::{Clear, ClearType},
};

use super::row::{ColumnArgs, compact, shorten, width};
use spc_core::attention::{self, Attention};
use spc_core::client::{CurrentUser, ServiceNowClient};
use spc_core::columns::{self, ColumnSet, ListColumn};
use spc_core::credentials::KeyringCredentialStore;
use spc_core::images::is_valid_sys_id;
use spc_core::query::{Column, Filter, ListQuery, MultiFilter, Selection};
use spc_core::seen::Seen;
use spc_core::ticket::{ListRequest, TicketKind, TicketSummary};

const LIST_LIMIT: u32 = 20;
const DEFAULT_WIDTH: usize = 80;
const MIN_COLUMN_WIDTH: usize = 36;
const SEPARATOR: &str = " │ ";

#[derive(Debug)]
struct Assignments {
    user: CurrentUser,
    incidents: Vec<TicketSummary>,
    cases: Vec<TicketSummary>,
    group_incidents: Vec<TicketSummary>,
    group_cases: Vec<TicketSummary>,
    tasks: Vec<TicketSummary>,
    group_tasks: Vec<TicketSummary>,
    changes: Vec<TicketSummary>,
    group_changes: Vec<TicketSummary>,
    change_tasks: Vec<TicketSummary>,
    group_change_tasks: Vec<TicketSummary>,
    /// Incidents and cases (yours or your groups') with an unanswered customer reply; loaded
    /// separately so replies beyond the list limits are not missed.
    replies: Vec<(TicketKind, TicketSummary)>,
    /// Filled by [`Assignments::mark_attention`]; the state column shows the reason instead.
    attention: Vec<(TicketKind, TicketSummary)>,
}

impl Assignments {
    /// Collects the tickets needing attention: every reply first, then new and updated tickets
    /// from the lists already loaded (no extra requests).
    fn mark_attention(&mut self, seen: &Seen) {
        let context = attention::Context {
            seen,
            user_name: self.user.user_name.as_deref(),
            user_sys_id: self.user.user_sys_id.as_deref(),
        };
        let lists = [
            (TicketKind::Incident, &self.incidents),
            (TicketKind::UniBeCase, &self.cases),
            (TicketKind::Incident, &self.group_incidents),
            (TicketKind::UniBeCase, &self.group_cases),
            (TicketKind::IncidentTask, &self.tasks),
            (TicketKind::IncidentTask, &self.group_tasks),
            (TicketKind::Change, &self.changes),
            (TicketKind::Change, &self.group_changes),
            (TicketKind::ChangeTask, &self.change_tasks),
            (TicketKind::ChangeTask, &self.group_change_tasks),
        ];
        let replies = self.replies.iter().map(|(kind, ticket)| (*kind, ticket));
        let others = lists
            .into_iter()
            .flat_map(|(kind, tickets)| tickets.iter().map(move |ticket| (kind, ticket)));
        let mut found: Vec<(Attention, TicketKind, TicketSummary)> = Vec::new();
        for (kind, ticket) in replies.chain(others) {
            if found
                .iter()
                .any(|(_, _, known)| known.number == ticket.number)
            {
                continue;
            }
            if let Some(attention) = context.attention(kind, &ticket.tracking) {
                let mut ticket = ticket.clone();
                ticket.state = attention.column().to_owned();
                found.push((attention, kind, ticket));
            }
        }
        found.sort_by_key(|(attention, _, _)| *attention);
        self.attention = found
            .into_iter()
            .map(|(_, kind, ticket)| (kind, ticket))
            .collect();
    }
}

#[derive(Debug, Args)]
pub struct StatusCommand {
    /// Refresh every SECONDS (default: 30); requires a terminal
    #[arg(long, value_name = "SECONDS", num_args = 0..=1, default_missing_value = "30",
        value_parser = clap::value_parser!(u32).range(1..))]
    pub watch: Option<u32>,
    #[command(flatten)]
    pub columns: ColumnArgs,
}

impl StatusCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        check_watch(self.watch, stdout().is_terminal())?;
        let columns = self.columns.resolve(ColumnSet::Tickets)?;
        let profile = KeyringCredentialStore::load()
            .context("cannot show assignments without a saved login; run `spc login` first")?;
        let client = super::connect(&profile).await?;
        let portal = match client.compatibility() {
            Some(compatibility) => format!(
                "{}, {}",
                profile.service_endpoint(),
                super::build_label(compatibility)
            ),
            None => profile.service_endpoint().to_owned(),
        };
        loop {
            let mut assignments = load_assignments(&client).await?;
            // Reloaded on every refresh to pick up tickets opened elsewhere meanwhile.
            assignments.mark_attention(&Seen::load_or_warn(&mut |warning| {
                eprintln!("warning: {warning}")
            }));
            let refreshed_at = self
                .watch
                .map(|_| {
                    time::OffsetDateTime::now_local()
                        .context("failed to determine local refresh time")
                        .map(format_refresh_time)
                })
                .transpose()?;
            let (width, height) = if stdout().is_terminal() {
                let (width, height) = crossterm::terminal::size()?;
                let width = if self.watch.is_some() {
                    width.saturating_sub(1).max(1)
                } else {
                    width
                };
                (width as usize, self.watch.map(|_| height as usize))
            } else {
                (DEFAULT_WIDTH, None)
            };
            let display = format_status(
                &assignments,
                &portal,
                width,
                height,
                refreshed_at.as_deref(),
                &columns,
            );
            if self.watch.is_some() {
                execute!(stdout(), MoveTo(0, 0), Clear(ClearType::All))?;
                print!("{display}");
            } else {
                println!("{display}");
            }
            stdout().flush()?;
            match self.watch {
                Some(seconds) => tokio::time::sleep(Duration::from_secs(u64::from(seconds))).await,
                None => return Ok(()),
            }
        }
    }
}

fn format_refresh_time(value: time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        value.year(),
        u8::from(value.month()),
        value.day(),
        value.hour(),
        value.minute(),
        value.second()
    )
}

fn check_watch(watch: Option<u32>, interactive: bool) -> anyhow::Result<()> {
    if watch.is_some() && !interactive {
        bail!("`spc status --watch` needs an interactive terminal");
    }
    Ok(())
}

async fn load_assignments(client: &ServiceNowClient) -> anyhow::Result<Assignments> {
    let user = client
        .current_user()
        .await
        .context("the saved session is not valid; run `spc login` again")?;
    let id = user
        .user_sys_id
        .as_deref()
        .filter(|id| is_valid_sys_id(id))
        .context("current user response has no valid user sys_id")?;
    let groups = client
        .user_groups(id)
        .await
        .context("failed to load your assignment groups")?;
    let mut personal_query = ListQuery::active();
    personal_query.set_filter(
        Column::AssignedTo,
        Filter::Multi(MultiFilter {
            values: vec![Selection {
                value: id.to_owned(),
                label: user.name().to_owned(),
            }],
            include_empty: false,
        }),
    );
    let request = ListRequest::new(LIST_LIMIT, 0)?;
    let (
        incidents,
        cases,
        group_incidents,
        group_cases,
        tasks,
        group_tasks,
        changes,
        group_changes,
        change_tasks,
        group_change_tasks,
        reply_incidents,
        reply_cases,
    ) = tokio::try_join!(
        async {
            client
                .list(TicketKind::Incident, &personal_query, request)
                .await
                .context("failed to load assigned incidents")
        },
        async {
            client
                .list(TicketKind::UniBeCase, &personal_query, request)
                .await
                .context("failed to load assigned UniBe cases")
        },
        async {
            client
                .group_assignments(TicketKind::Incident, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load group incidents")
        },
        async {
            client
                .group_assignments(TicketKind::UniBeCase, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load group UniBe cases")
        },
        async {
            client
                .list(TicketKind::IncidentTask, &personal_query, request)
                .await
                .context("failed to load assigned incident tasks")
        },
        async {
            client
                .group_assignments(TicketKind::IncidentTask, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load group incident tasks")
        },
        async {
            client
                .list(TicketKind::Change, &personal_query, request)
                .await
                .context("failed to load assigned changes")
        },
        async {
            client
                .group_assignments(TicketKind::Change, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load group changes")
        },
        async {
            client
                .list(TicketKind::ChangeTask, &personal_query, request)
                .await
                .context("failed to load assigned change tasks")
        },
        async {
            client
                .group_assignments(TicketKind::ChangeTask, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load group change tasks")
        },
        async {
            client
                .reply_pending(TicketKind::Incident, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load incidents with customer replies")
        },
        async {
            client
                .reply_pending(TicketKind::UniBeCase, &groups, id, LIST_LIMIT)
                .await
                .context("failed to load UniBe cases with customer replies")
        }
    )?;
    let replies = reply_incidents
        .into_iter()
        .map(|ticket| (TicketKind::Incident, ticket))
        .chain(
            reply_cases
                .into_iter()
                .map(|ticket| (TicketKind::UniBeCase, ticket)),
        )
        .collect();
    Ok(Assignments {
        user,
        incidents,
        cases,
        group_incidents,
        group_cases,
        tasks,
        group_tasks,
        changes,
        group_changes,
        change_tasks,
        group_change_tasks,
        replies,
        attention: Vec::new(),
    })
}

/// The number, the short description in the remaining space, and the other columns that fit.
fn row(
    kind: TicketKind,
    ticket: &TicketSummary,
    columns: &[ListColumn],
    max_width: usize,
) -> String {
    let number = shorten(&ticket.number, max_width);
    let remaining = max_width.saturating_sub(width(&number));
    if remaining <= 2 {
        return number;
    }
    let described = columns.contains(&ListColumn::ShortDescription);
    let reserved = if described { 10 } else { 2 };
    let mut extras = String::new();
    for &column in columns {
        if matches!(
            column,
            ListColumn::Number | ListColumn::ShortDescription | ListColumn::Attention
        ) {
            continue;
        }
        let value = compact(column, kind, ticket);
        if value.is_empty() {
            continue;
        }
        let extra = match column {
            ListColumn::State => format!("  [{}]", shorten(&value, 12)),
            ListColumn::AssignmentGroup => format!("  ({})", shorten(&value, 12)),
            ListColumn::Requester
            | ListColumn::Caller
            | ListColumn::OpenedBy
            | ListColumn::CreatedBy
            | ListColumn::AssignedTo => format!("  {}", shorten(&value, 20)),
            _ => format!("  {}", shorten(&value, 12)),
        };
        if width(&extras) + width(&extra) + reserved <= remaining {
            extras.push_str(&extra);
        }
    }
    if !described {
        return format!("{number}{extras}");
    }
    let description_width = remaining - 2 - width(&extras);
    format!(
        "{number}  {}{extras}",
        shorten(&ticket.short_description, description_width)
    )
}

fn section(
    title: &str,
    tickets: &[(TicketKind, &TicketSummary)],
    columns: &[ListColumn],
    max_width: usize,
    max_rows: usize,
) -> Vec<String> {
    let mut lines = vec![shorten(title, max_width)];
    if tickets.is_empty() {
        lines.push(shorten("Nothing here ^_^", max_width));
    } else {
        let visible = if tickets.len() >= max_rows {
            max_rows.saturating_sub(2)
        } else {
            tickets.len()
        };
        lines.extend(
            tickets
                .iter()
                .take(visible)
                .map(|&(kind, ticket)| row(kind, ticket, columns, max_width)),
        );
        if visible < tickets.len() {
            lines.push(shorten(
                &format!("+{} more", tickets.len() - visible),
                max_width,
            ));
        }
    }
    lines
}

/// Section title, ticket kind, tickets, and whether rows show who the ticket is assigned to.
type Section<'a> = (&'a str, TicketKind, &'a [TicketSummary], bool);

fn section_lines(
    (title, kind, tickets, show_assignment): Section,
    columns: &[ListColumn],
    max_width: usize,
    max_rows: usize,
) -> Vec<String> {
    // The assignment is implied in the sections of your own tickets; a section has one kind.
    let columns: Vec<_> = columns::visible(columns, ColumnSet::Tickets, false)
        .into_iter()
        .filter(|column| {
            show_assignment
                || !matches!(column, ListColumn::AssignmentGroup | ListColumn::AssignedTo)
        })
        .collect();
    let tickets: Vec<_> = tickets.iter().map(|ticket| (kind, ticket)).collect();
    section(title, &tickets, &columns, max_width, max_rows)
}

fn append_pair(
    lines: &mut Vec<String>,
    left: Section,
    right: Section,
    columns: &[ListColumn],
    terminal_width: usize,
    max_rows: usize,
) {
    if terminal_width >= 2 * MIN_COLUMN_WIDTH + width(SEPARATOR) {
        let left_width = (terminal_width - width(SEPARATOR)) / 2;
        let right_width = terminal_width - left_width - width(SEPARATOR);
        let left_lines = section_lines(left, columns, left_width, max_rows);
        let right_lines = section_lines(right, columns, right_width, max_rows);
        for index in 0..left_lines.len().max(right_lines.len()) {
            let lhs = left_lines.get(index).map(String::as_str).unwrap_or("");
            let rhs = right_lines.get(index).map(String::as_str).unwrap_or("");
            lines.push(format!(
                "{lhs}{}{SEPARATOR}{rhs}",
                " ".repeat(left_width - width(lhs))
            ));
        }
    } else {
        lines.extend(section_lines(left, columns, terminal_width, max_rows));
        lines.push(String::new());
        lines.extend(section_lines(right, columns, terminal_width, max_rows));
    }
}

fn format_status(
    assignments: &Assignments,
    endpoint: &str,
    terminal_width: usize,
    terminal_height: Option<usize>,
    refreshed_at: Option<&str>,
    columns: &[ListColumn],
) -> String {
    let terminal_width = terminal_width.max(1);
    let wide = terminal_width >= 2 * MIN_COLUMN_WIDTH + width(SEPARATOR);
    fn own<'a>(title: &'a str, kind: TicketKind, tickets: &'a [TicketSummary]) -> Section<'a> {
        (title, kind, tickets, false)
    }
    fn group<'a>(title: &'a str, kind: TicketKind, tickets: &'a [TicketSummary]) -> Section<'a> {
        (title, kind, tickets, true)
    }
    let pairs: [(Section, Section); 5] = [
        (
            own(
                "Assigned Incidents",
                TicketKind::Incident,
                &assignments.incidents,
            ),
            own(
                "Assigned UniBe Cases",
                TicketKind::UniBeCase,
                &assignments.cases,
            ),
        ),
        (
            group(
                "Group Incidents",
                TicketKind::Incident,
                &assignments.group_incidents,
            ),
            group(
                "Group UniBe Cases",
                TicketKind::UniBeCase,
                &assignments.group_cases,
            ),
        ),
        (
            own(
                "Assigned Incident Tasks",
                TicketKind::IncidentTask,
                &assignments.tasks,
            ),
            group(
                "Group Incident Tasks",
                TicketKind::IncidentTask,
                &assignments.group_tasks,
            ),
        ),
        (
            own("Assigned Changes", TicketKind::Change, &assignments.changes),
            group(
                "Group Changes",
                TicketKind::Change,
                &assignments.group_changes,
            ),
        ),
        (
            own(
                "Assigned Change Tasks",
                TicketKind::ChangeTask,
                &assignments.change_tasks,
            ),
            group(
                "Group Change Tasks",
                TicketKind::ChangeTask,
                &assignments.group_change_tasks,
            ),
        ),
    ];
    // Header (2 lines), blank lines between sections, and the refresh line (2) stay on screen.
    // Part 0 is the full-width attention section, then one part per pair (two when narrow).
    let rows = |index: usize| match terminal_height {
        Some(height) => {
            let available = height.saturating_sub(4 + pairs.len());
            let (available, parts) = if wide {
                (available, pairs.len() + 1)
            } else {
                (available.saturating_sub(pairs.len()), 2 * pairs.len() + 1)
            };
            let extra = usize::from(index < available % parts);
            (available / parts + extra).max(2)
        }
        None => usize::MAX,
    };
    let mut lines = vec![
        shorten(
            &format!("Logged in as {} ({endpoint})", assignments.user.name()),
            terminal_width,
        ),
        String::new(),
    ];
    let attention: Vec<_> = assignments
        .attention
        .iter()
        .map(|(kind, ticket)| (*kind, ticket))
        .collect();
    // The state of these rows is the reason, so it is always shown.
    let mut attention_columns = columns.to_vec();
    if !attention_columns.contains(&ListColumn::State) {
        attention_columns.insert(1.min(attention_columns.len()), ListColumn::State);
    }
    lines.extend(section(
        "Needs Attention",
        &attention,
        &attention_columns,
        terminal_width,
        rows(0),
    ));
    for (index, (left, right)) in pairs.into_iter().enumerate() {
        lines.push(String::new());
        append_pair(
            &mut lines,
            left,
            right,
            columns,
            terminal_width,
            rows(index + 1),
        );
    }
    if let Some(refreshed_at) = refreshed_at {
        lines.push(String::new());
        lines.push(shorten(
            &format!("Last refreshed: {refreshed_at} (local)"),
            terminal_width,
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    /// The status reply query: unresolved, not the user's own tickets.
    const REPLY: &str = "u_customer_reply_pending=true^stateNOT IN6,20\
        ^ref_incident.caller_id!=javascript:gs.getUserID()^ORref_incident.caller_idISEMPTY\
        ^ref_sn_customerservice_unibe_case.u_affected_user!=javascript:gs.getUserID()\
        ^ORref_sn_customerservice_unibe_case.u_affected_userISEMPTY";

    use mockito::{Matcher, Server};

    use super::*;
    use spc_core::credentials::LoginProfile;
    use spc_core::ticket::Reference;

    fn ticket(number: &str, description: &str, state: &str) -> TicketSummary {
        TicketSummary {
            number: number.into(),
            short_description: description.into(),
            state: state.into(),
            priority: String::new(),
            assignment_group: None,
            assigned_to: None,
            cmdb_ci: None,
            outage: Default::default(),
            tracking: Default::default(),
            ..TicketSummary::default()
        }
    }

    fn defaults() -> Vec<ListColumn> {
        ColumnSet::Tickets.default_columns()
    }

    #[test]
    fn rows_show_the_chosen_columns_that_fit() {
        let mut item = ticket("INC001", "Printer", "New");
        item.priority = "3 - Moderate".into();
        item.u_affected_user_email = "ann@example.org".into();
        let columns = [
            ListColumn::Number,
            ListColumn::Requester,
            ListColumn::Priority,
        ];
        assert_eq!(
            row(TicketKind::Incident, &item, &columns, 80),
            "INC001  ann@example.org  P3"
        );
        assert_eq!(row(TicketKind::Incident, &item, &columns, 12), "INC001  P3");
    }

    fn assignments(
        incidents: Vec<TicketSummary>,
        group_incidents: Vec<TicketSummary>,
    ) -> Assignments {
        Assignments {
            user: serde_json::from_str(r#"{"user_display_name":"Jane Doe"}"#).unwrap(),
            incidents,
            cases: Vec::new(),
            group_incidents,
            group_cases: Vec::new(),
            tasks: Vec::new(),
            group_tasks: Vec::new(),
            changes: Vec::new(),
            group_changes: Vec::new(),
            change_tasks: Vec::new(),
            group_change_tasks: Vec::new(),
            replies: Vec::new(),
            attention: Vec::new(),
        }
    }

    #[tokio::test]
    async fn loads_only_active_personal_assignments_from_both_tables() {
        let mut server = Server::new_async().await;
        let identity = server
            .mock("GET", "/api/now/ui/user/current_user")
            .with_body(r#"{"result":{"user_sys_id":"abc123","user_display_name":"Jane Doe"}}"#)
            .create_async()
            .await;
        let memberships = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::Any)
            .with_body(r#"{"result":[]}"#)
            .create_async()
            .await;
        let mut lists = Vec::new();
        for (table, number) in [
            ("incident", "INC001"),
            ("sn_customerservice_unibe_case", "UniBe001"),
            ("incident_task", "TASK001"),
            ("change_request", "CHG001"),
            ("change_task", "CTASK001"),
        ] {
            lists.push(
                server
                    .mock("GET", format!("/api/now/v2/table/{table}").as_str())
                    .match_query(Matcher::AllOf(vec![
                        Matcher::UrlEncoded(
                            "sysparm_query".into(),
                            "active=true^assigned_toINabc123^ORDERBYDESCnumber".into(),
                        ),
                        Matcher::UrlEncoded("sysparm_limit".into(), "20".into()),
                        Matcher::UrlEncoded("sysparm_offset".into(), "0".into()),
                    ]))
                    .with_body(format!(r#"{{"result":[{{"number":"{number}"}}]}}"#))
                    .create_async()
                    .await,
            );
        }
        for table in ["incident", "sn_customerservice_unibe_case"] {
            lists.push(
                server
                    .mock("GET", format!("/api/now/v2/table/{table}").as_str())
                    .match_query(Matcher::UrlEncoded(
                        "sysparm_query".into(),
                        format!(
                            "active=true^{REPLY}^assigned_to=abc123\
                         ^ORDERBYDESCsys_updated_on"
                        ),
                    ))
                    .with_body(r#"{"result":[]}"#)
                    .create_async()
                    .await,
            );
        }
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let assignments = load_assignments(&ServiceNowClient::new(&profile).unwrap())
            .await
            .unwrap();
        assert_eq!(assignments.user.name(), "Jane Doe");
        assert_eq!(assignments.incidents[0].number, "INC001");
        assert_eq!(assignments.cases[0].number, "UniBe001");
        assert_eq!(assignments.tasks[0].number, "TASK001");
        assert_eq!(assignments.changes[0].number, "CHG001");
        assert_eq!(assignments.change_tasks[0].number, "CTASK001");
        assert!(assignments.group_incidents.is_empty());
        identity.assert_async().await;
        memberships.assert_async().await;
        for list in lists {
            list.assert_async().await;
        }
    }

    #[tokio::test]
    async fn loads_group_tickets_without_personal_duplicates() {
        let mut server = Server::new_async().await;
        let identity = server
            .mock("GET", "/api/now/ui/user/current_user")
            .with_body(r#"{"result":{"user_sys_id":"user1"}}"#)
            .create_async()
            .await;
        let membership = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "user=user1^group.active=true^ORDERBYsys_id".into(),
            ))
            .with_body(r#"{"result":[{"group":"grp1"},{"group":"grp2"}]}"#)
            .create_async()
            .await;
        let mut requests = Vec::new();
        for table in [
            "incident",
            "sn_customerservice_unibe_case",
            "incident_task",
            "change_request",
            "change_task",
        ] {
            for (query, number) in [
                (
                    "active=true^assigned_toINuser1^ORDERBYDESCnumber",
                    "Personal",
                ),
                (
                    "active=true^assignment_groupINgrp1,grp2^assigned_to!=user1^ORassigned_toISEMPTY^ORDERBYDESCnumber",
                    "Group",
                ),
            ] {
                requests.push(
                    server
                        .mock("GET", format!("/api/now/v2/table/{table}").as_str())
                        .match_query(Matcher::UrlEncoded("sysparm_query".into(), query.into()))
                        .with_body(format!(r#"{{"result":[{{"number":"{number}"}}]}}"#))
                        .create_async()
                        .await,
                );
            }
        }
        for table in ["incident", "sn_customerservice_unibe_case"] {
            requests.push(
                server
                    .mock("GET", format!("/api/now/v2/table/{table}").as_str())
                    .match_query(Matcher::UrlEncoded(
                        "sysparm_query".into(),
                        format!(
                            "active=true^{REPLY}^assigned_to=user1\
                         ^ORassignment_groupINgrp1,grp2^ORDERBYDESCsys_updated_on"
                        ),
                    ))
                    .with_body(r#"{"result":[{"number":{"display_value":"Reply","value":"Reply"},"u_customer_reply_pending":{"display_value":"true","value":"true"}}]}"#)
                    .create_async()
                    .await,
            );
        }
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let result = load_assignments(&ServiceNowClient::new(&profile).unwrap())
            .await
            .unwrap();
        assert_eq!(result.incidents[0].number, "Personal");
        assert_eq!(result.group_incidents[0].number, "Group");
        assert_eq!(result.cases[0].number, "Personal");
        assert_eq!(result.group_cases[0].number, "Group");
        assert_eq!(result.tasks[0].number, "Personal");
        assert_eq!(result.group_tasks[0].number, "Group");
        assert_eq!(result.changes[0].number, "Personal");
        assert_eq!(result.group_changes[0].number, "Group");
        assert_eq!(result.change_tasks[0].number, "Personal");
        assert_eq!(result.group_change_tasks[0].number, "Group");
        assert_eq!(result.replies.len(), 2);
        assert_eq!(result.replies[1].0, TicketKind::UniBeCase);
        assert!(result.replies[0].1.tracking.reply_pending);
        identity.assert_async().await;
        membership.assert_async().await;
        for request in requests {
            request.assert_async().await;
        }
    }

    #[tokio::test]
    async fn rejects_missing_or_invalid_user_id_before_listing() {
        for id in ["null", r#""a^b""#] {
            let mut server = Server::new_async().await;
            let identity = server
                .mock("GET", "/api/now/ui/user/current_user")
                .with_body(format!(r#"{{"result":{{"user_sys_id":{id}}}}}"#))
                .create_async()
                .await;
            let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
            let error = load_assignments(&ServiceNowClient::new(&profile).unwrap())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("valid user sys_id"));
            identity.assert_async().await;
        }
    }

    #[test]
    fn renders_responsive_sections_and_empty_states() {
        let incidents = vec![ticket(
            "INC001",
            "An exceptionally long description with details",
            "In Progress",
        )];
        let mut group = ticket("INC002", "Group queue ticket", "New");
        group.assignment_group = Some(Reference {
            display_value: "Service Desk".into(),
            link: None,
        });
        let assignments = assignments(incidents, vec![group]);
        let wide = format_status(
            &assignments,
            "https://portal.example",
            110,
            None,
            Some("2026-12-18 09:15:29"),
            &defaults(),
        );
        assert!(wide.contains("Assigned Incidents"));
        assert!(wide.contains("Assigned UniBe Cases"));
        assert!(wide.contains("Group Incidents"));
        assert!(wide.contains("Group UniBe Cases"));
        assert!(wide.contains("Assigned Incident Tasks"));
        assert!(wide.contains("Group Incident Tasks"));
        assert!(wide.contains("Service Desk"));
        assert!(wide.contains("Last refreshed: 2026-12-18 09:15:29 (local)"));
        assert!(wide.contains("Nothing here ^_^"));
        assert!(wide.contains("INC001"));
        assert!(wide.contains("[In Progress]"));
        assert!(wide.contains('…'));
        assert!(wide.lines().all(|line| width(line) <= 110));
        let narrow = format_status(
            &assignments,
            "https://portal.example",
            42,
            None,
            None,
            &defaults(),
        );
        assert!(!narrow.contains('│'));
        assert!(narrow.lines().all(|line| width(line) <= 42));
        assert!(narrow.find("Assigned Incidents") < narrow.find("Assigned UniBe Cases"));
        assert!(narrow.find("Assigned UniBe Cases") < narrow.find("Group Incidents"));
        assert!(narrow.find("Group UniBe Cases") < narrow.find("Assigned Incident Tasks"));
        assert!(!narrow.contains("Last refreshed"));
    }

    #[test]
    fn attention_section_lists_replies_first_without_duplicates() {
        let mut new = ticket("INC002", "Untouched", "New");
        new.tracking.state_value = "1".into();
        let mut reply = ticket("INC001", "Customer answered", "In Progress");
        reply.tracking.reply_pending = true;
        let mut updated = ticket("TASK001", "Changed by Bob", "Open");
        updated.tracking.sys_id = "t1".into();
        updated.tracking.updated_on = "2999-01-01 00:00:00".into();
        updated.tracking.updated_by = "bob".into();
        let mut resolved = ticket("INC003", "Thanks!", "Resolved");
        resolved.tracking.state_value = "6".into();
        resolved.tracking.reply_pending = true;
        let mut own = ticket("INC004", "My own", "Resolved");
        own.tracking.state_value = "6".into();
        own.tracking.reply_pending = true;
        own.tracking.customer_sys_id = "0123456789abcdef0123456789abcdef".into();
        let mut assignments = assignments(vec![new, reply.clone(), resolved, own], Vec::new());
        assignments.user = serde_json::from_str(
            r#"{"user_name":"jane","user_sys_id":"0123456789abcdef0123456789abcdef"}"#,
        )
        .unwrap();
        assignments.tasks = vec![updated, ticket("TASK002", "Quiet", "Open")];
        assignments.replies = vec![(TicketKind::Incident, reply)];

        assignments.mark_attention(&Seen::disabled());

        let marked: Vec<_> = assignments
            .attention
            .iter()
            .map(|(_, ticket)| (ticket.number.as_str(), ticket.state.as_str()))
            .collect();
        assert_eq!(
            marked,
            [
                ("INC001", "Reply"),
                ("INC002", "New"),
                ("INC003", "Resolved reply"),
                ("TASK001", "Updated")
            ]
        );
        let output = format_status(
            &assignments,
            "https://portal.example",
            110,
            Some(30),
            None,
            &defaults(),
        );
        assert!(output.find("Needs Attention") < output.find("Assigned Incidents"));
        assert!(output.contains("[Reply]"));
        assert!(output.lines().count() <= 30, "{output}");
    }

    #[test]
    fn removes_control_characters_from_portal_content() {
        let output = format_status(
            &assignments(vec![ticket("INC001", "\x1b[2J Bad\nline", "New")], vec![]),
            "https://portal.example",
            80,
            None,
            None,
            &defaults(),
        );
        assert!(!output.contains('\x1b'));
        assert!(output.contains("Bad line"));
    }

    #[test]
    fn watch_requires_terminal_but_one_shot_supports_pipes() {
        assert!(check_watch(Some(30), false).is_err());
        assert!(check_watch(Some(30), true).is_ok());
        assert!(check_watch(None, false).is_ok());
    }

    #[test]
    fn truncation_respects_wide_unicode_characters() {
        assert_eq!(shorten("長い説明", 3), "長…");
        assert_eq!(width(&shorten("長い説明", 3)), 3);
    }

    #[test]
    fn formats_local_refresh_time() {
        let local = time::OffsetDateTime::from_unix_timestamp(0)
            .unwrap()
            .to_offset(time::UtcOffset::from_hms(1, 0, 0).unwrap());
        assert_eq!(format_refresh_time(local), "1970-01-01 01:00:00");
    }

    #[test]
    fn watch_keeps_both_queues_and_refresh_time_on_screen() {
        let tickets: Vec<_> = (0..20)
            .map(|index| ticket(&format!("INC{index:03}"), "Ticket", "New"))
            .collect();
        let assignments = assignments(tickets.clone(), tickets);
        let output = format_status(
            &assignments,
            "https://portal.example",
            100,
            Some(24),
            Some("2026-12-18 09:15:29"),
            &defaults(),
        );
        assert!(output.lines().count() <= 24);
        assert!(output.contains("Assigned Incidents"));
        assert!(output.contains("Group Incidents"));
        assert!(output.contains("Group Incident Tasks"));
        assert!(output.contains("Group Changes"));
        assert!(output.contains("Needs Attention"));
        assert!(output.contains("+19 more"));
        let narrow = format_status(
            &assignments,
            "https://portal.example",
            60,
            Some(40),
            None,
            &defaults(),
        );
        assert!(narrow.lines().count() <= 40);
        assert!(narrow.contains("Group Incident Tasks"));
        assert!(output.contains("Last refreshed: 2026-12-18 09:15:29"));
    }
}
