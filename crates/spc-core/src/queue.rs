//! Active tickets assigned to the agent or their groups that currently need attention.

use std::collections::HashSet;

use anyhow::{Context, bail};

use crate::attention::{self, Attention};
use crate::client::ServiceNowClient;
use crate::images::is_valid_sys_id;
use crate::seen::Seen;
use crate::ticket::{ListedTicket, TicketKind, TicketSummary};

pub const KINDS: [TicketKind; 5] = [
    TicketKind::Incident,
    TicketKind::UniBeCase,
    TicketKind::IncidentTask,
    TicketKind::Change,
    TicketKind::ChangeTask,
];

pub struct QueueEntry {
    pub ticket: ListedTicket,
    pub attention: Attention,
}

/// Loads the whole queue so sorting and local `Updated` filtering apply across every kind.
pub async fn load(
    client: &ServiceNowClient,
    user_sys_id: &str,
    user_name: &str,
    seen: &Seen,
) -> anyhow::Result<Vec<QueueEntry>> {
    if !is_valid_sys_id(user_sys_id) {
        bail!("current user response has no valid user sys_id");
    }
    let groups = client
        .user_groups(user_sys_id)
        .await
        .context("failed to load your assignment groups")?;
    let (incidents, cases, tasks, changes, change_tasks) = tokio::try_join!(
        client.queue_candidates(KINDS[0], &groups, user_sys_id),
        client.queue_candidates(KINDS[1], &groups, user_sys_id),
        client.queue_candidates(KINDS[2], &groups, user_sys_id),
        client.queue_candidates(KINDS[3], &groups, user_sys_id),
        client.queue_candidates(KINDS[4], &groups, user_sys_id),
    )?;
    Ok(collect(
        [incidents, cases, tasks, changes, change_tasks],
        user_sys_id,
        user_name,
        seen,
    ))
}

fn collect(
    lists: [Vec<TicketSummary>; KINDS.len()],
    user_sys_id: &str,
    user_name: &str,
    seen: &Seen,
) -> Vec<QueueEntry> {
    let context = attention::Context {
        seen,
        user_name: (!user_name.is_empty()).then_some(user_name),
        user_sys_id: Some(user_sys_id),
    };
    let mut known = HashSet::new();
    let mut entries: Vec<_> = KINDS
        .into_iter()
        .zip(lists)
        .flat_map(|(kind, tickets)| tickets.into_iter().map(move |ticket| (kind, ticket)))
        .filter_map(|(kind, ticket)| {
            let key = if is_valid_sys_id(&ticket.tracking.sys_id) {
                &ticket.tracking.sys_id
            } else {
                &ticket.number
            };
            if !known.insert((kind.table(), key.to_owned())) {
                return None;
            }
            let attention = context.attention(kind, &ticket.tracking)?;
            Some(QueueEntry {
                ticket: ListedTicket::from_summary(kind, ticket),
                attention,
            })
        })
        .collect();
    entries.sort_by(|left, right| {
        left.ticket
            .summary
            .tracking
            .updated_on
            .cmp(&right.ticket.summary.tracking.updated_on)
            .then_with(|| left.ticket.kind.table().cmp(right.ticket.kind.table()))
            .then_with(|| left.ticket.summary.number.cmp(&right.ticket.summary.number))
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::LoginProfile;
    use crate::ticket::Tracking;
    use mockito::{Matcher, Server};

    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn ticket(number: &str, id: &str, state: &str, updated: &str) -> TicketSummary {
        TicketSummary {
            number: number.to_owned(),
            tracking: Tracking {
                sys_id: id.to_owned(),
                state_value: state.to_owned(),
                updated_on: updated.to_owned(),
                updated_by: "someone else".to_owned(),
                ..Tracking::default()
            },
            ..TicketSummary::default()
        }
    }

    #[test]
    fn orders_all_kinds_by_oldest_update_and_deduplicates() {
        let seen = Seen::disabled();
        let mut lists: [Vec<TicketSummary>; KINDS.len()] = Default::default();
        lists[0] = vec![
            ticket("INC2", "two", "1", "2026-10-03 00:00:00"),
            ticket("INC1", "one", "1", "2026-10-01 00:00:00"),
            ticket("INC1", "one", "1", "2026-10-01 00:00:00"),
        ];
        lists[1] = vec![ticket("CASE1", "three", "1", "2026-10-02 00:00:00")];
        let entries = collect(lists, ME, "me", &seen);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.ticket.summary.number.as_str())
                .collect::<Vec<_>>(),
            ["INC1", "CASE1", "INC2"]
        );
    }

    #[test]
    fn opening_updated_clears_it_but_not_new_or_pending_reply() {
        let mut seen = Seen::disabled();
        let future = "2999-01-01 00:00:00";
        let mut lists: [Vec<TicketSummary>; KINDS.len()] = Default::default();
        lists[0] = vec![
            ticket("UPDATED", "updated", "2", future),
            ticket("NEW", "new", "1", future),
            ticket("REPLY", "reply", "2", future),
        ];
        lists[0][2].tracking.reply_pending = true;
        let entries = collect(lists.clone(), ME, "me", &seen);
        assert_eq!(entries.len(), 3);
        seen.mark(&lists[0][0].tracking);
        let entries = collect(lists, ME, "me", &seen);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.ticket.summary.number.as_str())
                .collect::<Vec<_>>(),
            ["NEW", "REPLY"]
        );
    }

    #[tokio::test]
    async fn loads_mixed_queue_from_personal_and_group_assignments() {
        const GROUP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let mut server = Server::new_async().await;
        let memberships = server
            .mock("GET", "/api/now/v2/table/sys_user_grmember")
            .match_query(Matcher::Any)
            .with_body(format!(r#"{{"result":[{{"group":"{GROUP}"}}]}}"#))
            .create_async()
            .await;
        let mut requests = Vec::new();
        for (kind, number, updated) in [
            (KINDS[0], "INC1", "2026-01-05 00:00:00"),
            (KINDS[1], "CASE1", "2026-01-01 00:00:00"),
            (KINDS[2], "TASK1", "2026-01-03 00:00:00"),
            (KINDS[3], "CHG1", "2026-01-02 00:00:00"),
            (KINDS[4], "CTASK1", "2026-01-04 00:00:00"),
        ] {
            let response = serde_json::json!({
                "result": [{
                    "sys_id": format!("{:0<32}", number),
                    "number": number,
                    "state": {"value":kind.new_state().unwrap(),"display_value":"New"},
                    "sys_updated_on": updated
                }]
            });
            requests.push(
                server
                    .mock("GET", format!("/api/now/v2/table/{}", kind.table()).as_str())
                    .match_query(Matcher::UrlEncoded(
                        "sysparm_query".into(),
                        format!(
                            "active=true^assigned_to={ME}^ORassignment_groupIN{GROUP}^ORDERBYsys_updated_on^ORDERBYsys_id"
                        ),
                    ))
                    .with_body(response.to_string())
                    .create_async()
                    .await,
            );
        }
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        let client = ServiceNowClient::new(&profile).unwrap();
        let entries = load(&client, ME, "me", &Seen::disabled()).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.ticket.summary.number.as_str())
                .collect::<Vec<_>>(),
            ["CASE1", "CHG1", "TASK1", "CTASK1", "INC1"]
        );
        memberships.assert_async().await;
        for request in requests {
            request.assert_async().await;
        }
    }
}
