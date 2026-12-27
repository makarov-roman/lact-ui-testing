//! Headless Mutter compositor, `RemoteDesktop` input, `ScreenCast` streams, and screenshots.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder},
    future::poll_fn,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, bail, ensure};
use futures_core::Stream as _;
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout},
};
use zbus::{
    Connection, DynamicType, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    message::Type,
};

pub const WAYLAND_DISPLAY: &str = "wayland-0";
const BTN_LEFT: i32 = 272;
const BTN_RIGHT: i32 = 273;
const SHIFT_L: u32 = 0xffe1;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
pub enum MouseButton {
    Left,
    Right,
}

pub struct Stream {
    pub node_id: u32,
    path: String,
    session_path: OwnedObjectPath,
}

pub struct Mutter {
    runtime_dir: PathBuf,
    conn: Connection,
    rd_session_path: String,
    rd_session_id: String,
    keepalive: Option<Stream>,
    // Field order matches teardown order on drop: compositor before session policy before PipeWire
    compositor: Child,
    wireplumber: Child,
    pipewire: Child,
}

impl Mutter {
    pub async fn start(dir: &Path, size: &str, animations: bool) -> anyhow::Result<Self> {
        let runtime_dir = dir.join("run/compositor");
        if runtime_dir.exists() {
            fs::remove_dir_all(&runtime_dir)?;
        }
        DirBuilder::new().mode(0o700).create(&runtime_dir)?;

        let config_dir = runtime_dir.join("config");
        let settings_dir = config_dir.join("glib-2.0/settings");
        fs::create_dir_all(&settings_dir)?;
        fs::write(
            settings_dir.join("keyfile"),
            format!("[org/gnome/desktop/interface]\nenable-animations={animations}\n"),
        )?;
        // Without a settings portal on the isolated bus, GTK reads animations from settings.ini
        let gtk_dir = config_dir.join("gtk-4.0");
        fs::create_dir_all(&gtk_dir)?;
        fs::write(
            gtk_dir.join("settings.ini"),
            format!(
                "[Settings]\ngtk-enable-animations={}\n",
                u8::from(animations)
            ),
        )?;

        let mut pipewire = spawn_daemon("pipewire", &[], &runtime_dir, None)?;
        wait_for_path(&runtime_dir.join("pipewire-0"), &mut pipewire, "pipewire").await?;

        let wireplumber = spawn_daemon("wireplumber", &[], &runtime_dir, None)?;
        let mut compositor = spawn_daemon(
            "mutter",
            &[
                "--headless",
                "--wayland",
                "--no-x11",
                "--wayland-display",
                WAYLAND_DISPLAY,
                "--virtual-monitor",
                size,
            ],
            &runtime_dir,
            Some(&config_dir),
        )?;
        wait_for_path(
            &runtime_dir.join(WAYLAND_DISPLAY),
            &mut compositor,
            "mutter",
        )
        .await?;

        let conn = Connection::session()
            .await
            .context("could not connect to session D-Bus")?;
        let rd_session_path = create_rd_session(&conn, &mut compositor).await?;
        let rd_session_id: String = conn
            .call_method(
                Some("org.gnome.Mutter.RemoteDesktop"),
                rd_session_path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.gnome.Mutter.RemoteDesktop.Session", "SessionId"),
            )
            .await
            .context("could not read RemoteDesktop SessionId")?
            .body()
            .deserialize::<OwnedVariant>()?
            .try_into()?;

        Ok(Self {
            runtime_dir,
            conn,
            rd_session_path: rd_session_path.to_string(),
            rd_session_id,
            keepalive: None,
            compositor,
            wireplumber,
            pipewire,
        })
    }

    /// Headless mutter only ticks frame callbacks while a `ScreenCast` stream is active, and
    /// discards the very first keypress while binding keyboard focus to the new window.
    pub async fn start_keepalive(&mut self) -> anyhow::Result<()> {
        self.keepalive = Some(self.create_stream(true).await?);
        let _ = self.press_keysym(SHIFT_L).await;
        Ok(())
    }

    pub async fn start_recording_stream(&self) -> anyhow::Result<Stream> {
        self.create_stream(false).await
    }

    pub async fn stop_stream(&self, stream: Stream) {
        let _ = timeout(
            SOCKET_TIMEOUT,
            self.conn.call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                stream.session_path.as_str(),
                Some("org.gnome.Mutter.ScreenCast.Session"),
                "Stop",
                &(),
            ),
        )
        .await;
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn config_dir(&self) -> PathBuf {
        self.runtime_dir.join("config")
    }

    pub async fn screenshot(&self, path: &Path) -> anyhow::Result<()> {
        let stream = self.keepalive.as_ref().context("no keepalive stream")?;
        let output = timeout(
            SCREENSHOT_TIMEOUT,
            Command::new("gst-launch-1.0")
                .args(["--quiet", "pipewiresrc"])
                .arg(format!("path={}", stream.node_id))
                .args([
                    "always-copy=true",
                    "do-timestamp=true",
                    "num-buffers=5",
                    "!",
                    "videoconvert",
                    "!",
                    "pngenc",
                    "snapshot=true",
                    "!",
                    "filesink",
                ])
                .arg(format!("location={}", path.display()))
                .env("PIPEWIRE_RUNTIME_DIR", &self.runtime_dir)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("timed out waiting for screenshot")??;
        ensure!(
            output.status.success(),
            "screenshot failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    pub async fn press_chord(&self, chord: &str) -> anyhow::Result<()> {
        let (modifiers, key) =
            parse_chord(chord).with_context(|| format!("invalid key chord: {chord:?}"))?;
        for &modifier in &modifiers {
            self.key_event(modifier, true).await?;
        }
        let result = self.press_keysym(key).await;
        for &modifier in modifiers.iter().rev() {
            let _ = self.key_event(modifier, false).await;
        }
        result
    }

    pub async fn type_text(&self, text: &str) -> anyhow::Result<()> {
        for ch in text.chars() {
            self.press_keysym(char_to_keysym(ch)).await?;
        }
        Ok(())
    }

    pub async fn pointer_motion_relative(&self, dx: f64, dy: f64) -> anyhow::Result<()> {
        self.call_rd("NotifyPointerMotionRelative", &(dx, dy)).await
    }

    pub async fn pointer_motion_absolute(&self, x: f64, y: f64) -> anyhow::Result<()> {
        let stream = self
            .keepalive
            .as_ref()
            .context("no active ScreenCast stream for absolute pointer motion")?;
        self.call_rd("NotifyPointerMotionAbsolute", &(stream.path.as_str(), x, y))
            .await
    }

    pub async fn pointer_button(&self, button: MouseButton, pressed: bool) -> anyhow::Result<()> {
        let code = match button {
            MouseButton::Left => BTN_LEFT,
            MouseButton::Right => BTN_RIGHT,
        };
        self.call_rd("NotifyPointerButton", &(code, pressed))
            .await?;
        if !pressed {
            sleep(Duration::from_millis(30)).await;
        }
        Ok(())
    }

    pub async fn scroll(&self, steps: i32) -> anyhow::Result<()> {
        self.call_rd("NotifyPointerAxisDiscrete", &(0u32, steps))
            .await?;
        sleep(Duration::from_millis(30)).await;
        Ok(())
    }

    pub async fn stop(mut self) {
        for process in [
            &mut self.compositor,
            &mut self.wireplumber,
            &mut self.pipewire,
        ] {
            let _ = process.kill().await;
        }
        let _ = fs::remove_dir_all(&self.runtime_dir);
    }

    async fn create_stream(&self, link_rd: bool) -> anyhow::Result<Stream> {
        let mut create_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        if link_rd {
            create_opts.insert(
                "remote-desktop-session-id",
                Variant::from(self.rd_session_id.as_str()),
            );
        }
        let session_path: OwnedObjectPath = self
            .conn
            .call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                "/org/gnome/Mutter/ScreenCast",
                Some("org.gnome.Mutter.ScreenCast"),
                "CreateSession",
                &(create_opts,),
            )
            .await
            .context("ScreenCast.CreateSession failed")?
            .body()
            .deserialize()?;

        let empty_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let stream_path: OwnedObjectPath = self
            .conn
            .call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                session_path.as_str(),
                Some("org.gnome.Mutter.ScreenCast.Session"),
                "RecordMonitor",
                &("", empty_opts),
            )
            .await
            .context("ScreenCast.RecordMonitor failed")?
            .body()
            .deserialize()?;

        // Subscribe before Start, because mutter emits PipeWireStreamAdded synchronously during Start
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("org.gnome.Mutter.ScreenCast.Stream")
            .member("PipeWireStreamAdded")
            .path(stream_path.as_str())
            .build()?;
        let mut signals = MessageStream::for_match_rule(rule, &self.conn, None).await?;

        if link_rd {
            self.call_rd("Start", &()).await?;
        } else {
            self.conn
                .call_method(
                    Some("org.gnome.Mutter.ScreenCast"),
                    session_path.as_str(),
                    Some("org.gnome.Mutter.ScreenCast.Session"),
                    "Start",
                    &(),
                )
                .await
                .context("ScreenCast.Session.Start failed")?;
        }

        let node_id: u32 = timeout(
            SOCKET_TIMEOUT,
            poll_fn(|cx| Pin::new(&mut signals).poll_next(cx)),
        )
        .await
        .context("timed out waiting for PipeWireStreamAdded")?
        .context("PipeWireStreamAdded signal stream ended")??
        .body()
        .deserialize()?;

        Ok(Stream {
            node_id,
            path: stream_path.to_string(),
            session_path,
        })
    }

    async fn press_keysym(&self, keysym: u32) -> anyhow::Result<()> {
        self.key_event(keysym, true).await?;
        sleep(Duration::from_millis(20)).await;
        self.key_event(keysym, false).await?;
        sleep(Duration::from_millis(30)).await;
        Ok(())
    }

    async fn key_event(&self, keysym: u32, pressed: bool) -> anyhow::Result<()> {
        self.call_rd("NotifyKeyboardKeysym", &(keysym, pressed))
            .await
    }

    async fn call_rd<B>(&self, method: &str, body: &B) -> anyhow::Result<()>
    where
        B: serde::Serialize + DynamicType,
    {
        self.conn
            .call_method(
                Some("org.gnome.Mutter.RemoteDesktop"),
                self.rd_session_path.as_str(),
                Some("org.gnome.Mutter.RemoteDesktop.Session"),
                method,
                body,
            )
            .await
            .with_context(|| format!("RemoteDesktop.{method} failed"))?;
        Ok(())
    }
}

fn spawn_daemon(
    program: &str,
    args: &[&str],
    runtime_dir: &Path,
    config_dir: Option<&Path>,
) -> anyhow::Result<Child> {
    let mut cmd = Command::new("setpriv");
    cmd.args(["--pdeathsig", "KILL"])
        .arg(program)
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if let Some(config_dir) = config_dir {
        cmd.env("XDG_CONFIG_HOME", config_dir)
            .env("GSETTINGS_BACKEND", "keyfile");
    }
    cmd.spawn()
        .with_context(|| format!("could not run {program}"))
}

async fn wait_for_path(path: &Path, process: &mut Child, name: &str) -> anyhow::Result<()> {
    for _ in 0..50 {
        if path.exists() {
            return Ok(());
        }
        if let Some(status) = process.try_wait()? {
            bail!("{name} quit with {status}, see session.log");
        }
        sleep(Duration::from_millis(100)).await;
    }
    bail!("timed out waiting for {}", path.display())
}

async fn create_rd_session(
    conn: &Connection,
    mutter: &mut Child,
) -> anyhow::Result<OwnedObjectPath> {
    for attempt in 0..50 {
        if let Some(status) = mutter.try_wait()? {
            bail!("mutter quit with {status}, see session.log");
        }
        match conn
            .call_method(
                Some("org.gnome.Mutter.RemoteDesktop"),
                "/org/gnome/Mutter/RemoteDesktop",
                Some("org.gnome.Mutter.RemoteDesktop"),
                "CreateSession",
                &(),
            )
            .await
        {
            Ok(reply) => return Ok(reply.body().deserialize()?),
            Err(_) if attempt < 49 => sleep(Duration::from_millis(100)).await,
            Err(error) => {
                return Err(error).context("mutter RemoteDesktop.CreateSession failed");
            }
        }
    }
    unreachable!()
}

fn parse_chord(input: &str) -> Option<(Vec<u32>, u32)> {
    let trimmed = input.trim();
    if trimmed.chars().count() == 1 {
        return Some((Vec::new(), key_name_to_keysym(trimmed)?));
    }
    let tokens: Vec<_> = input
        .split(['+', '-'])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect();
    let (target, modifiers) = tokens.split_last()?;
    let key = modifier_keysym(target).or_else(|| key_name_to_keysym(target))?;
    let modifiers = modifiers
        .iter()
        .map(|name| modifier_keysym(name))
        .collect::<Option<Vec<_>>>()?;
    Some((modifiers, key))
}

fn modifier_keysym(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(0xffe3),
        "shift" => Some(SHIFT_L),
        "alt" => Some(0xffe9),
        "super" | "meta" | "win" | "windows" | "cmd" | "command" => Some(0xffeb),
        _ => None,
    }
}

fn key_name_to_keysym(key: &str) -> Option<u32> {
    let named = match key.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "space" => 0x0020,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "page_up" => 0xff55,
        "page_down" => 0xff56,
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        "exclam" => char_to_keysym('!'),
        "quotedbl" => char_to_keysym('"'),
        "numbersign" => char_to_keysym('#'),
        "dollar" => char_to_keysym('$'),
        "percent" => char_to_keysym('%'),
        "ampersand" => char_to_keysym('&'),
        "apostrophe" | "quoteright" => char_to_keysym('\''),
        "parenleft" => char_to_keysym('('),
        "parenright" => char_to_keysym(')'),
        "asterisk" => char_to_keysym('*'),
        "plus" => char_to_keysym('+'),
        "comma" => char_to_keysym(','),
        "minus" => char_to_keysym('-'),
        "period" => char_to_keysym('.'),
        "slash" => char_to_keysym('/'),
        "colon" => char_to_keysym(':'),
        "semicolon" => char_to_keysym(';'),
        "less" => char_to_keysym('<'),
        "equal" => char_to_keysym('='),
        "greater" => char_to_keysym('>'),
        "question" => char_to_keysym('?'),
        "at" => char_to_keysym('@'),
        "bracketleft" => char_to_keysym('['),
        "backslash" => char_to_keysym('\\'),
        "bracketright" => char_to_keysym(']'),
        "asciicircum" => char_to_keysym('^'),
        "underscore" => char_to_keysym('_'),
        "grave" | "quoteleft" => char_to_keysym('`'),
        "braceleft" => char_to_keysym('{'),
        "bar" => char_to_keysym('|'),
        "braceright" => char_to_keysym('}'),
        "asciitilde" => char_to_keysym('~'),
        _ => {
            let mut chars = key.chars();
            let ch = chars.next()?;
            return chars.next().is_none().then(|| char_to_keysym(ch));
        }
    };
    Some(named)
}

fn char_to_keysym(ch: char) -> u32 {
    let cp = ch as u32;
    if cp > 0xff { 0x0100_0000 + cp } else { cp }
}
