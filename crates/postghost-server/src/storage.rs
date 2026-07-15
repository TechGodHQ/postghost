// Storage layer stub — will use SQLite via rusqlite or sqlx.
// Content, schedules, and workflow state persisted here.

use postghost::{Content, ContentId, Schedule, ScheduleId};

pub trait Storage: Send + Sync {
    fn save_content(&self, content: &Content) -> anyhow::Result<()>;
    fn get_content(&self, id: ContentId) -> anyhow::Result<Option<Content>>;
    fn list_content(&self) -> anyhow::Result<Vec<Content>>;

    fn save_schedule(&self, schedule: &Schedule) -> anyhow::Result<()>;
    fn get_schedule(&self, id: ScheduleId) -> anyhow::Result<Option<Schedule>>;
    fn list_pending_schedules(&self) -> anyhow::Result<Vec<Schedule>>;
}
