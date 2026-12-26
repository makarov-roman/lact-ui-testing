mod step;

use clap::Parser;

/// Drives the LACT GUI in a headless session that stays open between commands.
#[derive(Parser)]
#[command(version)]
enum Cli {
    /// List the available steps.
    Steps,
}

fn main() {
    match Cli::parse() {
        Cli::Steps => print!("{}", step::help()),
    }
}
