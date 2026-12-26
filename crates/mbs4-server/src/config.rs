use std::{path::PathBuf, time::Duration};

use crate::error::Result;
pub use clap::Parser;
#[cfg(feature = "mcp")]
use mbs4_app::mcp::auth::{IpFilter, IpRanges};
use mbs4_app::state::AppConfig;
use mbs4_types::config::BackendConfig;
use url::Url;

#[derive(Debug, Clone, clap::Parser)]
pub struct ServerConfig {
    #[command(flatten)]
    backend: BackendConfig,
    #[arg(
        short,
        long,
        default_value_t = 3000,
        env = "MBS4_LISTEN_PORT",
        help = "Port to listen on, consider changing base-url, if changing port and connecting locally"
    )]
    pub port: u16,
    #[arg(
        short,
        long,
        default_value = "127.0.0.1",
        env = "MBS4_LISTEN_ADDRESS",
        help = "Address to listen on"
    )]
    pub listen_address: String,

    #[arg(
        long,
        env = "MBS4_OIDC_CONFIG",
        help = "Path to OIDC configuration file, default location is in data directory"
    )]
    pub oidc_config: Option<String>,

    #[arg(
        long,
        env = "MBS4_BASE_URL",
        default_value = "http://localhost:3000",
        help = "Base URL of frontend app and server, as visible to users"
    )]
    pub base_url: Url,

    #[arg(
        long,
        env = "MBS4_BASE_BACKEND_URL",
        help = "Base URL of server, if different from base_url, defaults to base_url"
    )]
    pub base_backend_url: Option<Url>,

    #[arg(
        long,
        env = "MBS4_TOKEN_VALIDITY",
        default_value = "1 day",
        help = "Default token validity in human friendtly format (e.g. 1d, 1h, 1m, 1s - or combined)",
        value_parser = humantime::parse_duration
    )]
    pub token_validity: Duration,

    #[arg(
        long,
        env = "MBS4_UPLOAD_LIMIT_MB",
        default_value = "100",
        help = "Maximum upload size in MB"
    )]
    pub upload_limit_mb: usize,

    #[arg(
        long,
        env = "MBS4_DEFAULT_PAGE_SIZE",
        default_value = "100",
        help = "Default page size"
    )]
    pub default_page_size: u32,

    #[arg(
        long,
        env = "MBS4_CORS",
        help = "Enable CORS and also Cookies SameSite=None, useful for development, production should be false and web clients should have same URL as backend",
        default_value = "false"
    )]
    pub cors: bool,

    #[arg(
        long,
        env = "MBS4_STATIC_DIR",
        help = "Path to static client files; if not set, no static files are served"
    )]
    pub static_dir: Option<PathBuf>,

    #[arg(
        long,
        env = "MBS4_CSP",
        default_value = "object-src 'none'; base-uri 'self'; frame-ancestors 'none'",
        help = "Content-Security-Policy header for HTML/app (static) responses. Set empty to disable."
    )]
    pub csp: Option<String>,

    #[arg(
        long,
        env = "MBS4_VOICES_DIR",
        help = "Directory with Piper TTS voices ({id}.onnx and {id}.onnx.json); if not set, TTS voice endpoints report not found"
    )]
    pub voices_dir: Option<PathBuf>,

    #[arg(
        long,
        env = "MBS4_CROSS_ORIGIN_ISOLATION",
        default_value = "true",
        help = "Send COOP/COEP/CORP headers on the app HTML and served assets to enable cross-origin isolation (crossOriginIsolated => SharedArrayBuffer), needed for multithreaded ONNX in the browser"
    )]
    pub cross_origin_isolation: bool,

    #[arg(
        long,
        env = "MBS4_COEP_MODE",
        default_value = "require-corp",
        help = "Cross-Origin-Embedder-Policy value: 'require-corp' or 'credentialless'"
    )]
    pub coep_mode: String,

    #[cfg(feature = "observability")]
    #[arg(
        long,
        env = "MBS4_METRICS_TOKEN",
        help = "Bearer token required to access /metrics; if not set, the metrics endpoint is disabled"
    )]
    pub metrics_token: Option<String>,

    #[cfg(feature = "mcp")]
    #[arg(
        long,
        env = "MBS4_MCP_ALLOWED_IPS",
        default_value = "",
        help = "Comma-separated client IP addresses or ranges (e.g. 192.168.1.0/24) that can use MCP; if empty, all can"
    )]
    pub mcp_allowed_ips: IpRanges,

    #[cfg(feature = "mcp")]
    #[arg(
        long,
        env = "MBS4_MCP_TRUSTED_PROXIES",
        default_value = "127.0.0.0/8,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7",
        help = "Comma-separated IP addresses or ranges of reverse proxies, whose X-Forwarded-For header is used for --mcp-allowed-ips"
    )]
    pub mcp_trusted_proxies: IpRanges,
}

impl ServerConfig {
    pub fn load() -> Result<Self> {
        ServerConfig::try_parse().map_err(|e| e.into())
    }

    pub fn data_dir(&self) -> PathBuf {
        self.backend.data_dir()
    }

    pub fn files_dir(&self) -> PathBuf {
        self.backend.files_dir()
    }

    pub fn database_url(&self) -> String {
        self.backend.database_url()
    }

    pub fn index_path(&self) -> PathBuf {
        self.backend.index_path()
    }

    #[cfg(feature = "mcp")]
    pub fn mcp_ip_filter(&self) -> IpFilter {
        IpFilter {
            allowed: self.mcp_allowed_ips.clone(),
            trusted_proxies: self.mcp_trusted_proxies.clone(),
        }
    }
}

impl From<&ServerConfig> for AppConfig {
    fn from(config: &ServerConfig) -> Self {
        AppConfig {
            base_url: config.base_url.clone(),
            base_backend_url: config
                .base_backend_url
                .as_ref()
                .cloned()
                .unwrap_or_else(|| config.base_url.clone()),
            file_store_path: config.files_dir(),
            upload_limit_mb: config.upload_limit_mb,
            default_page_size: config.default_page_size,
            cors: config.cors,
            static_dir: config.static_dir.clone(),
            csp: config.csp.clone(),
            voices_dir: config.voices_dir.clone(),
            cross_origin_isolation: config.cross_origin_isolation,
            coep_mode: config.coep_mode.clone(),
        }
    }
}
