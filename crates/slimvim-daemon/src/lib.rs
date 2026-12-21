#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub use slimvim_system::{
    exec_service, file_service, lsp_service, path_guard, search_service, watch_service,
};
pub mod ws;

use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tower_http::services::{ServeDir, ServeFile};

use crate::file_service::FileService;
use crate::watch_service::WatchManager;
use crate::ws::ws_upgrade_handler;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8086;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_RG_BIN: &str = "rg";
pub const HEALTH_ROUTE: &str = "/health";
pub const WS_ROUTE: &str = "/ws";

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub workspace_root: PathBuf,
    pub static_dir: Option<PathBuf>,
    pub allowed_origins: Vec<String>,
    pub max_file_bytes: u64,
    pub rg_bin: String,
}

impl DaemonConfig {
    #[must_use]
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            static_dir: None,
            allowed_origins: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            rg_bin: DEFAULT_RG_BIN.to_owned(),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: DaemonConfig,
    pub file_service: FileService,
    pub watch_manager: WatchManager,
}

impl AppState {
    pub fn new(config: DaemonConfig) -> anyhow::Result<Self> {
        let file_service = FileService::new(&config.workspace_root, config.max_file_bytes)
            .map_err(|err| anyhow::anyhow!("failed to initialize file service: {}", err.to_protocol_error().message))?;
        let watch_manager = WatchManager::new(file_service.clone())?;
        Ok(Self {
            config,
            file_service,
            watch_manager,
        })
    }
}

pub fn build_router(state: AppState) -> Router {
    let mut router = Router::new()
        .route(WS_ROUTE, get(ws_upgrade_handler))
        .route(HEALTH_ROUTE, get(health_handler));

    if let Some(dir) = resolve_static_dir(state.config.static_dir.as_ref()) {
        let index_file = dir.join("index.html");
        let serve = ServeDir::new(&dir).fallback(ServeFile::new(index_file));
        router = router.fallback_service(serve);
    } else {
        router = router.fallback(missing_static_handler);
    }

    router.with_state(state)
}

pub(crate) fn resolve_static_dir(configured: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = configured {
        if dir.exists() {
            return Some(dir.clone());
        }
        return None;
    }
    let default_dist = PathBuf::from("web/dist");
    if default_dist.exists() {
        Some(default_dist)
    } else {
        None
    }
}

async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "workspace_root": state.file_service.canon_root().to_string_lossy(),
        "max_file_bytes": state.file_service.max_file_bytes(),
    }))
}

async fn missing_static_handler() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        "slimvim frontend assets not found; pass --static-dir <path> or build web/dist",
    )
}
