//! Whether a ticket needs the agent's attention, derived from fields every list already loads
//! (no extra requests per ticket).

use serde::Serialize;

use crate::query::{Atom, Operator};
use crate::seen::Seen;
use crate::ticket::{TicketKind, Tracking};

/// Background jobs (SLA, notifications) update tickets as this user; those are not news.
const SYSTEM_USER: &str = "system";

/// Most important first; a ticket shows only the first that applies.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    /// The customer answered and no agent replied since (`u_customer_reply_pending`).
    Reply,
    /// Still in its initial state.
    New,
    /// Someone else changed it since the user last opened it (local, see [`Seen`]).
    Updated,
}

impl Attention {
    /// Short keyword used in JSON and the filter language.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::New => "new",
            Self::Updated => "updated",
        }
    }

    /// Capitalized keyword for table columns, consistent with state labels.
    pub fn column(self) -> &'static str {
        match self {
            Self::Reply => "Reply",
            Self::New => "New",
            Self::Updated => "Updated",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Reply => "Customer replied",
            Self::New => "New",
            Self::Updated => "Updated by others",
        }
    }

    /// One-character marker for compact lists.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Reply => "●",
            Self::New => "+",
            Self::Updated => "•",
        }
    }

    /// The ServiceNow condition selecting tickets with this attention; `Updated` is local only.
    /// `New` lists the new states of all kinds, as lists may span tables and no kind uses
    /// another kind's new state.
    pub fn atom(self) -> Option<Atom> {
        match self {
            Self::Reply => Some(Atom::new(
                "u_customer_reply_pending",
                Operator::Equals,
                vec!["true".to_owned()],
            )),
            Self::New => {
                let mut states: Vec<String> = Vec::new();
                for kind in TicketKind::TASK_KINDS {
                    if let Some(state) = kind.new_state()
                        && !states.iter().any(|known| known == state)
                    {
                        states.push(state.to_owned());
                    }
                }
                Some(Atom::new("state", Operator::In, states))
            }
            Self::Updated => None,
        }
    }
}

/// What is known locally to judge [`Attention::Updated`].
pub struct Context<'a> {
    pub seen: &'a Seen,
    /// The current user's user name; without it `Updated` is never reported.
    pub user_name: Option<&'a str>,
}

impl Context<'_> {
    pub fn attention(&self, kind: TicketKind, tracking: &Tracking) -> Option<Attention> {
        if tracking.reply_pending && kind.supports_reply() {
            return Some(Attention::Reply);
        }
        if kind
            .new_state()
            .is_some_and(|state| tracking.state_value == state)
        {
            return Some(Attention::New);
        }
        self.updated_by_others(tracking)
            .then_some(Attention::Updated)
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracking(state: &str, reply: bool, updated_by: &str) -> Tracking {
        Tracking {
            sys_id: "a".into(),
            state_value: state.into(),
            reply_pending: reply,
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
        };
        let tracking = tracking("2", false, "bob");
        assert_eq!(anonymous.attention(TicketKind::Incident, &tracking), None);
    }
}
