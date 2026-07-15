use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type ContentId = Uuid;

/// The canonical content unit — independent of any platform.
/// One piece of content can be formatted for multiple platforms.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Content {
    pub id: ContentId,
    pub title: String,
    pub body: String,
    pub format: ContentFormat,
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Platform-specific variants derived from this content.
    pub variants: Vec<PlatformVariant>,
}

/// The source format of the content before platform formatting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    /// Raw text or markdown
    Markdown,
    /// Structured outline (title + sections)
    Outline,
    /// Rich text with formatting metadata
    RichText,
}

/// A platform-specific rendering of the content.
/// e.g. a Twitter thread, a LinkedIn post, an Instagram caption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformVariant {
    pub platform: crate::platform::Platform,
    pub formatted_text: String,
    /// Platform-specific metadata (e.g. image references, thread splits)
    pub metadata: serde_json::Value,
    pub formatted_at: DateTime<Utc>,
}

/// A draft is content in progress — not yet scheduled or published.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Draft {
    pub content: Content,
    pub state: crate::workflow::WorkflowState,
}
