use anyhow::{ensure, Result};
use std::{path::PathBuf, time::Duration};
use waydriver_lact_tools::harness::{LactHarness, LaunchOptions, Page};

#[tokio::main]
async fn main() -> Result<()> {
    let checkout = PathBuf::from("/home/roman/RustroverProjects/worktrees/LACT/smart-toucan/LACT");
    let harness = LactHarness::start(LaunchOptions {
        scenario: "detachable-pages-smart-toucan".into(),
        lact_bin: PathBuf::from("/tmp/lact-detach-app"),
        fixture: Some(checkout.join("tests/snapshots/amd/rx9070")),
        lact_checkout: checkout,
        allow_live_daemon: false,
        report_dir: PathBuf::from("/tmp/waydriver-lact"),
        resolution: "1600x1000".into(),
        record_video: false,
    }).await?;
    println!("Artifacts: {}", harness.run_dir().display());
    let result = run(&harness).await;
    if let Err(error) = &result { eprintln!("FAIL: {error:#}"); }
    let _ = harness.dump_tree("final").await;
    let _ = harness.capture("final").await;
    harness.finish().await?;
    result
}

async fn run(h: &LactHarness) -> Result<()> {
    h.dismiss_version_mismatch().await?;
    h.dump_tree("initial").await?;
    h.capture("initial").await?;
    let s = h.session();
    let pages = [Page::HardwareInfo, Page::Overclocking, Page::Thermals, Page::SoftwareInfo, Page::DisplayInfo];
    for page in pages {
        h.open_page(page).await?;
        ensure!(!s.locate("//Button[@name='Apply']").is_enabled().await?, "navigation marked settings edited");
        s.locate(&format!("//Button[@name='Open {} in a Window']", page.label())).click().await?;
        let window = s.locate(&format!("//Frame[@name='{}']", page.label()));
        window.wait_for_visible().await?;
        ensure!(window.locate(".//List[@name='Sidebar']").count().await? == 0, "detached window contains sidebar");
        ensure!(window.locate(".//Button[@name='Apply']").count().await? == 0, "detached window contains Apply");
        h.dump_tree(&format!("detached-{}", page.label())).await?;
        h.capture(&format!("detached-{}", page.label())).await?;
        window.locate(".//Button[@name='Close']").click().await?;
        window.wait_for_hidden().await?;
        ensure!(!s.locate("//Button[@name='Apply']").is_enabled().await?, "detach/close marked settings edited");
        println!("PASS: {} detach, content-only window, close reattaches without edits", page.label());
    }
    // Keep OC visible beside Thermals and verify a pending value survives reparenting.
    h.open_page(Page::Overclocking).await?;
    let spin = s.locate("//SpinButton").first();
    let before = spin.value().await?;
    println!("OC adjustment before edit: {before:?}");
    spin.focus().await?;
    s.press_keysym(0xff52).await?; // Up
    s.locate("//Button[@name='Apply']").wait_for_enabled().await?;
    let edited = spin.value().await?;
    s.locate("//Button[@name='Open Overclocking in a Window']").click().await?;
    let oc = s.locate("//Frame[@name='Overclocking']");
    oc.wait_for_visible().await?;
    ensure!(oc.locate(".//SpinButton").first().value().await?.current == edited.current, "pending edit lost on detach");
    h.open_page(Page::Thermals).await?;
    oc.wait_for_visible().await?;
    s.locate("//Button[@name='Open Thermals in a Window']").click().await?;
    s.locate("//Frame[@name='Thermals']").wait_for_visible().await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    h.capture("two-detached-pages").await?;
    h.dump_tree("two-detached-pages").await?;
    oc.locate(".//Button[@name='Close']").click().await?;
    oc.wait_for_hidden().await?;
    h.open_page(Page::Overclocking).await?;
    ensure!(s.locate("//Frame[@name='LACT']//SpinButton").first().value().await?.current == edited.current, "pending edit lost on reattach");
    ensure!(s.locate("//Button[@name='Apply']").is_enabled().await?, "pending edit flag lost on reattach");
    s.locate("//Button[@name='Revert']").click().await?;
    s.locate("//Button[@name='Apply']").wait_until(|items| items.len() == 1 && !items[0].states.contains(&"Enabled".to_string())).await?;
    println!("PASS: simultaneous detached pages, pending edit preserved, global Revert");
    Ok(())
}
