use std::sync::Arc;

use axum::{
    middleware::from_fn_with_state,
    routing::{any, Router},
};
use http::StatusCode;
use mbs4_auth::mcp::McpTokenManager;
use rmcp::transport::streamable_http_server::{
    session::never::NeverSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};

use crate::state::AppState;
use auth::{check_client_ip, check_token, IpFilter};
use tools::McpTools;

pub mod auth;
mod tools;

/// Paths where MCP clients look for OAuth support. The SPA fallback would answer them with
/// index.html and status 200.
const OAUTH_DISCOVERY_PATHS: [&str; 7] = [
    "/.well-known/oauth-protected-resource",
    "/.well-known/oauth-protected-resource/{*path}",
    "/.well-known/oauth-authorization-server",
    "/.well-known/oauth-authorization-server/{*path}",
    "/.well-known/openid-configuration",
    "/.well-known/openid-configuration/{*path}",
    "/mcp/.well-known/{*path}",
];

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

    let router = Router::new()
        .route_service("/mcp", service)
        .route_layer(from_fn_with_state(Arc::new(tokens), check_token))
        .route_layer(from_fn_with_state(Arc::new(ip_filter), check_client_ip));

    OAUTH_DISCOVERY_PATHS.iter().fold(router, |router, path| {
        router.route(path, any(|| async { StatusCode::NOT_FOUND }))
    })
}
