pub mod api;
pub mod config;
pub mod iris;
pub mod storage;

use std::net::SocketAddr;

use anyhow::Context;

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

    let state = api::AppState {
        storage,
        iris_client,
        config: config.clone(),
    };

    let app = api::build_router(state);
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("PostGhost server listening on {}", addr);
    axum::serve(listener, app).await?;

    Ok(())
}
