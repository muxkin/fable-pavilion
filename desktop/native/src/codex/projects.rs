use super::*;

impl History {
    pub(super) fn project_index(&self, db: &Connection) -> Result<ProjectIndex> {
        let mut stmt = db.prepare("SELECT id,name FROM projects ORDER BY position,id")?;
        let native = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut order: Vec<_> = native.iter().map(|(id, _)| id.clone()).collect();
        let mut names: HashMap<_, _> = native.into_iter().collect();
        let state = self.project_state()?;
        let aliases = &state["app-server-project-id-by-legacy-project-id-by-host"][&self.host_key];
        let canonical = |id: &str| aliases[id].as_str().unwrap_or(id).to_owned();
        if let Some(legacy) = state["local-projects"].as_object() {
            for project in legacy.values() {
                if let (Some(id), Some(name)) = (project["id"].as_str(), project["name"].as_str()) {
                    let id = canonical(id);
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        names.entry(id.clone())
                    {
                        order.push(id);
                        entry.insert(name.to_owned());
                    }
                }
            }
        }
        // The connection is read-only. Index overrides in its private TEMP
        // schema so a detail lookup never has to scan the full thread table.
        db.execute_batch(
            "CREATE TEMP TABLE membership (
                thread_id TEXT PRIMARY KEY, project TEXT, explicit INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE TEMP VIEW project_threads AS
                SELECT id,title,name,cwd,updated_at_ms,archived,is_visible,rollout_path,
                       CASE WHEN m.explicit THEN m.project
                            ELSE COALESCE(t.project_id, m.project) END AS project_id
                FROM threads t LEFT JOIN membership m ON m.thread_id=t.id;",
        )?;
        let mut put = db.prepare(
            "INSERT OR REPLACE INTO temp.membership(thread_id, project, explicit)
             SELECT key, value, ?2 FROM json_each(?1)",
        )?;
        let hints: HashMap<_, _> = state["thread-project-assignments"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(thread, assignment)| {
                let id = canonical(assignment["projectId"].as_str()?);
                let host = &state["thread-project-membership-host-ids"][thread];
                ((host.is_null() || host == "local" || host == self.host_key.as_str())
                    && assignment["projectKind"] == "local"
                    && names.contains_key(&id))
                .then_some((thread, id))
            })
            .collect();
        put.execute(params![serde_json::to_string(&hints)?, false])?;
        if let Some(ids) = state["projectless-thread-ids"].as_array() {
            db.execute(
                "INSERT OR REPLACE INTO temp.membership(thread_id, project, explicit)
                 SELECT value, NULL, 1 FROM json_each(?1) WHERE type='text'",
                [serde_json::to_string(ids)?],
            )?;
        }
        if let Some(snapshot) = self.sidebar.current() {
            let mut listed = Vec::new();
            for (id, name) in &snapshot.projects {
                if !listed.contains(id) {
                    listed.push(id.clone());
                    names.insert(id.clone(), name.clone());
                }
            }
            // Keep local history accessible when Desktop returns only a partial catalog.
            order.retain(|id| !listed.contains(id));
            listed.append(&mut order);
            order = listed;
            // A missing row keeps the offline result. A present NULL clears it.
            put.execute(params![serde_json::to_string(&snapshot.memberships)?, true])?;
        }
        Ok(ProjectIndex { names, order })
    }

    pub(super) fn projects(&self) -> Result<Value> {
        let db = self.database()?;
        let index = self.project_index(&db)?;
        let mut stmt = db.prepare(&format!(
            "SELECT project_id,COUNT(*) FROM project_threads WHERE {VISIBLE} GROUP BY project_id"
        ))?;
        let counts: HashMap<Option<String>, i64> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let projects: Vec<_> = index.order.iter().map(|id| json!({
            "id": id, "name": index.names[id], "count": counts.get(&Some(id.clone())).copied().unwrap_or_default()
        })).collect();
        Ok(
            json!({"projects":projects,"total":counts.values().sum::<i64>(),"ungrouped":counts.get(&None).copied().unwrap_or_default()}),
        )
    }
}
