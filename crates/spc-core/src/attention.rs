//! Whether a ticket needs the agent's attention, derived from fields every list already loads
//! (no extra requests per ticket).

use serde::Serialize;

use crate::query::{Atom, Condition, Operator};
use crate::seen::Seen;
use crate::ticket::{TicketKind, Tracking};

/// Background jobs (SLA, notifications) update tickets as this user; those are not news.
const SYSTEM_USER: &str = "system";
const REPLY_FLAG: &str = "u_customer_reply_pending";
/// The current user's sys_id, evaluated by ServiceNow in Table API queries.
const CURRENT_USER: &str = "javascript:gs.getUserID()";

/// Most important first; a ticket shows only the first that applies.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attention {
    /// The customer answered and no agent replied since (`u_customer_reply_pending`).
    Reply,
    /// Still in its initial state.
    New,
    /// The customer commented on a resolved ticket (often a thank-you, possibly "not fixed").
    /// ServiceNow keeps the flag until an agent comments, also after resolving.
    ResolvedReply,
    /// Someone else changed it since the user last opened it (local, see [`Seen`]).
    Updated,
}

impl Attention {
    /// Short keyword used in JSON and the filter language.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::New => "new",
            Self::ResolvedReply => "resolved-reply",
            Self::Updated => "updated",
        }
    }

    /// Capitalized keyword for table columns, consistent with state labels.
    pub fn column(self) -> &'static str {
        match self {
            Self::Reply => "Reply",
            Self::New => "New",
            Self::ResolvedReply => "Resolved reply",
            Self::Updated => "Updated",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Reply => "Customer replied",
            Self::New => "New",
            Self::ResolvedReply => "Customer commented after resolution",
            Self::Updated => "Updated by others",
        }
    }

    /// One-character marker for compact lists.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Reply => "●",
            Self::New => "+",
            Self::ResolvedReply => "○",
            Self::Updated => "•",
        }
    }

    /// The AND-combined ServiceNow conditions selecting tickets with this attention; `Updated`
    /// is local only. They hold for every task table, as lists may span tables: `New` lists the
    /// new states and resolved replies the resolved states of all kinds (no kind uses another
    /// kind's value), and the customer fields are dot-walked from `task`.
    pub fn conditions(self) -> Option<Vec<Condition>> {
        let mut conditions = match self {
            Self::Reply => vec![
                any_of(vec![reply_flag(Operator::Equals)]),
                any_of(vec![resolved(Operator::NotIn)]),
            ],
            Self::ResolvedReply => vec![
                any_of(vec![reply_flag(Operator::Equals)]),
                any_of(vec![resolved(Operator::In)]),
            ],
            Self::New => return Some(vec![any_of(vec![new_states(Operator::In)])]),
            Self::Updated => return None,
        };
        // Comments on the user's own tickets are no customer replies; empty customers stay.
        for field in TicketKind::TASK_KINDS
            .iter()
            .filter_map(|kind| kind.customer_query_field())
        {
            conditions.push(any_of(vec![
                current_user(field, Operator::NotEquals),
                Atom::new(field, Operator::IsEmpty, Vec::new()),
            ]));
        }
        Some(conditions)
    }

    /// The negation of [`Attention::conditions`], also AND-combined.
    pub fn negated_conditions(self) -> Option<Vec<Condition>> {
        let mut atoms = match self {
            Self::Reply => vec![reply_flag(Operator::NotEquals), resolved(Operator::In)],
            Self::ResolvedReply => vec![reply_flag(Operator::NotEquals), resolved(Operator::NotIn)],
            Self::New => return Some(vec![any_of(vec![new_states(Operator::NotIn)])]),
            Self::Updated => return None,
        };
        atoms.extend(
            TicketKind::TASK_KINDS
                .iter()
                .filter_map(|kind| kind.customer_query_field())
                .map(|field| current_user(field, Operator::Equals)),
        );
        Some(vec![any_of(atoms)])
    }
}

fn any_of(atoms: Vec<Atom>) -> Condition {
    Condition { any_of: atoms }
}

fn reply_flag(operator: Operator) -> Atom {
    Atom::new(REPLY_FLAG, operator, vec!["true".to_owned()])
}

fn current_user(field: &'static str, operator: Operator) -> Atom {
    Atom::new(field, operator, vec![CURRENT_USER.to_owned()])
}

fn resolved(operator: Operator) -> Atom {
    states(operator, |kind| kind.resolved_states().to_vec())
}

fn new_states(operator: Operator) -> Atom {
    states(operator, |kind| kind.new_state().into_iter().collect())
}

/// `state` compared with the deduplicated states of all task kinds.
fn states(operator: Operator, of: impl Fn(TicketKind) -> Vec<&'static str>) -> Atom {
    let mut states: Vec<String> = Vec::new();
    for state in TicketKind::TASK_KINDS.into_iter().flat_map(of) {
        if !states.iter().any(|known| known == state) {
            states.push(state.to_owned());
        }
    }
    Atom::new("state", operator, states)
}

/// `Reply` or `ResolvedReply` if the customer's reply flag counts: only kinds with replies, and
/// never on the user's own tickets (their own comments, e.g. generated resolution notes, set
/// the flag too). Without the user's sys_id every flag counts.
pub fn customer_reply(
    kind: TicketKind,
    tracking: &Tracking,
    user_sys_id: Option<&str>,
) -> Option<Attention> {
    let own = user_sys_id
        .is_some_and(|id| !id.is_empty() && tracking.customer_sys_id.eq_ignore_ascii_case(id));
    if !tracking.reply_pending || !kind.supports_reply() || own {
        return None;
    }
    Some(
        if kind
            .resolved_states()
            .contains(&tracking.state_value.as_str())
        {
            Attention::ResolvedReply
        } else {
            Attention::Reply
        },
    )
}

/// What is known locally to judge [`Attention::Updated`] and own tickets.
pub struct Context<'a> {
    pub seen: &'a Seen,
    /// The current user's user name; without it `Updated` is never reported.
    pub user_name: Option<&'a str>,
    /// The current user's sys_id; without it replies on their own tickets are reported.
    pub user_sys_id: Option<&'a str>,
}

impl Context<'_> {
    pub fn attention(&self, kind: TicketKind, tracking: &Tracking) -> Option<Attention> {
        let reply = customer_reply(kind, tracking, self.user_sys_id);
        if reply == Some(Attention::Reply) {
            return reply;
        }
        if kind
            .new_state()
            .is_some_and(|state| tracking.state_value == state)
        {
            return Some(Attention::New);
        }
        reply.or_else(|| {
            self.updated_by_others(tracking)
                .then_some(Attention::Updated)
        })
    }

    /// Whether the last change is unseen and was made by another person.
    pub fn updated_by_others(&self, tracking: &Tracking) -> bool {
        let Some(user_name) = self.user_name else {
            return false;
        };
        !tracking.updated_by.is_empty()
            && tracking.updated_by != SYSTEM_USER
            && !tracking.updated_by.eq_ignore_ascii_case(user_name)
            && self.seen.is_unseen(tracking)
    }

    /// Whether `Updated` could apply once the user name is known (to skip looking it up).
    pub fn may_be_updated(&self, tracking: &Tracking) -> bool {
        !tracking.updated_by.is_empty()
            && tracking.updated_by != SYSTEM_USER
            && self.seen.is_unseen(tracking)
    }

    /// Whether the marker depends on the current user, so looking them up is worth it.
    pub fn needs_user(&self, kind: TicketKind, tracking: &Tracking) -> bool {
        let reply = customer_reply(kind, tracking, None);
        let new = kind
            .new_state()
            .is_some_and(|state| tracking.state_value == state);
        (reply.is_some() && !tracking.customer_sys_id.is_empty())
            || (reply != Some(Attention::Reply) && !new && self.may_be_updated(tracking))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn tracking(state: &str, reply: bool, updated_by: &str) -> Tracking {
        Tracking {
            sys_id: "a".into(),
            state_value: state.into(),
            reply_pending: reply,
            customer_sys_id: String::new(),
            updated_on: "2999-01-01 00:00:00".into(),
            updated_by: updated_by.into(),
        }
    }

    #[test]
    fn reply_beats_new_beats_updated() {
        let seen = Seen::disabled();
        let context = Context {
            seen: &seen,
            user_name: Some("me"),
            user_sys_id: Some(ME),
        };
        let incident = TicketKind::Incident;
        assert_eq!(
            context.attention(incident, &tracking("1", true, "bob")),
            Some(Attention::Reply)
        );
        assert_eq!(
            context.attention(incident, &tracking("1", false, "bob")),
            Some(Attention::New)
        );
        assert_eq!(
            context.attention(incident, &tracking("2", false, "bob")),
            Some(Attention::Updated)
        );
        assert_eq!(
            context.attention(TicketKind::Change, &tracking("-5", false, "bob")),
            Some(Attention::New)
        );
        assert_eq!(
            context.attention(TicketKind::Change, &tracking("1", false, "bob")),
            Some(Attention::Updated)
        );
        // Problems start in state 101; their state 1 does not exist and is not new.
        assert_eq!(
            context.attention(TicketKind::Problem, &tracking("101", false, "me")),
            Some(Attention::New)
        );
        assert_eq!(
            context.attention(TicketKind::Problem, &tracking("1", false, "me")),
            None
        );
        // Tasks cannot be replied to; a stray flag is ignored.
        assert_eq!(
            context.attention(TicketKind::IncidentTask, &tracking("2", true, "me")),
            None
        );
    }

    #[test]
    fn own_and_system_updates_are_not_news() {
        let seen = Seen::disabled();
        let context = Context {
            seen: &seen,
            user_name: Some("Me"),
            user_sys_id: Some(ME),
        };
        for updater in ["me", "system", ""] {
            let tracking = tracking("2", false, updater);
            assert_eq!(context.attention(TicketKind::Incident, &tracking), None);
        }
        assert!(context.may_be_updated(&tracking("2", false, "me")));
        assert!(!context.may_be_updated(&tracking("2", false, "system")));

        let anonymous = Context {
            seen: &seen,
            user_name: None,
            user_sys_id: None,
        };
        let tracking = tracking("2", false, "bob");
        assert_eq!(anonymous.attention(TicketKind::Incident, &tracking), None);
    }

    #[test]
    fn replies_on_resolved_or_own_tickets_are_not_open_replies() {
        let seen = Seen::disabled();
        let context = Context {
            seen: &seen,
            user_name: Some("me"),
            user_sys_id: Some(ME),
        };
        let reply = |kind, state, customer: &str| {
            let mut tracking = tracking(state, true, "me");
            tracking.customer_sys_id = customer.into();
            context.attention(kind, &tracking)
        };
        for (kind, resolved) in [
            (TicketKind::Incident, "6"),
            (TicketKind::UniBeCase, "6"),
            (TicketKind::UniBeCase, "20"),
        ] {
            assert_eq!(reply(kind, "2", OTHER), Some(Attention::Reply));
            assert_eq!(reply(kind, "2", ""), Some(Attention::Reply));
            assert_eq!(reply(kind, resolved, OTHER), Some(Attention::ResolvedReply));
            assert_eq!(reply(kind, resolved, ""), Some(Attention::ResolvedReply));
            // Own comments (e.g. generated resolution notes) set the flag too.
            assert_eq!(reply(kind, "2", ME), None);
            assert_eq!(reply(kind, resolved, ME), None);
        }
        assert_eq!(reply(TicketKind::Incident, "1", ME), Some(Attention::New));
        // Without the user's sys_id every flag counts.
        let mut own = tracking("6", true, "me");
        own.customer_sys_id = ME.into();
        assert_eq!(
            customer_reply(TicketKind::Incident, &own, None),
            Some(Attention::ResolvedReply)
        );
        assert!(context.needs_user(TicketKind::Incident, &own));
        own.customer_sys_id.clear();
        own.updated_by = "system".into();
        assert!(!context.needs_user(TicketKind::Incident, &own));
    }

    #[test]
    fn resolved_replies_rank_below_new_and_above_updated() {
        assert!(Attention::New < Attention::ResolvedReply);
        assert!(Attention::ResolvedReply < Attention::Updated);
        assert_eq!(
            serde_json::to_value(Attention::ResolvedReply).unwrap(),
            Attention::ResolvedReply.keyword()
        );
    }

    #[test]
    fn conditions_exclude_resolved_and_own_tickets_on_every_task_table() {
        let encode = |conditions: Vec<Condition>| {
            crate::query::ListQuery {
                conditions,
                ..Default::default()
            }
            .encode()
            .unwrap()
        };
        let mine = "ref_incident.caller_id!=javascript:gs.getUserID()^ORref_incident.caller_idISEMPTY\
            ^ref_sn_customerservice_unibe_case.u_affected_user!=javascript:gs.getUserID()\
            ^ORref_sn_customerservice_unibe_case.u_affected_userISEMPTY";
        assert_eq!(
            encode(Attention::Reply.conditions().unwrap()),
            format!("u_customer_reply_pending=true^stateNOT IN6,20^{mine}^ORDERBYDESCnumber")
        );
        assert_eq!(
            encode(Attention::ResolvedReply.conditions().unwrap()),
            format!("u_customer_reply_pending=true^stateIN6,20^{mine}^ORDERBYDESCnumber")
        );
        assert_eq!(
            encode(Attention::Reply.negated_conditions().unwrap()),
            "u_customer_reply_pending!=true^ORstateIN6,20\
             ^ORref_incident.caller_id=javascript:gs.getUserID()\
             ^ORref_sn_customerservice_unibe_case.u_affected_user=javascript:gs.getUserID()\
             ^ORDERBYDESCnumber"
        );
        assert_eq!(
            encode(Attention::New.negated_conditions().unwrap()),
            "stateNOT IN1,-5,101^ORDERBYDESCnumber"
        );
        assert_eq!(
            encode(Attention::New.conditions().unwrap()),
            "stateIN1,-5,101^ORDERBYDESCnumber"
        );
        assert!(Attention::Updated.conditions().is_none());
        for kind in TicketKind::TASK_KINDS {
            if let Some(field) = kind.customer_field() {
                assert_eq!(
                    kind.customer_query_field().unwrap(),
                    format!("ref_{}.{field}", kind.table())
                );
            }
        }
    }
}
