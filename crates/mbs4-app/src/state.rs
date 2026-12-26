use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
};

#[cfg(feature = "mcp")]
use crate::ebook_format::text::TextExtractor;
use crate::{
    auth::rate_limit::LoginRateLimiter,
    ebook_format::convertor::{ConversionObserver, Convertor},
    error::Result,
    events::EventHub,
    search::Search,
};
use axum::extract::FromRef;
use mbs4_auth::config::OIDCConfig;
use mbs4_auth::token::TokenManager;
use mbs4_dal::Pool;
use mbs4_store::file_store::FileStore;
use url::Url;

#[derive(Clone)]
pub struct AppState {
    state: Arc<AppStateInner>,
}

impl AppState {
    pub async fn new(
        shutdown: tokio_util::sync::CancellationToken,
        oidc_config: Option<OIDCConfig>,
        app_config: AppConfig,
        pool: Pool,
        tokens: TokenManager,
        search: Search,
        conversion_observer: Arc<dyn ConversionObserver>,
    ) -> anyhow::Result<Self> {
        let state = RwLock::new(AppStateVolatile {});
        let store = FileStore::new(&app_config.file_store_path);
        let events = EventHub::new();
        let convertor = Convertor::new(
            events.clone(),
            store.clone(),
            pool.clone(),
            conversion_observer,
        )
        .await?;
        #[cfg(feature = "mcp")]
        let texts = TextExtractor::new(pool.clone(), store.clone(), convertor.clone());
        Ok(AppState {
            state: Arc::new(AppStateInner {
                shutdown,
                oidc_providers_config: oidc_config,
                state,
                app_config,
                pool,
                store,
                #[cfg(feature = "mcp")]
                texts,
                tokens,
                search,
                events,
                convertor,
                login_limiter: LoginRateLimiter::new(),
            }),
        })
    }

    pub fn login_limiter(&self) -> &LoginRateLimiter {
        &self.state.login_limiter
    }
    pub fn get_oidc_provider(&self, name: &str) -> Option<mbs4_auth::config::OIDCProviderConfig> {
        self.state
            .oidc_providers_config
            .as_ref()
            .and_then(|c| c.get_provider(name).cloned())
    }

    pub fn known_oidc_providers(&self) -> Vec<String> {
        self.state
            .oidc_providers_config
            .as_ref()
            .map(|c| c.available_providers())
            .unwrap_or_default()
    }

    pub fn config(&self) -> &AppConfig {
        &self.state.app_config
    }

    pub fn build_url(&self, relative_url: &str) -> Result<Url> {
        let base = &self.config().base_url;
        let url = base.join(relative_url)?;
        Ok(url)
    }

    pub fn build_backend_url(&self, relative_url: &str) -> Result<Url> {
        let base = &self.config().base_backend_url;
        let url = base.join(relative_url)?;
        Ok(url)
    }

    pub fn pool(&self) -> &Pool {
        &self.state.pool
    }

    pub fn store(&self) -> &FileStore {
        &self.state.store
    }

    #[cfg(feature = "mcp")]
    pub fn texts(&self) -> &TextExtractor {
        &self.state.texts
    }

    pub fn tokens(&self) -> &TokenManager {
        &self.state.tokens
    }

    pub fn search(&self) -> &Search {
        &self.state.search
    }

    pub fn events(&self) -> &EventHub {
        &self.state.events
    }

    pub fn convertor(&self) -> &Convertor {
        &self.state.convertor
    }

    pub fn shutdown_signal(&self) -> &tokio_util::sync::CancellationToken {
        &self.state.shutdown
    }
}

struct AppStateInner {
    pool: Pool,
    oidc_providers_config: Option<OIDCConfig>,
    app_config: AppConfig,
    tokens: TokenManager,
    store: FileStore,
    #[cfg(feature = "mcp")]
    texts: TextExtractor,
    #[allow(dead_code)]
    state: RwLock<AppStateVolatile>,
    search: Search,
    events: EventHub,
    convertor: Convertor,
    shutdown: tokio_util::sync::CancellationToken,
    login_limiter: LoginRateLimiter,
}

#[derive(Debug)]
pub struct AppConfig {
    pub base_url: Url,
    pub base_backend_url: Url,
    pub file_store_path: PathBuf,
    pub static_dir: Option<PathBuf>,
    pub upload_limit_mb: usize,
    pub default_page_size: u32,
    pub cors: bool,
    pub csp: Option<String>,
    /// Directory holding Piper TTS voices (`{id}.onnx` + `{id}.onnx.json`). When
    /// unset the `/tts/piper/...` endpoints report the voices as not found.
    pub voices_dir: Option<PathBuf>,
    /// Send COOP/COEP/CORP headers so the SPA (and served assets) are cross
    /// origin isolated, enabling `SharedArrayBuffer` and multithreaded ONNX.
    pub cross_origin_isolation: bool,
    /// `Cross-Origin-Embedder-Policy` value: `require-corp` or `credentialless`.
    pub coep_mode: String,
}

pub struct AppStateVolatile {}

impl FromRef<AppState> for () {
    fn from_ref(_input: &AppState) -> Self {}
}
