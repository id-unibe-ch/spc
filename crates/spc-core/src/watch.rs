//! Change detection for `spc daemon`: compares freshly loaded tickets with the previous
//! snapshot and reports what deserves a notification.

use std::collections::{HashMap, HashSet};

use crate::attention::{Attention, customer_reply};
use crate::config::NotifySettings;
use crate::ticket::{TicketKind, TicketSummary};

const SYSTEM_USER: &str = "system";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Reply,
    /// The customer commented on a resolved ticket.
    ResolvedReply,
    AssignedToMe,
    NewInGroup,
    Updated,
    /// A change to a ticket that is only in scope because the user watches it.
    Watched,
}

impl Event {
    pub fn label(self) -> &'static str {
        match self {
            Self::Reply => "Customer reply",
            Self::ResolvedReply => "Customer reply on resolved ticket",
            Self::AssignedToMe => "Assigned to you",
            Self::NewInGroup => "New in your group",
            Self::Updated => "Updated",
            Self::Watched => "Watched ticket updated",
        }
    }

    fn enabled(self, settings: &NotifySettings) -> bool {
        match self {
            Self::Reply => settings.reply,
            Self::ResolvedReply => settings.resolved_reply,
            Self::AssignedToMe => settings.assigned_to_me,
            Self::NewInGroup => settings.new_in_group,
            Self::Updated => settings.updated,
            Self::Watched => settings.watched,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notification {
    pub kind: TicketKind,
    pub event: Event,
    pub number: String,
    pub short_description: String,
    pub updated_by: String,
}

#[derive(Clone, Debug)]
struct Entry {
    /// A customer reply that counts ([`customer_reply`]): not on the user's own tickets.
    reply: Option<Attention>,
    assigned_to_me: bool,
    updated_on: String,
}

pub struct Watcher {
    user_sys_id: String,
    user_name: String,
    groups: HashSet<String>,
    settings: NotifySettings,
    tickets: HashMap<String, Entry>,
    seeded: Vec<TicketKind>,
}

impl Watcher {
    pub fn new(
        user_sys_id: String,
        user_name: String,
        groups: impl IntoIterator<Item = String>,
        settings: NotifySettings,
    ) -> Self {
        Self {
            user_sys_id,
            user_name,
            groups: groups.into_iter().collect(),
            settings,
            tickets: HashMap::new(),
            seeded: Vec::new(),
        }
    }

    /// Records the loaded tickets of `kind` and returns the enabled notifications. The first
    /// load of a kind only seeds the snapshot, so starting the daemon is silent. Tickets missing
    /// from a load are kept, as loads are limited to the most recently updated ones.
    pub fn update(&mut self, kind: TicketKind, tickets: &[TicketSummary]) -> Vec<Notification> {
        let seeded = self.seeded.contains(&kind);
        if !seeded {
            self.seeded.push(kind);
        }
        let mut notifications = Vec::new();
        for ticket in tickets {
            let tracking = &ticket.tracking;
            if tracking.sys_id.is_empty() {
                continue;
            }
            let entry = Entry {
                reply: customer_reply(kind, tracking, Some(&self.user_sys_id)),
                assigned_to_me: ticket
                    .assigned_to
                    .as_ref()
                    .and_then(|user| user.sys_id())
                    .is_some_and(|id| id == self.user_sys_id),
                updated_on: tracking.updated_on.clone(),
            };
            let previous = self.tickets.insert(tracking.sys_id.clone(), entry.clone());
            if !seeded {
                continue;
            }
            if let Some(event) = self
                .event(kind, ticket, &entry, previous.as_ref())
                .filter(|event| event.enabled(&self.settings))
            {
                notifications.push(Notification {
                    kind,
                    event,
                    number: ticket.number.clone(),
                    short_description: ticket.short_description.clone(),
                    updated_by: tracking.updated_by.clone(),
                });
            }
        }
        notifications
    }

    fn event(
        &self,
        kind: TicketKind,
        ticket: &TicketSummary,
        entry: &Entry,
        previous: Option<&Entry>,
    ) -> Option<Event> {
        let changed = previous.is_none_or(|previous| entry.updated_on > previous.updated_on);
        if !changed {
            return None;
        }
        let by_other = self.updated_by_other(&ticket.tracking.updated_by);
        if kind == TicketKind::Outage {
            return by_other.then_some(Event::Updated);
        }
        let in_group = ticket
            .assignment_group
            .as_ref()
            .and_then(|group| group.sys_id())
            .is_some_and(|id| self.groups.contains(id));
        if !entry.assigned_to_me && !in_group {
            // Only loaded because the user watches it; a new entry means someone added them.
            return by_other.then_some(Event::Watched);
        }
        // Resolving or reopening a ticket with a pending reply is no new reply.
        if let Some(reply) = entry.reply
            && !previous.is_some_and(|previous| previous.reply.is_some())
        {
            return Some(if reply == Attention::ResolvedReply {
                Event::ResolvedReply
            } else {
                Event::Reply
            });
        }
        if entry.assigned_to_me
            && !previous.is_some_and(|previous| previous.assigned_to_me)
            && by_other
        {
            return Some(Event::AssignedToMe);
        }
        if previous.is_none()
            && in_group
            && kind
                .new_state()
                .is_some_and(|state| ticket.tracking.state_value == state)
        {
            return Some(Event::NewInGroup);
        }
        (previous.is_some() && by_other).then_some(Event::Updated)
    }

    fn updated_by_other(&self, updated_by: &str) -> bool {
        !updated_by.is_empty()
            && updated_by != SYSTEM_USER
            && !updated_by.eq_ignore_ascii_case(&self.user_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ticket::{Reference, Tracking};

    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const GROUP: &str = "cccccccccccccccccccccccccccccccc";

    fn reference(table: &str, id: &str) -> Option<Reference> {
        Some(Reference {
            display_value: id.into(),
            link: Some(format!("https://portal.example/api/now/table/{table}/{id}")),
        })
    }

    fn ticket(sys_id: &str, assignee: &str, updated_on: &str, updated_by: &str) -> TicketSummary {
        TicketSummary {
            number: format!("INC{sys_id}"),
            short_description: "Printer".into(),
            state: "New".into(),
            priority: String::new(),
            assignment_group: reference("sys_user_group", GROUP),
            assigned_to: (!assignee.is_empty())
                .then(|| reference("sys_user", assignee))
                .flatten(),
            cmdb_ci: None,
            outage: Default::default(),
            tracking: Tracking {
                sys_id: sys_id.into(),
                state_value: "2".into(),
                reply_pending: false,
                customer_sys_id: String::new(),
                updated_on: updated_on.into(),
                updated_by: updated_by.into(),
            },
            ..TicketSummary::default()
        }
    }

    fn watcher(settings: NotifySettings) -> Watcher {
        Watcher::new(ME.into(), "me".into(), [GROUP.to_owned()], settings)
    }

    fn events(notifications: Vec<Notification>) -> Vec<(String, Event)> {
        notifications
            .into_iter()
            .map(|notification| (notification.number, notification.event))
            .collect()
    }

    #[test]
    fn first_load_is_silent_and_unchanged_tickets_stay_silent() {
        let mut watcher = watcher(NotifySettings::default());
        let mut existing = ticket("1", "", "2026-01-01 10:00:00", "other");
        existing.tracking.reply_pending = true;
        assert!(
            watcher
                .update(TicketKind::Incident, &[existing.clone()])
                .is_empty()
        );
        assert!(watcher.update(TicketKind::Incident, &[existing]).is_empty());
    }

    #[test]
    fn detects_reply_assignment_new_and_update() {
        let mut watcher = watcher(NotifySettings::default());
        let quiet = ticket("1", "", "2026-01-01 10:00:00", "other");
        let mine = ticket("2", OTHER, "2026-01-01 10:00:00", "other");
        let updated = ticket("3", "", "2026-01-01 10:00:00", "other");
        watcher.update(
            TicketKind::Incident,
            &[quiet.clone(), mine.clone(), updated.clone()],
        );

        let mut reply = quiet;
        reply.tracking.reply_pending = true;
        reply.tracking.updated_on = "2026-01-01 11:00:00".into();
        let mut assigned = mine;
        assigned.assigned_to = reference("sys_user", ME);
        assigned.tracking.updated_on = "2026-01-01 11:00:00".into();
        let mut changed = updated;
        changed.tracking.updated_on = "2026-01-01 11:00:00".into();
        let mut new = ticket("4", "", "2026-01-01 11:00:00", "other");
        new.tracking.state_value = TicketKind::Incident.new_state().unwrap().into();

        assert_eq!(
            events(watcher.update(TicketKind::Incident, &[reply, assigned, changed, new])),
            vec![
                ("INC1".into(), Event::Reply),
                ("INC2".into(), Event::AssignedToMe),
                ("INC3".into(), Event::Updated),
                ("INC4".into(), Event::NewInGroup),
            ]
        );
    }

    #[test]
    fn detects_new_change_requests_in_their_initial_state() {
        let mut watcher = watcher(NotifySettings::default());
        let mut existing = ticket("1", "", "2026-01-01 10:00:00", "other");
        existing.number = "CHG001".into();
        assert!(
            watcher
                .update(TicketKind::Change, std::slice::from_ref(&existing))
                .is_empty()
        );

        let mut change = ticket("2", "", "2026-01-01 11:00:00", "other");
        change.number = "CHG002".into();
        change.tracking.state_value = "-5".into();

        assert_eq!(
            events(watcher.update(TicketKind::Change, &[existing, change])),
            vec![("CHG002".into(), Event::NewInGroup)]
        );
    }

    #[test]
    fn outage_updates_notify_as_public_record_updates() {
        let mut watcher = watcher(NotifySettings::default());
        let mut outage = ticket("OUT1", "", "2026-01-01 10:00:00", "other");
        outage.number = "OUT1".into();
        outage.assignment_group = None;
        watcher.update(TicketKind::Outage, &[outage.clone()]);
        outage.tracking.updated_on = "2026-01-01 11:00:00".into();

        assert_eq!(
            events(watcher.update(TicketKind::Outage, &[outage])),
            vec![("OUT1".into(), Event::Updated)]
        );
    }

    #[test]
    fn ignores_own_and_system_updates_and_replies_on_kinds_without_replies() {
        let mut watcher = watcher(NotifySettings::default());
        let ticket_a = ticket("1", "", "2026-01-01 10:00:00", "other");
        watcher.update(TicketKind::IncidentTask, std::slice::from_ref(&ticket_a));
        for updated_by in ["me", "ME", "system"] {
            let mut later = ticket_a.clone();
            later.tracking.updated_on = format!("2026-01-01 1{}:00:00", updated_by.len());
            later.tracking.updated_by = updated_by.into();
            later.tracking.reply_pending = true;
            assert!(
                watcher
                    .update(TicketKind::IncidentTask, &[later])
                    .is_empty(),
                "{updated_by}"
            );
        }
    }

    #[test]
    fn changes_to_watched_only_tickets_are_reported_as_watched() {
        let mut loud = watcher(NotifySettings::default());
        let mut watched = ticket("1", OTHER, "2026-01-01 10:00:00", "other");
        watched.assignment_group = reference("sys_user_group", OTHER);
        loud.update(TicketKind::Incident, std::slice::from_ref(&watched));

        let mut replied = watched.clone();
        replied.tracking.reply_pending = true;
        replied.tracking.updated_on = "2026-01-01 11:00:00".into();
        let mut added = ticket("2", "", "2026-01-01 11:00:00", "other");
        added.assignment_group = reference("sys_user_group", OTHER);
        added.tracking.state_value = TicketKind::Incident.new_state().unwrap().into();
        let mut own = added.clone();
        own.tracking.sys_id = "3".into();
        own.number = "INC3".into();
        own.tracking.updated_by = "me".into();
        assert_eq!(
            events(loud.update(TicketKind::Incident, &[replied, added, own])),
            vec![
                ("INC1".into(), Event::Watched),
                ("INC2".into(), Event::Watched),
            ]
        );

        let mut quiet = watcher(NotifySettings {
            watched: false,
            ..NotifySettings::default()
        });
        quiet.update(TicketKind::Incident, std::slice::from_ref(&watched));
        watched.tracking.updated_on = "2026-01-01 12:00:00".into();
        assert!(quiet.update(TicketKind::Incident, &[watched]).is_empty());
    }

    #[test]
    fn disabled_events_are_not_reported() {
        let mut watcher = watcher(NotifySettings {
            updated: false,
            ..NotifySettings::default()
        });
        let original = ticket("1", "", "2026-01-01 10:00:00", "other");
        watcher.update(TicketKind::Incident, std::slice::from_ref(&original));
        let mut later = original;
        later.tracking.updated_on = "2026-01-01 11:00:00".into();
        assert!(watcher.update(TicketKind::Incident, &[later]).is_empty());
    }

    #[test]
    fn replies_on_resolved_tickets_have_their_own_event_and_own_tickets_none() {
        let original = ticket("1", ME, "2026-01-01 10:00:00", "other");
        let mut own = ticket("2", ME, "2026-01-01 10:00:00", "other");
        own.tracking.customer_sys_id = ME.into();
        let mut resolved = original.clone();
        resolved.tracking.state_value = "6".into();
        resolved.tracking.reply_pending = true;
        resolved.tracking.customer_sys_id = OTHER.into();
        resolved.tracking.updated_on = "2026-01-01 11:00:00".into();
        let mut own_reply = own.clone();
        own_reply.tracking.reply_pending = true;
        own_reply.tracking.updated_on = "2026-01-01 11:00:00".into();

        let mut loud = watcher(NotifySettings::default());
        loud.update(TicketKind::Incident, &[original.clone(), own.clone()]);
        assert_eq!(
            events(loud.update(TicketKind::Incident, &[resolved.clone(), own_reply.clone()])),
            vec![
                ("INC1".into(), Event::ResolvedReply),
                // The user's own comment is an ordinary update (by "other" here).
                ("INC2".into(), Event::Updated),
            ]
        );
        assert_eq!(
            Event::ResolvedReply.label(),
            "Customer reply on resolved ticket"
        );

        let mut quiet = watcher(NotifySettings {
            resolved_reply: false,
            ..NotifySettings::default()
        });
        quiet.update(TicketKind::Incident, &[original]);
        assert!(quiet.update(TicketKind::Incident, &[resolved]).is_empty());
    }
}
