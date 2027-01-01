//! LACT running in its own headless compositor.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    process::{Child, Command},
    time::sleep,
};

use crate::{
    DAEMON_LOG, LOG, Options, Source,
    blocks::Block,
    daemon::Daemon,
    mutter::{MouseButton, Mutter, WAYLAND_DISPLAY},
    proxy::{Backend, Proxy, StatsChanges},
    snapshot,
    step::{Step, Target},
    tree::{self, ActionOutcome, Element, Tree},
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
const DRAG_STEPS: u16 = 20;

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
    mutter: Mutter,
    tree: Tree,
    process: Mutex<Child>,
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
        let mut mutter = Mutter::start(dir, &options.size, options.animations)
            .await
            .context("could not start the compositor")?;

        let runtime_dir = mutter.runtime_dir();
        let config_dir = mutter.config_dir();
        write_ui_config(size, options.light, &config_dir.join("lact"))?;

        let mut daemon = None;
        let backend = match &options.source {
            Source::Snapshot(name) => {
                Some(Backend::Snapshot(snapshot::load(&options.checkout, name)?))
            }
            Source::Daemon(name) => {
                let daemon = daemon
                    .insert(Daemon::start(options, name, dir, &runtime_dir.join("daemon")).await?);
                Some(Backend::Daemon(daemon.socket.clone()))
            }
            Source::Live => None,
        };
        let proxy = match backend {
            Some(backend) => Some(Proxy::start(backend, stats_changes.clone()).await?),
            None => None,
        };

        let log = File::options()
            .create(true)
            .append(true)
            .open(dir.join(LOG))?;
        let mut command = Command::new("setpriv");
        command
            .args(["--pdeathsig", "KILL"])
            .arg(&options.bin)
            .arg("gui");
        if let Some(proxy) = &proxy {
            command.args(["--tcp-address", &proxy.address.to_string()]);
        }
        for (var, subdir) in [
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            let path = runtime_dir.join(subdir);
            fs::create_dir_all(&path)?;
            command.env(var, path);
        }
        let mut process = command
            .current_dir(&options.checkout)
            .env("WAYLAND_DISPLAY", WAYLAND_DISPLAY)
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("XDG_CONFIG_HOME", &config_dir)
            .env("GSETTINGS_BACKEND", "keyfile")
            .env("NO_AT_BRIDGE", "0")
            .env("GTK_A11Y", "atspi")
            .env("GDK_BACKEND", "wayland")
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .env("NO_COLOR", "1")
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .context("could not start LACT")?;

        let tree = Tree::connect(&mut process, STARTUP_TIMEOUT).await?;
        mutter.start_keepalive().await?;

        let app = Self {
            mutter,
            tree,
            process: Mutex::new(process),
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

    pub async fn stop(mut self) -> anyhow::Result<()> {
        let _ = self
            .process
            .get_mut()
            .expect("the lock is not poisoned")
            .kill()
            .await;
        self.mutter.stop().await;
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
            self.process
                .lock()
                .expect("the lock is not poisoned")
                .try_wait()?
                .is_none()
                && self.tree.is_running().await?,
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
        let xml = self.tree.read().await?;
        let find = |xpath: &str| tree::query(&xml, xpath);

        let mut open = path.len();
        while open > 0 && !find(&path[open - 1].opens)?.iter().any(|w| w.showing) {
            open -= 1;
        }
        let mut expected = find(&format!("{SIDEBAR}/ancestor::Window"))?;
        for block in &path[..open] {
            expected.extend(find(&format!("({})/ancestor-or-self::*", block.opens))?);
        }
        let windows = find("//Window | //Dialog | //AlertDialog")?;
        if let Some(window) = windows.iter().find(|window| {
            window.showing
                && !expected
                    .iter()
                    .any(|other| other.bus == window.bus && other.path == window.path)
        }) {
            bail!(
                "{} is in the way, close it or use `block`",
                window.name.as_deref().unwrap_or("an unnamed window")
            );
        }
        Ok(&path[open..])
    }

    async fn is_open(&self, block: &Block) -> anyhow::Result<bool> {
        Ok(self.find(&block.opens).await?.iter().any(|w| w.showing))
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
            Step::Page(_)
                | Step::Click(_)
                | Step::Rclick(_)
                | Step::Drag(_)
                | Step::Hover(_)
                | Step::Key(_)
                | Step::Type(_)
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
            Step::Rclick(target) => {
                self.scroll_target(target).await?;
                self.pointer_click(target, MouseButton::Right).await?;
            }
            Step::Drag([from, to]) => self.drag(from, to).await?,
            Step::Hover(target) => {
                self.scroll_target(target).await?;
                self.move_pointer(self.position(target).await?).await?;
            }
            Step::Key(chord) => self.mutter.press_chord(chord).await?,
            Step::Type(text) => self.mutter.type_text(text).await?,
            Step::Expect(xpath) => {
                self.find_visible(xpath).await?;
            }
            Step::Gone(xpath) => {
                self.wait_for(xpath, "none", |matches| !matches.iter().any(|w| w.showing))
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
        let log_length = fs::read(&log_path)?.len();
        ensure!(self.proxy.is_some(), "stats can't be changed with --live");
        ensure!(changes.is_object(), "the changed stats must be a map");
        self.stats_changes
            .lock()
            .expect("the lock is not poisoned")
            .push(changes.clone());
        sleep(STATS_POLL_INTERVAL + RENDER_DELAY).await;
        self.ensure_running().await?;

        let log = fs::read(&log_path)?;
        let log = String::from_utf8_lossy(&log[log_length..]);
        if let Some((_, error)) = log.split_once("could not fetch stats: ") {
            self.stats_changes
                .lock()
                .expect("the lock is not poisoned")
                .pop();
            let error = error.lines().next().unwrap_or_default();
            bail!("LACT can't read the changed stats: {error}");
        }
        Ok(())
    }

    /// The startup dialogs block the main window, or cover it.
    async fn wait_until_ready(&self) -> anyhow::Result<()> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            self.ensure_running().await?;
            // Startup can block the GTK main loop for a few seconds (e.g. Vulkan/wgpu init)
            let xml = match self.tree.read().await {
                Ok(xml) => xml,
                Err(error) => {
                    self.ensure_running().await?;
                    if Instant::now() < deadline {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    if let Ok(screenshot) = self.screenshot("failure").await {
                        return Err(error.context(format!(
                            "the main window did not open, see {}",
                            screenshot.display()
                        )));
                    }
                    return Err(error);
                }
            };
            for dialog in STARTUP_DIALOGS {
                if let Some(close) =
                    tree::query(&xml, &format!("{dialog}//Button[@name='Close']"))?.first()
                    && close.showing
                    && let Err(error) = self.act(close).await
                {
                    eprintln!("could not close {dialog}, it may be closing already: {error:#}");
                }
            }
            if !tree::query(&xml, SIDEBAR)?.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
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
        self.tree
            .select_child(&sidebar.bus, &sidebar.path, i32::try_from(index)?)
            .await?;
        self.find_visible(&format!("{SIDEBAR}/*[@name='{name}' and @selected='true']"))
            .await?;
        Ok(())
    }

    async fn find(&self, xpath: &str) -> anyhow::Result<Vec<Element>> {
        self.ensure_running().await?;
        tree::query(&self.tree.read().await?, xpath)
    }

    async fn find_visible(&self, xpath: &str) -> anyhow::Result<Element> {
        let (_, mut matches) = self
            .wait_for(xpath, "one visible widget", |matches| {
                matches.len() == 1 && matches[0].showing
            })
            .await?;
        Ok(matches.remove(0))
    }

    /// Returns the tree and matches that ended the wait. Reading the tree once more while LACT
    /// rebuilds a part of it could miss them.
    async fn wait_for(
        &self,
        xpath: &str,
        expected: &str,
        is_expected: impl Fn(&[Element]) -> bool,
    ) -> anyhow::Result<(String, Vec<Element>)> {
        let deadline = Instant::now() + STEP_TIMEOUT;
        loop {
            self.ensure_running().await?;
            let xml = self.tree.read().await?;
            let matches = tree::query(&xml, xpath)?;
            if is_expected(&matches) {
                return Ok((xml, matches));
            }
            if Instant::now() > deadline {
                let details = describe_matches(&matches);
                bail!(
                    "expected {expected}, {} match {xpath}{details}",
                    matches.len()
                );
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Clicks a control through AT-SPI, returns false if it does not support that.
    async fn act(&self, widget: &Element) -> anyhow::Result<bool> {
        match self.tree.do_action(&widget.bus, &widget.path).await? {
            ActionOutcome::Performed => Ok(true),
            ActionOutcome::Refused => {
                bail!(
                    "the widget refused to be clicked (it may be disabled or covered by a dialog)"
                )
            }
            ActionOutcome::NotSupported => Ok(false),
        }
    }

    async fn click(&self, target: &Target) -> anyhow::Result<()> {
        if let Target::XPath(xpath) = target {
            // GTK misplaces the popover of a button that is out of view
            self.scroll_into_view(xpath).await?;
            let (_, mut matches) = self
                .wait_for(xpath, "one visible and enabled widget", |matches| {
                    matches.len() == 1 && matches[0].showing && matches[0].sensitive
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

        self.pointer_click(target, MouseButton::Left).await
    }

    async fn scroll_target(&self, target: &Target) -> anyhow::Result<()> {
        if let Target::XPath(xpath) = target {
            self.scroll_into_view(xpath).await?;
        }
        Ok(())
    }

    async fn pointer_click(&self, target: &Target, button: MouseButton) -> anyhow::Result<()> {
        self.move_pointer(self.position(target).await?).await?;
        self.mutter.pointer_button(button, true).await?;
        sleep(Duration::from_millis(50)).await;
        self.mutter.pointer_button(button, false).await
    }

    async fn drag(&self, from: &Target, to: &Target) -> anyhow::Result<()> {
        let [x1, y1] = self.position(from).await?;
        let [x2, y2] = self.position(to).await?;
        self.move_pointer([x1, y1]).await?;
        self.mutter.pointer_button(MouseButton::Left, true).await?;
        sleep(Duration::from_millis(50)).await;
        let result: anyhow::Result<()> = async {
            for step in 1..=DRAG_STEPS {
                let t = f64::from(step) / f64::from(DRAG_STEPS);
                self.mutter
                    .pointer_motion_absolute(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t)
                    .await?;
                sleep(Duration::from_millis(20)).await;
            }
            Ok(())
        }
        .await;
        let release = self.mutter.pointer_button(MouseButton::Left, false).await;
        result?;
        release
    }

    async fn position(&self, target: &Target) -> anyhow::Result<[f64; 2]> {
        let xpath = match target {
            Target::Point(point) => return Ok(*point),
            Target::XPath(xpath) => xpath,
        };
        let (xml, matches) = self
            .wait_for(xpath, "one visible widget", |matches| {
                matches.len() == 1 && matches[0].showing
            })
            .await?;
        let bounds = matches[0].bounds.context("the widget has no position")?;
        let mut x = f64::from(bounds.center_x());
        let mut y = f64::from(bounds.center_y());

        // GTK leaves the padding of the parent widgets out of the reported positions. It matters
        // for list rows, where it is the space around their only child.
        let row = format!("({xpath})/ancestor::ListItem[count(*)=1]");
        for (row, content) in tree::query(&xml, &row)?
            .iter()
            .zip(tree::query(&xml, &format!("{row}/*"))?)
        {
            if let (Some(row), Some(content)) = (row.bounds, content.bounds) {
                x += f64::from(row.width - content.width) / 2.0;
                y += f64::from(row.height - content.height) / 2.0;
            }
        }

        let [left, top] = self.window_origin(&xml, xpath).await?;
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
    async fn window_origin(&self, xml: &str, xpath: &str) -> anyhow::Result<[f64; 2]> {
        let query = format!("({xpath})/ancestor-or-self::Window");
        let window = match tree::query(xml, &query)?
            .into_iter()
            .find(|window| window.showing)
            .and_then(|window| window.bounds)
        {
            Some(bounds) => bounds,
            None => self
                .find_visible(&query)
                .await?
                .bounds
                .context("the window has no size")?,
        };
        let (width, height) = self.size;
        Ok([
            ((f64::from(width) - f64::from(window.width)) / 2.0).max(0.0),
            ((f64::from(height) - f64::from(window.height)) / 2.0).max(0.0),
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
            self.ensure_running().await?;
            let xml = self.tree.read().await?;
            let Some(area) = tree::query(&xml, &area)?
                .first()
                .and_then(|area| area.bounds)
            else {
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
            #[allow(clippy::cast_possible_truncation)]
            let steps = (f64::from(distance) / step) as i32;

            // The edge of the area, because sliders would react to the wheel
            let [left, top] = self.window_origin(&xml, xpath).await?;
            self.move_pointer([
                left + f64::from(area.x) + 5.0,
                top + f64::from(area.center_y()),
            ])
            .await?;
            self.mutter
                .scroll(if steps == 0 { distance.signum() } else { steps })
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
            self.mutter
                .pointer_motion_absolute(x - offset, y - offset)
                .await?;
            sleep(Duration::from_millis(60)).await;
        }
        Ok(())
    }

    /// An idle window sends no frames. A key press would help too, but it closes tooltips.
    async fn nudge(&self) -> anyhow::Result<()> {
        for offset in [1.0, -1.0] {
            self.mutter.pointer_motion_relative(offset, 0.0).await?;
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
        let mut recording = Recording::start(&self.mutter, video, self.size).await?;
        match self.wait_for_first_frame(&mut recording).await {
            Ok(()) => {
                self.recording = Some(recording);
                Ok(())
            }
            Err(error) => {
                recording.cancel(&self.mutter).await;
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
        recording.finish(&self.mutter, files).await
    }

    async fn screenshot(&self, name: &str) -> anyhow::Result<PathBuf> {
        sleep(RENDER_DELAY).await;
        self.nudge().await?;
        let path = self.dir.join(format!("{}.png", name.replace('/', "-")));
        self.mutter.screenshot(&path).await?;
        Ok(path)
    }

    async fn tree(&self, name: &str) -> anyhow::Result<PathBuf> {
        let xml = self.tree.read().await?;
        let path = self.dir.join(format!("{}.xml", name.replace('/', "-")));
        fs::write(&path, xml.as_bytes())
            .with_context(|| format!("could not write {}", path.display()))?;
        Ok(path)
    }
}

fn describe_matches(matches: &[Element]) -> String {
    match matches {
        [] => String::new(),
        [only] => {
            if !only.showing {
                " (hidden)".to_owned()
            } else if !only.sensitive {
                " (disabled)".to_owned()
            } else {
                String::new()
            }
        }
        many => {
            let items: Vec<_> = many
                .iter()
                .take(5)
                .map(|widget| match &widget.name {
                    Some(name) => format!("{} '{name}'", widget.role),
                    None => widget.role.clone(),
                })
                .collect();
            let suffix = if many.len() > 5 { ", ..." } else { "" };
            format!(" ({}{suffix})", items.join(", "))
        }
    }
}

fn parse_size(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

fn write_ui_config((width, height): (u32, u32), light: bool, dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    // The compositor maximizes windows that are as large as the screen
    let config = json!({
        "window_size": { "width": width, "height": height },
        "stats_poll_interval_ms": u64::try_from(STATS_POLL_INTERVAL.as_millis())?,
        "color_scheme": if light { "Light" } else { "Dark" },
    });
    fs::write(dir.join("ui.yaml"), config.to_string())?;
    Ok(())
}
