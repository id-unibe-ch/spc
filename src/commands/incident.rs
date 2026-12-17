use anyhow::bail;
use clap::{Args, Subcommand};

use crate::cli::GlobalArgs;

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
    /// Create a new incident
    Create(CreateArgs),
    /// Update an existing incident
    Update(UpdateArgs),
}

impl IncidentCommand {
    pub async fn run(self, global: &GlobalArgs) -> anyhow::Result<()> {
        match self.action {
            IncidentAction::List(args) => args.run(global).await,
            IncidentAction::Show(args) => args.run(global).await,
            IncidentAction::Create(args) => args.run(global).await,
            IncidentAction::Update(args) => args.run(global).await,
        }
    }
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum number of incidents to return
    #[arg(long, default_value_t = 20)]
    pub limit: u32,
    /// Filter by state
    #[arg(long)]
    pub state: Option<String>,
}

impl ListArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        bail!("incident list: not implemented yet")
    }
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
}

impl ShowArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        bail!("incident show: not implemented yet")
    }
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Short description
    #[arg(long)]
    pub short_description: String,
    /// Detailed description
    #[arg(long)]
    pub description: Option<String>,
}

impl CreateArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        bail!("incident create: not implemented yet")
    }
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Incident number (e.g. INC0012345)
    pub number: String,
    /// New short description
    #[arg(long)]
    pub short_description: Option<String>,
    /// New detailed description
    #[arg(long)]
    pub description: Option<String>,
    /// New state
    #[arg(long)]
    pub state: Option<String>,
}

impl UpdateArgs {
    pub async fn run(self, _global: &GlobalArgs) -> anyhow::Result<()> {
        bail!("incident update: not implemented yet")
    }
}
