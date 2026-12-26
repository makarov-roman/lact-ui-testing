use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener};
use waydriver::{CompositorRuntime, SelectBy, Session, SessionConfig};
use waydriver::backend::PointerButton;
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

const DIR: &str = "/tmp/opencode/lact-target-temp-repro";

#[tokio::main]
async fn main() -> Result<()> {
    let checkout = PathBuf::from("/home/roman/Projects/worktrees/LACT/glossy-heath/LACT");
    let mut compositor = MutterCompositor::new();
    compositor.start(Some("1600x1100"), Some(1.0)).await?;
    let state = compositor.state().unwrap();
    let s = Session::start(
        Box::new(compositor),
        Box::new(MutterInput::new(state.clone())),
        Box::new(MutterCapture::new(state)),
        SessionConfig {
            command: checkout.join("target/debug/lact").display().to_string(),
            args: vec!["gui".into(), "--log-level".into(), "debug".into()],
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
    s.set_default_timeout(Duration::from_secs(10));
    let s = Arc::new(s);
    let path = format!("{DIR}/waydriver.sock");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    println!("READY artifacts={DIR}");
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await?;
        let command: Value = serde_json::from_str(&line)?;
        let op = command["op"].as_str().context("missing op")?;
        let result: Result<Value> = async {
            let xpath = command["xpath"].as_str().unwrap_or("//*");
            match op {
                "tree" => {
                    let path = format!("{DIR}/{}.xml", command["name"].as_str().unwrap_or("tree"));
                    std::fs::write(&path, s.dump_tree().await?)?;
                    Ok(json!(path))
                },
                "capture" => {
                    let path = format!("{DIR}/{}.png", command["name"].as_str().unwrap_or("capture"));
                    s.press_keysym(0xffe1).await?;
                    let bytes = s.take_screenshot().await?;
                    let start = bytes.windows(4).position(|w| w == [0x89, b'P', b'N', b'G']).context("no PNG")?;
                    std::fs::write(&path, &bytes[start..])?;
                    Ok(json!(path))
                },
                "query" => Ok(json!(format!("{:#?}", s.locate(xpath).inspect_all().await?))),
                "click" => { s.locate(xpath).click().await?; Ok(json!(true)) },
                "pointer" => {
                    let x = command["x"].as_f64().context("missing x")?;
                    let y = command["y"].as_f64().context("missing y")?;
                    s.pointer_motion_absolute(x - 12.0, y - 12.0).await?;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    s.pointer_motion_absolute(x, y).await?;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    s.pointer_button_down(PointerButton::Left).await?;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    s.pointer_button_up(PointerButton::Left).await?;
                    Ok(json!(true))
                },
                "type" => { s.type_text(command["value"].as_str().context("missing value")?).await?; Ok(json!(true)) },
                "cached-tree" => {
                    let path = format!("{DIR}/cached.xml");
                    std::fs::write(&path, s.dump_tree_cached().await?)?;
                    Ok(json!(path))
                },
                "fill" => { s.locate(xpath).fill(command["value"].as_str().context("missing value")?).await?; Ok(json!(true)) },
                "select" => { s.locate(xpath).select_option(SelectBy::Label(command["value"].as_str().context("missing value")?)).await?; Ok(json!(true)) },
                "key" => { s.press_keysym(command["value"].as_u64().context("missing value")? as u32).await?; Ok(json!(true)) },
                "quit" => Ok(json!(true)),
                _ => anyhow::bail!("unknown op"),
            }
        }.await;
        let response = match result {
            Ok(value) => json!({"ok":value}),
            Err(error) => json!({"error":format!("{error:#}")}),
        };
        stream.write_all(format!("{response}\n").as_bytes()).await?;
        if op == "quit" { break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Arc::try_unwrap(s).map_err(|_| anyhow::anyhow!("session referenced"))?.kill().await?;
    std::fs::remove_file(path)?;
    Ok(())
}
