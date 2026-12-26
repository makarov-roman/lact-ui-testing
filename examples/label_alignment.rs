use waydriver_lact_tools::harness::{LactHarness, LaunchOptions, Page};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let checkout = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let harness = LactHarness::start(LaunchOptions {
        scenario: "label-alignment".into(),
        lact_bin: checkout.join("target/debug/lact"),
        lact_checkout: checkout,
        fixture: None,
        allow_live_daemon: true,
        report_dir: "/tmp/opencode/waydriver-lact".into(),
        resolution: "1280x1000".into(),
        record_video: false,
    }).await?;
    let result = async {
        harness.dismiss_version_mismatch().await?;
        harness.open_page(Page::Overclocking).await?;
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        let close = harness.session().locate("//Dialog[@name='Service Setup']//Button[@name='Close']");
        if close.count().await? > 0 {
            close.click().await?;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        println!("{:?}", harness.capture("overclocking").await?);
        println!("{:?}", harness.dump_tree("overclocking").await?);
        anyhow::Ok(())
    }.await;
    harness.finish().await?;
    result
}
