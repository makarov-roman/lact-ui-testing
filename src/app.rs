//! LACT running in its own headless compositor.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tokio::{process::Command, time::sleep};
use waydriver::{
    CompositorRuntime, GSettingEntry, GSettingsConfig, SelectBy, Session, SessionConfig,
    atspi::{self, ActionOutcome, ElementInfo},
    backend::PointerButton,
};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

use crate::{
    LOG, Options, Source,
    snapshot::SnapshotDaemon,
    step::{Step, Target},
};

const SIDEBAR: &str = "//List[ListItem[@name='Hardware Info']]";
const STARTUP_DIALOGS: [&str; 2] = [
    "//Dialog[@name='Service Setup']",
    "//AlertDialog[@name='Version mismatch']",
];
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// Clicked with their accessibility action. Other widgets, e.g. labels, may have unrelated actions.
const CONTROL_ROLES: [&str; 7] = [
    "Button",
    "ToggleButton",
    "CheckBox",
    "Switch",
    "MenuItem",
    "ListItem",
    "Tab",
];
/// The title above the sidebar, which does not react to the pointer
const IDLE_POSITION: [f64; 2] = [10.0, 10.0];
/// The lowest interval that LACT accepts
const STATS_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Time for the UI to render the result of the previous step
const RENDER_DELAY: Duration = Duration::from_millis(250);

pub struct App {
    session: Arc<Session>,
    dir: PathBuf,
    size: (u32, u32),
    daemon: Option<SnapshotDaemon>,
}

impl App {
    pub async fn launch(options: &Options, dir: &Path) -> anyhow::Result<Self> {
        let size = parse_size(&options.size).context("the size must look like 1100x800")?;
        let mut compositor = MutterCompositor::new().with_gsettings(GSettingsConfig {
            isolated: true,
            initial: vec![GSettingEntry::new(
                "org.gnome.desktop.interface",
                "enable-animations",
                "false",
            )],
        });
        compositor
            .start(Some(&options.size), Some(1.0))
            .await
            .context("could not start the compositor")?;
        let state = compositor
            .state()
            .context("the compositor has no state after starting")?;

        write_ui_config(
            size,
            options.light,
            &state.runtime_dir().join("config/lact"),
        )?;

        // The session discards the error output, which has the panics
        let mut args = vec![
            "-c".to_owned(),
            r#"log=$1; shift; exec "$@" >>"$log" 2>&1"#.to_owned(),
            "sh".to_owned(),
            dir.join(LOG).display().to_string(),
            options.bin.display().to_string(),
            "gui".to_owned(),
        ];
        let mut daemon = None;
        if let Source::Snapshot(name) = &options.source {
            let daemon = daemon.insert(SnapshotDaemon::start(&options.checkout, name).await?);
            args.extend(["--tcp-address".to_owned(), daemon.address.to_string()]);
        }
        let mut extra_env = vec![
            ("GDK_BACKEND".to_owned(), "wayland".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ("LC_ALL".to_owned(), "C.UTF-8".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
            ("RUST_BACKTRACE".to_owned(), "1".to_owned()),
        ];
        if let Source::Sysfs(name) = &options.source {
            let path = copy_fixture(&options.checkout, name, dir).await?;
            extra_env.push((
                "_LACT_DRM_SYSFS_PATH".to_owned(),
                path.display().to_string(),
            ));
        }

        let session = Session::start(
            Box::new(compositor),
            Box::new(MutterInput::new(state.clone())),
            Box::new(MutterCapture::new(state)),
            SessionConfig {
                command: "sh".to_owned(),
                args,
                cwd: Some(options.checkout.display().to_string()),
                app_name: "LACT".to_owned(),
                video_output: None,
                video_bitrate: None,
                video_fps: None,
                prewarm_visual: false,
                visual_region_tuning: Default::default(),
                visual_text_tuning: Default::default(),
                visual_click_tuning: Default::default(),
                gsettings_isolated: true,
                xdg_isolated: true,
                extra_env,
                capture_external_effects: false,
            },
        )
        .await
        .context("could not start LACT")?;
        session.set_default_timeout(STEP_TIMEOUT);

        let app = Self {
            session: Arc::new(session),
            dir: dir.to_owned(),
            size,
            daemon,
        };
        app.wait_until_ready().await?;
        Ok(app)
    }

    pub async fn stop(self) -> anyhow::Result<()> {
        Arc::into_inner(self.session)
            .context("the session is still in use")?
            .kill()
            .await
            .context("could not stop LACT")
    }

    /// Runs the steps until one of them fails.
    pub async fn run(&self, steps: &[Step]) -> Value {
        let mut files = Vec::new();
        for step in steps {
            if let Err(error) = self.run_step(step, &mut files).await {
                files.extend(self.screenshot("failure").await);
                files.extend(self.tree("failure").await);
                files.push(self.dir.join(LOG));
                return json!({
                    "ok": false,
                    "failed": step,
                    "error": format!("{error:#}"),
                    "files": files,
                });
            }
        }
        json!({ "ok": true, "files": files })
    }

    async fn run_step(&self, step: &Step, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
        match step {
            Step::Page(name) => self.open_page(name).await?,
            Step::Click(target) => self.click(target).await?,
            Step::Hover(target) => {
                self.move_pointer(self.position(target).await?).await?;
            }
            Step::Key(chord) => self.session.press_chord(chord).await?,
            Step::Expect(xpath) => {
                self.find_visible(xpath).await?;
            }
            Step::Gone(xpath) => {
                self.session
                    .locate(xpath)
                    .wait_until(|matches| {
                        !matches
                            .iter()
                            .any(|widget| widget.states.iter().any(|state| state == "showing"))
                    })
                    .await?;
            }
            Step::Wait(ms) => sleep(Duration::from_millis(*ms)).await,
            Step::Stats(changes) => self.update_stats(changes).await?,
            Step::Screenshot(name) => files.push(self.screenshot(name).await?),
            Step::Tree(name) => files.push(self.tree(name).await?),
        }
        Ok(())
    }

    async fn update_stats(&self, changes: &Value) -> anyhow::Result<()> {
        let log_path = self.dir.join(LOG);
        let log_length = std::fs::read(&log_path)?.len();
        self.daemon
            .as_ref()
            .context("stats can only be changed with --snapshot")?
            .update_stats(changes)?;
        sleep(STATS_POLL_INTERVAL + RENDER_DELAY).await;

        let log = std::fs::read(&log_path)?;
        let log = String::from_utf8_lossy(&log[log_length..]);
        if let Some((_, error)) = log.split_once("could not fetch stats: ") {
            let error = error.lines().next().unwrap_or_default();
            bail!("LACT can't read the changed stats: {error}");
        }
        Ok(())
    }

    /// The startup dialogs block the main window, or cover it.
    async fn wait_until_ready(&self) -> anyhow::Result<()> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            for dialog in STARTUP_DIALOGS {
                let close = self
                    .session
                    .locate(dialog)
                    .locate(".//Button[@name='Close']");
                if close.count().await? > 0 {
                    close.click().await?;
                }
            }
            if self.session.locate(SIDEBAR).count().await? > 0 {
                return Ok(());
            }
            if Instant::now() > deadline {
                let screenshot = self.screenshot("failure").await?;
                bail!("the main window did not open, see {}", screenshot.display());
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn open_page(&self, name: &str) -> anyhow::Result<()> {
        self.session
            .locate(SIDEBAR)
            .select_option(SelectBy::Label(name))
            .await?;
        self.session
            .locate(&format!("{SIDEBAR}/*[@name='{name}' and @selected='true']"))
            .wait_for_present()
            .await?;
        Ok(())
    }

    async fn find_visible(&self, xpath: &str) -> anyhow::Result<ElementInfo> {
        let widget = self.session.locate(xpath);
        let result = widget.wait_for_visible().await;
        let mut matches = widget.inspect_all().await?;
        if result.is_err() || matches.len() != 1 {
            bail!(
                "expected one visible widget, {} match {xpath}",
                matches.len()
            );
        }
        Ok(matches.remove(0))
    }

    async fn click(&self, target: &Target) -> anyhow::Result<()> {
        if let Target::XPath(xpath) = target {
            let widget = self.find_visible(xpath).await?;
            self.session
                .locate(xpath)
                .wait_for_enabled()
                .await
                .context("the widget is disabled")?;
            if CONTROL_ROLES.contains(&widget.role.as_str()) {
                let connection = self
                    .session
                    .a11y_connection
                    .as_ref()
                    .context("the session has no accessibility connection")?;
                // An open tooltip would keep the control from opening a popover
                self.move_pointer(IDLE_POSITION).await?;
                let (bus, path) = &widget.ref_;
                match atspi::try_do_action_on(connection, xpath, bus, path).await? {
                    ActionOutcome::Performed => return Ok(()),
                    ActionOutcome::Refused => bail!("the widget refused to be clicked"),
                    ActionOutcome::NotSupported => (),
                }
            }
        }

        self.move_pointer(self.position(target).await?).await?;
        self.session
            .pointer_button_down(PointerButton::Left)
            .await?;
        sleep(Duration::from_millis(50)).await;
        self.session.pointer_button_up(PointerButton::Left).await?;
        Ok(())
    }

    /// The window is maximized, so window coordinates are screen coordinates.
    async fn position(&self, target: &Target) -> anyhow::Result<[f64; 2]> {
        let xpath = match target {
            Target::Point(point) => return Ok(*point),
            Target::XPath(xpath) => xpath,
        };
        let bounds = self
            .find_visible(xpath)
            .await?
            .bounds
            .context("the widget has no position")?;
        let mut x = f64::from(bounds.center_x());
        let mut y = f64::from(bounds.center_y());

        // GTK leaves the padding of the parent widgets out of the reported positions. It matters
        // for list rows, where it is the space around their only child.
        let row = format!("({xpath})/ancestor::ListItem[count(*)=1]");
        let rows = self.session.locate(&row).inspect_all().await?;
        let contents = self
            .session
            .locate(&format!("{row}/*"))
            .inspect_all()
            .await?;
        for (row, content) in rows.iter().zip(&contents) {
            if let (Some(row), Some(content)) = (row.bounds, content.bounds) {
                x += f64::from(row.width - content.width) / 2.0;
                y += f64::from(row.height - content.height) / 2.0;
            }
        }

        let (width, height) = self.size;
        ensure!(
            (0.0..f64::from(width)).contains(&x) && (0.0..f64::from(height)).contains(&y),
            "the widget is outside of the window at {x}, {y}, use a larger --size"
        );
        Ok([x, y])
    }

    /// The compositor ignores a click unless the pointer has already moved over the window.
    async fn move_pointer(&self, [x, y]: [f64; 2]) -> anyhow::Result<()> {
        for offset in [4.0, 0.0] {
            self.session
                .pointer_motion_absolute(x - offset, y - offset)
                .await?;
            sleep(Duration::from_millis(60)).await;
        }
        Ok(())
    }

    async fn screenshot(&self, name: &str) -> anyhow::Result<PathBuf> {
        sleep(RENDER_DELAY).await;
        // An idle window sends no frames. A key press would too, but it closes tooltips.
        for offset in [1.0, -1.0] {
            self.session.pointer_motion_relative(offset, 0.0).await?;
        }
        let bytes = self.session.take_screenshot().await?;
        let start = bytes
            .windows(4)
            .position(|window| window == b"\x89PNG")
            .context("the screenshot is not a PNG")?;
        self.save(&format!("{name}.png"), &bytes[start..])
    }

    async fn tree(&self, name: &str) -> anyhow::Result<PathBuf> {
        let tree = self.session.dump_tree().await?;
        self.save(&format!("{name}.xml"), tree.as_bytes())
    }

    fn save(&self, name: &str, contents: &[u8]) -> anyhow::Result<PathBuf> {
        let path = self.dir.join(name.replace('/', "-"));
        std::fs::write(&path, contents)
            .with_context(|| format!("could not write {}", path.display()))?;
        Ok(path)
    }
}

/// Applying settings writes to the fixture, which should not modify the checkout.
async fn copy_fixture(checkout: &Path, name: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    let source = checkout.join("tests/snapshots").join(name);
    let copy = dir.join("sysfs");
    let status = Command::new("cp")
        .arg("--recursive")
        .arg("--no-target-directory")
        .args([&source, &copy])
        .status()
        .await?;
    ensure!(status.success(), "could not copy {}", source.display());
    Ok(copy)
}

fn parse_size(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

fn write_ui_config((width, height): (u32, u32), light: bool, dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    // The compositor maximizes windows that are as large as the screen
    let config = json!({
        "window_size": { "width": width, "height": height },
        "stats_poll_interval_ms": STATS_POLL_INTERVAL.as_millis() as u64,
        "color_scheme": if light { "Light" } else { "Dark" },
    });
    std::fs::write(dir.join("ui.yaml"), config.to_string())?;
    Ok(())
}
