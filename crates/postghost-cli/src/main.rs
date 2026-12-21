use anyhow::Result;
use clap::Parser;
use serde_json::json;

mod cli;

use cli::{Cli, Commands};

fn server_url(args: &Cli) -> String {
    args.url
        .as_deref()
        .unwrap_or("http://localhost:8092")
        .trim_end_matches('/')
        .to_string()
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Cli::parse();

    // `postghost-server` installs its own subscriber when serving; installing
    // one here too would panic on the double global default.
    if !matches!(&args.command, Commands::Serve { .. }) {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
            )
            .init();
    }

    let base = server_url(&args);
    let client = reqwest::Client::new();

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
            let resp = client
                .post(format!("{}/api/v1/content", base))
                .json(&json!({
                    "title": title,
                    "body": content_body,
                }))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                println!("Created content: {}", serde_json::to_string_pretty(&body)?);
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::Format { id, platform } => {
            let resp = client
                .post(format!("{}/api/v1/content/{}/format", base, id))
                .json(&json!({
                    "platform": platform,
                    "include_hashtags": true,
                    "include_call_to_action": false,
                }))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                println!("Variant: {}", serde_json::to_string_pretty(&body)?);
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::Schedule { id, platform, at } => {
            let resp = client
                .post(format!("{}/api/v1/schedule", base))
                .json(&json!({
                    "content_id": id,
                    "platform": platform,
                    "scheduled_for": at,
                }))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                println!("Scheduled: {}", serde_json::to_string_pretty(&body)?);
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::Publish { id } => {
            let resp = client
                .post(format!("{}/api/v1/publish/{}", base, id))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                println!("Published: {}", serde_json::to_string_pretty(&body)?);
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::State { id, transition } => {
            let resp = client
                .patch(format!("{}/api/v1/content/{}/state", base, id))
                .json(&json!({ "transition": transition }))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                println!(
                    "State transitioned: {}",
                    serde_json::to_string_pretty(&body)?
                );
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::List { state: _ } => {
            let resp = client
                .get(format!("{}/api/v1/content", base))
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                if let Some(items) = body.get("content").and_then(|c| c.as_array()) {
                    if items.is_empty() {
                        println!("No content yet.");
                    } else {
                        for item in items {
                            println!(
                                "{}  {}  [{}]",
                                item.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                                item.get("title").and_then(|v| v.as_str()).unwrap_or("?"),
                                item.get("workflow_state")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("?"),
                            );
                        }
                    }
                }
            } else {
                eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
            }
        }

        Commands::Doctor => {
            println!(
                "postghost {} — checking server...",
                env!("CARGO_PKG_VERSION")
            );
            match client.get(format!("{}/health", base)).send().await {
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

        Commands::Key { command } => match command {
            cli::KeyCommands::Create { name } => {
                let resp = client
                    .post(format!("{}/api/v1/keys", base))
                    .json(&json!({ "name": name }))
                    .send()
                    .await?;
                if resp.status().is_success() {
                    let body: serde_json::Value = resp.json().await?;
                    // Surface the raw key prominently — it's only returned once.
                    if let Some(key) = body.get("key").and_then(|v| v.as_str()) {
                        println!("API key created. Store this securely — it won't be shown again:");
                        println!("  {}", key);
                        println!();
                        println!(
                            "id:         {}",
                            body.get("id").and_then(|v| v.as_str()).unwrap_or("?")
                        );
                        println!(
                            "name:       {}",
                            body.get("name").and_then(|v| v.as_str()).unwrap_or("?")
                        );
                        println!(
                            "created_at: {}",
                            body.get("created_at")
                                .and_then(|v| v.as_str())
                                .unwrap_or("?")
                        );
                    } else {
                        println!("{}", serde_json::to_string_pretty(&body)?);
                    }
                } else {
                    eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
                }
            }
            cli::KeyCommands::List => {
                let resp = client.get(format!("{}/api/v1/keys", base)).send().await?;
                if resp.status().is_success() {
                    let body: serde_json::Value = resp.json().await?;
                    if let Some(keys) = body.get("keys").and_then(|k| k.as_array()) {
                        if keys.is_empty() {
                            println!("No agent keys.");
                        } else {
                            for k in keys {
                                println!(
                                    "{}  {}  created={}  last_used={}",
                                    k.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                                    k.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                                    k.get("created_at").and_then(|v| v.as_str()).unwrap_or("?"),
                                    k.get("last_used_at")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("never"),
                                );
                            }
                        }
                    }
                } else {
                    eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
                }
            }
            cli::KeyCommands::Revoke { id } => {
                let resp = client
                    .delete(format!("{}/api/v1/keys/{}", base, id))
                    .send()
                    .await?;
                if resp.status() == reqwest::StatusCode::NO_CONTENT {
                    println!("Key {} revoked.", id);
                } else if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    eprintln!("Key {} not found.", id);
                } else {
                    eprintln!("Error: HTTP {} — {}", resp.status(), resp.text().await?);
                }
            }
        },
    }

    Ok(())
}
