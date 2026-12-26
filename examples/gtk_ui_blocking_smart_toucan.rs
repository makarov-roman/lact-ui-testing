use anyhow::Result;
use waydriver::CompositorRuntime;
use waydriver_compositor_mutter::MutterCompositor;

#[tokio::main]
async fn main() -> Result<()> {
    let mut compositor = MutterCompositor::new();
    compositor.start(Some("1600x1000"), Some(1.0)).await?;
    let result = tokio::process::Command::new(std::env::args().nth(1).unwrap())
        .args(["app::page_navigation::tests::dialog_and_operation_blockers", "--nocapture"])
        .env("GDK_BACKEND", "wayland")
        .env("GTK_A11Y", "none")
        .env("WAYLAND_DISPLAY", compositor.wayland_display())
        .env("XDG_RUNTIME_DIR", compositor.runtime_dir())
        .env("XDG_CONFIG_HOME", "/tmp/lact-detach-test-config")
        .status().await;
    compositor.stop().await?;
    anyhow::ensure!(result?.success(), "GTK dialog blocking test failed");
    Ok(())
}
