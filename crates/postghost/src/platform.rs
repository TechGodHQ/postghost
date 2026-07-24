use serde::{Deserialize, Serialize};

/// Platforms PostGhost can format and publish content to.
/// Transport is handled by Iris — PostGhost formats and sends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    /// Twitter/X — threads and single posts
    #[default]
    Twitter,
    /// LinkedIn — professional posts and articles
    LinkedIn,
    /// Instagram — captions, stories, reels descriptions
    Instagram,
    /// Blog (self-hosted or external)
    Blog,
    /// Generic — any platform Iris supports
    Other(String),
}

impl Platform {
    /// Character/payload limits per platform.
    pub fn char_limit(&self) -> Option<usize> {
        match self {
            Platform::Twitter => Some(280),
            Platform::Instagram => Some(2200),
            Platform::LinkedIn => Some(3000),
            Platform::Blog => None,
            Platform::Other(_) => None,
        }
    }

    /// Whether this platform supports multi-part content (threads).
    pub fn supports_threads(&self) -> bool {
        matches!(self, Platform::Twitter | Platform::Other(_))
    }

    /// Canonical string key for database storage.
    /// Unit variants use their serde name (e.g. `"twitter"`).
    /// `Other` uses `"other:<value>"` so the payload survives round-trip.
    pub fn to_db_key(&self) -> String {
        match self {
            Platform::Twitter => "twitter".to_string(),
            Platform::LinkedIn => "linked_in".to_string(),
            Platform::Instagram => "instagram".to_string(),
            Platform::Blog => "blog".to_string(),
            Platform::Other(name) => format!("other:{}", name),
        }
    }

    /// Parse a database key back into a Platform.
    pub fn from_db_key(s: &str) -> Self {
        match s {
            "twitter" => Platform::Twitter,
            "linked_in" => Platform::LinkedIn,
            "instagram" => Platform::Instagram,
            "blog" => Platform::Blog,
            other => {
                if let Some(name) = other.strip_prefix("other:") {
                    Platform::Other(name.to_string())
                } else {
                    Platform::Other(other.to_string())
                }
            }
        }
    }
}

/// Specification for how content should be formatted for a platform.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformSpec {
    pub platform: Platform,
    pub tone: Option<String>,
    pub max_length: Option<usize>,
    pub include_hashtags: bool,
    pub include_call_to_action: bool,
}

impl Default for PlatformSpec {
    fn default() -> Self {
        Self {
            platform: Platform::Twitter,
            tone: None,
            max_length: None,
            include_hashtags: true,
            include_call_to_action: false,
        }
    }
}
