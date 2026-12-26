use anyhow::Result;
use std::{path::PathBuf, time::Duration};
use waydriver::{CompositorRuntime, Session, SessionConfig};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

#[tokio::main]
async fn main() -> Result<()> {
    let checkout = PathBuf::from(std::env::args().nth(1).unwrap());
    for theme in ["adwaita", "breeze"] {
        let wrapper = PathBuf::from(format!("/tmp/opencode/checkbox-button-{theme}.sh"));
        std::fs::write(&wrapper, format!(
            "#!/bin/sh\nmkdir -p \"$XDG_CONFIG_HOME/lact\"\nprintf 'theme: {theme}\\ncolor_scheme: Light\\n' > \"$XDG_CONFIG_HOME/lact/ui.yaml\"\nunset DISPLAY\nexec '{}' \"$@\"\n",
            checkout.join("target/debug/lact").display()
        ))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))?;
        let mut compositor = MutterCompositor::new();
        compositor.start(Some("1600x1200"), Some(1.0)).await?;
        let state = compositor.state().unwrap();
        let input = MutterInput::new(state.clone());
        let capture = MutterCapture::new(state);
        let s = Session::start(Box::new(compositor), Box::new(input), Box::new(capture), SessionConfig {
            command: wrapper.display().to_string(),
            args: vec!["gui".into(), "--log-level".into(), "debug".into()],
            cwd: Some(checkout.display().to_string()),
            app_name: "LACT".into(),
            video_output: None, video_bitrate: None, video_fps: None,
            prewarm_visual: false,
            visual_region_tuning: Default::default(),
            visual_text_tuning: Default::default(),
            visual_click_tuning: Default::default(),
            gsettings_isolated: true, xdg_isolated: true,
            extra_env: vec![
                ("GDK_BACKEND".into(), "wayland".into()),
                ("LANG".into(), "C.UTF-8".into()),
                ("LC_ALL".into(), "C.UTF-8".into()),
                ("_LACT_DRM_SYSFS_PATH".into(), checkout.join("tests/snapshots/amd/rx580").display().to_string()),
            ],
            capture_external_effects: false,
        }).await?;
        let dir = PathBuf::from(format!("/tmp/opencode/checkbox-button-captures/{theme}"));
        std::fs::create_dir_all(&dir)?;
        let s = std::sync::Arc::new(s);
        let result = inspect(&s, &dir).await;
        std::fs::write(dir.join("app.log"), s.stdout_lines().join("\n"))?;
        std::sync::Arc::try_unwrap(s).ok().unwrap().kill().await?;
        result?;
    }
    Ok(())
}

async fn save(s: &Session, dir: &std::path::Path, name: &str) -> Result<()> {
    std::fs::write(dir.join(format!("{name}.xml")), s.dump_tree().await?)?;
    let bytes = s.take_screenshot().await?;
    let start = bytes.windows(4).position(|w| w == [0x89, b'P', b'N', b'G']).unwrap();
    std::fs::write(dir.join(format!("{name}.png")), &bytes[start..])?;
    Ok(())
}

async fn inspect(s: &std::sync::Arc<Session>, dir: &std::path::Path) -> Result<()> {
    tokio::time::sleep(Duration::from_secs(2)).await;
    save(s, dir, "startup").await?;
    s.locate("//List[ListItem[@name='Overclocking']]").select_option(waydriver::SelectBy::Label("Overclocking")).await?;
    s.press_chord("Alt+F10").await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    save(s, dir, "unchecked").await?;
    let heading = s.locate("//Label[@name='Core']").screen_bounds().await?;
    let x = f64::from(heading.x + 48);
    let y = f64::from(heading.y + 88);
    s.pointer_motion_absolute(x - 12.0, y - 12.0).await?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    s.pointer_motion_absolute(x, y).await?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    s.pointer_button_down(waydriver::backend::PointerButton::Left).await?;
    tokio::time::sleep(Duration::from_millis(60)).await;
    s.pointer_button_up(waydriver::backend::PointerButton::Left).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    save(s, dir, "checked").await?;
    s.press_keysym(0x20).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    save(s, dir, "keyboard-unchecked").await?;
    Ok(())
}
