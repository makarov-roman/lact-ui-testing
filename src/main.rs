use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use tokio::process::Command;
use waydriver_lact_tools::config::{load_target, TargetSpec};
use waydriver_lact_tools::harness::{LactHarness, LaunchOptions, WAYDRIVER_VERSION};
use waydriver_lact_tools::report::{RunReport, RunStatus};
use waydriver_lact_tools::scenarios::{run_scenario, Scenario};

#[derive(Parser)]
#[command(
    version,
    about = "Repeatable, isolated Waydriver scenarios for the LACT GTK application"
)]
struct Cli {
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Subcommand)]
enum CommandKind {
    /// Run one complete scenario in a new Waydriver session.
    Run(RunArgs),
    /// List stable and experimental target manifests.
    ListTargets {
        /// Emit compact JSON rather than pretty-printed JSON.
        #[arg(long)]
        compact: bool,
    },
}

#[derive(Args)]
struct RunArgs {
    /// Scenario to execute.
    #[arg(value_enum)]
    scenario: Scenario,

    /// Target manifest name, or a direct path to a target TOML file.
    #[arg(long, default_value = "master")]
    target: String,

    /// LACT checkout whose source revision and binary should be tested.
    #[arg(long, env = "LACT_CHECKOUT")]
    lact_checkout: PathBuf,

    /// LACT executable. Defaults to <LACT_CHECKOUT>/target/debug/lact.
    #[arg(long, env = "LACT_BIN")]
    lact_bin: Option<PathBuf>,

    /// Override the target manifest's read-only AMD sysfs fixture.
    #[arg(long)]
    fixture: Option<PathBuf>,

    /// Allow LACT to connect to an existing host daemon. Without this flag,
    /// visible daemon sockets make the run fail before LACT is launched.
    #[arg(long)]
    allow_live_daemon: bool,

    /// Base directory for run artifacts.
    #[arg(long, default_value = "/tmp/waydriver-lact")]
    report_dir: PathBuf,

    /// Headless display resolution.
    #[arg(long, default_value = "1280x900")]
    resolution: String,

    /// Record a WebM alongside screenshots and trees.
    #[arg(long)]
    record_video: bool,

    /// Emit compact JSON rather than pretty-printed JSON.
    #[arg(long)]
    compact: bool,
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

    let cli = Cli::parse();
    match cli.command {
        CommandKind::ListTargets { compact } => match list_targets() {
            Ok(targets) => {
                print_json(&targets, compact);
                ExitCode::SUCCESS
            }
            Err(error) => {
                print_error("list-targets", &error, compact);
                ExitCode::FAILURE
            }
        },
        CommandKind::Run(args) => {
            let compact = args.compact;
            let report = execute(args).await;
            let exit = if report.status == RunStatus::Failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
            print_json(&report, compact);
            exit
        }
    }
}

async fn execute(args: RunArgs) -> RunReport {
    let started_at_ms = now_ms();
    let started = Instant::now();
    let mut report = RunReport::new(args.scenario.as_str(), &args.target, started_at_ms);
    report.waydriver_version = WAYDRIVER_VERSION.to_string();
    report.lact_checkout = Some(args.lact_checkout.clone());
    report.allow_live_daemon = args.allow_live_daemon;

    let target = match load_target(&args.target) {
        Ok(target) => target,
        Err(error) => return finish_failed(report, started, error),
    };
    report.target = target.id.clone();
    report.target_status = Some(target.status);
    report.expected_lact_revision = target.lact_revision.clone();
    report.capabilities = target.capabilities.clone();

    if let Some(expected_scenario) = &target.scenario {
        if expected_scenario != args.scenario.as_str() {
            return finish_failed(
                report,
                started,
                anyhow::anyhow!(
                    "target {} is reserved for scenario {expected_scenario}, not {}",
                    target.id,
                    args.scenario.as_str()
                ),
            );
        }
    }

    let lact_revision = match git_revision(&args.lact_checkout).await {
        Ok(revision) => revision,
        Err(error) => return finish_failed(report, started, error),
    };
    report.lact_revision = Some(lact_revision.clone());

    if let Some(expected) = &target.lact_revision {
        if expected != &lact_revision {
            return finish_failed(
                report,
                started,
                anyhow::anyhow!(
                    "target {} requires LACT revision {expected}, but checkout is {lact_revision}",
                    target.id
                ),
            );
        }
    }

    let missing: Vec<_> = args
        .scenario
        .required_capabilities()
        .iter()
        .filter(|capability| !target.capabilities.iter().any(|item| item == **capability))
        .map(|item| (*item).to_string())
        .collect();
    if !missing.is_empty() {
        report.status = RunStatus::Skipped;
        report.error = Some(format!(
            "target {} does not declare required capabilities: {}",
            target.id,
            missing.join(", ")
        ));
        report.duration_ms = started.elapsed().as_millis();
        persist_report(&mut report);
        return report;
    }

    let lact_bin = args
        .lact_bin
        .unwrap_or_else(|| args.lact_checkout.join("target/debug/lact"));
    report.lact_bin = Some(lact_bin.clone());

    let fixture = if args.allow_live_daemon {
        None
    } else {
        match resolve_fixture(&args.lact_checkout, args.fixture.as_deref(), &target) {
            Ok(fixture) => Some(fixture),
            Err(error) => return finish_failed(report, started, error),
        }
    };
    report.fixture = fixture.clone();

    let options = LaunchOptions {
        scenario: args.scenario.as_str().to_string(),
        lact_checkout: args.lact_checkout,
        lact_bin,
        fixture,
        allow_live_daemon: args.allow_live_daemon,
        report_dir: args.report_dir,
        resolution: args.resolution,
        record_video: args.record_video,
    };

    let mut harness = match LactHarness::start(options).await {
        Ok(harness) => harness,
        Err(error) => return finish_failed(report, started, error),
    };
    report.run_dir = Some(harness.run_dir().to_path_buf());
    report.session_id = Some(harness.session_id().to_string());

    let outcome = run_scenario(args.scenario, &mut harness).await;
    let cleanup = harness.finish().await;

    match outcome {
        Ok(output) => {
            report.status = RunStatus::Passed;
            report.available_pages = output.available_pages;
            report.assertions = output.assertions;
            report.artifacts = output.artifacts;
        }
        Err(error) => {
            report.status = RunStatus::Failed;
            report.error = Some(format!("{error:#}"));
        }
    }

    if let Err(error) = cleanup {
        report.status = RunStatus::Failed;
        let cleanup_error = format!("session cleanup failed: {error:#}");
        report.error = Some(match report.error.take() {
            Some(existing) => format!("{existing}; {cleanup_error}"),
            None => cleanup_error,
        });
    }

    report.duration_ms = started.elapsed().as_millis();
    persist_report(&mut report);
    report
}

fn resolve_fixture(
    checkout: &Path,
    override_path: Option<&Path>,
    target: &TargetSpec,
) -> anyhow::Result<PathBuf> {
    let path = if let Some(path) = override_path {
        path.to_path_buf()
    } else {
        let relative = target.fixture.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "target {} has no fixture; use --fixture or --allow-live-daemon",
                target.id
            )
        })?;
        checkout.join(relative)
    };

    anyhow::ensure!(
        path.is_dir(),
        "LACT fixture directory does not exist: {}",
        path.display()
    );
    Ok(path)
}

async fn git_revision(checkout: &Path) -> anyhow::Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(checkout)
        .stdin(Stdio::null())
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{} is not a readable Git checkout: {}",
        checkout.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn list_targets() -> anyhow::Result<Vec<TargetSpec>> {
    waydriver_lact_tools::config::list_targets()
}

fn finish_failed(mut report: RunReport, started: Instant, error: anyhow::Error) -> RunReport {
    report.status = RunStatus::Failed;
    report.error = Some(format!("{error:#}"));
    report.duration_ms = started.elapsed().as_millis();
    persist_report(&mut report);
    report
}

fn persist_report(report: &mut RunReport) {
    let Some(run_dir) = report.run_dir.as_ref() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(run_dir)
        .and_then(|_| serde_json::to_vec_pretty(report).map_err(std::io::Error::other))
        .and_then(|contents| std::fs::write(run_dir.join("summary.json"), contents))
    {
        let message = format!("could not persist summary.json: {error}");
        report.error = Some(match report.error.take() {
            Some(existing) => format!("{existing}; {message}"),
            None => message,
        });
        report.status = RunStatus::Failed;
    }
}

fn print_json<T: Serialize>(value: &T, compact: bool) {
    let encoded = if compact {
        serde_json::to_string(value)
    } else {
        serde_json::to_string_pretty(value)
    };
    match encoded {
        Ok(encoded) => println!("{encoded}"),
        Err(error) => print_error("serialize-output", &error.into(), true),
    }
}

fn print_error(action: &str, error: &anyhow::Error, compact: bool) {
    let payload = serde_json::json!({
        "status": "failed",
        "action": action,
        "error": format!("{error:#}"),
    });
    if compact {
        println!("{payload}");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("error payload is serializable")
        );
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
