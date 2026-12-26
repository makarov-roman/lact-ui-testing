use anyhow::Result;
use std::{path::PathBuf, sync::Arc, time::Duration};
use waydriver::{CompositorRuntime, Session, SessionConfig};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

#[tokio::main]
async fn main() -> Result<()> {
    let checkout = PathBuf::from(std::env::args().nth(1).expect("checkout"));
    let fixture = std::env::args().nth(2).unwrap_or_else(|| "rx6900xt".into());
    let stage = std::env::args().nth(3).unwrap_or_else(|| "explore".into());
    let dir = PathBuf::from(format!("/tmp/waydriver-lact/power-frame-revert-{fixture}-{stage}"));
    std::fs::create_dir_all(&dir)?;
    let mut compositor = MutterCompositor::new();
    compositor.start(Some("1600x1200"), Some(1.0)).await?;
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
            video_output: (stage == "revert").then(|| dir.join("revert.webm")),
            video_bitrate: None,
            video_fps: Some(60),
            prewarm_visual: false,
            visual_region_tuning: Default::default(),
            visual_text_tuning: Default::default(),
            visual_click_tuning: Default::default(),
            gsettings_isolated: true,
            xdg_isolated: true,
            extra_env: [
                ("GDK_BACKEND".into(), "wayland".into()),
                ("LANG".into(), "C.UTF-8".into()),
            ]
            .into_iter()
            .chain((fixture != "live").then(|| {
                (
                    "_LACT_DRM_SYSFS_PATH".into(),
                    checkout.join(format!("tests/snapshots/amd/{fixture}")).display().to_string(),
                )
            }))
            .collect(),
            capture_external_effects: false,
        },
    )
    .await?;
    session.set_default_timeout(Duration::from_secs(10));
    let session = Arc::new(session);
    let result = run(&session, &dir, &stage).await;
    if let Err(error) = &result {
        eprintln!("FAIL: {error:#}");
    }
    std::fs::write(dir.join("app.log"), session.stdout_lines().join("\n"))?;
    std::fs::write(dir.join("final.xml"), session.dump_tree().await.unwrap_or_default())?;
    shot(&session, &dir, "final").await.ok();
    Arc::try_unwrap(session).ok().unwrap().kill().await?;
    println!("Artifacts: {}", dir.display());
    result
}

async fn shot(s: &Arc<Session>, dir: &PathBuf, name: &str) -> Result<()> {
    let bytes = s.take_screenshot().await?;
    let start = bytes.windows(4).position(|w| w == [0x89, b'P', b'N', b'G']).unwrap();
    std::fs::write(dir.join(format!("{name}.png")), &bytes[start..])?;
    Ok(())
}

async fn run(s: &Arc<Session>, dir: &PathBuf, stage: &str) -> Result<()> {
    tokio::time::sleep(Duration::from_secs(4)).await;
    for xpath in [
        "//AlertDialog[@name='Version mismatch']//Button[@name='Close']",
        "//Dialog[@name='Service Setup']//Button[@name='Close']",
    ] {
        let button = s.locate(xpath);
        if button.count().await? > 0 {
            button.click().await?;
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::write(dir.join("initial.xml"), s.dump_tree().await?)?;
    shot(s, dir, "initial").await?;
    if stage != "revert" {
        return Ok(());
    }
    s.locate("//List").first().select_option(waydriver::SelectBy::Label("Overclocking")).await?;
    s.press_chord("Super+Up").await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    shot(s, dir, "oc").await?;
    std::fs::write(dir.join("oc.xml"), s.dump_tree().await?)?;
    let coords: Vec<f64> = std::env::var("CLICK").unwrap_or_default().split(',').filter_map(|v| v.parse().ok()).collect();
    if coords.len() != 2 {
        return Ok(());
    }
    click(s, coords[0], coords[1]).await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    shot(s, dir, "changed").await?;
    let revert: Vec<f64> = std::env::var("REVERT").unwrap_or_default().split(',').filter_map(|v| v.parse().ok()).collect();
    click(s, revert[0], revert[1]).await?;
    for i in 0..12 {
        shot(s, dir, &format!("after-revert-{i:02}")).await?;
    }
    tokio::time::sleep(Duration::from_millis(1000)).await;
    shot(s, dir, "after-revert-settled").await?;
    Ok(())
}

async fn click(s: &Arc<Session>, x: f64, y: f64) -> Result<()> {
    use waydriver::backend::PointerButton;
    s.pointer_motion_absolute(x - 12.0, y - 12.0).await?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    s.pointer_motion_absolute(x, y).await?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    s.pointer_button_down(PointerButton::Left).await?;
    tokio::time::sleep(Duration::from_millis(60)).await;
    s.pointer_button_up(PointerButton::Left).await?;
    Ok(())
}
