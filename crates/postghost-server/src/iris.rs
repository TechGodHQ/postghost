use anyhow::Result;
use serde_json::Value;

/// HTTP client for the Iris messaging API.
/// PostGhost calls Iris to publish content to platforms.
pub struct IrisClient {
    base_url: String,
    client: reqwest::Client,
}

impl IrisClient {
    pub fn new(base_url: String) -> Self {
        Self {
            base_url,
            client: reqwest::Client::new(),
        }
    }

    /// Send a message through Iris to a platform.
    pub async fn send_message(&self, conversation_id: &str, body: &str) -> Result<Value> {
        let url = format!("{}/api/v1/messages", self.base_url);
        let payload = serde_json::json!({
            "conversation_id": conversation_id,
            "body": body,
        });
        let resp = self.client.post(&url).json(&payload).send().await?;
        let result: Value = resp.json().await?;
        Ok(result)
    }

    /// List available platforms/conversations from Iris.
    pub async fn list_conversations(&self) -> Result<Value> {
        let url = format!("{}/api/v1/conversations", self.base_url);
        let resp = self.client.get(&url).send().await?;
        let result: Value = resp.json().await?;
        Ok(result)
    }

    /// Health check against Iris.
    pub async fn health(&self) -> Result<bool> {
        let url = format!("{}/health", self.base_url);
        let resp = self.client.get(&url).send().await?;
        Ok(resp.status().is_success())
    }
}
