use std::sync::Arc;

use axum::{middleware::from_fn_with_state, routing::get, Router};
use mbs4_auth::mcp::McpTokenManager;
use rmcp::transport::streamable_http_server::{
    session::never::NeverSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};

use crate::state::AppState;
use auth::{check_client_ip, check_token, IpFilter};
use download::{download, DownloadState};
use tools::McpTools;

pub mod auth;
mod download;
mod error;
mod reading;
mod tools;

/// `download_path` is where [`download_router`] is mounted.
pub fn router(
    state: AppState,
    tokens: Arc<McpTokenManager>,
    ip_filter: Arc<IpFilter>,
    download_path: &'static str,
) -> Router {
    let tools = McpTools::new(state.clone(), tokens.clone(), download_path);
    // Host check only protects servers without authentication
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_cancellation_token(state.shutdown_signal().child_token())
        .disable_allowed_hosts();
    let service = StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );

    Router::new()
        .route_service("/", service)
        .route_layer(from_fn_with_state(tokens, check_token))
        .route_layer(from_fn_with_state(ip_filter, check_client_ip))
}

/// Links are signed, so there is no other authentication.
pub fn download_router(
    state: AppState,
    tokens: Arc<McpTokenManager>,
    ip_filter: Arc<IpFilter>,
) -> Router {
    Router::new()
        .route("/{token}", get(download))
        .route_layer(from_fn_with_state(ip_filter, check_client_ip))
        .with_state(DownloadState { app: state, tokens })
}
