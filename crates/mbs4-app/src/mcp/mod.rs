use std::sync::Arc;

use axum::{middleware::from_fn_with_state, Router};
use mbs4_auth::mcp::McpTokenManager;
use rmcp::transport::streamable_http_server::{
    session::never::NeverSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};

use crate::state::AppState;
use auth::{check_client_ip, check_token, IpFilter};
use tools::McpTools;

pub mod auth;
mod error;
mod reading;
mod tools;

pub fn router(state: AppState, tokens: McpTokenManager, ip_filter: IpFilter) -> Router {
    // Host check only protects servers without authentication
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_cancellation_token(state.shutdown_signal().child_token())
        .disable_allowed_hosts();
    let service = StreamableHttpService::new(
        move || Ok(McpTools::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    );

    Router::new()
        .route_service("/", service)
        .route_layer(from_fn_with_state(Arc::new(tokens), check_token))
        .route_layer(from_fn_with_state(Arc::new(ip_filter), check_client_ip))
}
