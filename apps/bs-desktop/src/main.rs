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
        Some("internal-browser-bridge") => {
            let code = bs_browser::run_browser_proxy_bridge_from_args(args)?;
            if code != std::process::ExitCode::SUCCESS {
                std::process::exit(1);
            }
            Ok(())
        }
        _ => {
            // Keep logs on disk too: an app started with `open` has no terminal (OPS-PANIC).
            let log_dir = bs_storage::AppPaths::default_home()
                .ok()
                .map(|paths| paths.logs_dir());
            let log_file = bs_desktop::logging::init_desktop_logging(log_dir.as_deref());
            bs_core::panic_hook::install_panic_hook();
            if let Some(path) = log_file {
                tracing::info!(path = %path.display(), "desktop log file");
            }
            bs_desktop::run_desktop_app()
        }
    }
}
