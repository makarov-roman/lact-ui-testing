mod plot_colors;
mod power_page;
mod smoke;

use clap::ValueEnum;
use serde::Serialize;

use crate::harness::{Artifact, LactHarness};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Scenario {
    Smoke,
    PlotColors,
    PowerPage,
}

impl Scenario {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smoke => "smoke",
            Self::PlotColors => "plot-colors",
            Self::PowerPage => "power-page",
        }
    }

    pub fn required_capabilities(self) -> &'static [&'static str] {
        match self {
            Self::PowerPage => &["page.power"],
            Self::Smoke | Self::PlotColors => &[],
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ScenarioOutput {
    pub available_pages: Vec<String>,
    pub assertions: Vec<String>,
    pub artifacts: Vec<Artifact>,
}

pub async fn run_scenario(
    scenario: Scenario,
    harness: &mut LactHarness,
) -> anyhow::Result<ScenarioOutput> {
    match scenario {
        Scenario::Smoke => smoke::run(harness).await,
        Scenario::PlotColors => plot_colors::run(harness).await,
        Scenario::PowerPage => power_page::run(harness).await,
    }
}
