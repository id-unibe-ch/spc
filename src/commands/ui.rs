use clap::Args;

#[derive(Debug, Args)]
pub struct UiCommand {}

impl UiCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        crate::ui::run().await
    }
}
