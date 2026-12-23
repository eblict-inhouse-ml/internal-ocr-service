//! Shared application state and the `serve` command.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Context as _;
use secrecy::ExposeSecret as _;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tokio::{
    net::TcpListener,
    sync::{broadcast, Notify, Semaphore},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    audit,
    auth::{self, login::LoginGuard, password::Passwords, ratelimit::ClientLimiters},
    config::Config,
    db,
    gateway::GatewayClient,
    http,
    jobs::{
        self, fanout,
        tracker::{Tracker, TrackerSettings},
    },
    ops, tasks, webhooks,
};

/// How long `serve` waits for the database before giving up at startup.
const STARTUP_DB_WAIT: Duration = Duration::from_secs(30);

/// Audit retention runs once a day (and at startup).
const AUDIT_RETENTION_PERIOD: Duration = Duration::from_secs(24 * 3600);

/// Expired sessions are deleted every 10 minutes.
const SESSION_PURGE_PERIOD: Duration = Duration::from_secs(600);

/// Replay nonces are swept every minute.
const NONCE_SWEEP_PERIOD: Duration = Duration::from_secs(60);

/// Job retention also runs once a day (and at startup).
const JOB_RETENTION_PERIOD: Duration = Duration::from_secs(24 * 3600);

/// How long shutdown waits for the tracker to release its leases.
const TRACKER_STOP_WAIT: Duration = Duration::from_secs(10);

/// State shared by every request handler.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: PgPool,
    /// The only holder of the gateway credentials (design D1).
    pub gateway: Arc<GatewayClient>,
    /// Bounds buffered uploads to `OCR_MAX_CONCURRENT_UPLOADS` (design D4/D7).
    pub upload_slots: Arc<Semaphore>,
    /// Signalled when a job starts tracking, so the tracker claims it at once.
    pub tracker_wake: Arc<Notify>,
    /// IDs of changed jobs, fed by this instance's `LISTEN` connection.
    pub job_updates: broadcast::Sender<Uuid>,
    /// Per-machine-client request budgets (design D14).
    pub client_limits: Arc<ClientLimiters>,
    pub passwords: Arc<Passwords>,
    pub login_guard: Arc<LoginGuard>,
    /// Signalled when the receiver stores a new webhook event.
    pub webhook_wake: Arc<Notify>,
    /// The latest webhook-delivery listing (admin view).
    pub webhook_deliveries: webhooks::monitor::Cache,
}

impl AppState {
    pub fn new(config: Arc<Config>, db: PgPool) -> anyhow::Result<Self> {
        let gateway = GatewayClient::new(&config.gateway).context("cannot build gateway client")?;
        let slots = usize::try_from(config.limits.max_concurrent_uploads).unwrap_or(usize::MAX);
        Ok(Self {
            gateway: Arc::new(gateway),
            upload_slots: Arc::new(Semaphore::new(slots)),
            tracker_wake: Arc::new(Notify::new()),
            job_updates: fanout::channel(),
            client_limits: Arc::default(),
            passwords: Arc::new(Passwords::new(&config.password)?),
            login_guard: Arc::default(),
            webhook_wake: Arc::new(Notify::new()),
            webhook_deliveries: Arc::default(),
            config,
            db,
        })
    }

    /// Replaces the gateway client (tests point it at the fake gateway).
    pub fn with_gateway(mut self, gateway: GatewayClient) -> Self {
        self.gateway = Arc::new(gateway);
        self
    }
}

/// Lazily connected pool: startup does not wait for the database, and
/// `/readyz` reports when it is unreachable.
pub fn db_pool(config: &Config) -> anyhow::Result<PgPool> {
    pool_for(&config.database.url, config.database.max_connections)
}

/// A lazily connected pool for `url`.
pub fn pool_for(url: &secrecy::SecretString, max_connections: u32) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy(url.expose_secret())
        .context("DATABASE_URL: cannot build connection pool")
}

/// Runs the API and metrics listeners until SIGTERM or Ctrl-C.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    let config = Arc::new(config);
    let metrics = ops::metrics::install();
    ops::metrics::spawn_upkeep(metrics.clone());

    let db = db_pool(&config)?;
    db::wait_until_reachable(&db, STARTUP_DB_WAIT).await?;
    db::prepare(&db, config.database.auto_migrate).await?;
    let state = AppState::new(config.clone(), db)?;
    let shutdown = CancellationToken::new();
    let tracker = spawn_background_tasks(&state, &shutdown);
    let _listener = fanout::start_listener(
        state.db.clone(),
        state.job_updates.clone(),
        shutdown.clone(),
    )
    .await;
    let api = http::router(state);

    let api_listener = TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("BIND_ADDR: cannot listen on {}", config.bind_addr))?;
    let metrics_listener = TcpListener::bind(config.metrics_bind_addr)
        .await
        .with_context(|| {
            format!(
                "METRICS_BIND_ADDR: cannot listen on {}",
                config.metrics_bind_addr
            )
        })?;
    if config.gateway.base_url.scheme() == "http" {
        tracing::warn!(
            "OCR_GATEWAY_ALLOW_INSECURE is on: gateway calls use plain HTTP, so documents, \
             results, the API key, and any Basic auth password cross the network unencrypted"
        );
    }
    tracing::info!(api = %config.bind_addr, metrics = %config.metrics_bind_addr, "listening");

    tokio::spawn(wait_for_signal(shutdown.clone()));

    let api_server = axum::serve(
        api_listener,
        api.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned());
    let metrics_server = axum::serve(metrics_listener, ops::metrics::router(metrics))
        .with_graceful_shutdown(shutdown.clone().cancelled_owned());

    let served = tokio::try_join!(
        async { api_server.await.context("API listener failed") },
        async { metrics_server.await.context("metrics listener failed") },
    );
    shutdown.cancel();
    // Let the tracker free its leases so another instance resumes at once.
    if tokio::time::timeout(TRACKER_STOP_WAIT, tracker)
        .await
        .is_err()
    {
        tracing::warn!("tracker did not stop in time; its leases will expire");
    }
    served?;
    tracing::info!("shut down");
    Ok(())
}

/// Starts the background tasks; returns the tracker's handle.
fn spawn_background_tasks(state: &AppState, shutdown: &CancellationToken) -> JoinHandle<()> {
    let db = state.db.clone();
    let days = state.config.retention.audit_retention_days;
    tasks::spawn_periodic(
        "audit-retention",
        AUDIT_RETENTION_PERIOD,
        shutdown.clone(),
        move || {
            let db = db.clone();
            async move {
                let removed = audit::purge_expired(&db, days).await?;
                tracing::info!(removed, retention_days = days, "audit retention ran");
                Ok(())
            }
        },
    );
    let db = state.db.clone();
    tasks::spawn_periodic(
        "nonce-sweep",
        NONCE_SWEEP_PERIOD,
        shutdown.clone(),
        move || {
            let db = db.clone();
            async move {
                let removed = auth::machine::sweep_nonces(&db).await?;
                tracing::debug!(removed, "expired nonces swept");
                Ok(())
            }
        },
    );
    let (db, cfg) = (state.db.clone(), state.config.session.clone());
    tasks::spawn_periodic(
        "session-purge",
        SESSION_PURGE_PERIOD,
        shutdown.clone(),
        move || {
            let (db, cfg) = (db.clone(), cfg.clone());
            async move {
                let removed = auth::session::purge_expired(&db, &cfg).await?;
                tracing::debug!(removed, "expired sessions purged");
                Ok(())
            }
        },
    );
    let db = state.db.clone();
    let days = state.config.retention.job_retention_days;
    tasks::spawn_periodic(
        "job-retention",
        JOB_RETENTION_PERIOD,
        shutdown.clone(),
        move || {
            let db = db.clone();
            async move {
                let removed = jobs::repo::purge_finished(&db, days).await?;
                tracing::info!(removed, retention_days = days, "job retention ran");
                Ok(())
            }
        },
    );
    if state.config.webhook.enabled {
        webhooks::processor::spawn(state.clone(), shutdown.clone());
        webhooks::monitor::spawn(state.clone(), shutdown.clone());
    }
    let settings = TrackerSettings::from_config(&state.config);
    Tracker::new(state.clone(), settings).spawn(shutdown.clone())
}

async fn wait_for_signal(token: CancellationToken) {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutdown signal received");
    token.cancel();
}
