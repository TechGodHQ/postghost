use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// Iris HTTP API URL — PostGhost sends content via Iris for publishing.
    pub iris_url: String,
    /// Database path for local storage (SQLite or similar).
    pub database_url: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8092,
            iris_url: "http://localhost:8090".to_string(),
            database_url: "postghost.db".to_string(),
        }
    }
}

impl ServerConfig {
    /// Load config from file (YAML/TOML) with env var overrides.
    pub fn load() -> anyhow::Result<Self> {
        let config = config::Config::builder()
            .add_source(config::File::with_name("config/postghost").required(false))
            .add_source(
                config::Environment::with_prefix("POSTGHOST")
                    .separator("__")
                    .try_parsing(true),
            )
            .build()?;

        config.try_deserialize().or_else(|_| Ok(Self::default()))
    }
}
