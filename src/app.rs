//! LACT running in its own headless compositor.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tokio::time::sleep;
use waydriver::{
    CompositorRuntime, GSettingEntry, GSettingsConfig, Session, SessionConfig,
    atspi::{self, ActionOutcome, ElementInfo},
    backend::{PointerAxis, PointerButton},
};
use waydriver_capture_mutter::MutterCapture;
use waydriver_compositor_mutter::MutterCompositor;
use waydriver_input_mutter::MutterInput;

use crate::{
    DAEMON_LOG, LOG, Options, Source,
    blocks::Block,
    daemon::Daemon,
    proxy::{Backend, Proxy, StatsChanges},
    snapshot,
    step::{Step, Target},
    tree,
    video::Recording,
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
    "Checkbox",
    "Switch",
    "MenuItem",
    "ListItem",
    "Tab",
];
/// The title above the sidebar, which does not react to the pointer
const IDLE_POSITION: [f64; 2] = [10.0, 10.0];
/// Widgets closer than this to the edge of a scrolled area may be cut off
const SCROLL_MARGIN: i32 = 30;
const SCROLL_TIMEOUT: Duration = Duration::from_secs(1);
/// The lowest interval that LACT accepts
const STATS_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Time for the UI to render the result of the previous step
const RENDER_DELAY: Duration = Duration::from_millis(250);

pub struct Failure {
    pub step: Option<Step>,
    pub block: Option<String>,
    pub error: anyhow::Error,
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self {
            step: None,
            block: None,
            error,
        }
    }
}

pub struct App {
    session: Arc<Session>,
    capture: MutterCapture,
    recording: Option<Recording>,
    dir: PathBuf,
    size: (u32, u32),
    daemon: Option<Daemon>,
    proxy: Option<Proxy>,
    stats_changes: StatsChanges,
    /// If the UI may differ from how it was after the launch
    touched: bool,
}

impl App {
    pub async fn launch(
        options: &Options,
        dir: &Path,
        stats_changes: StatsChanges,
    ) -> anyhow::Result<Self> {
        let size = parse_size(&options.size).context("the size must look like 1100x800")?;
        let mut compositor = MutterCompositor::new().with_gsettings(GSettingsConfig {
            isolated: true,
            initial: vec![GSettingEntry::new(
                "org.gnome.desktop.interface",
                "enable-animations",
                if options.animations { "true" } else { "false" },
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

        let mut daemon = None;
        let backend = match &options.source {
            Source::Snapshot(name) => {
                Some(Backend::Snapshot(snapshot::load(&options.checkout, name)?))
            }
            Source::Daemon(name) => {
                let config_dir = state.runtime_dir().join("daemon");
                let daemon = daemon.insert(Daemon::start(options, name, dir, &config_dir).await?);
                Some(Backend::Daemon(daemon.socket.clone()))
            }
            Source::Live => None,
        };
        let proxy = match backend {
            Some(backend) => Some(Proxy::start(backend, stats_changes.clone()).await?),
            None => None,
        };

        // The session discards the error output, which has the panics
        let mut args = vec![
            "-c".to_owned(),
            r#"log=$1; shift; exec "$@" >>"$log" 2>&1"#.to_owned(),
            "sh".to_owned(),
            dir.join(LOG).display().to_string(),
            options.bin.display().to_string(),
            "gui".to_owned(),
        ];
        if let Some(proxy) = &proxy {
            args.extend(["--tcp-address".to_owned(), proxy.address.to_string()]);
        }
        let extra_env = vec![
            ("GDK_BACKEND".to_owned(), "wayland".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ("LC_ALL".to_owned(), "C.UTF-8".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
            ("RUST_BACKTRACE".to_owned(), "1".to_owned()),
        ];

        let capture = MutterCapture::new(state.clone());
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

        let app = Self {
            session: Arc::new(session),
            capture,
            recording: None,
            dir: dir.to_owned(),
            size,
            daemon,
            proxy,
            stats_changes,
            touched: false,
        };
        app.wait_until_ready().await?;
        Ok(app)
    }

    pub async fn stop(self) -> anyhow::Result<()> {
        kill(self.session).await?;
        match self.daemon {
            Some(daemon) => daemon.stop().await,
            None => Ok(()),
        }
    }

    pub async fn needs_relaunch(&self) -> anyhow::Result<bool> {
        Ok(self.touched || self.ensure_running().await.is_err())
    }

    async fn ensure_running(&self) -> anyhow::Result<()> {
        ensure!(
            tree::is_running(&self.session).await?,
            "LACT has quit, see {LOG}"
        );
        if let Some(daemon) = &self.daemon {
            ensure!(
                daemon.is_running()?,
                "the LACT daemon has quit, see {DAEMON_LOG}"
            );
        }
        Ok(())
    }

    /// Opens the blocks one after another, each is the parent of the next one. Skips those that are
    /// open already.
    pub async fn open(&mut self, path: &[&Block], files: &mut Vec<PathBuf>) -> Result<(), Failure> {
        let remaining = self.skip_open(path).await?;
        for block in remaining {
            let fail = |step: Option<&Step>, error| Failure {
                step: step.cloned(),
                block: Some(block.name.clone()),
                error,
            };
            // It can depend on the settings of the GPU, e.g. on the fan mode
            if self
                .is_open(block)
                .await
                .map_err(|error| fail(None, error))?
            {
                continue;
            }
            let opens = Step::Expect(block.opens.clone());
            for step in block.steps.iter().chain([&opens]) {
                self.run_step(step, files)
                    .await
                    .map_err(|error| fail(Some(step), error))?;
            }
        }
        Ok(())
    }

    /// Returns the blocks below the last one that is open.
    async fn skip_open<'a, 'b>(&self, path: &'a [&'b Block]) -> anyhow::Result<&'a [&'b Block]> {
        let tree = tree::read(&self.session).await?;
        let find = |xpath: &str| atspi::evaluate_xpath_detailed(&tree, xpath);

        let mut open = path.len();
        while open > 0 && !find(&path[open - 1].opens)?.iter().any(is_showing) {
            open -= 1;
        }
        let mut expected = find(&format!("{SIDEBAR}/ancestor::Window"))?;
        for block in &path[..open] {
            expected.extend(find(&format!("({})/ancestor-or-self::*", block.opens))?);
        }
        let windows = find("//Window | //Dialog | //AlertDialog")?;
        if let Some(window) = windows.iter().find(|window| {
            is_showing(window) && !expected.iter().any(|other| other.ref_ == window.ref_)
        }) {
            bail!(
                "{} is in the way, close it or use `block`",
                window.name.as_deref().unwrap_or("an unnamed window")
            );
        }
        Ok(&path[open..])
    }

    async fn is_open(&self, block: &Block) -> anyhow::Result<bool> {
        Ok(self.find(&block.opens).await?.iter().any(is_showing))
    }

    /// What helps to understand why a step failed.
    pub async fn save_failure(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        files.extend(self.screenshot("failure").await);
        files.extend(self.tree("failure").await);
        files
    }

    pub async fn run_step(&mut self, step: &Step, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
        self.touched |= matches!(
            step,
            Step::Page(_) | Step::Click(_) | Step::Hover(_) | Step::Key(_) | Step::Type(_)
        );
        if let Some(recording) = &mut self.recording {
            recording.add_step(step.to_string());
        }
        match step {
            Step::Page(name) => self.open_page(name).await?,
            Step::Record(name) => {
                self.finish_recording(files).await?;
                self.start_recording(name).await?;
            }
            Step::Block(_) | Step::Enter(_) => bail!("a block can't be opened inside of another"),
            Step::Click(target) => self.click(target).await?,
            Step::Hover(target) => {
                self.move_pointer(self.position(target).await?).await?;
            }
            Step::Key(chord) => self.session.press_chord(chord).await?,
            Step::Type(text) => self.session.type_text(text).await?,
            Step::Expect(xpath) => {
                self.find_visible(xpath).await?;
            }
            Step::Gone(xpath) => {
                self.wait_for(xpath, "none", |matches| !matches.iter().any(is_showing))
                    .await?;
            }
            Step::Wait(ms) => sleep(Duration::from_millis(*ms)).await,
            Step::Stats(changes) => self.update_stats(changes).await?,
            Step::Screenshot(name) => files.push(self.screenshot(name).await?),
            Step::Tree(name) => files.push(self.tree(name).await?),
        }
        self.ensure_running().await
    }

    async fn update_stats(&self, changes: &Value) -> anyhow::Result<()> {
        let log_path = self.dir.join(LOG);
        let log_length = std::fs::read(&log_path)?.len();
        ensure!(self.proxy.is_some(), "stats can't be changed with --live");
        ensure!(changes.is_object(), "the changed stats must be a map");
        self.stats_changes
            .lock()
            .expect("the lock is not poisoned")
            .push(changes.clone());
        sleep(STATS_POLL_INTERVAL + RENDER_DELAY).await;
        self.ensure_running().await?;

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
                let close = format!("{dialog}//Button[@name='Close']");
                if let Some(close) = self.find(&close).await?.first()
                    && is_showing(close)
                    && let Err(error) = self.act(close).await
                {
                    eprintln!("could not close {dialog}, it may be closing already: {error:#}");
                }
            }
            if !self.find(SIDEBAR).await?.is_empty() {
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
        let sidebar = self.find_visible(SIDEBAR).await?;
        let pages: Vec<_> = self
            .find(&format!("{SIDEBAR}/*"))
            .await?
            .into_iter()
            .filter_map(|page| page.name)
            .collect();
        let index = pages
            .iter()
            .position(|page| page == name)
            .with_context(|| format!("no page {name}, there are {}", pages.join(", ")))?;
        let (bus, path) = &sidebar.ref_;
        atspi::select_child_on(
            tree::connection(&self.session)?,
            SIDEBAR,
            bus,
            path,
            index as i32,
        )
        .await?;
        self.find_visible(&format!("{SIDEBAR}/*[@name='{name}' and @selected='true']"))
            .await?;
        Ok(())
    }

    async fn find(&self, xpath: &str) -> anyhow::Result<Vec<ElementInfo>> {
        self.ensure_running().await?;
        let tree = tree::read(&self.session).await?;
        Ok(atspi::evaluate_xpath_detailed(&tree, xpath)?)
    }

    async fn find_visible(&self, xpath: &str) -> anyhow::Result<ElementInfo> {
        let mut matches = self
            .wait_for(xpath, "one visible widget", |matches| {
                matches.len() == 1 && is_showing(&matches[0])
            })
            .await?;
        Ok(matches.remove(0))
    }

    /// Returns the matches that ended the wait. Reading the tree once more while LACT rebuilds a
    /// part of it could miss them.
    async fn wait_for(
        &self,
        xpath: &str,
        expected: &str,
        is_expected: impl Fn(&[ElementInfo]) -> bool,
    ) -> anyhow::Result<Vec<ElementInfo>> {
        let deadline = Instant::now() + STEP_TIMEOUT;
        loop {
            let matches = self.find(xpath).await?;
            if is_expected(&matches) {
                return Ok(matches);
            }
            if Instant::now() > deadline {
                bail!("expected {expected}, {} match {xpath}", matches.len());
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Clicks a control through AT-SPI, returns false if it does not support that.
    async fn act(&self, widget: &ElementInfo) -> anyhow::Result<bool> {
        let (bus, path) = &widget.ref_;
        match atspi::try_do_action_on(tree::connection(&self.session)?, &widget.role, bus, path)
            .await?
        {
            ActionOutcome::Performed => Ok(true),
            ActionOutcome::Refused => bail!("the widget refused to be clicked"),
            ActionOutcome::NotSupported => Ok(false),
        }
    }

    async fn click(&self, target: &Target) -> anyhow::Result<()> {
        if let Target::XPath(xpath) = target {
            // GTK misplaces the popover of a button that is out of view
            self.scroll_into_view(xpath).await?;
            let mut matches = self
                .wait_for(xpath, "one visible and enabled widget", |matches| {
                    matches.len() == 1
                        && is_showing(&matches[0])
                        && has_state(&matches[0], "sensitive")
                })
                .await?;
            let widget = matches.remove(0);
            if CONTROL_ROLES.contains(&widget.role.as_str()) {
                // An open tooltip would keep the control from opening a popover
                self.move_pointer(IDLE_POSITION).await?;
                if self.act(&widget).await? {
                    return Ok(());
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

    async fn position(&self, target: &Target) -> anyhow::Result<[f64; 2]> {
        let xpath = match target {
            Target::Point(point) => return Ok(*point),
            Target::XPath(xpath) => xpath,
        };
        self.scroll_into_view(xpath).await?;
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
        let rows = self.find(&row).await?;
        let contents = self.find(&format!("{row}/*")).await?;
        for (row, content) in rows.iter().zip(&contents) {
            if let (Some(row), Some(content)) = (row.bounds, content.bounds) {
                x += f64::from(row.width - content.width) / 2.0;
                y += f64::from(row.height - content.height) / 2.0;
            }
        }

        let [left, top] = self.window_origin(xpath).await?;
        x += left;
        y += top;

        let (width, height) = self.size;
        ensure!(
            (0.0..f64::from(width)).contains(&x) && (0.0..f64::from(height)).contains(&y),
            "the widget is outside of the window at {x}, {y}, use a larger --size"
        );
        Ok([x, y])
    }

    /// Widget positions are relative to the window. The main window fills the screen, and the
    /// compositor centers the smaller ones.
    async fn window_origin(&self, xpath: &str) -> anyhow::Result<[f64; 2]> {
        let window = self
            .find_visible(&format!("({xpath})/ancestor-or-self::Window"))
            .await?
            .bounds
            .context("the window has no size")?;
        let (width, height) = self.size;
        Ok([
            (f64::from(width) - f64::from(window.width)) / 2.0,
            (f64::from(height) - f64::from(window.height)) / 2.0,
        ])
    }

    /// Uses the mouse wheel, because GTK does not support scrolling through AT-SPI.
    async fn scroll_into_view(&self, xpath: &str) -> anyhow::Result<()> {
        // Popovers are inside of their expanded button, and don't scroll with the page
        let area = format!(
            "({xpath})/ancestor::*[@expanded='true' or ScrollBar[@showing='true']][1][ScrollBar]"
        );
        let mut y = self.center_y(xpath).await?;
        let mut direction = None;
        loop {
            let areas = self.find(&area).await?;
            let Some(area) = areas.first().and_then(|area| area.bounds) else {
                return Ok(());
            };
            let margin = SCROLL_MARGIN.min(area.height / 4);
            let distance = if y > area.y + area.height - margin {
                y - (area.y + area.height - margin)
            } else if y < area.y + margin {
                y - (area.y + margin)
            } else {
                return Ok(());
            };
            // One step can be larger than a small area
            if direction.is_some_and(|direction| direction != distance.signum()) {
                return Ok(());
            }
            direction = Some(distance.signum());
            // The distance that GTK scrolls with one step
            let step = f64::from(area.height).powf(2.0 / 3.0);
            let steps = (f64::from(distance) / step) as i32;

            // The edge of the area, because sliders would react to the wheel
            let [left, top] = self.window_origin(xpath).await?;
            self.move_pointer([
                left + f64::from(area.x) + 5.0,
                top + f64::from(area.center_y()),
            ])
            .await?;
            self.session
                .pointer_axis_discrete(
                    PointerAxis::Vertical,
                    if steps == 0 { distance.signum() } else { steps },
                )
                .await?;

            let deadline = Instant::now() + SCROLL_TIMEOUT;
            let previous_y = y;
            while y == previous_y {
                if Instant::now() > deadline {
                    // The end of the area
                    return Ok(());
                }
                sleep(Duration::from_millis(50)).await;
                y = self.center_y(xpath).await?;
            }
        }
    }

    async fn center_y(&self, xpath: &str) -> anyhow::Result<i32> {
        Ok(self
            .find_visible(xpath)
            .await?
            .bounds
            .context("the widget has no position")?
            .center_y())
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

    /// An idle window sends no frames. A key press would help too, but it closes tooltips.
    async fn nudge(&self) -> anyhow::Result<()> {
        for offset in [1.0, -1.0] {
            self.session.pointer_motion_relative(offset, 0.0).await?;
        }
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    async fn start_recording(&mut self, name: &str) -> anyhow::Result<()> {
        // It is used in commands
        let name = name.replace(|c: char| !c.is_alphanumeric(), "-");
        let video = self.dir.join(name).with_extension("webm");
        let mut recording = Recording::start(&self.capture, video, self.size).await?;
        match self.wait_for_first_frame(&mut recording).await {
            Ok(()) => {
                self.recording = Some(recording);
                Ok(())
            }
            Err(error) => {
                recording.cancel(&self.capture).await?;
                Err(error)
            }
        }
    }

    async fn wait_for_first_frame(&self, recording: &mut Recording) -> anyhow::Result<()> {
        let deadline = Instant::now() + STEP_TIMEOUT;
        while !recording.has_begun()? {
            ensure!(Instant::now() < deadline, "the recording did not begin");
            self.nudge().await?;
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    pub async fn finish_recording(&mut self, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
        let Some(recording) = self.recording.take() else {
            return Ok(());
        };
        // So that the video lasts until now
        self.nudge().await?;
        sleep(Duration::from_millis(100)).await;
        recording.finish(&self.capture, files).await
    }

    async fn screenshot(&self, name: &str) -> anyhow::Result<PathBuf> {
        sleep(RENDER_DELAY).await;
        self.nudge().await?;
        let bytes = self.session.take_screenshot().await?;
        let start = bytes
            .windows(4)
            .position(|window| window == b"\x89PNG")
            .context("the screenshot is not a PNG")?;
        self.save(&format!("{name}.png"), &bytes[start..])
    }

    async fn tree(&self, name: &str) -> anyhow::Result<PathBuf> {
        let tree = tree::read(&self.session).await?;
        self.save(&format!("{name}.xml"), tree.as_bytes())
    }

    fn save(&self, name: &str, contents: &[u8]) -> anyhow::Result<PathBuf> {
        let path = self.dir.join(name.replace('/', "-"));
        std::fs::write(&path, contents)
            .with_context(|| format!("could not write {}", path.display()))?;
        Ok(path)
    }
}

async fn kill(session: Arc<Session>) -> anyhow::Result<()> {
    Arc::into_inner(session)
        .context("the session is still in use")?
        .kill()
        .await
        .context("could not stop LACT")
}

fn is_showing(widget: &ElementInfo) -> bool {
    has_state(widget, "showing")
}

fn has_state(widget: &ElementInfo, name: &str) -> bool {
    widget.states.iter().any(|state| state == name)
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
