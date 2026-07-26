use anyhow::ensure;

use super::ScenarioOutput;
use crate::harness::LactHarness;

pub async fn run(harness: &LactHarness) -> anyhow::Result<ScenarioOutput> {
    let dismissed = harness.dismiss_version_mismatch().await?;
    let pages = harness.available_pages().await?;
    ensure!(!pages.is_empty(), "LACT sidebar exposed no pages");

    let artifacts = vec![
        harness.capture("smoke").await?,
        harness.dump_tree("smoke").await?,
    ];
    let mut assertions = vec![
        "LACT sidebar became ready".to_string(),
        format!("sidebar exposed {} pages", pages.len()),
    ];
    if dismissed {
        assertions.push("version mismatch dialog was dismissed".to_string());
    }

    Ok(ScenarioOutput {
        available_pages: pages,
        assertions,
        artifacts,
    })
}
