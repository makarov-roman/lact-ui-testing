use anyhow::{ensure, Result};
use std::{path::PathBuf, time::Duration};
use waydriver_lact_tools::{config::load_target, harness::{LactHarness, LaunchOptions, Page}};

#[tokio::main]
async fn main() -> Result<()> {
    let checkout = PathBuf::from("/home/roman/RustroverProjects/worktrees/LACT/leafy-beam/LACT");
    let target = load_target("master")?;
    ensure!(target.capabilities.iter().any(|c| c == "page.overclocking"));
    let fixture = std::env::args().nth(1).unwrap_or_else(|| "rx580".into());
    let harness = LactHarness::start(LaunchOptions {
        scenario: format!("oc-masonry-leafy-beam-{fixture}"),
        lact_bin: checkout.join("target/debug/lact"),
        fixture: Some(checkout.join(format!("tests/snapshots/amd/{fixture}"))),
        lact_checkout: checkout,
        allow_live_daemon: false,
        report_dir: "/tmp/waydriver-lact".into(),
        resolution: "1600x1200".into(),
        record_video: false,
    }).await?;
    println!("Artifacts: {}", harness.run_dir().display());
    let result = run(&harness).await;
    if let Err(error) = &result { eprintln!("FAIL: {error:#}"); }
    harness.dump_tree("final").await?;
    harness.capture("final").await?;
    harness.finish().await?;
    result
}

async fn run(h: &LactHarness) -> Result<()> {
    h.dismiss_version_mismatch().await?;
    h.open_page(Page::Overclocking).await?;
    let s = h.session();
    tokio::time::sleep(Duration::from_millis(800)).await;
    h.capture("initial").await?;
    h.dump_tree("initial").await?;
    s.press_chord("Alt+F10").await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    h.capture("wide").await?;
    h.dump_tree("wide").await?;
    // The deep card controls exceed Waydriver's tree depth; use the visible
    // toggle position relative to Core's heading (GTK reports page margins twice).
    if std::env::args().nth(1).as_deref() == Some("rx580") {
        let heading = s.locate("//Label[@name='Core']").screen_bounds().await?;
        let x = f64::from(heading.x + 48);
        let y = f64::from(heading.y + 68);
        s.pointer_motion_absolute(x - 12.0, y - 12.0).await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        s.pointer_motion_absolute(x, y).await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        s.pointer_button_down(waydriver::backend::PointerButton::Left).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        s.pointer_button_up(waydriver::backend::PointerButton::Left).await?;
        tokio::time::sleep(Duration::from_millis(800)).await;
        h.capture("wide-expanded").await?;
        h.dump_tree("wide-expanded").await?;
        let core = s.locate("//Label[@name='Core']").screen_bounds().await?;
        let vram = s.locate("//Label[@name='VRAM']").screen_bounds().await?;
        let power = s.locate("//Label[@name='Power']").screen_bounds().await?;
        ensure!(core.x < vram.x && power.x == vram.x && power.y > vram.y, "Power did not pack below VRAM after Core expansion");
        println!("PASS: expanding Core packs Power below VRAM");
    }
    s.press_chord("Super+Left").await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    h.capture("narrow-expanded").await?;
    h.dump_tree("narrow-expanded").await?;
    let core = s.locate("//Label[@name='Core']").screen_bounds().await?;
    let vram = s.locate("//Label[@name='VRAM']").screen_bounds().await?;
    ensure!(core.x == vram.x && core.y < vram.y, "narrow window did not use one column");
    std::fs::write(h.run_dir().join("app.log"), s.stdout_lines().join("\n"))?;
    println!("PASS: narrow window uses one column");
    Ok(())
}
