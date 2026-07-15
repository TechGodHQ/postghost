pub mod api;
pub mod config;
pub mod iris;
pub mod storage;

use std::net::SocketAddr;

pub async fn run(config: config::ServerConfig) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let iris_client = iris::IrisClient::new(config.iris_url.clone());
    let state = api::AppState {
        iris_client,
        config: config.clone(),
    };

    let app = api::build_router(state);
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;

    tracing::info!("PostGhost server listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}
