use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type ScheduleId = Uuid;

/// When and where content should be published.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub id: ScheduleId,
    pub content_id: crate::content::ContentId,
    pub platform: crate::platform::Platform,
    pub scheduled_for: DateTime<Utc>,
    pub status: ScheduleStatus,
    pub created_at: DateTime<Utc>,
}

/// Lifecycle of a scheduled publication.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    /// Waiting for the scheduled time
    Pending,
    /// Being processed / sent via Iris
    InProgress,
    /// Successfully published
    Published,
    /// Failed to publish — see logs
    Failed,
    /// Cancelled before publishing
    Cancelled,
}
