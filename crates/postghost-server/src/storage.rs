use std::sync::Mutex;

use anyhow::{Context, Result};
use chrono::Utc;
use postghost::{
    Content, ContentFormat, ContentId, Platform, PlatformVariant, Schedule, ScheduleId,
    ScheduleStatus, WorkflowState,
};
use rusqlite::Connection;
use uuid::Uuid;

pub struct SqliteStorage {
    conn: Mutex<Connection>,
}

impl SqliteStorage {
    pub fn new(database_url: &str) -> Result<Self> {
        let conn = Connection::open(database_url)
            .with_context(|| format!("Failed to open database: {}", database_url))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS content (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                format TEXT NOT NULL DEFAULT 'markdown',
                tags TEXT NOT NULL DEFAULT '[]',
                workflow_state TEXT NOT NULL DEFAULT 'draft',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS content_variants (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_id TEXT NOT NULL REFERENCES content(id),
                platform TEXT NOT NULL,
                formatted_text TEXT NOT NULL,
                metadata TEXT NOT NULL DEFAULT '{}',
                formatted_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS schedules (
                id TEXT PRIMARY KEY,
                content_id TEXT NOT NULL REFERENCES content(id),
                platform TEXT NOT NULL,
                scheduled_for TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at TEXT NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    pub fn save_content(&self, content: &Content) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO content (id, title, body, format, tags, workflow_state, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                content.id.to_string(),
                content.title,
                content.body,
                serde_json::to_string(&content.format)?,
                serde_json::to_string(&content.tags)?,
                serde_json::to_string(&content.variants.first().map(|v| WorkflowState::Draft).unwrap_or_default())?,
                content.created_at.to_rfc3339(),
                content.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_content(&self, id: ContentId) -> Result<Option<Content>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, title, body, format, tags, created_at, updated_at FROM content WHERE id = ?1")?;
        let mut rows = stmt.query([id.to_string()])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Content {
                id: Uuid::parse_str(row.get::<_, String>(0)?.as_str())?,
                title: row.get(1)?,
                body: row.get(2)?,
                format: serde_json::from_str(&row.get::<_, String>(3)?)?,
                tags: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                created_at: chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(5)?)?.with_timezone(&Utc),
                updated_at: chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(6)?)?.with_timezone(&Utc),
                variants: vec![],
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_content(&self) -> Result<Vec<ContentSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, title, format, workflow_state, created_at, updated_at FROM content ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |row| {
            Ok(ContentSummary {
                id: row.get::<_, String>(0)?,
                title: row.get(1)?,
                format: row.get(2)?,
                workflow_state: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn delete_content(&self, id: ContentId) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM content WHERE id = ?1", [id.to_string()])?;
        Ok(())
    }

    pub fn add_variant(&self, content_id: ContentId, variant: &PlatformVariant) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO content_variants (content_id, platform, formatted_text, metadata, formatted_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                content_id.to_string(),
                serde_json::to_string(&variant.platform)?,
                variant.formatted_text,
                variant.metadata.to_string(),
                variant.formatted_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn save_schedule(&self, schedule: &Schedule) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO schedules (id, content_id, platform, scheduled_for, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                schedule.id.to_string(),
                schedule.content_id.to_string(),
                serde_json::to_string(&schedule.platform)?,
                schedule.scheduled_for.to_rfc3339(),
                serde_json::to_string(&schedule.status)?,
                schedule.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_pending_schedules(&self) -> Result<Vec<ScheduleRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, content_id, platform, scheduled_for, status, created_at FROM schedules WHERE status = 'pending' ORDER BY scheduled_for ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(ScheduleRow {
                id: row.get(0)?,
                content_id: row.get(1)?,
                platform: row.get(2)?,
                scheduled_for: row.get(3)?,
                status: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ContentSummary {
    pub id: String,
    pub title: String,
    pub format: String,
    pub workflow_state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScheduleRow {
    pub id: String,
    pub content_id: String,
    pub platform: String,
    pub scheduled_for: String,
    pub status: String,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_save_and_get_content() {
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content = Content {
            id: Uuid::new_v4(),
            title: "Test Post".to_string(),
            body: "Hello world".to_string(),
            format: ContentFormat::Markdown,
            tags: vec!["test".to_string()],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();
        let retrieved = storage.get_content(content.id).unwrap();
        assert!(retrieved.is_some());
        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.title, "Test Post");
        assert_eq!(retrieved.body, "Hello world");
    }

    #[test]
    fn test_list_content() {
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        for i in 0..3 {
            let content = Content {
                id: Uuid::new_v4(),
                title: format!("Post {}", i),
                body: "body".to_string(),
                format: ContentFormat::Markdown,
                tags: vec![],
                created_at: now,
                updated_at: now,
                variants: vec![],
            };
            storage.save_content(&content).unwrap();
        }
        let list = storage.list_content().unwrap();
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn test_schedule_lifecycle() {
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content_id = Uuid::new_v4();

        let content = Content {
            id: content_id,
            title: "Scheduled Post".to_string(),
            body: "content".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        let schedule = Schedule {
            id: Uuid::new_v4(),
            content_id,
            platform: Platform::Twitter,
            scheduled_for: now + chrono::Duration::hours(1),
            status: ScheduleStatus::Pending,
            created_at: now,
        };
        storage.save_schedule(&schedule).unwrap();

        let pending = storage.list_pending_schedules().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].content_id, content_id.to_string());
    }
}
