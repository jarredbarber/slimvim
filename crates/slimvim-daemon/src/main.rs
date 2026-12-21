#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use slimvim_daemon::{
    AppState, DEFAULT_HOST, DEFAULT_MAX_FILE_BYTES, DEFAULT_PORT, DaemonConfig, build_router,
};
use slimvim_system::{NvimImportOptions, import_neovim_colorscheme_with_options};
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ImportThemeFormat {
    Toml,
    Json,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Import a Neovim colorscheme via headless `nvim` into SlimVim ThemeTokens.
    ImportTheme {
        /// Neovim colorscheme name (e.g. `tokyonight-night`, `habamax`).
        name: String,
        /// Output format (`toml` or `json`).
        #[arg(long, value_enum, default_value_t = ImportThemeFormat::Toml)]
        format: ImportThemeFormat,
        /// Optional output path; writes to stdout when omitted.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Optional path or executable name for `nvim`.
        #[arg(long)]
        nvim_bin: Option<String>,
        /// Load user Neovim config and plugins instead of `-u NONE`.
        #[arg(long)]
        load_plugins: bool,
    },
}

#[derive(Debug, Parser)]
#[command(name = "slimvim-daemon", about = "WebSocket + HTTP system daemon for slimvim")]
struct Cli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,

    #[arg(long, env = "SLIMVIM_HOST", default_value = DEFAULT_HOST)]
    host: String,

    #[arg(long, env = "SLIMVIM_PORT", default_value_t = DEFAULT_PORT)]
    port: u16,

    #[arg(long, env = "SLIMVIM_WORKSPACE", default_value = ".")]
    workspace: PathBuf,

    #[arg(long, env = "SLIMVIM_STATIC_DIR")]
    static_dir: Option<PathBuf>,

    #[arg(long = "origin", env = "SLIMVIM_ORIGINS", value_delimiter = ',')]
    origins: Vec<String>,

    #[arg(long, env = "SLIMVIM_MAX_FILE_BYTES", default_value_t = DEFAULT_MAX_FILE_BYTES)]
    max_file_bytes: u64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if let Some(DaemonCommand::ImportTheme {
        name,
        format,
        out,
        nvim_bin,
        load_plugins,
    }) = cli.command
    {
        return run_import_theme(&name, format, out.as_deref(), nvim_bin.as_deref(), load_plugins);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let mut config = DaemonConfig::new(cli.workspace);
    config.static_dir = cli.static_dir;
    config.allowed_origins = cli.origins;
    config.max_file_bytes = cli.max_file_bytes;

    let state = AppState::new(config)?;
    let app = build_router(state);

    let addr: SocketAddr = format!("{}:{}", cli.host, cli.port).parse()?;
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    info!("slimvim-daemon listening on http://{local_addr}");

    axum::serve(with_tcp_nodelay(listener), app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

fn run_import_theme(
    name: &str,
    format: ImportThemeFormat,
    out: Option<&std::path::Path>,
    nvim_bin: Option<&str>,
    load_plugins: bool,
) -> anyhow::Result<()> {
    let options = NvimImportOptions {
        nvim_bin,
        load_plugins,
        ..NvimImportOptions::default()
    };
    let tokens = import_neovim_colorscheme_with_options(name, &options)?;
    let rendered = match format {
        ImportThemeFormat::Toml => tokens.to_toml_string(),
        ImportThemeFormat::Json => format!("{}\n", serde_json::to_string_pretty(&tokens)?),
    };
    if let Some(path) = out {
        std::fs::write(path, rendered)?;
    } else {
        print!("{rendered}");
    }
    Ok(())
}

fn with_tcp_nodelay(
    listener: TcpListener,
) -> axum::serve::TapIo<TcpListener, impl FnMut(&mut tokio::net::TcpStream) + Send + 'static> {
    use axum::serve::ListenerExt as _;

    listener.tap_io(|tcp_stream| {
        if let Err(err) = tcp_stream.set_nodelay(true) {
            tracing::trace!("failed to set TCP_NODELAY on incoming connection: {err:#}");
        }
    })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_defaults_and_flags() {
        let defaults = Cli::try_parse_from(["slimvim-daemon"])
            .unwrap_or_else(|e| panic!("default cli parse: {e}"));
        assert_eq!(defaults.host, DEFAULT_HOST);
        assert_eq!(defaults.port, DEFAULT_PORT);
        assert_eq!(defaults.workspace, PathBuf::from("."));
        assert_eq!(defaults.max_file_bytes, DEFAULT_MAX_FILE_BYTES);
        assert!(defaults.origins.is_empty());

        let custom = Cli::try_parse_from([
            "slimvim-daemon",
            "--workspace",
            "/tmp/repo",
            "--static-dir",
            "/tmp/dist",
            "--origin",
            "https://slimvim.jbarb.io",
            "--origin",
            "https://staging.jbarb.io",
            "--port",
            "9000",
        ])
        .unwrap_or_else(|e| panic!("custom cli parse: {e}"));
        assert_eq!(custom.workspace, PathBuf::from("/tmp/repo"));
        assert_eq!(custom.static_dir, Some(PathBuf::from("/tmp/dist")));
        assert_eq!(
            custom.origins,
            vec![
                "https://slimvim.jbarb.io".to_owned(),
                "https://staging.jbarb.io".to_owned()
            ]
        );
        assert_eq!(custom.port, 9000);
        assert!(custom.command.is_none());

        let import_cmd = Cli::try_parse_from([
            "slimvim-daemon",
            "import-theme",
            "tokyonight-night",
            "--format",
            "json",
            "--out",
            "/tmp/tokyonight.json",
            "--nvim-bin",
            "/opt/homebrew/bin/nvim",
            "--load-plugins",
        ])
        .unwrap_or_else(|e| panic!("import-theme cli parse: {e}"));
        assert!(matches!(
            import_cmd.command,
            Some(DaemonCommand::ImportTheme {
                ref name,
                format: ImportThemeFormat::Json,
                out: Some(_),
                nvim_bin: Some(_),
                load_plugins: true,
            }) if name == "tokyonight-night"
        ));
    }
}
