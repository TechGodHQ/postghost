//! Background scheduler — polls for due schedules and publishes content via Iris.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::watch;
use tokio::time::{interval, Interval};

use crate::api::AppState;
use postghost::ScheduleStatus;

/// How often the scheduler wakes up to check for due schedules.
const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Run the scheduler loop until `shutdown` is signalled.
///
/// Every [`POLL_INTERVAL`], queries pending schedules and publishes any whose
/// `scheduled_for` time has arrived. Errors per-schedule are logged and the
/// schedule marked `Failed`; the loop itself never panics on individual
/// schedule failures.
pub async fn run(state: Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
    tracing::info!("scheduler started — polling every {:?}", POLL_INTERVAL);
    let mut ticker = interval_at_aligned();
    // First tick completes immediately; consume it so we don't process on startup.
    ticker.tick().await;

    loop {
        // Wait for either the next tick or a shutdown signal.
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }

        if let Err(e) = poll_once(&state).await {
            tracing::error!("scheduler poll error: {e:#}");
        }
    }

    tracing::info!("scheduler stopped");
}

/// Create an interval whose first real tick fires one POLL_INTERVAL from now.
fn interval_at_aligned() -> Interval {
    let mut t = interval(POLL_INTERVAL);
    // Don't fire the first tick immediately — we consumed one above, but set
    // `set_missed_tick_behavior` so backpressure doesn't pile up.
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    t
}

/// One poll cycle: fetch due pending schedules and process them.
async fn poll_once(state: &Arc<AppState>) -> anyhow::Result<()> {
    let pending = state.storage.list_pending_schedules()?;
    if pending.is_empty() {
        return Ok(());
    }

    let now = Utc::now();
    for row in pending {
        let due_at = match chrono::DateTime::parse_from_rfc3339(&row.scheduled_for) {
            Ok(dt) => dt.with_timezone(&Utc),
            Err(e) => {
                tracing::error!(
                    "schedule {} has invalid scheduled_for {:?}: {e}",
                    row.id,
                    row.scheduled_for
                );
                let _ = state
                    .storage
                    .update_schedule_status(&row.id, ScheduleStatus::Failed);
                continue;
            }
        };

        if due_at > now {
            continue;
        }

        tracing::info!("schedule {} is due — processing", row.id);
        process_schedule(state, &row).await;
    }

    Ok(())
}

/// Process a single due schedule: claim it atomically, fetch content, send to
/// Iris, mark Published/Failed.
async fn process_schedule(state: &Arc<AppState>, row: &crate::storage::ScheduleRow) {
    // Atomically claim the schedule: only transition Pending → InProgress if
    // the schedule is still pending. This prevents double-processing under
    // concurrent poll cycles or multiple server instances.
    match state.storage.claim_schedule(&row.id) {
        Ok(true) => tracing::info!("schedule {} claimed — processing", row.id),
        Ok(false) => {
            tracing::debug!("schedule {} already claimed or terminal — skipping", row.id);
            return;
        }
        Err(e) => {
            tracing::error!("schedule {}: failed to claim: {e:#}", row.id);
            return;
        }
    }

    // Fetch the associated content.
    let content_id = match uuid::Uuid::parse_str(&row.content_id) {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(
                "schedule {}: invalid content_id {:?}: {e}",
                row.id,
                row.content_id
            );
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Failed);
            return;
        }
    };

    let content = match state.storage.get_content(content_id) {
        Ok(Some(c)) => c,
        Ok(None) => {
            tracing::error!(
                "schedule {}: content {} not found — marking Failed",
                row.id,
                row.content_id
            );
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Failed);
            return;
        }
        Err(e) => {
            tracing::error!(
                "schedule {}: failed to fetch content {}: {e:#}",
                row.id,
                row.content_id
            );
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Failed);
            return;
        }
    };

    // Select the best text for this platform: prefer the matching variant, fall
    // back to the raw body. (COD-378 will add full platform-aware formatting.)
    let platform = postghost::Platform::from_db_key(&row.platform);
    let text = content
        .variants
        .iter()
        .find(|v| v.platform == platform)
        .map(|v| v.formatted_text.clone())
        .unwrap_or_else(|| content.body.clone());

    // Dispatch to Iris, with a timeout so a single hung publish can't block
    // the scheduler loop indefinitely.
    let iris_result = tokio::time::timeout(
        Duration::from_secs(30),
        state
            .iris_client
            .send_message(&content_id.to_string(), &text),
    )
    .await;

    match iris_result {
        Ok(Ok(resp)) => {
            tracing::info!("schedule {}: published via Iris — {:?}", row.id, resp);
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Published);
        }
        Ok(Err(e)) => {
            tracing::error!("schedule {}: Iris publish failed: {e:#}", row.id);
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Failed);
        }
        Err(_) => {
            tracing::error!("schedule {}: Iris publish timed out after 30s", row.id);
            let _ = state
                .storage
                .update_schedule_status(&row.id, ScheduleStatus::Failed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;
    use crate::iris::IrisClient;
    use crate::storage::SqliteStorage;
    use postghost::{Content, ContentFormat, Platform, Schedule};
    use uuid::Uuid;

    fn test_state(storage: SqliteStorage) -> Arc<AppState> {
        Arc::new(AppState {
            storage,
            iris_client: IrisClient::new("http://127.0.0.1:1".to_string()),
            config: ServerConfig::default(),
        })
    }

    fn save_content(storage: &SqliteStorage) -> Uuid {
        let now = Utc::now();
        let id = Uuid::new_v4();
        let content = Content {
            id,
            title: "Scheduled".to_string(),
            body: "hello world".to_string(),
            format: ContentFormat::Markdown,
            tags: vec![],
            created_at: now,
            updated_at: now,
            variants: vec![],
        };
        storage.save_content(&content).unwrap();
        id
    }

    fn save_due_schedule(storage: &SqliteStorage, content_id: Uuid) -> String {
        let now = Utc::now();
        let schedule = Schedule {
            id: Uuid::new_v4(),
            content_id,
            platform: Platform::Twitter,
            scheduled_for: now - chrono::Duration::minutes(1), // due
            status: ScheduleStatus::Pending,
            created_at: now,
        };
        let id = schedule.id.to_string();
        storage.save_schedule(&schedule).unwrap();
        id
    }

    #[test]
    fn test_update_schedule_status_round_trip() {
        let storage = SqliteStorage::in_memory().unwrap();
        let content_id = save_content(&storage);
        let schedule_id = save_due_schedule(&storage, content_id);

        // Existing row updates.
        assert!(storage
            .update_schedule_status(&schedule_id, ScheduleStatus::InProgress)
            .unwrap());

        // Non-existent row returns false.
        assert!(!storage
            .update_schedule_status("deadbeef", ScheduleStatus::Failed)
            .unwrap());
    }

    #[tokio::test]
    async fn test_poll_once_marks_failed_when_iris_unreachable() {
        // Iris points at a closed port — send_message will fail, schedule must
        // end up Failed, not stuck InProgress.
        let storage = SqliteStorage::in_memory().unwrap();
        let content_id = save_content(&storage);
        let schedule_id = save_due_schedule(&storage, content_id);

        let state = test_state(storage);
        poll_once(&state).await.unwrap();

        // The schedule should now be Failed (Iris unreachable).
        let status = state
            .storage
            .get_schedule_status(&schedule_id)
            .unwrap()
            .unwrap();
        assert_eq!(status, ScheduleStatus::Failed);
    }

    #[tokio::test]
    async fn test_poll_once_skips_not_yet_due() {
        let storage = SqliteStorage::in_memory().unwrap();
        let now = Utc::now();
        let content_id = save_content(&storage);

        // Future schedule — should remain Pending.
        let schedule = Schedule {
            id: Uuid::new_v4(),
            content_id,
            platform: Platform::Twitter,
            scheduled_for: now + chrono::Duration::hours(1),
            status: ScheduleStatus::Pending,
            created_at: now,
        };
        let id = schedule.id.to_string();
        storage.save_schedule(&schedule).unwrap();

        let state = test_state(storage);
        poll_once(&state).await.unwrap();

        let status = state.storage.get_schedule_status(&id).unwrap().unwrap();
        assert_eq!(status, ScheduleStatus::Pending);
    }

    #[tokio::test]
    async fn test_poll_once_marks_failed_when_content_missing() -> anyhow::Result<()> {
        // The schedules FK (`content_id TEXT NOT NULL REFERENCES content(id)`)
        // normally prevents this scenario — you can't delete content while a
        // schedule references it. But if FK enforcement is off, or content is
        // removed via raw SQL, the scheduler must handle `get_content` returning
        // `None` gracefully: mark the schedule Failed, don't panic.
        //
        // We simulate this by inserting a schedule with FK checks disabled.
        let storage = SqliteStorage::in_memory()?;
        let now = Utc::now();
        let ghost_id = Uuid::new_v4();
        let sched_id = Uuid::new_v4();

        storage.insert_schedule_raw_for_test(
            &sched_id.to_string(),
            &ghost_id.to_string(),
            "twitter",
            &(now - chrono::Duration::minutes(1)).to_rfc3339(),
            &now.to_rfc3339(),
        )?;

        let state = test_state(storage);
        poll_once(&state).await?;

        // The schedule referencing ghost content should no longer be pending.
        let pending = state.storage.list_pending_schedules()?;
        assert!(pending.is_empty(), "schedule should not be pending anymore");
        Ok(())
    }
}
