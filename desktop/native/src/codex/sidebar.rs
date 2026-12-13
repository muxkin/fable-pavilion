use super::*;
use crate::{
    app_tools::{self, AppTools, Tool},
    conversations,
};
use tokio::time::timeout;

// Only cache local IDs and project labels, never previews or conversation content.
#[derive(Default)]
pub(super) struct Snapshot {
    pub projects: Vec<(String, String)>,
    pub memberships: HashMap<String, Option<String>>,
}

#[derive(Default)]
struct State {
    generation: u64,
    checked: Option<Instant>,
    snapshot: Option<Arc<Snapshot>>,
}

#[derive(Default)]
pub(super) struct Cache {
    state: Mutex<State>,
    refresh: tokio::sync::Mutex<()>,
}

impl Cache {
    pub(super) fn current(&self) -> Option<Arc<Snapshot>> {
        self.state.lock().unwrap().snapshot.clone()
    }
}

impl Snapshot {
    fn add_page(&mut self, page: &Value, ids: &HashMap<String, String>) -> Result<Option<String>> {
        let threads = page["threads"].as_array().context("无效的桌面会话列表")?;
        ensure!(threads.len() <= 50, "桌面会话列表过长");
        for row in threads {
            if row["kind"] != "codex" || row["hostId"] != "local" {
                continue;
            }
            let Some(thread) = row["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) else {
                continue;
            };
            let membership = match row.get("projectId") {
                Some(Value::Null) => None,
                Some(Value::String(id)) if ids.contains_key(id) => Some(ids[id].clone()),
                // Unknown hosts, project kinds and missing fields cannot clear local state.
                _ => continue,
            };
            self.memberships
                .entry(thread.to_string())
                .or_insert(membership);
        }
        match &page["nextCursor"] {
            Value::Null => Ok(None),
            Value::String(s) if (1..=4096).contains(&s.len()) => Ok(Some(s.clone())),
            _ => anyhow::bail!("无效的桌面会话游标"),
        }
    }
}

impl History {
    pub(crate) fn invalidate_sidebar(&self) {
        let mut state = self.sidebar.state.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.checked = None;
        state.snapshot = None;
    }

    // Coalesce simultaneous reads of the list, counts and selected thread. Bound
    // desktop I/O independently of the number of pages retained in the local DB.
    pub(crate) async fn refresh_sidebar(&self, tools: &AppTools) {
        let _guard = self.sidebar.refresh.lock().await;
        let generation = {
            let state = self.sidebar.state.lock().unwrap();
            let ttl = if state.snapshot.is_some() { 20 } else { 5 };
            if state
                .checked
                .is_some_and(|at| at.elapsed() < Duration::from_secs(ttl))
            {
                return;
            }
            state.generation
        };
        let mut snapshot = Snapshot::default();
        // Completed pages remain usable if the next page is slow or unavailable.
        let result = timeout(
            Duration::from_secs(3),
            self.load_sidebar(tools, &mut snapshot),
        )
        .await;
        let mut state = self.sidebar.state.lock().unwrap();
        if state.generation == generation {
            state.checked = Some(Instant::now());
            state.snapshot = (matches!(result, Ok(Ok(()))) || !snapshot.memberships.is_empty())
                .then(|| Arc::new(snapshot));
        }
    }

    async fn load_sidebar(&self, tools: &AppTools, snapshot: &mut Snapshot) -> Result<()> {
        let catalog = tools.refresh().await;
        ensure!(
            catalog.has(Tool::Threads) && catalog.has(Tool::Projects),
            "桌面未提供项目会话列表"
        );
        let history = self.clone();
        let anchor = tokio::task::spawn_blocking(move || history.anchor("new")).await??;
        let projects = conversations::projects(tools, self.clone(), &anchor).await?;
        let mut ids = HashMap::new();
        for project in projects {
            ids.insert(project.desktop_id, project.id.clone());
            ids.insert(project.id.clone(), project.id.clone());
            snapshot.projects.push((project.id, project.name));
        }
        let mut stream = tools.connect(Tool::Threads).await?;
        let mut args = json!({"mode":"history","source":"codex","hostId":"local","limit":50});
        let mut seen = HashSet::new();
        for _ in 0..20 {
            let page = app_tools::call(
                &mut stream,
                &anchor,
                Uuid::new_v4(),
                Tool::Threads,
                args.clone(),
            )
            .await?;
            let Some(cursor) = snapshot.add_page(&page, &ids)? else {
                break;
            };
            if !seen.insert(cursor.clone()) {
                break;
            }
            args["cursor"] = json!(cursor);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_membership_source_for_list_filter_counts_and_detail() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Connection::open(temp.path().join("state_5.sqlite"))?;
        db.execute_batch("CREATE TABLE threads(id TEXT,title TEXT,cwd TEXT,archived INTEGER,rollout_path TEXT,updated_at INTEGER,project_id TEXT);
            CREATE TABLE projects(id TEXT,name TEXT);
            INSERT INTO projects VALUES ('native','Old label'),('other','Other');")?;
        let history = History::open(temp.path())?;
        let ids: Vec<_> = (0..5).map(|_| Uuid::new_v4().to_string()).collect();
        for id in &ids {
            db.execute(
                "INSERT INTO threads VALUES (?1,'Fixture','/work',0,'',100,'other')",
                [id],
            )?;
        }
        let mut snapshot = Snapshot::default();
        snapshot.projects.push(("native".into(), "Desktop".into()));
        let aliases = HashMap::from([("legacy".into(), "native".into())]);
        let cursor = snapshot.add_page(
            &json!({"threads":[
            {"kind":"codex","hostId":"local","id":ids[0],"projectId":null},
            {"kind":"codex","hostId":"local","id":ids[1],"projectId":"legacy"},
            {"kind":"codex","hostId":"remote","id":ids[2],"projectId":null},
            {"kind":"codex","hostId":"local","id":ids[3]},
            {"kind":"chatgpt","hostId":"local","id":ids[4],"projectId":null}
        ],"nextCursor":"page-2"}),
            &aliases,
        )?;
        assert_eq!(cursor.as_deref(), Some("page-2"));
        history.sidebar.state.lock().unwrap().snapshot = Some(Arc::new(snapshot));
        let counts = history.projects()?;
        assert_eq!(counts["ungrouped"], 1);
        assert_eq!(
            counts["projects"][0],
            json!({"id":"native","name":"Desktop","count":1})
        );
        assert_eq!(counts["projects"][1]["count"], 3);
        assert_eq!(
            history.threads(&json!({"project":"none"}))?["threads"][0]["id"],
            ids[0]
        );
        assert_eq!(
            history.threads(&json!({"project":"native","q":"Desktop"}))?["threads"][0]["id"],
            ids[1]
        );
        let detail = |id: &String| {
            history
                .rpc("thread.read", &json!({"id":id}), &Value::Null)
                .unwrap()
                .unwrap()
        };
        assert!(detail(&ids[0])["thread"]["projectId"].is_null());
        assert_eq!(detail(&ids[1])["thread"]["projectName"], "Desktop");
        history.invalidate_sidebar();
        assert_eq!(detail(&ids[0])["thread"]["projectId"], "other");
        Ok(())
    }
}
