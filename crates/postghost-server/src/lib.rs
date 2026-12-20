pub mod agent_api;
pub mod api;
pub mod auth;
pub mod config;
pub mod format;
pub mod iris;
pub mod mcp;
pub mod scheduler;
pub mod storage;

use std::net::SocketAddr;

use anyhow::Context;
use tokio::sync::watch;

pub async fn run(config: config::ServerConfig) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let storage = storage::SqliteStorage::new(&config.database_url)
        .context("Failed to initialize database")?;
    let iris_client = iris::IrisClient::new(config.iris_url.clone());

    tracing::info!(
        "PostGhost server starting — {}:{}, Iris: {}, DB: {}",
        config.host,
        config.port,
        config.iris_url,
        config.database_url
    );

    let state = std::sync::Arc::new(api::AppState {
        storage,
        iris_client,
        config: config.clone(),
    });

    // Shutdown signal — a watch channel the scheduler monitors. axum's graceful
    // shutdown drives it via the `with_graceful_shutdown` closure below.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Bind the listener BEFORE spawning the scheduler, so a port-in-use failure
    // returns early without leaking a detached polling task.
    let app = api::build_router_from_arc(state.clone())?;
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("PostGhost server listening on {}", addr);

    // Spawn the background scheduler now that the listener is bound.
    let sched = tokio::spawn(scheduler::run(state.clone(), shutdown_rx));

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            // Wait for SIGINT (Ctrl+C) OR SIGTERM — either signals shutdown.
            wait_for_shutdown_signal().await;
            tracing::info!("shutdown signal received — stopping scheduler");
            let _ = shutdown_tx.send(true);
        })
        .await?;

    // After axum returns, wait for the scheduler task to finish so we don't
    // exit mid-publish. Bound by a timeout so a hung Iris call can't pin the
    // process forever.
    match tokio::time::timeout(std::time::Duration::from_secs(10), sched).await {
        Ok(Ok(())) => tracing::info!("scheduler stopped cleanly"),
        Ok(Err(e)) => tracing::error!("scheduler task error: {e:#}"),
        Err(_) => tracing::warn!("scheduler did not stop within 10s — exiting anyway"),
    }
    Ok(())
}

/// Wait for either SIGINT (Ctrl+C) or SIGTERM.
///
/// `tokio::signal::ctrl_c()` only catches SIGINT. Production shutdown paths
/// (docker stop, systemd, k8s) send SIGTERM, so we must handle both.
#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};

    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");

    tokio::select! {
        _ = term.recv() => tracing::info!("received SIGTERM"),
        _ = int.recv() => tracing::info!("received SIGINT"),
    }
}

/// Non-Unix fallback (Windows) — only SIGINT is available.
#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("received interrupt signal");
}
