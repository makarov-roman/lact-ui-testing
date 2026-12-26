//! Stands in for the daemon by replaying one of its test snapshots over TCP.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};

const DEVICE_ID: &str = "snapshot";

pub struct SnapshotDaemon {
    pub address: SocketAddr,
    snapshot: Arc<Mutex<Value>>,
    task: JoinHandle<()>,
}

impl SnapshotDaemon {
    pub async fn start(checkout: &Path, name: &str) -> anyhow::Result<Self> {
        let file_name = format!("lact_daemon__tests__{}.snap", name.replace('/', "__"));
        let path = checkout
            .join("lact-daemon/src/tests/snapshots")
            .join(file_name);
        let contents = std::fs::read_to_string(&path)
            .with_context(|| format!("could not read snapshot {}", path.display()))?;
        let json = contents
            .splitn(3, "---\n")
            .nth(2)
            .context("snapshot has no insta header")?;
        let snapshot: Value = serde_json::from_str(json).context("snapshot is not JSON")?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let snapshot = Arc::new(Mutex::new(snapshot));

        let task = tokio::spawn(accept(listener, snapshot.clone()));
        Ok(Self {
            address,
            snapshot,
            task,
        })
    }

    /// Follows JSON Merge Patch, so `null` removes a value.
    pub fn update_stats(&self, changes: &Value) -> anyhow::Result<()> {
        ensure!(changes.is_object(), "the changed stats must be a map");
        let mut snapshot = self.snapshot.lock().expect("snapshot lock is not poisoned");
        merge(&mut snapshot["stats"], changes);
        Ok(())
    }
}

impl Drop for SnapshotDaemon {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Has to keep running, because LACT falls back to the real daemon if it can't connect.
async fn accept(listener: TcpListener, snapshot: Arc<Mutex<Value>>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let snapshot = snapshot.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, &snapshot).await {
                        eprintln!("snapshot connection failed: {error:#}");
                    }
                });
            }
            Err(error) => {
                eprintln!("could not accept a snapshot connection: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn serve(mut stream: TcpStream, snapshot: &Mutex<Value>) -> anyhow::Result<()> {
    let (reader, mut writer) = stream.split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        let request: Value = serde_json::from_str(&line)?;
        let command = request["command"].as_str().unwrap_or_default();
        let data = respond(
            command,
            &snapshot.lock().expect("snapshot lock is not poisoned"),
        );
        let response = match data {
            Some(data) => json!({ "status": "ok", "data": data }),
            None => json!({
                "status": "error",
                "data": {
                    "description": format!("{command} is not available in a snapshot"),
                    "source": null,
                },
            }),
        };
        writer.write_all(format!("{response}\n").as_bytes()).await?;
    }
    Ok(())
}

fn respond(command: &str, snapshot: &Value) -> Option<Value> {
    let recorded = |key: &str| snapshot.get(key).filter(|value| !value.is_null()).cloned();
    match command {
        "ping" | "get_gpu_config" => Some(Value::Null),
        "list_devices" => Some(json!([{ "id": DEVICE_ID, "name": "Snapshot GPU" }])),
        "system_info" => Some(json!({
            "version": "snapshot",
            "profile": "snapshot",
            "kernel_version": "",
            "amdgpu_overdrive_enabled": true,
        })),
        "list_profiles" => Some(json!({
            "profiles": {},
            "current_profile": null,
            "auto_switch": false,
            "watcher_state": null,
        })),
        "device_info" | "device_api_info" => recorded("info"),
        "device_stats" => recorded("stats"),
        "device_clocks_info" => recorded("clocks_info"),
        "device_power_profile_modes" => recorded("power_profile_modes"),
        "get_power_states" => recorded("power_states"),
        _ => None,
    }
}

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
