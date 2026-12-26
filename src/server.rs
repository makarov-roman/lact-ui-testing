//! The background process that keeps a session open between commands.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    time::{Instant, timeout_at},
};

use crate::{
    DAEMON_LOG, LOG, Options, SOCKET, Source,
    app::{App, Failure},
    blocks::Blocks,
    proxy::StatsChanges,
    step::Step,
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Request {
    Do(Vec<Step>),
    Restart,
    Stop,
}

pub async fn serve(dir: &Path) -> anyhow::Result<()> {
    let options = Options::load(dir)?;
    let idle_timeout = Duration::from_secs(options.idle_minutes * 60);
    let mut server = Server {
        options,
        dir: dir.to_owned(),
        stats_changes: Arc::default(),
        app: None,
    };
    server.restart().await?;

    let listener = UnixListener::bind(dir.join(SOCKET))?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut deadline = Instant::now() + idle_timeout;

    loop {
        let stream = tokio::select! {
            accepted = timeout_at(deadline, listener.accept()) => match accepted {
                Ok(accepted) => accepted?.0,
                Err(_) => break,
            },
            _ = terminate.recv() => break,
        };
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        // A connection without a request only checks if the session is alive
        let Ok(request) = serde_json::from_str(&line) else {
            continue;
        };

        let is_stop = matches!(request, Request::Stop);
        let response = match request {
            Request::Do(steps) => server.run(&steps).await,
            Request::Restart => server.restart().await.map(|()| json!({ "ok": true })),
            Request::Stop => server.stop().await.map(|()| json!({ "ok": true })),
        }
        .unwrap_or_else(|error| json!({ "ok": false, "error": format!("{error:#}") }));
        // The client may be gone already, which should not end the session
        let _ = stream.write_all(format!("{response}\n").as_bytes()).await;
        if is_stop {
            return Ok(());
        }
        deadline = Instant::now() + idle_timeout;
    }
    server.stop().await
}

pub async fn send(dir: &Path, request: &Request) -> anyhow::Result<Value> {
    let stream = UnixStream::connect(dir.join(SOCKET))
        .await
        .with_context(|| {
            format!(
                "no running session in {} (see `lact-ui-testing list`)",
                dir.display()
            )
        })?;
    let mut stream = BufReader::new(stream);
    let request = serde_json::to_string(request)?;
    stream.write_all(format!("{request}\n").as_bytes()).await?;
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    serde_json::from_str(&line).context("the session ended without a response")
}

struct Server {
    options: Options,
    dir: PathBuf,
    /// Kept when a block relaunches LACT
    stats_changes: StatsChanges,
    app: Option<App>,
}

impl Server {
    /// Also resets the changed stats.
    async fn restart(&mut self) -> anyhow::Result<()> {
        self.stats_changes = Arc::default();
        self.relaunch().await
    }

    async fn relaunch(&mut self) -> anyhow::Result<()> {
        self.stop().await?;
        self.app = Some(App::launch(&self.options, &self.dir, self.stats_changes.clone()).await?);
        Ok(())
    }

    async fn stop(&mut self) -> anyhow::Result<()> {
        match self.app.take() {
            Some(app) => app.stop().await,
            None => Ok(()),
        }
    }

    /// Runs the steps until one of them fails.
    async fn run(&mut self, steps: &[Step]) -> anyhow::Result<Value> {
        let blocks = self.load_blocks(steps)?;
        let mut files = Vec::new();
        let mut output = json!({ "ok": true });
        for step in steps {
            if let Err(failure) = self.run_step(step, blocks.as_ref(), &mut files).await {
                output = json!({
                    "ok": false,
                    "failed": failure.step.as_ref().unwrap_or(step),
                });
                if let Some(block) = failure.block {
                    output["block"] = json!(block);
                }
                output["error"] = json!(format!("{:#}", failure.error));
                if let Some(app) = &self.app {
                    files.extend(app.save_failure().await);
                }
                files.push(self.dir.join(LOG));
                if matches!(self.options.source, Source::Daemon(_)) {
                    files.push(self.dir.join(DAEMON_LOG));
                }
                break;
            }
        }
        if let Some(app) = &mut self.app
            && let Err(error) = app.finish_recording(&mut files).await
        {
            output["ok"] = json!(false);
            output["recording_error"] = json!(format!("{error:#}"));
        }
        output["files"] = json!(files);
        Ok(output)
    }

    /// They are loaded every time, so they can be edited while the session is open.
    fn load_blocks(&self, steps: &[Step]) -> anyhow::Result<Option<Blocks>> {
        let mut names = steps
            .iter()
            .filter_map(|step| match step {
                Step::Block(name) | Step::Enter(name) => Some(name),
                _ => None,
            })
            .peekable();
        if names.peek().is_none() {
            return Ok(None);
        }
        let blocks = Blocks::load(self.options.blocks.as_deref())?;
        for name in names {
            blocks.path(name)?;
        }
        Ok(Some(blocks))
    }

    async fn run_step(
        &mut self,
        step: &Step,
        blocks: Option<&Blocks>,
        files: &mut Vec<PathBuf>,
    ) -> Result<(), Failure> {
        if matches!(step, Step::Block(_))
            && let Some(app) = &self.app
            && app.needs_relaunch().await?
        {
            if app.is_recording() {
                return Err(
                    anyhow!("`block` relaunches LACT, so `record` has to come after it").into(),
                );
            }
            self.relaunch().await?;
        }
        let app = self
            .app
            .as_mut()
            .context("LACT is not running, use `restart`")?;
        match step {
            Step::Block(name) | Step::Enter(name) => {
                let blocks = blocks.context("the blocks are not loaded")?;
                app.open(&blocks.path(name)?, files).await
            }
            step => Ok(app.run_step(step, files).await?),
        }
    }
}
