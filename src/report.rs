use std::path::PathBuf;

use serde::Serialize;

use crate::config::TargetStatus;
use crate::harness::Artifact;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct RunReport {
    pub status: RunStatus,
    pub scenario: String,
    pub target: String,
    pub target_status: Option<TargetStatus>,
    pub started_at_ms: u128,
    pub duration_ms: u128,
    pub waydriver_version: String,
    pub lact_checkout: Option<PathBuf>,
    pub lact_bin: Option<PathBuf>,
    pub lact_revision: Option<String>,
    pub expected_lact_revision: Option<String>,
    pub fixture: Option<PathBuf>,
    pub allow_live_daemon: bool,
    pub capabilities: Vec<String>,
    pub available_pages: Vec<String>,
    pub session_id: Option<String>,
    pub assertions: Vec<String>,
    pub artifacts: Vec<Artifact>,
    pub run_dir: Option<PathBuf>,
    pub error: Option<String>,
}

impl RunReport {
    pub fn new(
        scenario: impl Into<String>,
        target: impl Into<String>,
        started_at_ms: u128,
    ) -> Self {
        Self {
            status: RunStatus::Failed,
            scenario: scenario.into(),
            target: target.into(),
            target_status: None,
            started_at_ms,
            duration_ms: 0,
            waydriver_version: String::new(),
            lact_checkout: None,
            lact_bin: None,
            lact_revision: None,
            expected_lact_revision: None,
            fixture: None,
            allow_live_daemon: false,
            capabilities: Vec::new(),
            available_pages: Vec::new(),
            session_id: None,
            assertions: Vec::new(),
            artifacts: Vec::new(),
            run_dir: None,
            error: None,
        }
    }
}
