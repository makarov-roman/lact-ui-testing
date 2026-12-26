use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context};
use serde::Serialize;
use waydriver::backend::PointerButton;
use waydriver::{CompositorRuntime, SelectBy, Session, SessionConfig};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

pub const WAYDRIVER_VERSION: &str = "0.3.10";
const SIDEBAR_XPATH: &str = "//List[ListItem[@name='Hardware Info']]";
const SERVICE_SETUP_XPATH: &str = "//Dialog[@name='Service Setup']";
/// How far below their real on-screen position GTK reports AT-SPI bounds for Thermals page
/// widgets. The sidebar's bounds are correct, so this is not a session-wide offset.
const THERMALS_BOUNDS_Y_ERROR_PX: f64 = 20.0;

pub struct LaunchOptions {
    pub scenario: String,
    pub lact_checkout: PathBuf,
    pub lact_bin: PathBuf,
    pub fixture: Option<PathBuf>,
    pub allow_live_daemon: bool,
    pub report_dir: PathBuf,
    pub resolution: String,
    pub record_video: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    HardwareInfo,
    Overclocking,
    Power,
    Thermals,
    SoftwareInfo,
    DisplayInfo,
}

impl Page {
    pub fn label(self) -> &'static str {
        match self {
            Self::HardwareInfo => "Hardware Info",
            Self::Overclocking => "Overclocking",
            Self::Power => "Power",
            Self::Thermals => "Thermals",
            Self::SoftwareInfo => "Software Info",
            Self::DisplayInfo => "Display Info",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Artifact {
    pub name: String,
    pub kind: String,
    pub path: PathBuf,
}

pub struct LactHarness {
    session: Option<Arc<Session>>,
    run_dir: PathBuf,
}

impl LactHarness {
    pub async fn start(options: LaunchOptions) -> anyhow::Result<Self> {
        ensure!(
            options.lact_bin.is_file(),
            "LACT binary does not exist: {}",
            options.lact_bin.display()
        );
        ensure!(
            options.lact_checkout.is_dir(),
            "LACT checkout does not exist: {}",
            options.lact_checkout.display()
        );

        if options.allow_live_daemon {
            ensure!(
                options.fixture.is_none(),
                "--allow-live-daemon cannot be combined with a sysfs fixture"
            );
        } else {
            ensure!(
                options.fixture.as_ref().is_some_and(|path| path.is_dir()),
                "safe mode requires an existing read-only sysfs fixture"
            );
        }

        let run_dir = create_run_dir(&options.report_dir, &options.scenario)?;
        let video_output = options
            .record_video
            .then(|| run_dir.join(format!("{}.webm", options.scenario)));

        let mut compositor = MutterCompositor::new();
        compositor
            .start(Some(&options.resolution), Some(1.0))
            .await
            .context("could not start the headless Mutter compositor")?;
        let state = compositor
            .state()
            .expect("Mutter state is available immediately after start");
        let input = MutterInput::new(state.clone());
        let capture = MutterCapture::new(state);

        let mut extra_env = vec![
            ("GDK_BACKEND".to_string(), "wayland".to_string()),
            ("LANG".to_string(), "C.UTF-8".to_string()),
            ("LC_ALL".to_string(), "C.UTF-8".to_string()),
            ("RUST_BACKTRACE".to_string(), "1".to_string()),
        ];
        if let Some(fixture) = &options.fixture {
            extra_env.push((
                "_LACT_DRM_SYSFS_PATH".to_string(),
                fixture.display().to_string(),
            ));
        }

        let session = Session::start(
            Box::new(compositor),
            Box::new(input),
            Box::new(capture),
            SessionConfig {
                command: options.lact_bin.display().to_string(),
                args: vec![
                    "gui".to_string(),
                    "--log-level".to_string(),
                    "debug".to_string(),
                ],
                cwd: Some(options.lact_checkout.display().to_string()),
                app_name: "LACT".to_string(),
                video_output,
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
        .context("could not start LACT in the Waydriver session")?;
        session.set_default_timeout(Duration::from_secs(10));
        let session = Arc::new(session);

        dismiss_service_setup(&session).await?;

        session
            .locate(SIDEBAR_XPATH)
            .wait_for_present()
            .await
            .context("LACT sidebar did not become ready")?;

        Ok(Self {
            session: Some(session),
            run_dir,
        })
    }

    /// Selects a page on the Thermals fan control switcher.
    ///
    /// The AT-SPI bounds GTK reports for widgets inside the Thermals page sit
    /// [`THERMALS_BOUNDS_Y_ERROR_PX`] below where they actually render, so `click()`, `activate()`
    /// and `pointer_click()` all land under the tab and silently do nothing. Correct the centre
    /// and drive the pointer manually — including the approach-then-settle warmup, without which
    /// the compositor drops the press.
    pub async fn select_fan_control_page(&self, name: &str) -> anyhow::Result<()> {
        let session = self.session();
        let tab = session.locate(&format!("//Tab[@name='{name}']"));
        let bounds = tab.screen_bounds().await?;
        let (cx, cy) = (
            f64::from(bounds.center_x()),
            f64::from(bounds.center_y()) - THERMALS_BOUNDS_Y_ERROR_PX,
        );

        session
            .pointer_motion_absolute((cx - 12.0).max(0.0), (cy - 12.0).max(0.0))
            .await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        session.pointer_motion_absolute(cx, cy).await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        session.pointer_button_down(PointerButton::Left).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        session.pointer_button_up(PointerButton::Left).await?;

        let selected = session.locate(&format!("//Tab[@name='{name}'][@selected='true']"));
        selected
            .with_timeout(Duration::from_secs(3))
            .wait_for_present()
            .await
            .with_context(|| format!("fan control page {name} did not become selected"))?;
        Ok(())
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn session_id(&self) -> &str {
        &self.session().id
    }

    pub async fn dismiss_version_mismatch(&self) -> anyhow::Result<bool> {
        let dialog = self
            .session()
            .locate("//AlertDialog[@name='Version mismatch']");
        let close = dialog.locate(".//Button[@name='Close']");
        if close.count().await? == 0 {
            return Ok(false);
        }
        close.click().await?;
        dialog
            .with_timeout(Duration::from_secs(3))
            .wait_for_hidden()
            .await?;
        Ok(true)
    }

    pub async fn available_pages(&self) -> anyhow::Result<Vec<String>> {
        let pages = self
            .session()
            .locate(&format!("{SIDEBAR_XPATH}/*"))
            .inspect_all()
            .await?;
        Ok(pages.into_iter().filter_map(|page| page.name).collect())
    }

    pub async fn open_page(&self, page: Page) -> anyhow::Result<()> {
        self.session()
            .locate(SIDEBAR_XPATH)
            .select_option(SelectBy::Label(page.label()))
            .await
            .with_context(|| format!("could not select LACT page {}", page.label()))?;
        self.session()
            .locate(&format!(
                "{SIDEBAR_XPATH}/*[@name='{}' and @selected='true']",
                page.label()
            ))
            .wait_for_present()
            .await
            .with_context(|| format!("LACT page {} did not become selected", page.label()))
    }

    pub async fn capture(&self, name: &str) -> anyhow::Result<Artifact> {
        self.session().press_keysym(0xffe1).await?;
        let bytes = self.session().take_screenshot().await?;
        let png_start = bytes
            .windows(4)
            .position(|window| window == [0x89, b'P', b'N', b'G'])
            .context("Waydriver screenshot did not contain PNG data")?;
        let path = self.run_dir.join(format!("{}.png", safe_name(name)));
        fs::write(&path, &bytes[png_start..])
            .with_context(|| format!("could not write screenshot {}", path.display()))?;
        Ok(Artifact {
            name: name.to_string(),
            kind: "screenshot".to_string(),
            path,
        })
    }

    pub async fn dump_tree(&self, name: &str) -> anyhow::Result<Artifact> {
        let tree = self.session().dump_tree().await?;
        let path = self.run_dir.join(format!("{}.xml", safe_name(name)));
        fs::write(&path, tree)
            .with_context(|| format!("could not write accessibility tree {}", path.display()))?;
        Ok(Artifact {
            name: name.to_string(),
            kind: "accessibility-tree".to_string(),
            path,
        })
    }

    pub fn session(&self) -> &Arc<Session> {
        self.session
            .as_ref()
            .expect("session remains present until finish")
    }

    pub async fn finish(mut self) -> anyhow::Result<()> {
        let session = self
            .session
            .take()
            .expect("session remains present until finish");
        let session = Arc::try_unwrap(session)
            .map_err(|_| anyhow::anyhow!("LACT session still has outstanding references"))?;
        session.kill().await.context("could not stop LACT session")
    }
}

/// Without a running system service LACT opens the standalone-mode dialog *before* it builds the
/// main window, so the sidebar never appears until it is closed. Races the dialog against the
/// sidebar rather than waiting on it outright, so a live-daemon run — where the dialog never shows
/// — does not pay a timeout.
async fn dismiss_service_setup(session: &Arc<Session>) -> anyhow::Result<bool> {
    let dialog = session.locate(SERVICE_SETUP_XPATH);
    let sidebar = session.locate(SIDEBAR_XPATH);
    let deadline = Instant::now() + Duration::from_secs(10);

    loop {
        if dialog.count().await? > 0 {
            break;
        }
        if sidebar.count().await? > 0 || Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    dialog
        .locate(".//Button[@name='Close']")
        .click()
        .await
        .context("could not close the LACT Service Setup dialog")?;
    dialog
        .with_timeout(Duration::from_secs(3))
        .wait_for_hidden()
        .await
        .context("LACT Service Setup dialog stayed open after Close")?;
    Ok(true)
}

fn create_run_dir(base: &Path, scenario: &str) -> anyhow::Result<PathBuf> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let run_dir = base.join(format!(
        "{}-{timestamp}-{}",
        safe_name(scenario),
        std::process::id()
    ));
    fs::create_dir_all(&run_dir)
        .with_context(|| format!("could not create report directory {}", run_dir.display()))?;
    Ok(run_dir)
}

fn safe_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}
