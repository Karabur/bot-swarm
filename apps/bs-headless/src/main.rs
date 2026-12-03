//! Entrypoint for the UI-less `bot-swarm-daemon` binary (`T8.2`).

use anyhow::Result;
use bs_headless::cli::{run_cli, HeadlessCli};
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    // Panics go through `tracing` (journald / JSON / stderr) as well (review-3 OPS-PANIC).
    bs_core::panic_hook::install_panic_hook();
    let cli = HeadlessCli::parse();
    run_cli(cli).await
}
