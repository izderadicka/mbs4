use std::net::SocketAddr;

use crate::config::ServerConfig;
use crate::error::Result;
use crate::observability::Observability;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::{
    response::IntoResponse,
    routing::{any, get},
    Router,
};
use mbs4_app::auth::{auth_router, token::TokenLayer};
use mbs4_app::search::Search;
use mbs4_app::state::{AppConfig, AppState};
use mbs4_auth::{config::OIDCConfig, secret::load_or_create_secret};
use tokio::task::spawn_blocking;
use tower::ServiceBuilder;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tracing::{debug, info};

pub async fn run(args: ServerConfig) -> Result<()> {
    let (state, observability) = build_state(&args).await?;
    run_with_state(args, state, observability).await
}

fn shutdown() -> tokio_util::sync::CancellationToken {
    let root_token = tokio_util::sync::CancellationToken::new();
    let token = root_token.child_token();
    tokio::spawn(async move {
        let sigint = tokio::signal::ctrl_c();
        #[cfg(unix)]
        let mut _sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
        #[cfg(unix)]
        let sigterm = _sigterm.recv();
        #[cfg(unix)]
        #[cfg(not(unix))]
        let sigterm = std::future::pending();
        tokio::select! {
            _ = sigint => info!("Got SIGINT to shutdown"),
            _ = sigterm => info!("Got SIGTERM to shutdown"),
        }
        root_token.cancel();
    });
    token
}

pub async fn run_with_state(
    args: ServerConfig,
    state: AppState,
    observability: Observability,
) -> Result<()> {
    let ip: std::net::IpAddr = args.listen_address.parse()?;
    let addr = std::net::SocketAddr::from((ip, args.port));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    run_with_state_and_listener(args, state, observability, listener).await
}

pub async fn run_with_state_and_listener(
    args: ServerConfig,
    state: AppState,
    observability: Observability,
    listener: tokio::net::TcpListener,
) -> Result<()> {
    let shutdown = state.shutdown_signal().clone();
    let mut app = main_router(state, &args, &observability)?;

    if args.cors {
        app = app.layer(
            // TODO: Consider if we want to allow credentials and restrict headers
            tower_http::cors::CorsLayer::very_permissive(),
        );
    }

    debug!("Listening on {}", listener.local_addr().unwrap());

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.cancelled_owned())
    .await?;

    Ok(())
}

#[cfg(feature = "openapi")]
fn api_docs() -> utoipa::openapi::OpenApi {
    use utoipa::openapi::Components;

    #[derive(utoipa::OpenApi)]
    #[openapi(modifiers(&SecurityAddon), security(("bearer" = [])), info(license(name="MIT", identifier="MIT")))]
    struct OpenApi;

    struct SecurityAddon;

    impl utoipa::Modify for SecurityAddon {
        fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
            use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};

            if openapi.components.is_none() {
                openapi.components = Some(Components::new());
            }

            openapi.components.as_mut().unwrap().add_security_scheme(
                "bearer",
                SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
            );
        }
    }

    use utoipa::OpenApi as _;
    OpenApi::openapi()
        .nest("/api/ebook", mbs4_app::rest_api::ebook::api_docs())
        .nest("/api/format", mbs4_app::rest_api::format::api_docs())
        .nest("/api/convert", mbs4_app::ebook_format::api_docs())
        .nest("/api/genre", mbs4_app::rest_api::genre::api_docs())
        .nest("/api/language", mbs4_app::rest_api::language::api_docs())
        .nest("/api/series", mbs4_app::rest_api::series::api_docs())
        .nest("/api/source", mbs4_app::rest_api::source::api_docs())
        .nest("/api/author", mbs4_app::rest_api::author::api_docs())
        .nest(
            "/api/conversion",
            mbs4_app::rest_api::conversion::api_docs(),
        )
        .nest(
            "/api/conversion-batch",
            mbs4_app::rest_api::conversion_batch::api_docs(),
        )
        .nest("/api/bookshelf", mbs4_app::rest_api::bookshelf::api_docs())
        .nest("/auth", mbs4_app::auth::api_docs())
        .nest("/files", mbs4_app::store::rest_api::api_docs())
        .nest("/search", mbs4_app::search::api_docs())
        .nest("/tts", mbs4_app::tts::api_docs())
        .nest("/users", mbs4_app::user::api_docs())
}

/// The server is not an OAuth provider, but the SPA fallback would answer these with index.html
/// and status 200.
const OAUTH_DISCOVERY_PATHS: [&str; 6] = [
    "/.well-known/oauth-protected-resource",
    "/.well-known/oauth-protected-resource/{*path}",
    "/.well-known/oauth-authorization-server",
    "/.well-known/oauth-authorization-server/{*path}",
    "/.well-known/openid-configuration",
    "/.well-known/openid-configuration/{*path}",
];

#[cfg(feature = "mcp")]
const MCP_DOWNLOAD_PATH: &str = "/mcp-download";

#[cfg_attr(not(feature = "mcp"), allow(unused_variables))]
fn main_router(
    state: AppState,
    args: &ServerConfig,
    observability: &Observability,
) -> Result<Router<()>> {
    // Not needed now
    // let session_store = tower_sessions::MemoryStore::default();
    // let session_layer = tower_sessions::SessionManagerLayer::new(session_store)
    //     .with_secure(false)
    //     .with_expiry(tower_sessions::Expiry::OnInactivity(
    //         time::Duration::seconds(15),
    //     ));

    let mut protected = Router::new()
        .nest("/users", mbs4_app::user::router())
        .nest(
            "/files",
            mbs4_app::store::router(state.config().upload_limit_mb),
        )
        .nest("/api/language", mbs4_app::rest_api::language::router())
        .nest("/api/format", mbs4_app::rest_api::format::router())
        .nest("/api/convert", mbs4_app::ebook_format::router())
        .nest("/api/genre", mbs4_app::rest_api::genre::router())
        .nest("/api/series", mbs4_app::rest_api::series::router())
        .nest("/api/source", mbs4_app::rest_api::source::router())
        .nest("/api/author", mbs4_app::rest_api::author::router())
        .nest("/api/ebook", mbs4_app::rest_api::ebook::router())
        .nest("/api/conversion", mbs4_app::rest_api::conversion::router())
        .nest(
            "/api/conversion-batch",
            mbs4_app::rest_api::conversion_batch::router(),
        )
        .nest("/api/bookshelf", mbs4_app::rest_api::bookshelf::router())
        .nest("/search", mbs4_app::search::router())
        .nest("/events", mbs4_app::events::router());

    // Piper TTS voices are only mounted when configured. The browser/ONNX runtime
    // fetches them without an Authorization header, so they authenticate via the
    // token cookie that `TokenLayer` falls back to.
    if state.config().voices_dir.is_some() {
        protected = protected.nest("/tts", mbs4_app::tts::router());
    }

    let protected = protected
        // All above routes are protected
        .layer(TokenLayer::new(state.clone()))
        .nest("/auth", auth_router());

    let mut router = protected
        .layer(tower_cookies::CookieManagerLayer::new())
        .with_state(state.clone())
        // static and public resources
        .route("/health", get(health));

    for path in OAUTH_DISCOVERY_PATHS {
        router = router.route(path, any(StatusCode::NOT_FOUND));
    }

    #[cfg(feature = "mcp")]
    {
        use std::sync::Arc;

        let tokens = mbs4_auth::mcp::McpTokenManager::from_data_dir(&args.data_dir())?;
        let tokens = Arc::new(tokens);
        let ip_filter = Arc::new(args.mcp_ip_filter());
        router = router
            .nest(
                "/mcp",
                mbs4_app::mcp::router(
                    state.clone(),
                    tokens.clone(),
                    ip_filter.clone(),
                    MCP_DOWNLOAD_PATH,
                ),
            )
            .nest(
                MCP_DOWNLOAD_PATH,
                mbs4_app::mcp::download_router(state.clone(), tokens, ip_filter),
            )
            .route("/mcp/.well-known/{*path}", any(StatusCode::NOT_FOUND));
    }

    router = observability.apply(router);

    if let Some(ref static_path) = state.config().static_dir {
        let static_service =
            ServeDir::new(static_path).fallback(ServeFile::new(static_path.join("index.html")));

        // CSP is only meaningful on rendered documents, i.e. the static SPA served here.
        let csp_layer = state
            .config()
            .csp
            .as_deref()
            .filter(|policy| !policy.is_empty())
            .map(|policy| {
                SetResponseHeaderLayer::overriding(
                    axum::http::header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_str(policy).expect("invalid CSP header value"),
                )
            });

        // Cross-origin isolation on the app HTML and its assets: COOP/COEP make
        // the document crossOriginIsolated (=> SharedArrayBuffer, multithreaded
        // ONNX), CORP lets same-origin assets be embedded under COEP.
        let isolation = state.config().cross_origin_isolation;
        let coop_layer = isolation.then(|| {
            SetResponseHeaderLayer::overriding(
                HeaderName::from_static("cross-origin-opener-policy"),
                HeaderValue::from_static("same-origin"),
            )
        });
        let coep_layer = isolation.then(|| {
            SetResponseHeaderLayer::overriding(
                HeaderName::from_static("cross-origin-embedder-policy"),
                coep_header_value(&state.config().coep_mode),
            )
        });
        let corp_layer = isolation.then(|| {
            SetResponseHeaderLayer::overriding(
                HeaderName::from_static("cross-origin-resource-policy"),
                HeaderValue::from_static("same-origin"),
            )
        });

        let static_service = ServiceBuilder::new()
            .option_layer(csp_layer)
            .option_layer(coop_layer)
            .option_layer(coep_layer)
            .option_layer(corp_layer)
            .service(static_service);
        router = router.fallback_service(static_service);
    }

    #[cfg(feature = "openapi")]
    {
        let docs = api_docs();
        router = router.merge(
            utoipa_swagger_ui::SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", docs),
        );
    }

    Ok(router.layer(SetResponseHeaderLayer::overriding(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    )))
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "OK")
}

fn coep_header_value(mode: &str) -> HeaderValue {
    match mode {
        "credentialless" => HeaderValue::from_static("credentialless"),
        _ => HeaderValue::from_static("require-corp"),
    }
}

pub async fn build_state(config: &ServerConfig) -> Result<(AppState, Observability)> {
    let observability = Observability::new(config)?;
    let data_dir = config.data_dir();
    let oidc_config_file = config.oidc_config.clone().or_else(|| {
        let path = data_dir.join("oidc-config.toml");
        //it's ok in async context here as it's quick and called only on init
        if path.exists() {
            Some(path.to_string_lossy().to_string())
        } else {
            None
        }
    });
    let oidc_config = match oidc_config_file {
        Some(f) => Some(spawn_blocking(move || OIDCConfig::load_config(&f)).await??),
        None => None,
    };

    let app_config: AppConfig = config.into();

    if !app_config.file_store_path.is_dir() {
        tokio::fs::create_dir_all(&app_config.file_store_path).await?;
        info!("Created directory for ebook files");
    }

    let pool = mbs4_dal::new_pool(&config.database_url()).await?;

    // Its OK here to block, as it's short and called only on init;

    let secret = load_or_create_secret(&data_dir.join("secret"))?;
    let tokens =
        mbs4_auth::token::TokenManager::new(&secret[0..32], &secret[32..], config.token_validity);
    let search = Search::new(
        &config.index_path(),
        pool.clone(),
        observability.indexing_observer(),
    )
    .await?;
    let state = AppState::new(
        shutdown(),
        oidc_config,
        app_config,
        pool,
        tokens,
        search,
        observability.conversion_observer(),
    )
    .await?;
    Ok((state, observability))
}
