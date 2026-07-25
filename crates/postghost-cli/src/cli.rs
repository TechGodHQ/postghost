use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "postghost")]
#[command(version, about = "LLM-first content development platform")]
#[command(
    long_about = "PostGhost drafts, formats, schedules, and publishes content across platforms via Iris."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Server URL (default: http://localhost:8092)
    #[arg(long, global = true, env = "POSTGHOST_URL")]
    pub url: Option<String>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Start the PostGhost server
    Serve {
        /// Host to bind
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        /// Port to bind
        #[arg(long, default_value_t = 8092)]
        port: u16,
    },

    /// Create a new content draft
    Draft {
        /// Title of the draft
        #[arg(long)]
        title: String,
        /// Content body (or use --from-stdin)
        #[arg(long)]
        body: Option<String>,
        /// Read body from stdin
        #[arg(long)]
        from_stdin: bool,
    },

    /// Format content for a specific platform
    Format {
        /// Content ID
        #[arg(long)]
        id: String,
        /// Target platform
        #[arg(long)]
        platform: String,
    },

    /// Schedule content for publishing
    Schedule {
        /// Content ID
        #[arg(long)]
        id: String,
        /// Platform
        #[arg(long)]
        platform: String,
        /// ISO 8601 datetime (e.g. 2026-07-20T09:00:00Z)
        #[arg(long)]
        at: String,
    },

    /// Publish content immediately via Iris
    Publish {
        /// Content ID
        #[arg(long)]
        id: String,
    },

    /// Transition the workflow state of content
    State {
        /// Content ID
        #[arg(long)]
        id: String,
        /// Transition to apply: submit_for_review, approve, schedule, publish, archive, request_changes
        #[arg(long)]
        transition: String,
    },

    /// List all content
    List {
        /// Filter by workflow state
        #[arg(long)]
        state: Option<String>,
    },

    /// Manage agent API keys
    Key {
        #[command(subcommand)]
        command: KeyCommands,
    },

    /// Show server health and Iris connection status
    Doctor,
}

#[derive(Subcommand)]
pub enum KeyCommands {
    /// Create a new agent API key
    Create {
        /// Human-readable name for the key
        #[arg(long)]
        name: String,
    },
    /// List all agent API keys (without raw values)
    List,
    /// Revoke an agent API key by id
    Revoke {
        /// Key id
        #[arg(long)]
        id: String,
    },
}
