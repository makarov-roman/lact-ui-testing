//! The background process that keeps a session open between commands.

use std::{path::Path, time::Duration};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    time::{Instant, timeout_at},
};

use crate::{Options, SOCKET, app::App, step::Step};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Request {
    Do(Vec<Step>),
    Restart,
    Stop,
}

pub async fn serve(dir: &Path) -> anyhow::Result<()> {
    let options = Options::load(dir)?;
    let mut app = Some(App::launch(&options, dir).await?);

    let listener = UnixListener::bind(dir.join(SOCKET))?;
    let mut terminate = signal(SignalKind::terminate())?;
    let idle_timeout = Duration::from_secs(options.idle_minutes * 60);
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
            Request::Do(steps) => match &app {
                Some(app) => app.run(&steps).await,
                None => failure("LACT is not running, use `restart`"),
            },
            Request::Restart => match restart(&mut app, &options, dir).await {
                Ok(()) => json!({ "ok": true }),
                Err(error) => failure(&format!("{error:#}")),
            },
            Request::Stop => match stop(&mut app).await {
                Ok(()) => json!({ "ok": true }),
                Err(error) => failure(&format!("{error:#}")),
            },
        };
        // The client may be gone already, which should not end the session
        let _ = stream.write_all(format!("{response}\n").as_bytes()).await;
        if is_stop {
            return Ok(());
        }
        deadline = Instant::now() + idle_timeout;
    }
    stop(&mut app).await
}

pub async fn send(dir: &Path, request: &Request) -> anyhow::Result<Value> {
    let stream = UnixStream::connect(dir.join(SOCKET))
        .await
        .with_context(|| format!("no running session in {}", dir.display()))?;
    let mut stream = BufReader::new(stream);
    let request = serde_json::to_string(request)?;
    stream.write_all(format!("{request}\n").as_bytes()).await?;
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    serde_json::from_str(&line).context("the session ended without a response")
}

async fn restart(app: &mut Option<App>, options: &Options, dir: &Path) -> anyhow::Result<()> {
    stop(app).await?;
    *app = Some(App::launch(options, dir).await?);
    Ok(())
}

async fn stop(app: &mut Option<App>) -> anyhow::Result<()> {
    match app.take() {
        Some(app) => app.stop().await,
        None => Ok(()),
    }
}

fn failure(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}
