pub use imp::Observability;

#[cfg(feature = "observability")]
mod imp {
    use std::{
        sync::Arc,
        task::{Context, Poll},
        time::{Duration, Instant},
    };

    use crate::config::ServerConfig;
    use axum::{
        extract::MatchedPath,
        http::{HeaderMap, Request, StatusCode},
        response::{IntoResponse, Response},
        routing::get,
        Router,
    };
    use futures::future::BoxFuture;
    use mbs4_app::ebook_format::convertor::{
        ConversionEvent, ConversionObserver, ConversionOperation,
    };
    use mbs4_search::{IndexBatchEvent, IndexOperation, IndexingObserver, SearchTarget};
    use opentelemetry::{
        metrics::{Counter, Histogram, Meter, MeterProvider as _},
        KeyValue,
    };
    use opentelemetry_sdk::{metrics::SdkMeterProvider, Resource};
    use prometheus::{Encoder, Registry, TextEncoder};
    use tower::{Layer, Service};

    const FTS_ITEM_DURATION_BUCKETS_SECONDS: [f64; 13] = [
        0.000_010, // 10µs
        0.000_025, // 25µs
        0.000_050, // 50µs
        0.000_100, // 100µs
        0.000_250, // 250µs
        0.000_500, // 500µs
        0.001_000, // 1ms
        0.002_500, // 2.5ms
        0.005_000, // 5ms
        0.010_000, // 10ms
        0.025_000, // 25ms
        0.050_000, // 50ms
        0.100_000, // 100ms
    ];

    const CONVERSION_DURATION_BUCKETS_SECONDS: [f64; 10] =
        [0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0];

    const HTTP_DURATION_BUCKETS_SECONDS: [f64; 16] = [
        0.0, 0.0005, 0.001, 0.002, 0.003, 0.004, 0.005, 0.0075, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5,
        1.0, 2.0,
    ];

    #[derive(Clone)]
    pub struct Observability {
        state: Arc<ObservabilityInner>,
    }

    struct ObservabilityInner {
        http_metrics: HttpMetrics,
        search_metrics: SearchMetrics,
        conversion_metrics: ConversionMetrics,
        metrics_token: Option<Arc<str>>,
        registry: Registry,
        _meter_provider: SdkMeterProvider,
    }

    impl Observability {
        pub fn new(config: &ServerConfig) -> anyhow::Result<Self> {
            let registry = Registry::new();
            let exporter = opentelemetry_prometheus::exporter()
                .with_registry(registry.clone())
                .build()?;
            let resource = Resource::builder()
                .with_service_name(env!("CARGO_PKG_NAME"))
                .build();
            let meter_provider = SdkMeterProvider::builder()
                .with_resource(resource)
                .with_reader(exporter)
                .build();
            let meter = meter_provider.meter("mbs4-server");
            Ok(Self {
                state: Arc::new(ObservabilityInner {
                    http_metrics: HttpMetrics::new(&meter),
                    search_metrics: SearchMetrics::new(&meter),
                    conversion_metrics: ConversionMetrics::new(&meter),
                    metrics_token: config.metrics_token.as_deref().map(Arc::<str>::from),
                    registry,
                    _meter_provider: meter_provider,
                }),
            })
        }

        pub fn apply(&self, router: Router<()>) -> Router<()> {
            let mut router = router.layer(HttpMetricsLayer::new(self.clone()));

            if let Some(metrics_token) = self.state.metrics_token.clone() {
                let observability = self.clone();
                router = router.route(
                    "/metrics",
                    get(move |headers| {
                        metrics_endpoint(headers, metrics_token.clone(), observability.clone())
                    }),
                );
            }

            router
        }

        fn record_http_request(
            &self,
            method: &str,
            route: Option<&str>,
            status: u16,
            duration: Duration,
        ) {
            self.state
                .http_metrics
                .record_request(method, route, status, duration);
        }

        fn render_prometheus(&self) -> anyhow::Result<String> {
            let metric_families = self.state.registry.gather();
            let mut encoded = Vec::new();
            TextEncoder::new().encode(&metric_families, &mut encoded)?;
            Ok(String::from_utf8(encoded)?)
        }

        pub fn indexing_observer(&self) -> Arc<dyn IndexingObserver> {
            Arc::new(self.clone())
        }

        pub fn conversion_observer(&self) -> Arc<dyn ConversionObserver> {
            Arc::new(self.clone())
        }
    }

    impl IndexingObserver for Observability {
        fn on_index_batch(&self, event: &IndexBatchEvent) {
            if event.operation != IndexOperation::Upsert {
                return;
            }

            self.state.search_metrics.record_batch(event);
        }
    }

    impl ConversionObserver for Observability {
        fn on_conversion(&self, event: &ConversionEvent) {
            let attrs = [
                KeyValue::new("operation", event.operation.as_str()),
                KeyValue::new("success", event.success),
            ];
            self.state.conversion_metrics.items.add(1, &attrs);
            self.state
                .conversion_metrics
                .duration
                .record(event.duration.as_secs_f64(), &attrs);
        }
    }

    #[derive(Clone)]
    struct ConversionMetrics {
        items: Counter<u64>,
        duration: Histogram<f64>,
    }

    impl ConversionMetrics {
        fn new(meter: &Meter) -> Self {
            let items = meter
                .u64_counter("conv.items")
                .with_description("Number of conversion operations")
                .build();
            let duration = meter
                .f64_histogram("conv.duration")
                .with_unit("s")
                .with_description("Conversion operation duration")
                .with_boundaries(CONVERSION_DURATION_BUCKETS_SECONDS.into())
                .build();

            // Pre-initialize counters for all operation × success combinations
            for operation in [
                ConversionOperation::Convert,
                ConversionOperation::MetaExtract,
                ConversionOperation::TextExtract,
            ] {
                for success in [true, false] {
                    let attrs = [
                        KeyValue::new("operation", operation.as_str()),
                        KeyValue::new("success", success),
                    ];
                    items.add(0, &attrs);
                }
            }

            Self { items, duration }
        }
    }

    #[derive(Clone)]
    struct HttpMetrics {
        request_duration: Histogram<f64>,
    }

    #[derive(Clone)]
    struct SearchMetrics {
        indexed_items: Counter<u64>,
        indexing_errors: Counter<u64>,
        indexing_duration: Histogram<f64>,
    }

    impl SearchMetrics {
        fn new(meter: &Meter) -> Self {
            let indexed_items = meter
                .u64_counter("fts.index.items")
                .with_description("Number of full text index items successfully committed")
                .build();
            let indexing_errors = meter
                .u64_counter("fts.index.errors")
                .with_description("Number of full text index items that failed to be indexed")
                .build();
            let indexing_duration = meter
                .f64_histogram("fts.index.duration")
                .with_unit("s")
                .with_description("Average indexing duration per item")
                .with_boundaries(FTS_ITEM_DURATION_BUCKETS_SECONDS.into())
                .build();

            // Initialize all label combinations so they appear in Prometheus from the start
            for entity in [
                SearchTarget::Ebook,
                SearchTarget::Author,
                SearchTarget::Series,
            ] {
                let attrs = [KeyValue::new("entity", entity.to_string())];
                indexed_items.add(0, &attrs);
                indexing_errors.add(0, &attrs);
            }

            Self {
                indexed_items,
                indexing_errors,
                indexing_duration,
            }
        }

        fn record_batch(&self, event: &IndexBatchEvent) {
            self.record_entity(SearchTarget::Ebook, event.counts.ebooks, event.success);
            self.record_entity(SearchTarget::Author, event.counts.authors, event.success);
            self.record_entity(SearchTarget::Series, event.counts.series, event.success);

            let total = event.counts.ebooks + event.counts.authors + event.counts.series;
            if total > 0 {
                let duration_attrs = [KeyValue::new("success", event.success)];
                self.indexing_duration
                    .record(event.duration.as_secs_f64() / total as f64, &duration_attrs);
            }
        }

        fn record_entity(&self, entity: SearchTarget, count: u64, success: bool) {
            if count == 0 {
                return;
            }

            let attrs = [KeyValue::new("entity", entity.to_string())];
            if success {
                self.indexed_items.add(count, &attrs);
            } else {
                self.indexing_errors.add(count, &attrs);
            }
        }
    }

    impl HttpMetrics {
        fn new(meter: &Meter) -> Self {
            let request_duration = meter
                .f64_histogram("http.server.request.duration")
                .with_unit("s")
                .with_boundaries(HTTP_DURATION_BUCKETS_SECONDS.into())
                .with_description("HTTP request duration in seconds")
                .build();

            Self { request_duration }
        }

        fn record_request(
            &self,
            method: &str,
            route: Option<&str>,
            status: u16,
            duration: Duration,
        ) {
            let mut attrs = vec![
                KeyValue::new("http.request.method", method.to_owned()),
                KeyValue::new("http.response.status_code", i64::from(status)),
            ];
            if let Some(route) = route {
                attrs.push(KeyValue::new("http.route", route.to_owned()));
            }

            self.request_duration.record(duration.as_secs_f64(), &attrs);
        }
    }

    #[derive(Clone)]
    struct HttpMetricsLayer {
        observability: Observability,
    }

    impl HttpMetricsLayer {
        fn new(observability: Observability) -> Self {
            Self { observability }
        }
    }

    impl<S> Layer<S> for HttpMetricsLayer {
        type Service = HttpMetricsService<S>;

        fn layer(&self, inner: S) -> Self::Service {
            HttpMetricsService {
                inner,
                observability: self.observability.clone(),
            }
        }
    }

    #[derive(Clone)]
    struct HttpMetricsService<S> {
        inner: S,
        observability: Observability,
    }

    impl<S, B> Service<Request<B>> for HttpMetricsService<S>
    where
        S: Service<Request<B>, Response = Response> + Clone + Send + 'static,
        S::Future: Send + 'static,
        S::Error: Send + 'static,
        B: Send + 'static,
    {
        type Response = Response;
        type Error = S::Error;
        type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.inner.poll_ready(cx)
        }

        fn call(&mut self, request: Request<B>) -> Self::Future {
            let started_at = Instant::now();
            let method = request.method().as_str().to_owned();
            let route = request
                .extensions()
                .get::<MatchedPath>()
                .map(MatchedPath::as_str)
                .map(str::to_owned);
            let observability = self.observability.clone();
            let mut inner = self.inner.clone();

            Box::pin(async move {
                let response = inner.call(request).await?;

                if route.as_deref() != Some("/metrics") {
                    observability.record_http_request(
                        &method,
                        route.as_deref(),
                        response.status().as_u16(),
                        started_at.elapsed(),
                    );
                }

                Ok(response)
            })
        }
    }

    async fn metrics_endpoint(
        headers: HeaderMap,
        metrics_token: Arc<str>,
        observability: Observability,
    ) -> impl IntoResponse {
        let authorized = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|token| token == metrics_token.as_ref());

        if !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    axum::http::header::WWW_AUTHENTICATE,
                    "Bearer realm=\"metrics\"",
                )],
            )
                .into_response();
        }

        match observability.render_prometheus() {
            Ok(body) => (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; version=0.0.4; charset=utf-8",
                )],
                body,
            )
                .into_response(),
            Err(error) => {
                tracing::error!("Failed to render metrics: {error}");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

#[cfg(not(feature = "observability"))]
mod imp {
    use crate::config::ServerConfig;
    use axum::Router;
    use mbs4_app::ebook_format::convertor::{noop_conversion_observer, ConversionObserver};
    use mbs4_search::{noop_indexing_observer, IndexingObserver};
    use std::sync::Arc;

    #[derive(Clone, Default)]
    pub struct Observability;

    impl Observability {
        pub fn new(_config: &ServerConfig) -> anyhow::Result<Self> {
            Ok(Self)
        }

        pub fn apply(&self, router: Router<()>) -> Router<()> {
            router
        }

        pub fn indexing_observer(&self) -> Arc<dyn IndexingObserver> {
            noop_indexing_observer()
        }

        pub fn conversion_observer(&self) -> Arc<dyn ConversionObserver> {
            noop_conversion_observer()
        }
    }
}
