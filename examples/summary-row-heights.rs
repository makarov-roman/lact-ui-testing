use std::{path::PathBuf, time::Duration};
use waydriver::{CompositorRuntime, Session, SessionConfig};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let checkout = PathBuf::from(std::env::args().nth(1).expect("checkout"));
    let mut compositor = MutterCompositor::new();
    compositor.start(Some("1500x1100"), Some(1.0)).await?;
    let state = compositor.state().unwrap();
    let session = Session::start(
        Box::new(compositor),
        Box::new(MutterInput::new(state.clone())),
        Box::new(MutterCapture::new(state)),
        SessionConfig {
            command: checkout.join("target/debug/lact").display().to_string(),
            args: vec!["gui".into()],
            cwd: Some(checkout.display().to_string()),
            app_name: "LACT".into(),
            video_output: None, video_bitrate: None, video_fps: None,
            prewarm_visual: false,
            visual_region_tuning: Default::default(),
            visual_text_tuning: Default::default(),
            visual_click_tuning: Default::default(),
            gsettings_isolated: true, xdg_isolated: true,
            extra_env: vec![("GDK_BACKEND".into(), "wayland".into()), ("LANG".into(), "C.UTF-8".into())],
            capture_external_effects: false,
        },
    ).await?;
    let session = std::sync::Arc::new(session);
    let result = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        for xpath in ["//AlertDialog[@name='Version mismatch']//Button[@name='Close']", "//Dialog[@name='Service Setup']//Button[@name='Close']"] {
            let button = session.locate(xpath);
            if button.count().await? > 0 { button.click().await?; }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        session.locate("//List").select_option(waydriver::SelectBy::Label("Overclocking")).await?;
        session.key_down(0xffe9).await?;
        session.press_keysym(0xffc7).await?;
        session.key_up(0xffe9).await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let dir = PathBuf::from("/tmp/opencode/summary-row-heights");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("overclocking.xml"), session.dump_tree().await?)?;
        let bytes = session.take_screenshot().await?;
        let start = bytes.windows(4).position(|w| w == [0x89, b'P', b'N', b'G']).unwrap();
        std::fs::write(dir.join("overclocking.png"), &bytes[start..])?;
        anyhow::Ok(())
    }.await;
    std::sync::Arc::try_unwrap(session).ok().unwrap().kill().await?;
    result
}
