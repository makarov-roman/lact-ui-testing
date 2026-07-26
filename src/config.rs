use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetStatus {
    Stable,
    Experimental,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetSpec {
    pub id: String,
    pub status: TargetStatus,
    pub scenario: Option<String>,
    pub upstream_pr: Option<String>,
    pub lact_revision: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub fixture: Option<String>,
}

pub fn load_target(name_or_path: &str) -> anyhow::Result<TargetSpec> {
    let direct = PathBuf::from(name_or_path);
    let path = if direct.is_file() {
        direct
    } else {
        ensure!(
            name_or_path
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')),
            "target name contains unsupported characters: {name_or_path}"
        );
        target_paths()
            .into_iter()
            .map(|dir| dir.join(format!("{name_or_path}.toml")))
            .find(|candidate| candidate.is_file())
            .with_context(|| format!("unknown target {name_or_path}"))?
    };

    read_target(&path)
}

pub fn list_targets() -> anyhow::Result<Vec<TargetSpec>> {
    let mut targets = Vec::new();
    for dir in target_paths() {
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir)
            .with_context(|| format!("could not read target directory {}", dir.display()))?
        {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) == Some("toml") {
                targets.push(read_target(&path)?);
            }
        }
    }
    targets.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(targets)
}

fn read_target(path: &Path) -> anyhow::Result<TargetSpec> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("could not read target {}", path.display()))?;
    let target: TargetSpec =
        toml::from_str(&contents).with_context(|| format!("invalid target {}", path.display()))?;
    ensure!(!target.id.trim().is_empty(), "target id cannot be empty");
    Ok(target)
}

fn target_paths() -> [PathBuf; 2] {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    [root.join("targets"), root.join("experiments")]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{list_targets, load_target, TargetStatus};

    #[test]
    fn target_ids_are_unique() {
        let targets = list_targets().expect("target manifests should load");
        let mut ids = HashSet::new();
        for target in targets {
            assert!(ids.insert(target.id), "target ids must be unique");
        }
    }

    #[test]
    fn power_page_experiment_is_revision_scoped() {
        let target = load_target("pr-1048-power-page").expect("power-page experiment should load");
        assert_eq!(target.status, TargetStatus::Experimental);
        assert_eq!(target.scenario.as_deref(), Some("power-page"));
        assert!(target.capabilities.iter().any(|item| item == "page.power"));
        assert_eq!(
            target.lact_revision.as_deref().map(str::len),
            Some(40),
            "experimental target should pin a full commit SHA"
        );
    }
}
