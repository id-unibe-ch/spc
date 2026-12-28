use clap::Args;

#[derive(Debug, Args)]
pub struct UiCommand {}

impl UiCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        spc_tui::run().await
    }
}
