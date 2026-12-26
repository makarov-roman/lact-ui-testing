//! Runs the LACT daemon on a copy of the sysfs files of a GPU.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::{Child, Command},
    time::{Instant, sleep, timeout_at},
};

use crate::{DAEMON_LOG, Options};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Messages that are only in binaries with the code that reads the snapshots
const MOCK_MARKER: &str = "could not parse snapshot";
const NVIDIA_MOCK_MARKER: &str = "not supported on mock controllers";
/// The default config needs the user to be in the group `wheel` or `sudo`
const CONFIG: &str = "version: 7\ndaemon:\n  log_level: info\n";

pub struct Daemon {
    pub socket: PathBuf,
    process: Mutex<Child>,
}

impl Daemon {
    pub async fn start(
        options: &Options,
        snapshot: &str,
        dir: &Path,
        config_dir: &Path,
    ) -> anyhow::Result<Self> {
        let source = options.checkout.join("tests/snapshots").join(snapshot);
        check_support(&options.bin, snapshot, &source).await?;
        let sysfs = copy_snapshot(&source, dir).await?;
        let socket = dir.join("lactd.sock");
        fs::create_dir_all(config_dir)?;
        fs::write(config_dir.join("config.yaml"), CONFIG)?;

        let log = File::options()
            .create(true)
            .append(true)
            .open(dir.join(DAEMON_LOG))?;
        // Stops the daemon even if this process is killed
        let mut process = Command::new("setpriv")
            .args(["--pdeathsig", "KILL"])
            .arg(&options.bin)
            .arg("daemon")
            .env("_LACT_DRM_SYSFS_PATH", sysfs)
            .env("LACT_DAEMON_SOCKET_PATH", &socket)
            .env("LACT_DAEMON_CONFIG_DIR", config_dir)
            // It would change the settings of the real power-profiles-daemon
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("NO_COLOR", "1")
            .env("RUST_BACKTRACE", "1")
            .current_dir(&options.checkout)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .context("could not run the LACT daemon")?;

        wait_for_gpu(&mut process, &socket)
            .await
            .with_context(|| format!("the LACT daemon did not start, see {DAEMON_LOG}"))?;

        Ok(Self {
            socket,
            process: Mutex::new(process),
        })
    }

    pub fn is_running(&self) -> anyhow::Result<bool> {
        let mut process = self.process.lock().expect("the lock is not poisoned");
        Ok(process.try_wait()?.is_none())
    }

    pub async fn stop(mut self) -> anyhow::Result<()> {
        self.process
            .get_mut()
            .expect("the lock is not poisoned")
            .kill()
            .await
            .context("could not stop the LACT daemon")
    }
}

/// Without the mock code, the daemon ignores `info.json`. Older versions also open the real GPU if it
/// has the same PCI address as the one in the snapshot.
async fn check_support(bin: &Path, snapshot: &str, source: &Path) -> anyhow::Result<()> {
    ensure!(source.is_dir(), "no snapshot at {}", source.display());
    let has_info = source.join("info.json").exists();
    ensure!(
        !has_info || contains(bin, MOCK_MARKER).await?,
        "{} can't read {snapshot}, build it with `cargo build -p lact --features mock`",
        bin.display()
    );
    let is_nvidia = snapshot.starts_with("nvidia/");
    ensure!(
        !is_nvidia || has_info,
        "{snapshot} has no info.json, which NVIDIA snapshots need"
    );
    if contains(bin, NVIDIA_MOCK_MARKER).await? {
        return Ok(());
    }
    ensure!(
        !is_nvidia,
        "this version of LACT can't run its daemon on NVIDIA snapshots"
    );
    for card in fs::read_dir(source)? {
        let Ok(uevent) = fs::read_to_string(card?.path().join("device/uevent")) else {
            continue;
        };
        let address = uevent
            .lines()
            .find_map(|line| line.strip_prefix("PCI_SLOT_NAME="))
            .context("the snapshot has no PCI address")?;
        ensure!(
            !is_real_gpu(address),
            "this version of LACT would open the real GPU at {address}, which has the same address as {snapshot}"
        );
    }
    Ok(())
}

async fn contains(bin: &Path, text: &str) -> anyhow::Result<bool> {
    let status = Command::new("grep")
        .args(["--quiet", "--text", "--fixed-strings", text])
        .arg(bin)
        .env("LC_ALL", "C")
        .status()
        .await?;
    ensure!(
        matches!(status.code(), Some(0 | 1)),
        "could not read {}",
        bin.display()
    );
    Ok(status.success())
}

fn is_real_gpu(address: &str) -> bool {
    // The class of display controllers
    fs::read_to_string(format!("/sys/bus/pci/devices/{address}/class"))
        .is_ok_and(|class| class.starts_with("0x03"))
}

/// Applying settings writes to the snapshot, which should not modify the checkout.
async fn copy_snapshot(source: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let copy = dir.join("sysfs");
    if copy.exists() {
        fs::remove_dir_all(&copy)?;
    }
    let status = Command::new("cp")
        .args(["--recursive", "--dereference"])
        .arg("--no-target-directory")
        .args([source, &copy])
        .status()
        .await?;
    ensure!(status.success(), "could not copy {}", source.display());
    Ok(copy)
}

/// The daemon answers once it has loaded the GPUs.
async fn wait_for_gpu(process: &mut Child, socket: &Path) -> anyhow::Result<()> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let stream = loop {
        if let Ok(stream) = UnixStream::connect(socket).await {
            break stream;
        }
        if let Some(status) = process.try_wait()? {
            bail!("it quit with {status}");
        }
        ensure!(Instant::now() < deadline, "it did not open its socket");
        sleep(Duration::from_millis(20)).await;
    };
    let mut stream = BufReader::new(stream);
    stream
        .write_all(b"{\"command\":\"list_devices\"}\n")
        .await?;
    let mut response = String::new();
    timeout_at(deadline, stream.read_line(&mut response))
        .await
        .context("it did not find a GPU")??;
    let response: Value = serde_json::from_str(&response).context("it quit")?;
    ensure!(
        response["data"]
            .as_array()
            .is_some_and(|gpus| !gpus.is_empty()),
        "it did not find a GPU: {response}"
    );
    Ok(())
}
