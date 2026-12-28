//! Ticket detail content shared by `spc show`, the TUI, and the GUI: labelled fields,
//! kind-specific sections, and the description/timeline document.

use crate::activity::{ActivityEntry, ActivityView, activity_document};
use crate::attachments::Attachment;
use crate::attention::Attention;
use crate::change::PlanField;
use crate::description::description_markdown;
use crate::images::{ImageRef, description_markers};
use crate::markdown::Document;
use crate::ticket::{Reference, Ticket, TicketKind};
use crate::watchers::display_list;

pub fn image_label(number: usize, image: &ImageRef) -> String {
    format!("[{number}] {} ({})", image.name, image.source.label())
}

pub fn attachment_label(number: usize, attachment: &Attachment) -> String {
    format!(
        "[{number}] {} ({})",
        attachment.display_name(),
        attachment.display_type()
    )
}

pub fn reference(reference: &Option<Reference>, missing: &str) -> String {
    reference
        .as_ref()
        .map_or_else(|| missing.to_owned(), |r| r.display_value.clone())
}

/// Labelled detail fields in display order (the caller is omitted for tables without one).
pub fn metadata_rows(
    kind: TicketKind,
    ticket: &Ticket,
    attention: Option<Attention>,
) -> Vec<(&'static str, String)> {
    let mut rows = if kind == TicketKind::Outage {
        outage_rows(ticket)
    } else if kind == TicketKind::Change {
        change_rows(ticket)
    } else {
        vec![
            ("Number", ticket.number.clone()),
            ("Short description", ticket.short_description.clone()),
            ("State", ticket.state.clone()),
            ("Priority", ticket.priority.clone()),
            ("Impact", text_or(&ticket.impact, "-")),
            ("Urgency", text_or(&ticket.urgency, "-")),
            ("Caller", reference(&ticket.caller_id, "-")),
            ("Affected user", reference(&ticket.u_affected_user, "-")),
            ("Opened by", reference(&ticket.opened_by, "-")),
            ("Company", reference(&ticket.company, "-")),
            ("Assigned to", reference(&ticket.assigned_to, "Unassigned")),
            (
                "Assignment group",
                reference(&ticket.assignment_group, "Unassigned"),
            ),
            (
                "Technical service",
                reference(&ticket.u_technical_service, "-"),
            ),
            ("Service offering", reference(&ticket.service_offering, "-")),
            ("Business service", reference(&ticket.business_service, "-")),
            ("Channel", text_or(&ticket.contact_type, "-")),
            (
                "Competence center",
                reference(&ticket.u_competence_center, "-"),
            ),
        ]
    };
    if kind != TicketKind::Change {
        if !kind.has_caller() {
            rows.retain(|(label, _)| *label != "Caller");
        }
        if kind.parent().is_some() {
            rows.retain(|(label, _)| TASK_ROWS.contains(label));
        }
        if kind == TicketKind::ChangeTask {
            rows.extend(change_task_rows(ticket));
        }
        if kind == TicketKind::Problem {
            rows.extend(problem_rows(ticket));
        }
    }
    for list in kind.readable_watcher_lists() {
        rows.push((list.label(), display_list(ticket.watchers.get(*list))));
    }
    if let Some(attention) = attention {
        let after_state = rows
            .iter()
            .position(|(label, _)| *label == "State")
            .map_or(0, |i| i + 1);
        rows.insert(after_state, ("Attention", attention.label().to_owned()));
    }
    rows
}

fn outage_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let outage = &ticket.outage;
    vec![
        ("Number", ticket.number.clone()),
        ("Short description", ticket.short_description.clone()),
        ("Type", text_or(&outage.outage_type, "-")),
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        ("Begin", text_or(&outage.begin, "-")),
        ("End", text_or(&outage.end, "-")),
        ("Duration", text_or(&outage.duration, "-")),
    ]
}

/// Detail fields of a change; the plans follow the description as sections.
fn change_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let change = &ticket.change_details;
    let mut rows = vec![
        ("Number", ticket.number.clone()),
        ("Short description", ticket.short_description.clone()),
        ("Type", text_or(&change.change_type, "-")),
        ("State", ticket.state.clone()),
        ("Phase", text_or(&change.phase, "-")),
        ("Approval", text_or(&change.approval, "-")),
        ("Risk", text_or(&change.risk, "-")),
        ("Priority", ticket.priority.clone()),
        ("Impact", text_or(&ticket.impact, "-")),
        ("Urgency", text_or(&ticket.urgency, "-")),
        ("Requested by", reference(&change.requested_by, "-")),
        ("Change manager", reference(&change.u_change_manager, "-")),
        ("Opened by", reference(&ticket.opened_by, "-")),
        ("Assigned to", reference(&ticket.assigned_to, "Unassigned")),
        (
            "Assignment group",
            reference(&ticket.assignment_group, "Unassigned"),
        ),
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        (
            "Competence center",
            reference(&ticket.u_competence_center, "-"),
        ),
        ("Planned start", text_or(&change.start_date, "-")),
        ("Planned end", text_or(&change.end_date, "-")),
        ("Actual start", text_or(&change.work_start, "-")),
        ("Actual end", text_or(&change.work_end, "-")),
        ("Conflict status", text_or(&change.conflict_status, "-")),
    ];
    if !change.close_code.is_empty() {
        rows.push(("Close code", change.close_code.clone()));
    }
    rows
}

/// Detail fields only change tasks have, appended to the task rows.
fn change_task_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let task = &ticket.change_task;
    let mut rows = vec![
        ("Type", text_or(&task.change_task_type, "-")),
        ("Planned start", text_or(&task.planned_start_date, "-")),
        ("Planned end", text_or(&task.planned_end_date, "-")),
    ];
    if task.on_hold {
        rows.push(("On hold", text_or(&task.on_hold_reason, "Yes")));
    }
    let close_code = &ticket.change_details.close_code;
    if !close_code.is_empty() {
        rows.push(("Close code", close_code.clone()));
    }
    rows
}

/// Detail fields only problems have, appended to the common rows.
fn problem_rows(ticket: &Ticket) -> Vec<(&'static str, String)> {
    let problem = &ticket.problem;
    let mut rows = vec![
        ("Configuration item", reference(&ticket.cmdb_ci, "-")),
        (
            "Known error",
            if problem.known_error { "Yes" } else { "No" }.to_owned(),
        ),
    ];
    if !problem.resolution_code.is_empty() {
        rows.push(("Resolution code", problem.resolution_code.clone()));
    }
    rows
}

/// Kind-specific detail sections as Markdown (empty ones are left out).
pub fn close_sections(kind: TicketKind, ticket: &Ticket) -> String {
    let change = &ticket.change_details;
    let problem = &ticket.problem;
    let outage = &ticket.outage;
    let details = if kind == TicketKind::Outage {
        ""
    } else {
        outage.details.as_str()
    };
    let mut markdown = String::new();
    let plans = PlanField::ALL.map(|field| (field.label(), field.current(change)));
    for (label, text) in plans.into_iter().chain([
        ("Cause notes", problem.cause_notes.as_str()),
        ("Workaround", problem.workaround.as_str()),
        ("Fix notes", problem.fix_notes.as_str()),
        ("Close notes", change.close_notes.as_str()),
        ("Details", details),
        ("Message", outage.message.as_str()),
    ]) {
        if !text.trim().is_empty() {
            markdown.push_str(&format!("\n## {label}\n\n{}\n", text.trim()));
        }
    }
    markdown
}

/// The possible next states of a change as a Markdown section.
pub fn next_states_section(states: &[String]) -> String {
    let mut markdown = "\n## Next states\n\n".to_owned();
    if states.is_empty() {
        markdown.push_str("*None.*\n");
    }
    for state in states {
        markdown.push_str(&format!("* {state}\n"));
    }
    markdown
}

/// Detail fields incident and change tasks have; the parent is listed under "Related".
const TASK_ROWS: [&str; 7] = [
    "Number",
    "Short description",
    "State",
    "Priority",
    "Opened by",
    "Assigned to",
    "Assignment group",
];

/// The description section as Markdown, with image markers numbered like the image list.
pub fn description_section(kind: TicketKind, ticket: &Ticket, images: &[ImageRef]) -> String {
    let markdown = description_markdown(
        ticket.description_html(kind),
        ticket.description_plain(kind),
        &description_markers(images),
    )
    .unwrap_or_else(|| "*No description available.*".to_owned());
    format!("## Description\n\n{markdown}\n")
}

/// Description, close sections, next states (followed by `transition_hint`), and the timeline.
pub fn detail_document(
    kind: TicketKind,
    ticket: &Ticket,
    images: &[ImageRef],
    next_states: Option<&[String]>,
    transition_hint: &str,
    activity: &[ActivityEntry],
    view: ActivityView,
) -> Document {
    let mut document = Document::default();
    document.markdown(description_section(kind, ticket, images));
    if kind.shows_close_sections() {
        document.markdown(close_sections(kind, ticket));
        if let Some(states) = next_states {
            document.markdown(format!(
                "{}\n{transition_hint}",
                next_states_section(states)
            ));
        }
    }
    document.append(activity_document(activity, view, images));
    document
}

pub fn text_or(value: &str, missing: &str) -> String {
    if value.is_empty() {
        missing.to_owned()
    } else {
        value.to_owned()
    }
}
