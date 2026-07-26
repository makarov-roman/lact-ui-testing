use std::time::Duration;

use anyhow::{ensure, Context};

use super::ScenarioOutput;
use crate::harness::LactHarness;

pub async fn run(harness: &LactHarness) -> anyhow::Result<ScenarioOutput> {
    harness.dismiss_version_mismatch().await?;
    let pages = harness.available_pages().await?;
    let mut artifacts = Vec::new();
    let mut assertions = Vec::new();

    for (index, mode) in ["Light", "Dark", "Light"].into_iter().enumerate() {
        harness.session().press_chord("Ctrl+comma").await?;
        let dialog = harness
            .session()
            .locate("//Dialog[@name='Preferences']")
            .with_timeout(Duration::from_secs(5));
        dialog.wait_for_visible().await?;
        activate_color_scheme(harness, mode).await?;
        assertions.push(format!("{mode} color scheme became active"));

        harness.session().press_chord("Escape").await?;
        dialog.wait_for_hidden().await?;

        let show_graphs = harness.session().locate("//Button[@name='Show Graphs']");
        show_graphs.click().await?;
        let graphs = harness
            .session()
            .locate("//Window[@name='Historical Data']")
            .with_timeout(Duration::from_secs(5));
        graphs.wait_for_visible().await?;

        let artifact_name = format!("plot-{}-{index}", mode.to_lowercase());
        artifacts.push(harness.capture(&artifact_name).await?);
        artifacts.push(harness.dump_tree(&artifact_name).await?);

        if index < 2 {
            graphs.locate(".//Button[@name='Close']").click().await?;
            graphs.wait_for_hidden().await?;
        }
    }

    Ok(ScenarioOutput {
        available_pages: pages,
        assertions,
        artifacts,
    })
}

async fn activate_color_scheme(harness: &LactHarness, mode: &str) -> anyhow::Result<()> {
    let session = harness.session();

    // AdwPreferencesDialog lazily realizes its controls outside the normal
    // GetChildren tree. A focus walk makes them available through AT-SPI's
    // cache without relying on screen coordinates or OCR.
    session.focus_walk(24).await?;
    let controls = session.cached_accessibles().await?;
    let toggle = controls
        .iter()
        .find(|item| item.role == "ToggleButton" && item.name.as_deref() == Some(mode))
        .cloned()
        .with_context(|| {
            let available = controls
                .iter()
                .filter(|item| item.role == "ToggleButton")
                .filter_map(|item| item.name.as_deref())
                .collect::<Vec<_>>()
                .join(", ");
            format!("could not find {mode} in cached toggle buttons: {available}")
        })?;

    session.activate_ref(&toggle.ref_.0, &toggle.ref_.1).await?;
    session.press_keysym(0xffe1).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let controls = session.cached_accessibles().await?;
        if controls.iter().any(|item| {
            item.ref_ == toggle.ref_
                && item
                    .states
                    .iter()
                    .any(|state| state == "pressed" || state == "checked")
        }) {
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "{mode} toggle did not enter its active state"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
