use anyhow::ensure;

use super::ScenarioOutput;
use crate::harness::{LactHarness, Page};

pub async fn run(harness: &LactHarness) -> anyhow::Result<ScenarioOutput> {
    harness.dismiss_version_mismatch().await?;
    let pages = harness.available_pages().await?;
    ensure!(
        pages.iter().any(|page| page == Page::Power.label()),
        "target declared page.power, but the running LACT binary has no Power sidebar entry"
    );
    harness.open_page(Page::Power).await?;

    Ok(ScenarioOutput {
        available_pages: pages,
        assertions: vec![
            "running binary exposed the Power page".to_string(),
            "Power page was selected through the real sidebar".to_string(),
        ],
        artifacts: vec![
            harness.capture("power-page").await?,
            harness.dump_tree("power-page").await?,
        ],
    })
}
