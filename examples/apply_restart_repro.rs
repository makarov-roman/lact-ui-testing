use anyhow::Result;
use std::{sync::Arc, time::Duration};
use waydriver::{CompositorRuntime, SelectBy, Session, SessionConfig};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

async fn dump(s: &Session, run: i32, name: &str) -> Result<()> {
    std::fs::write(format!("/tmp/opencode/lact-apply-state/{run}-{name}.xml"), s.dump_tree().await?)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    for run in 1..=2 {
        let mut compositor = MutterCompositor::new();
        compositor.start(Some("1600x1000"), Some(1.0)).await?;
        let state = compositor.state().unwrap();
        let s = Session::start(
            Box::new(compositor),
            Box::new(MutterInput::new(state.clone())),
            Box::new(MutterCapture::new(state)),
            SessionConfig {
                command: "/tmp/opencode/lact-window-probe.sh".into(),
                args: vec!["gui".into(), "--log-level".into(), "info".into()],
                cwd: Some("/home/roman/Projects/LACT".into()),
                app_name: "LACT".into(),
                video_output: None, video_bitrate: None, video_fps: None,
                prewarm_visual: false,
                visual_region_tuning: Default::default(),
                visual_text_tuning: Default::default(),
                visual_click_tuning: Default::default(),
                gsettings_isolated: true, xdg_isolated: true,
                extra_env: vec![("GDK_BACKEND".into(), "wayland".into()), ("LANG".into(), "en_US.UTF-8".into())],
                capture_external_effects: false,
            },
        ).await?;
        s.set_default_timeout(Duration::from_secs(10));
        let s = Arc::new(s);
        let result = async {
            s.locate("//Window[@name='LACT']//Button[@name='Apply']").wait_for_present().await?;
            dump(&s, run, "initial").await?;
            if run == 1 {
                s.locate("//ListItem[@name='Display Info']//Button").click().await?;
                s.locate("//Window[@name='Display Info']").wait_for_visible().await?;
                dump(&s, run, "detached").await?;
                s.locate("//Window[@name='LACT']//Button[@name='Close']").first().click().await?;
                tokio::time::sleep(Duration::from_secs(1)).await;
                println!("Saved config: {}", std::fs::read_to_string("/tmp/opencode/lact-apply-state/config/lact/ui.yaml")?);
            } else {
                s.locate("//List[ListItem[@name='Overclocking']]").select_option(SelectBy::Label("Overclocking")).await?;
                dump(&s, run, "overclocking").await?;
                s.locate("//TabPanel[@name='Overclocking']//Button[@name='Default']").click().await?;
                tokio::time::sleep(Duration::from_millis(500)).await;
                s.locate("//Button[@name='Apply']").click().await?;
                tokio::time::sleep(Duration::from_secs(2)).await;
                dump(&s, run, "after-apply").await?;
                let bytes = s.take_screenshot().await?;
                let start = bytes.windows(4).position(|w| w == [0x89, b'P', b'N', b'G']).unwrap();
                std::fs::write("/tmp/opencode/lact-apply-state/after-apply.png", &bytes[start..])?;
            }
            anyhow::Ok(())
        }.await;
        if let Err(error) = &result { eprintln!("FAIL run {run}: {error:#}"); }
        let _ = dump(&s, run, "final").await;
        Arc::try_unwrap(s).map_err(|_| anyhow::anyhow!("session still referenced"))?.kill().await?;
        result?;
    }
    Ok(())
}
