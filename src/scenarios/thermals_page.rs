use anyhow::ensure;

use super::ScenarioOutput;
use crate::harness::{LactHarness, Page};

/// Automatic is selected on arrival, so visit it last: returning to it is the transition worth
/// asserting on.
const FAN_CONTROL_PAGES: [&str; 3] = ["Curve", "Static", "Automatic"];

pub async fn run(harness: &LactHarness) -> anyhow::Result<ScenarioOutput> {
    harness.dismiss_version_mismatch().await?;
    let pages = harness.available_pages().await?;
    ensure!(
        pages.iter().any(|page| page == Page::Thermals.label()),
        "target declared page.thermals, but the running LACT binary has no Thermals sidebar entry"
    );
    harness.open_page(Page::Thermals).await?;

    let mut assertions = vec!["Thermals page was selected through the real sidebar".to_string()];
    let mut artifacts = vec![
        harness.capture("thermals-page").await?,
        harness.dump_tree("thermals-page").await?,
    ];

    // Every fan control page must render through the switcher. The automatic page is empty on
    // GPUs without PMFW settings, which is what makes leaving and re-entering it worth covering:
    // the stack is hidden while it is empty so that it adds no stray spacing to the section.
    for page in FAN_CONTROL_PAGES {
        harness.select_fan_control_page(page).await?;
        assertions.push(format!("fan control page {page} was selected"));
        artifacts.push(harness.capture(&format!("thermals-fan-{page}")).await?);
    }

    Ok(ScenarioOutput {
        available_pages: pages,
        assertions,
        artifacts,
    })
}
