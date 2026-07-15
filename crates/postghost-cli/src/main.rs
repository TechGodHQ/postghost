use anyhow::Result;
use clap::Parser;

mod cli;

use cli::{Cli, Commands};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Cli::parse();

    match args.command {
        Commands::Serve { host, port } => {
            let mut config = postghost_server::config::ServerConfig::load()?;
            config.host = host;
            config.port = port;
            postghost_server::run(config).await?;
        }
        Commands::Draft {
            title,
            body,
            from_stdin,
        } => {
            let content_body = if from_stdin {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                body.unwrap_or_default()
            };
            println!("Draft: {} — {} chars", title, content_body.len());
        }
        Commands::Format { id, platform } => {
            println!("Formatting {} for {}", id, platform);
        }
        Commands::Schedule { id, platform, at } => {
            println!("Scheduling {} → {} at {}", id, platform, at);
        }
        Commands::Publish { id } => {
            let url = args.url.as_deref().unwrap_or("http://localhost:8092");
            println!("Publishing {} via {}", id, url);
            // TODO: call server API
        }
        Commands::List { state } => {
            let filter = state.unwrap_or_else(|| "all".to_string());
            println!("Content list (filter: {})", filter);
        }
        Commands::Doctor => {
            println!(
                "postghost {} — checking server...",
                env!("CARGO_PKG_VERSION")
            );
            let url = args.url.as_deref().unwrap_or("http://localhost:8092");
            match reqwest::get(format!("{}/health", url)).await {
                Ok(resp) if resp.status().is_success() => {
                    let body: serde_json::Value = resp.json().await?;
                    println!("Server: OK");
                    println!("Response: {}", serde_json::to_string_pretty(&body)?);
                }
                Ok(resp) => {
                    println!("Server: unhealthy (HTTP {})", resp.status());
                }
                Err(e) => {
                    println!("Server: unreachable — {}", e);
                    println!("Start with: postghost serve");
                }
            }
        }
    }

    Ok(())
}
