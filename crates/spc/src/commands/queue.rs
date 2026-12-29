//! A one-shot queue list and a persistent, interactive service-desk work loop.

use std::io::IsTerminal;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use dialoguer::{FuzzySelect, Select};

use spc_core::actions;
use spc_core::client::{CurrentUser, ServiceNowClient};
use spc_core::columns::{ColumnSet, ListColumn};
use spc_core::credentials::KeyringCredentialStore;
use spc_core::journal::JournalKind;
use spc_core::queue::{self, QueueEntry};
use spc_core::seen::Seen;
use spc_core::ticket::TicketKind;

use super::row::{ColumnArgs, clean, compact, shorten};
use super::ticket::{OutputFormat, ShowArgs, Terminal};

#[derive(Debug, Args)]
pub struct QueueCommand {
    #[command(subcommand)]
    action: Option<QueueAction>,
    #[command(flatten)]
    columns: ColumnArgs,
}

#[derive(Debug, Subcommand)]
enum QueueAction {
    /// Select tickets, view details, and work on them without leaving the queue
    Work,
}

impl QueueCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        if matches!(self.action, Some(QueueAction::Work))
            && (!std::io::stdin().is_terminal() || !std::io::stderr().is_terminal())
        {
            bail!("`spc queue work` needs an interactive terminal");
        }
        let columns = self.columns.resolve(ColumnSet::Tickets)?;
        let client = super::connect(&KeyringCredentialStore::load()?).await?;
        let user = client.current_user().await?;
        match self.action {
            Some(QueueAction::Work) => work(&client, &user, &columns).await,
            None => {
                let entries = load(&client, &user).await?;
                println!("{}", format_entries(&entries, &columns));
                Ok(())
            }
        }
    }
}

async fn load(client: &ServiceNowClient, user: &CurrentUser) -> anyhow::Result<Vec<QueueEntry>> {
    let user_id = user
        .user_sys_id
        .as_deref()
        .context("current user response has no user sys_id")?;
    let seen = Seen::load_or_warn(&mut |warning| eprintln!("warning: {warning}"));
    queue::load(
        client,
        user_id,
        user.user_name.as_deref().unwrap_or(""),
        &seen,
    )
    .await
}

/// One line per ticket: number, type and reason, last update, then the other columns.
fn label(entry: &QueueEntry, columns: &[ListColumn]) -> String {
    let summary = &entry.ticket.summary;
    let kind = entry.ticket.kind;
    let mut label = clean(&summary.number);
    if columns.contains(&ListColumn::Type) {
        label.push_str(&format!(" [{}]", kind.noun()));
    }
    if columns.contains(&ListColumn::Attention) {
        label.push_str(&format!(" {}", entry.attention.column()));
    }
    let values = columns
        .iter()
        .filter(|column| {
            !matches!(
                column,
                ListColumn::Number | ListColumn::Type | ListColumn::Attention
            )
        })
        .map(|column| compact(*column, kind, summary));
    for value in std::iter::once(clean(&summary.tracking.updated_on)).chain(values) {
        if !value.is_empty() {
            label.push_str(" · ");
            label.push_str(&value);
        }
    }
    label
}

fn format_entries(entries: &[QueueEntry], columns: &[ListColumn]) -> String {
    if entries.is_empty() {
        return "Queue is empty.".to_owned();
    }
    let mut lines = vec![format!(
        "Queue (oldest update first; {} tickets):",
        entries.len()
    )];
    lines.extend(entries.iter().map(|entry| label(entry, columns)));
    lines.join("\n")
}

#[derive(Clone, Copy)]
enum WorkAction {
    Reply,
    WorkNote,
    Resolve,
    Transition,
    AssignPerson,
    AssignGroup,
    Categorize,
}

impl WorkAction {
    fn for_kind(kind: TicketKind) -> Vec<(Self, &'static str)> {
        let mut actions = Vec::new();
        if kind.supports_reply() {
            actions.push((Self::Reply, "Reply to customer"));
        }
        actions.push((Self::WorkNote, "Add work note"));
        if kind.supports_resolve() {
            actions.push((Self::Resolve, "Resolve"));
        }
        if kind.supports_change_process() {
            actions.push((Self::Transition, "Transition change"));
        }
        actions.push((Self::AssignPerson, "Assign person"));
        actions.push((Self::AssignGroup, "Change assignment group"));
        if kind.supports_categorize() {
            actions.push((Self::Categorize, "Categorize"));
        }
        actions
    }

    async fn run(
        self,
        client: &ServiceNowClient,
        kind: TicketKind,
        number: &str,
    ) -> anyhow::Result<()> {
        let mut ui = Terminal;
        match self {
            Self::Reply => {
                actions::add_journal(client, kind, number, JournalKind::Comment, None, &mut ui)
                    .await
            }
            Self::WorkNote => {
                actions::add_journal(client, kind, number, JournalKind::WorkNote, None, &mut ui)
                    .await
            }
            Self::Resolve => actions::resolve(client, kind, number, None, None, &mut ui).await,
            Self::Transition => {
                actions::transition_change(client, number, None, None, None, &mut ui).await
            }
            Self::AssignPerson => actions::assigned_to(client, kind, number, false, &mut ui).await,
            Self::AssignGroup => {
                actions::assignment_group(client, kind, number, None, &mut ui).await
            }
            Self::Categorize => actions::categorize(client, kind, number, None, &mut ui).await,
        }
    }
}

async fn work(
    client: &ServiceNowClient,
    user: &CurrentUser,
    columns: &[ListColumn],
) -> anyhow::Result<()> {
    loop {
        let entries = load(client, user).await?;
        if entries.is_empty() {
            println!("Queue is empty.");
            let choices = ["Refresh", "Exit"];
            match Select::new()
                .with_prompt("Queue")
                .items(choices)
                .interact_opt()?
            {
                Some(0) => continue,
                _ => return Ok(()),
            }
        }
        // Longer labels would wrap and break the redrawing of the picker.
        let max_width = crossterm::terminal::size().map_or(100, |(width, _)| usize::from(width));
        let mut labels: Vec<_> = entries
            .iter()
            .map(|entry| shorten(&label(entry, columns), max_width.saturating_sub(4)))
            .collect();
        labels.push("Refresh".to_owned());
        labels.push("Exit".to_owned());
        let choice = FuzzySelect::new()
            .with_prompt("Choose a ticket (Esc to exit)")
            .items(&labels)
            .interact_opt()?;
        let Some(index) = choice else { return Ok(()) };
        if index == entries.len() {
            continue;
        }
        if index > entries.len() {
            return Ok(());
        }
        let entry = &entries[index];
        let kind = entry.ticket.kind;
        let number = &entry.ticket.summary.number;
        loop {
            if let Err(error) = (ShowArgs {
                number: number.clone(),
                open: false,
                format: OutputFormat::Text,
                timeline: false,
            })
            .run_with_client(kind, client)
            .await
            {
                eprintln!("Could not show {number}: {error:#}");
                break;
            }
            let actions = WorkAction::for_kind(kind);
            let mut options: Vec<_> = actions.iter().map(|(_, label)| *label).collect();
            options.extend(["Refresh details", "Back to queue", "Exit"]);
            match Select::new()
                .with_prompt(format!("Work on {number}"))
                .items(&options)
                .interact_opt()?
            {
                Some(index) if index < actions.len() => {
                    if let Err(error) = actions[index].0.run(client, kind, number).await {
                        eprintln!("Could not update {number}: {error:#}");
                    }
                    break;
                }
                Some(index) if index == actions.len() => continue,
                Some(index) if index == actions.len() + 1 => break,
                _ => return Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spc_core::attention::Attention;
    use spc_core::ticket::{ListedTicket, TicketSummary};

    #[test]
    fn list_has_no_selection_numbers_or_prompt() {
        let entries = [QueueEntry {
            ticket: ListedTicket::from_summary(
                TicketKind::Incident,
                TicketSummary {
                    number: "INC001".to_owned(),
                    short_description: "Printer broken".to_owned(),
                    ..TicketSummary::default()
                },
            ),
            attention: Attention::New,
        }];
        let output = format_entries(&entries, &ColumnSet::Tickets.default_columns());
        assert!(output.contains("\nINC001 [incident] New · Printer broken"));
        assert!(!output.contains("\n  1."));
        assert!(!output.contains("pick a number"));
        assert_eq!(format_entries(&[], &[]), "Queue is empty.");
    }

    #[test]
    fn only_offers_supported_work_actions() {
        let incident = WorkAction::for_kind(TicketKind::Incident);
        assert!(
            incident
                .iter()
                .any(|(_, label)| *label == "Reply to customer")
        );
        assert!(incident.iter().any(|(_, label)| *label == "Resolve"));
        let change = WorkAction::for_kind(TicketKind::Change);
        assert!(
            change
                .iter()
                .any(|(_, label)| *label == "Transition change")
        );
        assert!(
            !change
                .iter()
                .any(|(_, label)| *label == "Reply to customer")
        );
        assert!(!change.iter().any(|(_, label)| *label == "Resolve"));
        let task = WorkAction::for_kind(TicketKind::IncidentTask);
        assert!(!task.iter().any(|(_, label)| *label == "Categorize"));
    }
}
