use std::io::IsTerminal;

use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use comfy_table::{Attribute, Cell, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use termimad::MadSkin;

use crate::cli::GlobalArgs;
use crate::client::ServiceNowClient;
use crate::credentials::KeyringCredentialStore;
use crate::description::description_markdown;
use crate::images::{
    self, ImageRef, collect_images, description_markers, render_in_terminal, temp_file_name,
    terminal_graphics_supported, write_temp_image,
};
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
    /// List images of an incident and open one in the browser
    Images(ImagesArgs),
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
            IncidentAction::Images(args) => args.run(global).await,
        }
    }
}

fn client() -> anyhow::Result<ServiceNowClient> {
    ServiceNowClient::new(&KeyringCredentialStore::load()?)
}

/// Collects description images and image attachments; attachment errors only produce a warning.
async fn load_images(client: &ServiceNowClient, incident: &Incident) -> Vec<ImageRef> {
    let attachments = if incident.sys_id.is_empty() {
        Vec::new()
    } else {
        client
            .image_attachments(&incident.sys_id)
            .await
            .unwrap_or_else(|error| {
                eprintln!("warning: could not load attachments: {error:#}");
                Vec::new()
            })
    };
    collect_images(
        &incident.u_description_html,
        client.base_url(),
        &attachments,
    )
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
        let client = client()?;
        let incident = client.incident(number).await?;
        match self.format {
            OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&incident)?),
            OutputFormat::Text => {
                let images = load_images(&client, &incident).await;
                let styled = std::io::stdout().is_terminal();
                println!("{}", format_incident_metadata(&incident));
                println!();
                print!("{}", format_description(&incident, &images, styled));
                if !images.is_empty() {
                    println!();
                    print_images(&client, &incident.number, &images, styled).await;
                }
            }
        }
        Ok(())
    }
}

/// Prints the image list and, on terminals with graphics support, the images themselves.
async fn print_images(client: &ServiceNowClient, number: &str, images: &[ImageRef], styled: bool) {
    let graphics = styled && terminal_graphics_supported();
    print!("{}", render_markdown("## Images\n", styled));
    for (index, image) in images.iter().enumerate() {
        println!("{}", image_label(index + 1, image));
        if graphics {
            let rendered = match images::fetch(client, image).await {
                Ok(download) => render_in_terminal(&download.bytes),
                Err(error) => Err(error),
            };
            if let Err(error) = rendered {
                println!("  could not display image: {error:#}");
            }
        }
    }
    println!();
    println!("Open in browser: spc incident images {number} [--open <N>]");
}

#[derive(Debug, Args)]
pub struct ImagesArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// Open image N (1-based) in the browser without prompting
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub open: Option<u32>,
}

impl ImagesArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        let number = normalize_incident_number(&self.number)?;
        let client = client()?;
        let incident = client.incident(number).await?;
        let images = load_images(&client, &incident).await;
        if images.is_empty() {
            println!("No images found.");
            return Ok(());
        }

        let index = match self.open {
            Some(open) => {
                let open = open as usize;
                if open > images.len() {
                    bail!(
                        "image {open} does not exist; choose between 1 and {}",
                        images.len()
                    );
                }
                open - 1
            }
            None if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => {
                let labels: Vec<String> = images
                    .iter()
                    .enumerate()
                    .map(|(index, image)| image_label(index + 1, image))
                    .collect();
                let selection = dialoguer::Select::new()
                    .with_prompt("Open image in browser (Esc to cancel)")
                    .items(&labels)
                    .default(0)
                    .interact_opt()?;
                match selection {
                    Some(index) => index,
                    None => return Ok(()),
                }
            }
            None => {
                println!("{}", format_image_list(&images));
                return Ok(());
            }
        };

        let image = &images[index];
        let download = images::fetch(&client, image).await?;
        let content_type = download.content_type.as_deref().unwrap_or_default();
        let file_name = temp_file_name(&incident.number, index + 1, &image.name, content_type);
        let path = write_temp_image(&file_name, &download.bytes)?;
        open::that_detached(&path)
            .with_context(|| format!("failed to open {} in the browser", path.display()))?;
        println!("Opened {}", path.display());
        Ok(())
    }
}

fn image_label(number: usize, image: &ImageRef) -> String {
    format!("[{number}] {} ({})", image.name, image.source.label())
}

pub fn format_image_list(images: &[ImageRef]) -> String {
    let mut table = new_table();
    table.set_header(["#", "Name", "Source", "Type"].map(header));
    for (index, image) in images.iter().enumerate() {
        table.add_row([
            (index + 1).to_string(),
            image.name.clone(),
            image.source.label().to_owned(),
            image.content_type.clone().unwrap_or_else(|| "-".to_owned()),
        ]);
    }
    table.to_string()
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
pub fn format_description(incident: &Incident, images: &[ImageRef], styled: bool) -> String {
    let markdown = description_markdown(
        &incident.u_description_html,
        &incident.description,
        &description_markers(images),
    )
    .unwrap_or_else(|| "*No description available.*".to_owned());
    render_markdown(&format!("## Description\n\n{markdown}\n"), styled)
}

fn render_markdown(markdown: &str, styled: bool) -> String {
    if styled {
        MadSkin::default().term_text(markdown).to_string()
    } else {
        markdown.to_owned()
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
        let output = format_description(&incident(), &[], false);

        assert!(output.contains("# Steps"));
        assert!(output.contains("**password**"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn description_marks_images_and_list_numbers_them() {
        let mut incident = incident();
        incident.u_description_html =
            r#"<p>See <img src="https://x.invalid/a.png" alt="Error dialog"></p>"#.into();
        let base = reqwest::Url::parse("https://x.invalid/").unwrap();
        let images = collect_images(&incident.u_description_html, &base, &[]);

        let description = format_description(&incident, &images, false);
        let list = format_image_list(&images);

        assert!(
            description.contains("See [image 1: Error dialog]"),
            "{description}"
        );
        assert!(
            list.contains("Error dialog") && list.contains("description"),
            "{list}"
        );
    }

    #[test]
    fn styled_description_renders_markdown() {
        let output = format_description(&incident(), &[], true);

        assert!(output.contains("Steps"));
        assert!(output.contains("password"));
        assert!(!output.contains("**password**"));
    }
}
