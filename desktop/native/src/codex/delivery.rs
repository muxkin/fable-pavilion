use super::History;
use crate::codex_live::View;
use anyhow::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};
use uuid::Uuid;

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(20);

impl History {
    // A turn id is allocated before startup hooks and before the user's input is saved.
    // Check outside the stream pump so it can still deliver approvals and notifications.
    pub(crate) async fn confirm_user_input(
        &self,
        thread: Uuid,
        turn: &str,
        mut updates: watch::Receiver<Option<Arc<View>>>,
    ) -> bool {
        let wait = async {
            let mut delay = Duration::from_millis(100);
            loop {
                let live_item = updates.borrow_and_update().as_ref().is_some_and(|view| {
                    view.messages.iter().any(|m| {
                        m["role"] == "user" && m["turnId"] == turn && m["nativeItemId"].is_string()
                    })
                });
                let history = self.clone();
                let id = turn.to_owned();
                let saved = tokio::task::spawn_blocking(move || {
                    history.saved_user_input(thread, &id, live_item)
                })
                .await;
                if matches!(saved, Ok(Ok(true))) {
                    return true;
                }
                tokio::select! {
                    _ = sleep(delay) => {}
                    changed = updates.changed(), if !live_item => {
                        if changed.is_err() {
                            return false;
                        }
                        // Bound database reads even during high-frequency streaming.
                        sleep(Duration::from_millis(50)).await;
                    }
                }
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        };
        timeout(CONFIRM_TIMEOUT, wait).await.unwrap_or(false)
    }

    fn saved_user_input(&self, thread: Uuid, turn: &str, live_item: bool) -> Result<bool> {
        let path = self.home().join("thread_history_1.sqlite");
        if path.try_exists()? {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.busy_timeout(Duration::from_millis(250))?;
            // A paginated thread may already have a row but still have zero items.
            let saved = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM thread_items i
                  WHERE i.thread_id=t.thread_id AND i.turn_id=t.turn_id
                    AND i.item_id=t.first_user_item_id AND i.item_type='userMessage')
                 FROM thread_turns t WHERE t.thread_id=?1 AND t.turn_id=?2",
                    (thread.to_string(), turn),
                    |row| row.get::<_, bool>(0),
                )
                .optional()?;
            if let Some(saved) = saved {
                return Ok(saved);
            }
        } else if live_item {
            // Older clients without a projected history database publish native items.
            return Ok(true);
        }
        // Non-paginated sessions can coexist with a paginated history database.
        let (_, rollout) = self.media_context(thread)?;
        Ok(self
            .read_latest_messages(thread, &rollout)?
            .iter()
            .any(|message| message["role"] == "user" && message["turnId"] == turn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requires_the_saved_user_item_for_the_exact_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        Connection::open(home.join("state_5.sqlite"))?.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER, rollout_path TEXT, updated_at_ms INTEGER);"
        )?;
        let history = History::open(home)?;
        let id = Uuid::new_v4();
        let db = Connection::open(home.join("thread_history_1.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,first_user_item_id TEXT);
             CREATE TABLE thread_items(thread_id TEXT,turn_id TEXT,item_id TEXT,item_type TEXT);",
        )?;
        db.execute(
            "INSERT INTO thread_turns VALUES (?1,'new',NULL)",
            [id.to_string()],
        )?;
        db.execute("INSERT INTO thread_items VALUES (?1,'old','prompt','userMessage'),('other','new','prompt','userMessage'),(?1,'new','prompt','agentMessage')",[id.to_string()])?;
        assert!(!history.saved_user_input(id, "new", true)?);
        db.execute("UPDATE thread_turns SET first_user_item_id='prompt'", [])?;
        assert!(!history.saved_user_input(id, "new", true)?);
        let (updates, rx) = watch::channel(None);
        drop(updates);
        assert!(!history.confirm_user_input(id, "new", rx.clone()).await);
        db.execute(
            "INSERT INTO thread_items VALUES (?1,'new','prompt','userMessage')",
            [id.to_string()],
        )?;
        assert!(history.confirm_user_input(id, "new", rx).await);
        Ok(())
    }
}
