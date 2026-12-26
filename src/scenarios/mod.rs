mod plot_colors;
mod power_page;
mod smoke;
mod thermals_page;

use clap::ValueEnum;
use serde::Serialize;

use crate::harness::{Artifact, LactHarness};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Scenario {
    Smoke,
    PlotColors,
    PowerPage,
    ThermalsPage,
}

impl Scenario {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smoke => "smoke",
            Self::PlotColors => "plot-colors",
            Self::PowerPage => "power-page",
            Self::ThermalsPage => "thermals-page",
        }
    }

    pub fn required_capabilities(self) -> &'static [&'static str] {
        match self {
            Self::PowerPage => &["page.power"],
            Self::ThermalsPage => &["page.thermals"],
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
        Scenario::ThermalsPage => thermals_page::run(harness).await,
    }
}
