mod app;
mod server;
mod snapshot;
mod step;

use std::{
    fs::{self, DirBuilder, File},
    hash::{BuildHasher, RandomState},
    io::{ErrorKind, Read},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::Duration,
};

use anyhow::{Context, bail};
use clap::{Args, Parser};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{process::Command, time::sleep};

use server::Request;

const SOCKET: &str = "socket";
const OPTIONS: &str = "options.json";
const ERROR: &str = "error.txt";
const LOG: &str = "lact.log";
const ACCESSIBILITY_SERVICE: &str = "/usr/share/dbus-1/services/org.a11y.Bus.service";

/// Drives the LACT GUI in a headless session that stays open between commands.
#[derive(Parser)]
#[command(version)]
enum Cli {
    /// Open LACT in a new session, optionally running steps right away.
    Start {
        #[command(flatten)]
        args: StartArgs,
        /// Steps as YAML, `-` reads them from stdin. See `lact-ui-testing steps`.
        steps: Vec<String>,
    },
    /// Run steps in an open session, stopping at the first one that fails.
    Do {
        session: String,
        /// Steps as YAML, `-` reads them from stdin. See `lact-ui-testing steps`.
        #[arg(required = true)]
        steps: Vec<String>,
    },
    /// Relaunch LACT in an open session, e.g. after rebuilding it.
    Restart { session: String },
    /// Close a session. Its files are kept.
    Stop {
        #[arg(required_unless_present = "all")]
        session: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// List the open sessions.
    List,
    /// List the available steps.
    Steps,
    #[command(hide = true)]
    Serve { dir: PathBuf },
}

#[derive(Args)]
struct StartArgs {
    #[command(flatten)]
    source: SourceArgs,
    /// LACT checkout with the snapshots.
    #[arg(long, default_value = ".")]
    checkout: PathBuf,
    /// Defaults to `target/debug/lact` in the checkout.
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Size of the window, which fills the whole screen.
    #[arg(long, default_value = "1100x800")]
    size: String,
    /// Use the light color scheme.
    #[arg(long)]
    light: bool,
    /// Close the session after this many minutes without a command.
    #[arg(long, default_value_t = 10)]
    idle_minutes: u64,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct SourceArgs {
    /// Replay a daemon test snapshot, e.g. `amd/rx7800xt`. Settings can't be applied.
    #[arg(long)]
    snapshot: Option<String>,
    /// Run the embedded daemon on a sysfs fixture, e.g. `amd/rx7800xt`.
    #[arg(long)]
    sysfs: Option<String>,
    /// Use the daemon of this machine. Applying settings changes the real GPU!
    #[arg(long)]
    live: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Snapshot(String),
    Sysfs(String),
    Live,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Options {
    pub source: Source,
    pub checkout: PathBuf,
    pub bin: PathBuf,
    pub size: String,
    pub light: bool,
    pub idle_minutes: u64,
}

impl Options {
    fn new(args: StartArgs) -> anyhow::Result<Self> {
        let checkout = fs::canonicalize(&args.checkout)
            .with_context(|| format!("no checkout at {}", args.checkout.display()))?;
        let bin = args
            .bin
            .unwrap_or_else(|| checkout.join("target/debug/lact"));
        Ok(Self {
            source: match args.source {
                SourceArgs {
                    snapshot: Some(name),
                    ..
                } => Source::Snapshot(name),
                SourceArgs {
                    sysfs: Some(name), ..
                } => Source::Sysfs(name),
                _ => Source::Live,
            },
            bin: fs::canonicalize(&bin)
                .with_context(|| format!("no LACT binary at {}", bin.display()))?,
            checkout,
            size: args.size,
            light: args.light,
            idle_minutes: args.idle_minutes,
        })
    }

    fn load(dir: &Path) -> anyhow::Result<Self> {
        Ok(serde_json::from_slice(&fs::read(dir.join(OPTIONS))?)?)
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let output = run(Cli::parse())
        .await
        .unwrap_or_else(|error| json!({ "ok": false, "error": format!("{error:#}") }));
    if !output.is_null() {
        println!("{output}");
    }
    if output["ok"] == json!(false) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

async fn run(cli: Cli) -> anyhow::Result<Value> {
    match cli {
        Cli::Start { args, steps } => {
            let steps = read_steps(steps)?;
            let id = start(&Options::new(args)?).await?;
            let mut output = if steps.is_empty() {
                json!({ "ok": true })
            } else {
                server::send(&session_dir(&id)?, &Request::Do(steps)).await?
            };
            output["session"] = json!(id);
            Ok(output)
        }
        Cli::Do { session, steps } => {
            server::send(&session_dir(&session)?, &Request::Do(read_steps(steps)?)).await
        }
        Cli::Restart { session } => server::send(&session_dir(&session)?, &Request::Restart).await,
        Cli::Stop { session, .. } => {
            let sessions = match session {
                Some(session) => vec![session],
                None => open_sessions()?,
            };
            let mut stopped = Vec::new();
            let mut errors = Map::new();
            for session in sessions {
                match server::send(&session_dir(&session)?, &Request::Stop).await {
                    Ok(output) if output["ok"] == json!(true) => stopped.push(session),
                    Ok(output) => {
                        errors.insert(session, output["error"].clone());
                    }
                    Err(error) => {
                        errors.insert(session, json!(format!("{error:#}")));
                    }
                }
            }
            if errors.is_empty() {
                Ok(json!({ "ok": true, "stopped": stopped }))
            } else {
                Ok(json!({ "ok": false, "stopped": stopped, "error": errors }))
            }
        }
        Cli::List => open_sessions()?
            .into_iter()
            .map(|id| {
                let mut session = serde_json::to_value(Options::load(&session_dir(&id)?)?)?;
                session["session"] = json!(id);
                Ok(session)
            })
            .collect(),
        Cli::Steps => {
            print!("{}", step::help());
            Ok(Value::Null)
        }
        Cli::Serve { dir } => {
            if let Err(error) = server::serve(&dir).await {
                fs::write(dir.join(ERROR), format!("{error:#}"))?;
            }
            Ok(Value::Null)
        }
    }
}

/// Starts the background process and waits until LACT is ready.
async fn start(options: &Options) -> anyhow::Result<String> {
    let (id, dir) = create_session_dir()?;
    let runtime_dir = dir.join("run");
    DirBuilder::new().mode(0o700).create(&runtime_dir)?;
    fs::write(dir.join(OPTIONS), serde_json::to_vec(options)?)?;

    // LACT is single-instance and looked up by its name, so sessions can't share a bus
    let log_path = dir.join("session.log");
    let log = File::create(&log_path)?;
    let mut process = Command::new("dbus-run-session")
        .arg("--config-file")
        .arg(write_bus_config(&dir)?)
        .arg("--")
        .arg(std::env::current_exe()?)
        .arg("serve")
        .arg(&dir)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        // The default implementation needs a systemd user session on the bus
        .env("ATSPI_DBUS_IMPLEMENTATION", "dbus-daemon")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .context("could not run dbus-run-session")?;

    while !is_open(&dir) {
        if process.try_wait()?.is_some() {
            let error = fs::read_to_string(dir.join(ERROR)).unwrap_or_default();
            bail!("LACT did not start: {error}, see {}", log_path.display());
        }
        sleep(Duration::from_millis(50)).await;
    }
    Ok(id)
}

/// The default config would also start portals, a keyring and other parts of the desktop.
fn write_bus_config(dir: &Path) -> anyhow::Result<PathBuf> {
    let services = dir.join("services");
    fs::create_dir(&services)?;
    fs::copy(ACCESSIBILITY_SERVICE, services.join("org.a11y.Bus.service"))
        .with_context(|| format!("could not read {ACCESSIBILITY_SERVICE}"))?;
    let path = dir.join("bus.conf");
    fs::write(
        &path,
        format!(
            r#"<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <servicedir>{}</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            services.display()
        ),
    )?;
    Ok(path)
}

fn read_steps(mut sources: Vec<String>) -> anyhow::Result<Vec<step::Step>> {
    for source in &mut sources {
        if source == "-" {
            source.clear();
            std::io::stdin().read_to_string(source)?;
        }
    }
    step::parse(&sources)
}

fn create_session_dir() -> anyhow::Result<(String, PathBuf)> {
    fs::create_dir_all(sessions_dir()?)?;
    loop {
        let id = format!("{:04x}", RandomState::new().hash_one(0) & 0xffff);
        let dir = session_dir(&id)?;
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", dir.display()));
            }
        }
    }
}

/// The runtime directory is private to the user and is cleaned up on logout.
fn sessions_dir() -> anyhow::Result<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    Ok(Path::new(&runtime_dir).join("lact-ui-testing"))
}

fn session_dir(id: &str) -> anyhow::Result<PathBuf> {
    Ok(sessions_dir()?.join(id))
}

fn is_open(dir: &Path) -> bool {
    UnixStream::connect(dir.join(SOCKET)).is_ok()
}

fn open_sessions() -> anyhow::Result<Vec<String>> {
    Ok(fs::read_dir(sessions_dir()?)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_open(&entry.path()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect())
}
