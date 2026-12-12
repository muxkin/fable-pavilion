use super::History;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    sync::Arc,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const ALIASES: &str = "app-server-project-id-by-legacy-project-id-by-host";
const PROJECT_KEYS: &[&str] = &[
    ALIASES,
    "local-projects",
    "thread-project-assignments",
    "thread-project-membership-host-ids",
    "projectless-thread-ids",
];
const QUEUE: &str = "queued-follow-ups";

pub(super) struct LegacyState {
    modified: SystemTime,
    length: u64,
    value: Arc<Value>,
}

impl History {
    // Each SELECT sees a single snapshot including uncheckpointed WAL updates.
    // Never overlay stale JSON on keys cleared by Desktop, or on a failed read.
    fn desktop_settings(&self, keys: &[&str]) -> Result<Arc<Value>> {
        let path = self.home.join(".codex-global-state.sqlite");
        if !path.try_exists()? {
            return self.legacy_state();
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_millis(500))?;
        let mut stmt = db.prepare(
            "SELECT key, value FROM settings WHERE scope='global' AND key IN (SELECT value FROM json_each(?1))",
        )?;
        let mut rows = stmt.query([serde_json::to_string(keys)?])?;
        let mut state = json!({});
        let mut remaining = MAX_BYTES;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let raw = row.get_ref(1)?.as_str()?;
            remaining = remaining
                .checked_sub(raw.len() as u64)
                .context("桌面状态过大")?;
            state[key] = serde_json::from_str(raw).context("桌面状态格式无效")?;
        }
        Ok(Arc::new(state))
    }

    fn legacy_state(&self) -> Result<Arc<Value>> {
        let mut cached = self
            .global_cache
            .lock()
            .expect("global state mutex poisoned");
        let file = match File::open(self.home.join(".codex-global-state.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *cached = None;
                return Ok(Arc::new(Value::Null));
            }
            Err(error) => return Err(error.into()),
        };
        let info = file.metadata()?;
        let modified = info.modified()?;
        let length = info.len();
        if let Some(entry) = cached.as_ref()
            && entry.modified == modified
            && entry.length == length
        {
            return Ok(entry.value.clone());
        }
        ensure!(length <= MAX_BYTES, "桌面状态过大");
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "桌面状态过大");
        let value = Arc::new(serde_json::from_slice(&bytes)?);
        *cached = Some(LegacyState {
            modified,
            length,
            value: Arc::clone(&value),
        });
        Ok(value)
    }

    pub(super) fn project_state(&self) -> Result<Arc<Value>> {
        self.desktop_settings(PROJECT_KEYS)
    }

    pub fn project_aliases(&self) -> Result<Value> {
        Ok(self.desktop_settings(&[ALIASES])?[ALIASES][&self.host_key].clone())
    }

    // Desktop follower IPC replaces the queue using Desktop's own row shape.
    // App Server thread/queue items use a different protocol and cannot be mixed in.
    pub fn native_queue(&self, thread: Uuid) -> Result<Vec<Value>> {
        let state = self.desktop_settings(&[QUEUE])?;
        let queues = state[QUEUE]
            .as_object()
            .context("此桌面版本未提供原生队列")?;
        match queues.get(&thread.to_string()) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(rows) => rows.as_array().cloned().context("桌面队列格式无效"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    fn settings(home: &Path) -> Result<Connection> {
        let db = Connection::open(home.join(".codex-global-state.sqlite"))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             CREATE TABLE settings (scope TEXT, key TEXT, value TEXT, PRIMARY KEY(scope, key)) WITHOUT ROWID;",
        )?;
        Ok(db)
    }

    fn put(db: &Connection, key: &str, value: Value) -> Result<()> {
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES ('global', ?1, ?2)",
            [key, &value.to_string()],
        )?;
        Ok(())
    }

    fn history(home: &Path) -> Result<History> {
        Connection::open(home.join("state_5.sqlite"))?.execute_batch(
            "CREATE TABLE threads (id TEXT, title TEXT, cwd TEXT, archived INTEGER,
                rollout_path TEXT, updated_at INTEGER, project_id TEXT);
             CREATE TABLE projects (id TEXT, name TEXT);
             INSERT INTO projects VALUES ('native','Example project'), ('other','Other');
             INSERT INTO threads VALUES ('new','New','/work',0,'',5,NULL),
                ('existing','Existing','/work',0,'',4,'other'),
                ('remote','Remote','/work',0,'',3,NULL),
                ('none','Unassigned','/work',0,'',2,NULL),
                ('unknown','Unknown','/work',0,'',1,NULL);",
        )?;
        History::open(home)
    }

    #[test]
    fn projects_follow_sqlite_assignments_and_wal_changes_across_all_queries() -> Result<()> {
        let home = tempfile::tempdir()?;
        let history = history(home.path())?;
        let assignment = json!({"projectKind":"local","projectId":"legacy"});
        fs::write(
            home.path().join(".codex-global-state.json"),
            json!({
                "thread-project-assignments":{"unknown":{"projectKind":"local","projectId":"other"}}
            })
            .to_string(),
        )?;
        assert_eq!(history.projects()?["ungrouped"], 3);
        let db = settings(home.path())?;
        put(
            &db,
            ALIASES,
            json!({(history.host_key.clone()):{"legacy":"native"}}),
        )?;
        put(
            &db,
            "local-projects",
            json!({"legacy":{"id":"legacy","name":"Older name"}}),
        )?;
        put(
            &db,
            "thread-project-assignments",
            json!({
                "new":assignment, "existing":assignment, "remote":assignment, "none":assignment
            }),
        )?;
        put(
            &db,
            "thread-project-membership-host-ids",
            json!({"remote":"another-host","new":"local"}),
        )?;
        put(&db, "projectless-thread-ids", json!(["none"]))?;
        db.execute_batch(
            "INSERT INTO settings VALUES ('other','thread-project-assignments','invalid'),
                       ('global','unrelated','invalid');",
        )?;
        assert_eq!(history.project_aliases()?["legacy"], "native");
        let projects = history.projects()?;
        assert_eq!(projects["projects"].as_array().unwrap().len(), 2);
        assert_eq!(projects["projects"][0]["count"], 1);
        assert_eq!(projects["projects"][1]["count"], 1);
        assert_eq!(projects["ungrouped"], 3);
        let hits = history.threads(&json!({"q":"Example project","project":"native"}))?;
        assert_eq!(hits["threads"][0]["id"], "new");
        assert_eq!(hits["threads"][0]["projectName"], "Example project");
        let unassigned = history.threads(&json!({"project":"none"}))?;
        assert_eq!(unassigned["threads"].as_array().unwrap().len(), 3);
        assert_eq!(
            history.threads(&json!({"project":"other"}))?["threads"][0]["id"],
            "existing"
        );

        put(&db, "thread-project-assignments", json!({}))?;
        assert_eq!(history.projects()?["ungrouped"], 4);
        assert_eq!(
            history.threads(&json!({"q":"Example project"}))?["threads"],
            json!([])
        );
        Ok(())
    }

    #[test]
    fn queue_uses_only_current_desktop_state_and_fails_closed_on_invalid_data() -> Result<()> {
        let home = tempfile::tempdir()?;
        let history = history(home.path())?;
        let thread = Uuid::new_v4();
        fs::write(
            home.path().join(".codex-global-state.json"),
            json!({(QUEUE):{(thread.to_string()):[{"id":"old"}]}}).to_string(),
        )?;
        assert_eq!(history.native_queue(thread)?[0]["id"], "old");
        let db = settings(home.path())?;
        assert!(history.native_queue(thread).is_err());
        put(&db, QUEUE, json!({(thread.to_string()):[{"id":"current"}]}))?;
        assert_eq!(history.native_queue(thread)?[0]["id"], "current");
        put(&db, QUEUE, json!({}))?;
        assert!(history.native_queue(thread)?.is_empty());
        db.execute("UPDATE settings SET value='broken' WHERE key=?1", [QUEUE])?;
        assert!(history.native_queue(thread).is_err());
        assert_eq!(history.projects()?["ungrouped"], 4);
        Ok(())
    }
}
