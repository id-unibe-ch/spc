//! Everything the ticket detail views show, loaded in parallel.

use crate::actions::{
    images_from_attachments, load_activity, load_attachments, load_related, load_watchers,
};
use crate::activity::ActivityEntry;
use crate::attachments::Attachment;
use crate::attention::Attention;
use crate::client::ServiceNowClient;
use crate::images::{ImageRef, link_inline_images};
use crate::ticket::{Related, Ticket, TicketKind};

pub struct Detail {
    pub kind: TicketKind,
    pub ticket: Ticket,
    pub activity: Vec<ActivityEntry>,
    pub attachments: Vec<Attachment>,
    pub images: Vec<ImageRef>,
    pub related: Related,
    /// The possible next states of a change.
    pub next_states: Option<Vec<String>>,
    pub warnings: Vec<String>,
    /// Computed before the ticket is marked seen, so the pane still says why it was flagged.
    pub attention: Option<Attention>,
}

/// Loads a ticket with its activity, attachments, images, related records, watchers, and
/// (for changes) next states; partial failures become warnings.
pub async fn fetch_detail(
    client: &ServiceNowClient,
    kind: TicketKind,
    number: &str,
) -> anyhow::Result<Detail> {
    let mut ticket = client.ticket(kind, number).await?;
    let mut activity_warnings = Vec::new();
    let mut attachment_warnings = Vec::new();
    let mut related_warnings = Vec::new();
    let mut state_warnings = Vec::new();
    let mut warn_activity = |text| activity_warnings.push(text);
    let mut warn_attachments = |text| attachment_warnings.push(text);
    let mut warn_related = |text| related_warnings.push(text);
    let mut watcher_warnings = Vec::new();
    let mut warn_watchers = |text| watcher_warnings.push(text);
    let (activity, attachments, related, watchers, next_states) = tokio::join!(
        load_activity(client, kind, &ticket, true, &mut warn_activity),
        load_attachments(client, kind, &ticket, &mut warn_attachments),
        load_related(client, kind, &ticket, &mut warn_related),
        load_watchers(client, kind, &ticket, &mut warn_watchers),
        async {
            if !kind.supports_change_process() {
                return None;
            }
            match client.next_states(&ticket.sys_id).await {
                Ok(states) => Some(states.lines()),
                Err(error) => {
                    state_warnings.push(format!("could not load the next states: {error:#}"));
                    None
                }
            }
        },
    );
    let mut images = if kind.supports_images() {
        images_from_attachments(client, kind, &ticket, &attachments)
    } else {
        Vec::new()
    };
    if kind.supports_images() {
        link_inline_images(&mut images, &activity, client.base_url());
    }
    activity_warnings.extend(attachment_warnings);
    activity_warnings.extend(related_warnings);
    activity_warnings.extend(watcher_warnings);
    activity_warnings.extend(state_warnings);
    ticket.watchers = watchers;
    Ok(Detail {
        kind,
        ticket,
        activity,
        attachments,
        images,
        related,
        next_states,
        warnings: activity_warnings,
        attention: None,
    })
}
