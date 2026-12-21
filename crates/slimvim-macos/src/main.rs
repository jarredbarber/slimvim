#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use slimvim_macos::app::NativeApp;
use slimvim_macos::cli::{CliArgs, LaunchMode};
use slimvim_macos::clipboard::ClipboardAdapter;
use slimvim_macos::fonts::load_fonts;
use slimvim_macos::session::EditorSession;
use slimvim_system::{LocalSystem, SystemClient, SystemProvider};
use winit::event_loop::EventLoop;

const DEFAULT_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    if let Err(err) = run() {
        eprintln!("slimvim error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::parse();
    let target = args.resolve_launch_target()?;
    let fonts = load_fonts(args.font.as_deref(), args.fallback_font.as_deref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (provider, workspace_root): (Arc<dyn SystemProvider>, Option<std::path::PathBuf>) =
        match &target.mode {
            LaunchMode::Local { workspace_root } => {
                let local = rt.block_on(async {
                    LocalSystem::new(workspace_root, DEFAULT_MAX_FILE_BYTES)
                })?;
                (Arc::new(local), Some(workspace_root.clone()))
            }
            LaunchMode::Remote { ws_url } => {
                let client = rt.block_on(SystemClient::connect(ws_url))?;
                (Arc::new(client), None)
            }
        };

    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        args.font_size,
        args.line_height,
        1.0,
        ClipboardAdapter::new_system_or_memory(),
        rt.handle().clone(),
        provider,
        workspace_root.as_deref(),
    )?;
    session.set_styled_fonts(fonts.bold.as_deref(), fonts.italic.as_deref())?;

    session.load_initial_from_provider(&target.initial_uri, target.language_id.as_deref())?;

    let event_loop = EventLoop::new()?;
    let mut app = NativeApp::new(session);
    event_loop.run_app(&mut app)?;
    Ok(())
}
