//! What LACT connects to instead of the real daemon. It can change the reported stats.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::ensure;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixStream},
    task::JoinHandle,
    time::sleep,
};

use crate::snapshot;

/// JSON Merge Patches that are applied to the reported stats
pub type StatsChanges = Arc<Mutex<Vec<Value>>>;

pub enum Backend {
    /// The contents of a snapshot
    Snapshot(Value),
    /// The socket of a daemon
    Daemon(PathBuf),
}

pub struct Proxy {
    pub address: SocketAddr,
    task: JoinHandle<()>,
}

impl Proxy {
    pub async fn start(backend: Backend, changes: StatsChanges) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        Ok(Self {
            address: listener.local_addr()?,
            task: tokio::spawn(accept(listener, Arc::new(backend), changes)),
        })
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Has to keep running, because LACT falls back to the real daemon if it can't connect.
async fn accept(listener: TcpListener, backend: Arc<Backend>, changes: StatsChanges) {
    loop {
        match listener.accept().await {
            Ok((gui, _)) => {
                let backend = backend.clone();
                let changes = changes.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve(gui, &backend, &changes).await {
                        eprintln!("connection to LACT failed: {error:#}");
                    }
                });
            }
            Err(error) => {
                eprintln!("could not accept a connection: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn serve(gui: TcpStream, backend: &Backend, changes: &StatsChanges) -> anyhow::Result<()> {
    let mut gui = BufReader::new(gui);
    let mut line = String::new();
    while gui.read_line(&mut line).await? != 0 {
        let request: Value = serde_json::from_str(&line)?;
        let mut response = match backend {
            Backend::Snapshot(snapshot) => snapshot::respond(&request, snapshot),
            Backend::Daemon(socket) => {
                let mut daemon = BufReader::new(UnixStream::connect(socket).await?);
                daemon.write_all(line.as_bytes()).await?;
                line.clear();
                ensure!(daemon.read_line(&mut line).await? != 0, "the daemon quit");
                serde_json::from_str(&line)?
            }
        };
        if response["status"] == "ok" {
            if request["command"] == "device_stats" {
                for change in changes.lock().expect("the lock is not poisoned").iter() {
                    merge(&mut response["data"], change);
                }
            } else if request["command"] == "system_info" {
                // Otherwise it depends on the kernel module of this machine
                response["data"]["amdgpu_overdrive_enabled"] = json!(true);
            }
        }
        gui.write_all(format!("{response}\n").as_bytes()).await?;
        line.clear();
    }
    Ok(())
}

/// Follows JSON Merge Patch, where `null` removes a value.
fn merge(target: &mut Value, changes: &Value) {
    let Value::Object(changes) = changes else {
        *target = changes.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let target = target.as_object_mut().expect("the target is an object");
    for (key, value) in changes {
        if value.is_null() {
            target.shift_remove(key);
        } else {
            merge(target.entry(key).or_insert(Value::Null), value);
        }
    }
}
