use std::io::IsTerminal;

use clap::{Args, Subcommand, ValueEnum};
use comfy_table::{Attribute, Cell, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use termimad::MadSkin;

use crate::cli::GlobalArgs;
use crate::client::ServiceNowClient;
use crate::credentials::KeyringCredentialStore;
use crate::description::description_markdown;
use crate::incident::{
    Incident, IncidentListRequest, IncidentSummary, Reference, normalize_incident_number,
};

#[derive(Debug, Args)]
pub struct IncidentCommand {
    #[command(subcommand)]
    pub action: IncidentAction,
}

#[derive(Debug, Subcommand)]
pub enum IncidentAction {
    /// List incidents
    List(ListArgs),
    /// Show a single incident
    Show(ShowArgs),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

impl IncidentCommand {
    pub async fn run(self, global: &GlobalArgs) -> anyhow::Result<()> {
        match self.action {
            IncidentAction::List(args) => args.run(global).await,
            IncidentAction::Show(args) => args.run(global).await,
        }
    }
}

fn client() -> anyhow::Result<ServiceNowClient> {
    ServiceNowClient::new(&KeyringCredentialStore::load()?)
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum number of incidents to return
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: u32,
    /// Number of incidents to skip
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
}

impl ListArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let request = IncidentListRequest::new(self.limit, self.offset)?;
        let incidents = client()?.list_incidents(request).await?;
        let output = match self.format {
            OutputFormat::Json => serde_json::to_string_pretty(&incidents)?,
            OutputFormat::Text => format_incident_list(&incidents),
        };
        println!("{output}");
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
}

impl ShowArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let number = normalize_incident_number(&self.number)?;
        let incident = client()?.incident(number).await?;
        match self.format {
            OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&incident)?),
            OutputFormat::Text => {
                let styled = std::io::stdout().is_terminal();
                println!("{}", format_incident_metadata(&incident));
                println!();
                print!("{}", format_description(&incident, styled));
            }
        }
        Ok(())
    }
}

fn new_table() -> Table {
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic);
    table
}

fn header(label: &str) -> Cell {
    Cell::new(label).add_attribute(Attribute::Bold)
}

fn reference(reference: &Option<Reference>, missing: &str) -> String {
    reference
        .as_ref()
        .map_or_else(|| missing.to_owned(), |r| r.display_value.clone())
}

pub fn format_incident_list(incidents: &[IncidentSummary]) -> String {
    if incidents.is_empty() {
        return "No incidents found.".to_owned();
    }

    let mut table = new_table();
    table.set_header(
        [
            "Number",
            "Priority",
            "State",
            "Assignment group",
            "Short description",
        ]
        .map(header),
    );
    for incident in incidents {
        table.add_row([
            incident.number.clone(),
            incident.priority.clone(),
            incident.state.clone(),
            reference(&incident.assignment_group, "Unassigned"),
            incident.short_description.clone(),
        ]);
    }
    table.to_string()
}

pub fn format_incident_metadata(incident: &Incident) -> String {
    let rows = [
        ("Number", incident.number.clone()),
        ("Short description", incident.short_description.clone()),
        ("State", incident.state.clone()),
        ("Priority", incident.priority.clone()),
        (
            "Assigned to",
            reference(&incident.assigned_to, "Unassigned"),
        ),
        (
            "Assignment group",
            reference(&incident.assignment_group, "Unassigned"),
        ),
        (
            "Technical service",
            reference(&incident.u_technical_service, "-"),
        ),
        (
            "Service offering",
            reference(&incident.service_offering, "-"),
        ),
        (
            "Business service",
            reference(&incident.business_service, "-"),
        ),
    ];

    let mut table = new_table();
    for (label, value) in rows {
        table.add_row([header(label), Cell::new(value)]);
    }
    table.to_string()
}

/// Renders the description as styled Markdown on a terminal, or as raw Markdown otherwise.
pub fn format_description(incident: &Incident, styled: bool) -> String {
    let markdown = description_markdown(&incident.u_description_html, &incident.description)
        .unwrap_or_else(|| "*No description available.*".to_owned());
    let markdown = format!("## Description\n\n{markdown}\n");
    if styled {
        MadSkin::default().term_text(&markdown).to_string()
    } else {
        markdown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incident() -> Incident {
        serde_json::from_str(
            r#"{"number":"INC001","short_description":"Cannot sign in","state":"In Progress","priority":"2 - High","assigned_to":{"display_value":"Ada Lovelace","link":"https://x.invalid/u/1"},"assignment_group":"","u_description_html":"<h1>Steps</h1><p>Reset <b>password</b></p>","description":"plain","business_service":{"display_value":"Email","link":"https://x.invalid/s/1"}}"#,
        )
        .unwrap()
    }

    #[test]
    fn list_renders_table_or_empty_message() {
        assert_eq!(format_incident_list(&[]), "No incidents found.");

        let summary: IncidentSummary = serde_json::from_str(
            r#"{"number":"INC001","short_description":"Broken","state":"New","priority":"3 - Moderate","assignment_group":{"display_value":"Service Desk"}}"#,
        )
        .unwrap();
        let output = format_incident_list(&[summary]);

        assert!(output.contains("Assignment group"));
        assert!(output.contains('│'));
        for value in ["INC001", "3 - Moderate", "New", "Service Desk", "Broken"] {
            assert!(output.contains(value), "{value} missing in {output}");
        }
    }

    #[test]
    fn metadata_table_shows_references_and_placeholders() {
        let output = format_incident_metadata(&incident());

        assert!(output.contains("Ada Lovelace"));
        assert!(output.contains("Unassigned"));
        assert!(output.contains("Email"));
        assert!(!output.contains("https://x.invalid"));
    }

    #[test]
    fn plain_description_is_markdown_without_ansi() {
        let output = format_description(&incident(), false);

        assert!(output.contains("# Steps"));
        assert!(output.contains("**password**"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn styled_description_renders_markdown() {
        let output = format_description(&incident(), true);

        assert!(output.contains("Steps"));
        assert!(output.contains("password"));
        assert!(!output.contains("**password**"));
    }
}
