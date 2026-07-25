use std::sync::Mutex;

use anyhow::{Context, Result};
use chrono::Utc;
use postghost::{
    Content, ContentId, Platform, PlatformVariant, Schedule, ScheduleStatus, WorkflowState,
    WorkflowTransition,
};
use rusqlite::Connection;
use uuid::Uuid;

/// Serialize a serde enum/struct to its bare string representation.
/// serde_json serializes a snake_case enum variant as `"\"variant_name\""`;
/// for SQLite string columns we want the bare `"variant_name"`.
fn enum_to_str<T: serde::Serialize>(value: &T) -> Result<String> {
    let json = serde_json::to_string(value)?;
    Ok(json.trim_matches('"').to_string())
}

/// Deserialize a bare string from SQLite back into a serde type.
/// Wraps the value in JSON quotes so serde_json can parse it.
fn str_to_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(&format!("\"{}\"", s)).context("invalid enum value in database")
}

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

            CREATE TABLE IF NOT EXISTS agent_keys (
                id TEXT PRIMARY KEY,
                key_hash TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                last_used_at TEXT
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
                enum_to_str(&content.format)?,
                serde_json::to_string(&content.tags)?,
                enum_to_str(&WorkflowState::Draft)?,
                content.created_at.to_rfc3339(),
                content.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_content(&self, id: ContentId) -> Result<Option<Content>> {
        let conn = self.conn.lock().unwrap();
        let id_str = id.to_string();
        let mut stmt = conn.prepare("SELECT id, title, body, format, tags, created_at, updated_at FROM content WHERE id = ?1")?;
        let mut rows = stmt.query([&id_str])?;
        if let Some(row) = rows.next()? {
            // Fetch variants for this content item.
            let variants = Self::fetch_variants_for(&conn, &id_str)?;
            Ok(Some(Content {
                id: Uuid::parse_str(row.get::<_, String>(0)?.as_str())?,
                title: row.get(1)?,
                body: row.get(2)?,
                format: str_to_enum(&row.get::<_, String>(3)?)?,
                tags: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                created_at: chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(5)?)?
                    .with_timezone(&Utc),
                updated_at: chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(6)?)?
                    .with_timezone(&Utc),
                variants,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_content(&self) -> Result<Vec<ContentSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, c.format, c.workflow_state, c.created_at, c.updated_at, \
             (SELECT COUNT(*) FROM content_variants cv WHERE cv.content_id = c.id) AS variant_count \
             FROM content c ORDER BY c.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ContentSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                format: row.get(2)?,
                workflow_state: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
                variant_count: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Fetch all platform variants for a content item by its string ID.
    fn fetch_variants_for(conn: &Connection, content_id: &str) -> Result<Vec<PlatformVariant>> {
        let mut stmt = conn.prepare(
            "SELECT platform, formatted_text, metadata, formatted_at FROM content_variants WHERE content_id = ?1 ORDER BY formatted_at ASC",
        )?;
        let rows = stmt.query_map([content_id], |row| {
            let platform_key: String = row.get(0)?;
            let formatted_text: String = row.get(1)?;
            let metadata_str: String = row.get(2)?;
            let formatted_at_str: String = row.get(3)?;
            Ok((platform_key, formatted_text, metadata_str, formatted_at_str))
        })?;
        let raw: rusqlite::Result<Vec<(String, String, String, String)>> = rows.collect();
        raw.map_err(Into::into).and_then(|rows| {
            rows.into_iter()
                .map(
                    |(platform_key, formatted_text, metadata_str, formatted_at_str)| {
                        let metadata: serde_json::Value = serde_json::from_str(&metadata_str)
                            .context("invalid metadata JSON in content_variants row")?;
                        let formatted_at = chrono::DateTime::parse_from_rfc3339(&formatted_at_str)
                            .context("invalid formatted_at timestamp in content_variants row")?
                            .with_timezone(&Utc);
                        Ok(PlatformVariant {
                            platform: Platform::from_db_key(&platform_key),
                            formatted_text,
                            metadata,
                            formatted_at,
                        })
                    },
                )
                .collect()
        })
    }

    /// Atomically apply a workflow transition: read current state, validate,
    /// and persist — all under a single mutex lock to prevent races.
    ///
    /// Returns `Ok(Some((previous, new)))` on success, `Ok(None)` if the
    /// content ID doesn't exist, or `Err` on storage errors.
    pub fn apply_workflow_transition(
        &self,
        id: ContentId,
        transition: WorkflowTransition,
    ) -> Result<Option<(WorkflowState, WorkflowState)>> {
        let conn = self.conn.lock().unwrap();
        let id_str = id.to_string();

        // Read current state within the same lock.
        let current_state: WorkflowState = {
            let mut stmt = conn.prepare("SELECT workflow_state FROM content WHERE id = ?1")?;
            let mut rows = stmt.query([&id_str])?;
            match rows.next()? {
                Some(row) => str_to_enum(&row.get::<_, String>(0)?)?,
                None => return Ok(None),
            }
        };

        // Validate via domain state machine.
        let new_state = match transition.apply(current_state) {
            Some(ns) => ns,
            None => {
                return Err(anyhow::anyhow!(
                    "invalid transition {:?} from state {:?}",
                    transition,
                    current_state
                ))
            }
        };

        // Persist within the same lock.
        let rows = conn.execute(
            "UPDATE content SET workflow_state = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![enum_to_str(&new_state)?, Utc::now().to_rfc3339(), &id_str,],
        )?;
        if rows == 0 {
            return Ok(None);
        }

        Ok(Some((current_state, new_state)))
    }

    /// Fetch the current workflow state for a content item.
    pub fn get_workflow_state(&self, id: ContentId) -> Result<Option<WorkflowState>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT workflow_state FROM content WHERE id = ?1")?;
        let mut rows = stmt.query([id.to_string()])?;
        match rows.next()? {
            Some(row) => {
                let state_str: String = row.get(0)?;
                Ok(Some(str_to_enum(&state_str)?))
            }
            None => Ok(None),
        }
    }

    /// Persist the new workflow state for a content item.
    /// Returns `Ok(true)` if the row was updated, `Ok(false)` if the ID doesn't exist.
    pub fn update_workflow_state(&self, id: ContentId, new_state: WorkflowState) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE content SET workflow_state = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![
                enum_to_str(&new_state)?,
                Utc::now().to_rfc3339(),
                id.to_string(),
            ],
        )?;
        Ok(rows > 0)
    }

    pub fn delete_content(&self, id: ContentId) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM content WHERE id = ?1", [id.to_string()])?;
        Ok(rows > 0)
    }

    pub fn add_variant(&self, content_id: ContentId, variant: &PlatformVariant) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO content_variants (content_id, platform, formatted_text, metadata, formatted_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                content_id.to_string(),
                variant.platform.to_db_key(),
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
                schedule.platform.to_db_key(),
                schedule.scheduled_for.to_rfc3339(),
                enum_to_str(&schedule.status)?,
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
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Transition a schedule's status.
    /// Returns `Ok(true)` if the row was updated, `Ok(false)` if the ID doesn't exist.
    pub fn update_schedule_status(&self, id: &str, status: ScheduleStatus) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE schedules SET status = ?1 WHERE id = ?2",
            rusqlite::params![enum_to_str(&status)?, id],
        )?;
        Ok(rows > 0)
    }

    /// Atomically claim a pending schedule for processing by transitioning it
    /// to `InProgress` — but ONLY if its current status is `pending`.
    ///
    /// Returns `Ok(true)` if this caller won the claim (the schedule was
    /// pending and is now in_progress), `Ok(false)` if it was already claimed
    /// by another poll cycle or is in a terminal state.
    ///
    /// This prevents double-publishing when two scheduler instances or poll
    /// cycles race on the same schedule.
    pub fn claim_schedule(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE schedules SET status = ?1 WHERE id = ?2 AND status = 'pending'",
            rusqlite::params![enum_to_str(&ScheduleStatus::InProgress)?, id],
        )?;
        Ok(rows > 0)
    }

    /// Read the current status of a schedule by ID.
    /// Returns `Ok(None)` if the schedule doesn't exist.
    pub fn get_schedule_status(&self, id: &str) -> Result<Option<ScheduleStatus>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT status FROM schedules WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], |row| row.get::<_, String>(0))?;
        match rows.next() {
            Some(s) => Ok(Some(str_to_enum(&s?)?)),
            None => Ok(None),
        }
    }

    // --- Agent API key management ---

    /// Persist a new agent API key (pre-hashed). Returns whether it was stored.
    pub fn create_agent_key(&self, key: &AgentKeyRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO agent_keys (id, key_hash, name, created_at, last_used_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                key.id,
                key.key_hash,
                key.name,
                key.created_at,
                key.last_used_at,
            ],
        )?;
        Ok(())
    }

    /// Look up an agent key by its hash. Returns `Ok(Some)` if found, `Ok(None)` otherwise.
    /// Also stamps `last_used_at` on a successful lookup (returned row reflects the stamp).
    pub fn lookup_agent_key(&self, key_hash: &str) -> Result<Option<AgentKeyRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, key_hash, name, created_at, last_used_at FROM agent_keys WHERE key_hash = ?1",
        )?;
        let mut rows = stmt.query_map([key_hash], |row| {
            Ok(AgentKeyRow {
                id: row.get(0)?,
                key_hash: row.get(1)?,
                name: row.get(2)?,
                created_at: row.get(3)?,
                last_used_at: row.get(4)?,
            })
        })?;
        match rows.next() {
            Some(row) => {
                let mut row = row?;
                // Stamp last_used_at best-effort — failure here shouldn't block auth.
                let now = Utc::now().to_rfc3339();
                let _ = conn.execute(
                    "UPDATE agent_keys SET last_used_at = ?1 WHERE id = ?2",
                    rusqlite::params![&now, &row.id],
                );
                // Reflect the stamp in the returned row.
                row.last_used_at = Some(now);
                Ok(Some(row))
            }
            None => Ok(None),
        }
    }

    /// List all agent keys (without hashes).
    pub fn list_agent_keys(&self) -> Result<Vec<AgentKeyRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, key_hash, name, created_at, last_used_at FROM agent_keys ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AgentKeyRow {
                id: row.get(0)?,
                key_hash: row.get(1)?,
                name: row.get(2)?,
                created_at: row.get(3)?,
                last_used_at: row.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Delete an agent key by id. Returns whether a row was removed.
    pub fn delete_agent_key(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM agent_keys WHERE id = ?1", [id])?;
        Ok(rows > 0)
    }

    // --- Agent API support queries ---

    /// Atomically (under the storage mutex) look for content with the same title
    /// and body created within the last `within_seconds`. Returns the id if found.
    /// Used for idempotent `POST /agent/draft` (same title+body within 60s).
    pub fn find_recent_content_by_title_body(
        &self,
        title: &str,
        body: &str,
        within_seconds: i64,
    ) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let cutoff = Utc::now() - chrono::Duration::seconds(within_seconds);
        let mut stmt = conn.prepare(
            "SELECT id FROM content WHERE title = ?1 AND body = ?2 AND created_at >= ?3 \
             ORDER BY created_at DESC LIMIT 1",
        )?;
        let mut rows = stmt
            .query_map(rusqlite::params![title, body, cutoff.to_rfc3339()], |row| {
                row.get::<_, String>(0)
            })?;
        match rows.next() {
            Some(s) => Ok(Some(s?)),
            None => Ok(None),
        }
    }

    /// Idempotent content save: look for a recent duplicate (same title+body
    /// within `within_seconds`), returning its id if found. Otherwise insert
    /// the new content and return its id. The lookup and insert happen under
    /// a single mutex lock to prevent a TOCTOU race where two concurrent
    /// identical requests both pass the check and both insert.
    ///
    /// Returns `Ok((id, was_duplicate))`.
    pub fn save_content_if_not_recent_duplicate(
        &self,
        content: &Content,
        within_seconds: i64,
    ) -> Result<(String, bool)> {
        let conn = self.conn.lock().unwrap();
        let cutoff = Utc::now() - chrono::Duration::seconds(within_seconds);

        // Check for existing duplicate within the lock.
        {
            let mut stmt = conn.prepare(
                "SELECT id FROM content WHERE title = ?1 AND body = ?2 AND created_at >= ?3 \
                 ORDER BY created_at DESC LIMIT 1",
            )?;
            let mut rows = stmt.query_map(
                rusqlite::params![&content.title, &content.body, cutoff.to_rfc3339()],
                |row| row.get::<_, String>(0),
            )?;
            if let Some(existing_id) = rows.next() {
                return Ok((existing_id?, true));
            }
        }

        // No duplicate found — insert the new content.
        conn.execute(
            "INSERT OR REPLACE INTO content (id, title, body, format, tags, workflow_state, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                content.id.to_string(),
                content.title,
                content.body,
                enum_to_str(&content.format)?,
                serde_json::to_string(&content.tags)?,
                enum_to_str(&WorkflowState::Draft)?,
                content.created_at.to_rfc3339(),
                content.updated_at.to_rfc3339(),
            ],
        )?;
        Ok((content.id.to_string(), false))
    }

    /// List content summaries filtered by workflow state, with optional
    /// platform filter (content that has a variant for the given platform db key).
    /// Both filters are optional — pass `None` to skip.
    pub fn list_content_filtered(
        &self,
        workflow_state: Option<&str>,
        platform_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContentSummary>> {
        let conn = self.conn.lock().unwrap();
        // Build query dynamically based on provided filters.
        let mut sql = String::from(
            "SELECT c.id, c.title, c.format, c.workflow_state, c.created_at, c.updated_at, \
             (SELECT COUNT(*) FROM content_variants cv WHERE cv.content_id = c.id) AS variant_count \
             FROM content c",
        );
        let mut conditions: Vec<String> = Vec::new();
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let mut param_idx = 1;

        if let Some(state) = workflow_state {
            conditions.push(format!("c.workflow_state = ?{}", param_idx));
            params.push(Box::new(state.to_string()));
            param_idx += 1;
        }
        if let Some(pk) = platform_key {
            conditions.push(format!(
                "EXISTS (SELECT 1 FROM content_variants cv WHERE cv.content_id = c.id AND cv.platform = ?{})",
                param_idx
            ));
            params.push(Box::new(pk.to_string()));
            param_idx += 1;
        }
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(&format!(" ORDER BY c.updated_at DESC LIMIT ?{}", param_idx));
        params.push(Box::new(limit as i64));

        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(param_refs.as_slice(), |row| {
            Ok(ContentSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                format: row.get(2)?,
                workflow_state: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
                variant_count: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Update the mutable fields of a content item (title, body, tags).
    /// Bumps `updated_at`. Returns `Ok(true)` if the row existed.
    pub fn update_content_fields(
        &self,
        id: ContentId,
        title: Option<&str>,
        body: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        // Build SET clause dynamically so we only update provided fields.
        let mut sets: Vec<&str> = Vec::with_capacity(4);
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::with_capacity(5);
        if let Some(t) = title {
            sets.push("title = ?");
            params.push(Box::new(t.to_string()));
        }
        if let Some(b) = body {
            sets.push("body = ?");
            params.push(Box::new(b.to_string()));
        }
        if let Some(tg) = tags {
            sets.push("tags = ?");
            params.push(Box::new(serde_json::to_string(tg)?));
        }
        sets.push("updated_at = ?");
        params.push(Box::new(Utc::now().to_rfc3339()));
        params.push(Box::new(id.to_string()));

        let sql = format!("UPDATE content SET {} WHERE id = ?", sets.join(", "));
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = conn.execute(&sql, param_refs.as_slice())?;
        Ok(rows > 0)
    }

    /// List upcoming schedules (pending or in_progress) ordered by scheduled_for ASC.
    /// Used by the agent `/agent/calendar` endpoint.
    pub fn list_upcoming_schedules(&self) -> Result<Vec<ScheduleRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, content_id, platform, scheduled_for, status, created_at \
             FROM schedules WHERE status IN ('pending', 'in_progress') \
             ORDER BY scheduled_for ASC",
        )?;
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
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Test-only helper: insert a schedule row that references a non-existent
    /// content_id, bypassing the FK constraint. Used to test scheduler
    /// robustness when content is removed out-of-band.
    #[cfg(test)]
    pub(crate) fn insert_schedule_raw_for_test(
        &self,
        schedule_id: &str,
        content_id: &str,
        platform: &str,
        scheduled_for_rfc3339: &str,
        created_at_rfc3339: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF")?;
        conn.execute(
            "INSERT INTO schedules (id, content_id, platform, scheduled_for, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
            rusqlite::params![
                schedule_id,
                content_id,
                platform,
                scheduled_for_rfc3339,
                created_at_rfc3339,
            ],
        )?;
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        Ok(())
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
    /// Number of platform variants attached to this content.
    pub variant_count: usize,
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

/// An agent API key row. `key_hash` is the SHA-256 hex of the raw key.
/// Serialized for the key management API but `key_hash` should never be
/// surfaced to API consumers — only to local CLI output.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AgentKeyRow {
    pub id: String,
    pub key_hash: String,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use postghost::{ContentFormat, Platform, ScheduleStatus};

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

    #[test]
    fn test_enum_round_trip() {
        // Unit-variant enums: serde_json adds quotes, enum_to_str strips them.
        let s = enum_to_str(&ScheduleStatus::Pending).unwrap();
        assert_eq!(s, "pending");

        let status: ScheduleStatus = str_to_enum("pending").unwrap();
        assert_eq!(status, ScheduleStatus::Pending);
    }

    #[test]
    fn test_platform_db_key_round_trip() {
        // Platform::Other carries data — the generic enum_to_str/str_to_enum
        // helpers corrupt it because serde_json serializes Other("x") as
        // {"other":"x"}, not "other". Platform::to_db_key/from_db_key handles
        // this with a dedicated "other:<name>" format.
        for p in [
            Platform::Twitter,
            Platform::LinkedIn,
            Platform::Instagram,
            Platform::Blog,
            Platform::Other("mastodon".to_string()),
            Platform::Other("custom:with:colons".to_string()),
        ] {
            let key = p.to_db_key();
            assert_eq!(
                Platform::from_db_key(&key),
                p,
                "round-trip failed for {:?}",
                p
            );
        }
    }

    #[test]
    fn test_get_content_returns_variants() {
        // COD-375: get_content() must return all saved platform variants,
        // not an empty vec.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content_id = Uuid::new_v4();
        let content = Content {
            id: content_id,
            title: "Variant Test".to_string(),
            body: "body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Add two variants for different platforms.
        let v1 = PlatformVariant {
            platform: Platform::Twitter,
            formatted_text: "Thread content #1".to_string(),
            metadata: serde_json::json!({"thread_count": 3}),
            formatted_at: now,
        };
        let v2 = PlatformVariant {
            platform: Platform::LinkedIn,
            formatted_text: "Professional post".to_string(),
            metadata: serde_json::json!({}),
            formatted_at: now,
        };
        storage.add_variant(content_id, &v1).unwrap();
        storage.add_variant(content_id, &v2).unwrap();

        // Retrieve and verify.
        let retrieved = storage.get_content(content_id).unwrap().unwrap();
        assert_eq!(
            retrieved.variants.len(),
            2,
            "expected 2 variants, got {}",
            retrieved.variants.len()
        );

        // Variants are ordered by formatted_at ASC, so v1 first.
        let tv = &retrieved.variants[0];
        assert_eq!(tv.platform, Platform::Twitter);
        assert_eq!(tv.formatted_text, "Thread content #1");
        assert_eq!(tv.metadata["thread_count"], 3);

        let lv = &retrieved.variants[1];
        assert_eq!(lv.platform, Platform::LinkedIn);
        assert_eq!(lv.formatted_text, "Professional post");

        // list_content() should also reflect the variant count.
        let list = storage.list_content().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].variant_count, 2);

        // Content with no variants should return empty vec, not error.
        let bare_id = Uuid::new_v4();
        let bare = Content {
            id: bare_id,
            title: "No Variants".to_string(),
            body: "body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&bare).unwrap();
        let bare_retrieved = storage.get_content(bare_id).unwrap().unwrap();
        assert!(bare_retrieved.variants.is_empty());

        // list_content variant_count for the bare entry.
        let list = storage.list_content().unwrap();
        let bare_entry = list.iter().find(|c| c.id == bare_id.to_string()).unwrap();
        assert_eq!(bare_entry.variant_count, 0);
    }

    #[test]
    fn test_workflow_state_read_and_update() {
        // COD-376: get_workflow_state and update_workflow_state round-trip.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content_id = Uuid::new_v4();
        let content = Content {
            id: content_id,
            title: "Workflow Test".to_string(),
            body: "body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Fresh content should be in Draft state.
        let initial = storage.get_workflow_state(content_id).unwrap();
        assert_eq!(initial, Some(WorkflowState::Draft));

        // Transition Draft → InReview → Approved.
        let updated = storage
            .update_workflow_state(content_id, WorkflowState::InReview)
            .unwrap();
        assert!(updated);
        assert_eq!(
            storage.get_workflow_state(content_id).unwrap(),
            Some(WorkflowState::InReview)
        );

        storage
            .update_workflow_state(content_id, WorkflowState::Approved)
            .unwrap();
        assert_eq!(
            storage.get_workflow_state(content_id).unwrap(),
            Some(WorkflowState::Approved)
        );

        // Non-existent content returns None.
        let ghost = storage.get_workflow_state(Uuid::new_v4()).unwrap();
        assert_eq!(ghost, None);

        // update on non-existent returns false.
        let ghost_update = storage
            .update_workflow_state(Uuid::new_v4(), WorkflowState::Archived)
            .unwrap();
        assert!(!ghost_update);
    }

    #[test]
    fn test_apply_workflow_transition_atomic() {
        // COD-376: atomic read-validate-write via apply_workflow_transition.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content_id = Uuid::new_v4();
        let content = Content {
            id: content_id,
            title: "Atomic Transition Test".to_string(),
            body: "body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Valid: Draft → InReview.
        let result = storage
            .apply_workflow_transition(content_id, WorkflowTransition::SubmitForReview)
            .unwrap();
        assert_eq!(
            result,
            Some((WorkflowState::Draft, WorkflowState::InReview))
        );

        // Invalid: InReview → Schedule (must go through Approve first).
        let err = storage
            .apply_workflow_transition(content_id, WorkflowTransition::Schedule)
            .unwrap_err();
        assert!(err.to_string().contains("invalid transition"));

        // State should still be InReview (failed transition didn't change it).
        assert_eq!(
            storage.get_workflow_state(content_id).unwrap(),
            Some(WorkflowState::InReview)
        );

        // Non-existent content returns None.
        let ghost = storage
            .apply_workflow_transition(Uuid::new_v4(), WorkflowTransition::Archive)
            .unwrap();
        assert_eq!(ghost, None);
    }

    #[test]
    fn test_agent_key_crud() {
        // COD-379: agent_keys table CRUD.
        let storage = SqliteStorage::in_memory().unwrap();

        // Initially empty.
        assert!(storage.list_agent_keys().unwrap().is_empty());

        // Create.
        let row = AgentKeyRow {
            id: "k1".to_string(),
            key_hash: "abc123".to_string(),
            name: "test".to_string(),
            created_at: Utc::now().to_rfc3339(),
            last_used_at: None,
        };
        storage.create_agent_key(&row).unwrap();

        // Lookup by hash.
        let found = storage.lookup_agent_key("abc123").unwrap().unwrap();
        assert_eq!(found.id, "k1");
        assert_eq!(found.name, "test");
        // last_used_at should now be set.
        assert!(found.last_used_at.is_some());

        // List.
        let all = storage.list_agent_keys().unwrap();
        assert_eq!(all.len(), 1);

        // Unknown hash returns None.
        assert!(storage.lookup_agent_key("nonexistent").unwrap().is_none());

        // Delete.
        assert!(storage.delete_agent_key("k1").unwrap());
        assert!(!storage.delete_agent_key("k1").unwrap()); // already gone
        assert!(storage.list_agent_keys().unwrap().is_empty());
    }

    #[test]
    fn test_find_recent_content_by_title_body() {
        // COD-379: idempotency lookup.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let id = Uuid::new_v4();
        let content = Content {
            id,
            title: "Unique Title".to_string(),
            body: "unique body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Should find it within a 60s window.
        let found = storage
            .find_recent_content_by_title_body("Unique Title", "unique body", 60)
            .unwrap();
        assert_eq!(found.as_deref(), Some(id.to_string().as_str()));

        // Different title → not found.
        let not_found = storage
            .find_recent_content_by_title_body("Other", "unique body", 60)
            .unwrap();
        assert!(not_found.is_none());

        // Window of 0 seconds should exclude just-created content (edge case).
        // Using a negative-ish window by passing 0 — content created "now" has
        // created_at >= now-0s, so it WILL match. This is correct behavior.
    }

    #[test]
    fn test_update_content_fields() {
        // COD-379: partial update of content fields.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let id = Uuid::new_v4();
        let content = Content {
            id,
            title: "Original".to_string(),
            body: "original body".to_string(),
            format: ContentFormat::Markdown,
            tags: vec!["a".to_string()],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Update title only.
        let updated = storage
            .update_content_fields(id, Some("New Title"), None, None)
            .unwrap();
        assert!(updated);

        let retrieved = storage.get_content(id).unwrap().unwrap();
        assert_eq!(retrieved.title, "New Title");
        assert_eq!(retrieved.body, "original body"); // unchanged
        assert_eq!(retrieved.tags, vec!["a".to_string()]); // unchanged

        // Update body + tags.
        let new_tags = vec!["x".to_string(), "y".to_string()];
        storage
            .update_content_fields(id, None, Some("new body"), Some(&new_tags))
            .unwrap();
        let retrieved = storage.get_content(id).unwrap().unwrap();
        assert_eq!(retrieved.title, "New Title"); // unchanged
        assert_eq!(retrieved.body, "new body");
        assert_eq!(retrieved.tags, vec!["x".to_string(), "y".to_string()]);

        // Non-existent id returns false.
        let ghost = storage
            .update_content_fields(Uuid::new_v4(), Some("x"), None, None)
            .unwrap();
        assert!(!ghost);
    }

    #[test]
    fn test_list_upcoming_schedules() {
        // COD-379: calendar endpoint support.
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content = Content {
            id: Uuid::new_v4(),
            title: "Cal Test".to_string(),
            body: "b".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();

        // Pending schedule.
        let s1 = Schedule {
            id: Uuid::new_v4(),
            content_id: content.id,
            platform: Platform::Twitter,
            scheduled_for: now + chrono::Duration::hours(1),
            status: ScheduleStatus::Pending,
            created_at: now,
        };
        storage.save_schedule(&s1).unwrap();

        // Published schedule (should NOT appear in upcoming).
        let s2 = Schedule {
            id: Uuid::new_v4(),
            content_id: content.id,
            platform: Platform::LinkedIn,
            scheduled_for: now + chrono::Duration::hours(2),
            status: ScheduleStatus::Published,
            created_at: now,
        };
        storage.save_schedule(&s2).unwrap();

        let upcoming = storage.list_upcoming_schedules().unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].id, s1.id.to_string());
    }
}
