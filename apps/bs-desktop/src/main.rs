//! Bot Swarm macOS desktop daemon entrypoint and internal stdio/askpass helper modes (`T6.1`).

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("internal-mcp-stdio") => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(bs_mcp::run_stdio_to_uds_bridge_from_env())?;
            Ok(())
        }
        Some("internal-askpass") => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            bs_vault::run_askpass_client_from_env(&mut lock)?;
            Ok(())
        }
        _ => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .try_init();
            bs_desktop::run_desktop_app()
        }
    }
}
