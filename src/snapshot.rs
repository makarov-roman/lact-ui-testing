//! Stands in for the daemon by replaying one of its test snapshots.

use std::path::Path;

use anyhow::Context;
use serde_json::{Value, json};

pub fn load(checkout: &Path, name: &str) -> anyhow::Result<Value> {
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
    serde_json::from_str(json).context("snapshot is not JSON")
}

pub fn respond(request: &Value, snapshot: &Value) -> Value {
    let command = request["command"].as_str().unwrap_or_default();
    match find_data(command, snapshot) {
        Some(data) => json!({ "status": "ok", "data": data }),
        None => json!({
            "status": "error",
            "data": {
                "description": format!("{command} is not available in a snapshot"),
                "source": null,
            },
        }),
    }
}

fn find_data(command: &str, snapshot: &Value) -> Option<Value> {
    let recorded = |key: &str| snapshot.get(key).filter(|value| !value.is_null()).cloned();
    match command {
        "ping" | "get_gpu_config" => Some(Value::Null),
        "list_devices" => {
            let info = &snapshot["info"];
            let names = [
                &info["pci_info"]["device_pci_info"]["model"],
                &info["vulkan_instances"][0]["device_name"],
            ];
            let name = names.iter().find(|name| !name.is_null());
            Some(json!([{ "id": "snapshot", "name": name }]))
        }
        "system_info" => Some(json!({
            "version": "snapshot",
            "profile": "snapshot",
            "kernel_version": "",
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
