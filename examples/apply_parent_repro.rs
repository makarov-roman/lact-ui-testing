use anyhow::Result;
use waydriver::CompositorRuntime;
use waydriver_compositor_mutter::MutterCompositor;

#[tokio::main]
async fn main() -> Result<()> {
    for mode in ["immediate", "delayed"] {
    let mut compositor = MutterCompositor::new();
    compositor.start(Some("1280x900"), Some(1.0)).await?;
    let state = compositor.state().unwrap();
    state.conn().call_method(
        Some("org.gnome.Mutter.RemoteDesktop"),
        state.rd_session_path(),
        Some("org.gnome.Mutter.RemoteDesktop.Session"),
        "Start", &(),
    ).await?;
    for pressed in [true, false] {
        state.conn().call_method(
            Some("org.gnome.Mutter.RemoteDesktop"),
            state.rd_session_path(),
            Some("org.gnome.Mutter.RemoteDesktop.Session"),
            "NotifyKeyboardKeysym", &(0xffe1u32, pressed),
        ).await?;
    }
        println!("Mode: {mode}");
        let output = tokio::process::Command::new("/tmp/opencode/apply-parent-repro")
            .arg(mode)
            .env("GDK_BACKEND", "wayland")
            .env("GTK_A11Y", "none")
            .env("WAYLAND_DISPLAY", compositor.wayland_display())
            .env("XDG_RUNTIME_DIR", compositor.runtime_dir())
            .output().await?;
        print!("{}", String::from_utf8_lossy(&output.stdout));
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        anyhow::ensure!(output.status.success(), "reproducer failed");
    compositor.stop().await?;
    }
    Ok(())
}
