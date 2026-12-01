//! Entrypoint for the UI-less `bot-swarm-daemon` binary (`T8.2`).

use anyhow::Result;
use bs_headless::cli::{run_cli, HeadlessCli};
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = HeadlessCli::parse();
    run_cli(cli).await
}
