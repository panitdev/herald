use std::sync::Arc;

use anyhow::Context;
use clap::Args;
use surge::AuthProvider;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

use super::context;
use crate::blob_store::{DynBlobStore, FsBlobStore};
use crate::config::{self, Config};
use crate::domains::SurgeAccess;
use crate::state::AppState;
use crate::worker_client::{HttpWorkerFactory, InboundWorkerFactory};
use crate::{db, ids, mail_domains, realtime, receivers, routes};

/// Server settings come from the environment (`Config::from_env`), so serve
/// takes no flags yet.
#[derive(Debug, Args)]
pub struct ServeArgs {}

pub async fn serve(_args: ServeArgs) -> anyhow::Result<()> {
    let config = Config::from_env();

    let applied = context::run_migrations(&config.database_url).await?;
    tracing::info!(count = applied.len(), "migrations applied");

    let db = db::init_pool(&config.database_url).await;
    let ids = ids::IdGen::new(config.snowflake_machine_id, config.snowflake_node_id);
    let blob_store: DynBlobStore = Arc::new(FsBlobStore::new(config.blob_store_root.clone()));

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .context("failed to build HTTP client")?;

    let workers: Arc<dyn InboundWorkerFactory> = Arc::new(HttpWorkerFactory::new(http.clone()));

    let session_ttl = std::time::Duration::from_secs(config.surge_session_ttl_hours * 3600);
    let surge = SurgeAccess::connect(
        &config.surge_mode,
        &config.database_url,
        session_ttl,
        http.clone(),
    )
    .await
    .context("failed to build Surge access")?;
    let auth_setup = build_auth(&config, &surge, session_ttl).await;

    let state = AppState {
        db,
        config: config.clone(),
        ids,
        http,
        blob_store,
        workers,
        realtime: realtime::RealtimeHub::default(),
        auth: auth_setup.provider,
        surge,
    };

    // One resolver serves every mail DNS check for the life of the process.
    let dns: Arc<dyn mail_domains::Dns> = Arc::new(mail_domains::SystemDns::new());
    // The deployment-wide receiver must exist before anything replays mail:
    // legacy raw rows and the bundled Cloudflare worker both resolve to it.
    // Fatal like migrations: without it, legacy mail and the bundled worker have
    // no receiver to resolve to and inbound delivery silently stops.
    let system_receiver = receivers::ensure_system_receiver(&state, dns.as_ref())
        .await
        .context("failed to provision the system email receiver")?;
    tracing::info!(
        receiver_id = system_receiver.id,
        directory_id = %system_receiver.directory_id,
        enabled = system_receiver.enabled,
        "system email receiver provisioned"
    );

    // One job refreshes the cached Surge status and mail DNS, retries deferred
    // mail, and recovers staging for live and suspended receivers alike.
    tokio::spawn(mail_domains::run(state.clone(), dns));

    let cors_origins = config
        .cors_origins
        .iter()
        .map(|origin| origin.parse().expect("invalid CORS origin"))
        .collect::<Vec<_>>();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(cors_origins))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PATCH,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            // BrowserRouter's CSRF-guarded mutations (logout, factor management)
            // send this header; the outer CORS layer must allow it in preflights.
            axum::http::HeaderName::from_static("x-surge-csrf"),
        ])
        .allow_credentials(true);

    let app = routes::router()
        .with_state(state)
        .merge(auth_setup.surge_router)
        .layer(TraceLayer::new_for_http())
        .layer(cors);

    let addr = format!("0.0.0.0:{}", config.api_port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("failed to bind {addr}"))?;
    tracing::info!("listening on {addr}");
    // Surge's browser router keys rate limits on the peer address, and in
    // remote mode forwards it upstream as `X-Surge-Client-Ip`; neither works
    // without ConnectInfo in the request extensions.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

struct AuthSetup {
    provider: Arc<dyn surge::AuthProvider>,
    /// Browser-facing `/v1` perimeter. Every provider builds one now: embedded
    /// runs the handlers locally, remote reverse-proxies them to the upstream
    /// surge-server, and the test provider falls back to Surge's 501 stub.
    surge_router: axum::Router,
}

async fn build_auth(
    config: &Config,
    surge_access: &SurgeAccess,
    session_ttl: std::time::Duration,
) -> AuthSetup {
    match &config.surge_mode {
        #[cfg(feature = "test-provider")]
        config::SurgeMode::Test => {
            let provider = surge::test(surge::TestConfig::default())
                .expect("failed to build test auth provider");
            let surge_router =
                Arc::clone(&provider).browser_router(browser_config(config, session_ttl));

            AuthSetup {
                provider,
                surge_router,
            }
        }
        config::SurgeMode::Remote { url, service_token } => {
            let provider = surge::remote(surge::RemoteConfig {
                base_url: url.parse().expect("invalid SURGE_URL"),
                service_token: secrecy::SecretString::from(service_token.clone()),
                cache_ttl: std::time::Duration::from_secs(30),
                cache_max_entries: 10_000,
                timeout: std::time::Duration::from_secs(3),
            })
            .await
            .expect("failed to build surge remote provider");

            // Reverse proxy onto upstream's perimeter. Requires the service
            // token to carry the `browser_proxy` grant alongside `introspect`,
            // otherwise upstream rejects the `X-Surge-Client-Ip` this states
            // and rate-limits our whole user base under herald's own address.
            let surge_router =
                Arc::clone(&provider).browser_router(browser_config(config, session_ttl));

            tracing::info!("surge remote provider with proxied browser router mounted");

            AuthSetup {
                provider,
                surge_router,
            }
        }
        config::SurgeMode::Embedded { .. } => {
            // One engine serves both auth and Surge domain reads.
            let embedded = Arc::clone(
                surge_access
                    .embedded()
                    .expect("embedded mode builds an embedded provider"),
            );
            let engine = embedded.engine();

            let rate_limiter = Arc::new(surge::router::PostgresRateLimiter::new(
                engine,
                surge::router::RateLimitConfig::default(),
            ));

            // Mounting this also starts Surge's 15-minute maintenance sweep.
            let surge_router =
                Arc::clone(&embedded).browser_router(surge::router::BrowserRouterConfig {
                    rate_limiter: Some(rate_limiter),
                    return_origins: Some(config.cors_origins.clone()),
                    factor_policy: Some(surge::router::FactorPolicy::None),
                    allow_inline: Some(true),
                    ..browser_config(config, session_ttl)
                });

            tracing::info!("surge embedded provider with browser router mounted");

            AuthSetup {
                provider: embedded,
                surge_router,
            }
        }
    }
}

/// The fields every mode shares. Embedded-only knobs are left `None` here and
/// filled in by the embedded branch; `RemoteProvider` ignores them entirely.
fn browser_config(
    config: &Config,
    session_ttl: std::time::Duration,
) -> surge::router::BrowserRouterConfig {
    let auth_ui_origin = config
        .cors_origins
        .first()
        .cloned()
        .expect("CORS_ORIGIN must be set to mount the surge browser router");

    surge::router::BrowserRouterConfig {
        cookie_domain: config.surge_cookie_domain.clone(),
        session_ttl,
        auth_ui_origin,
        session_cors_origins: config.cors_origins.clone(),
        rate_limiter: None,
        return_origins: None,
        bare_identifier_directory: Some(uuid::Uuid::from_u128(1)),
        factor_policy: None,
        allow_inline: None,
        browser_public_origin: None,
        multi_account: true,
        maintenance_interval: None,
    }
}
