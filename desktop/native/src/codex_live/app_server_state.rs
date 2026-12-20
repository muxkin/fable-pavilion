use super::{View, app_server_tools, projection::project};
use crate::{requests, tool_activity};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

const MAX_TURNS: usize = 128;

pub(super) enum IncomingEffect {
    None,
    Deferred,
    Immediate,
    Closed,
}

pub(super) struct StreamState<'a> {
    pub(super) id: Uuid,
    id_str: String,
    epoch: Uuid,
    revision: u64,
    state: Value,
    pub(super) updates: &'a watch::Sender<Option<Arc<View>>>,
    pub(super) standalone: bool,
    pub(super) closed: bool,
    pub(super) needs_publish: bool,
    pub(super) plan_mode_supported: bool,
    pub(super) last_settings: Option<Value>,
}

impl<'a> StreamState<'a> {
    pub(super) fn new(id: Uuid, updates: &'a watch::Sender<Option<Arc<View>>>) -> Self {
        Self {
            id,
            id_str: id.to_string(),
            epoch: Uuid::new_v4(),
            revision: 0,
            state: json!({
                "id": id,
                "hostId": "local",
                "title": "未命名会话",
                "cwd": "",
                "updatedAt": 0,
                "threadRuntimeStatus": {"type": "idle"},
                "turns": [],
                "requests": [],
                "latestModel": null,
                "latestReasoningEffort": null,
                "latestThreadSettings": {},
                "latestCollaborationMode": {"mode": "default"},
            }),
            updates,
            standalone: false,
            closed: false,
            needs_publish: false,
            plan_mode_supported: true,
            last_settings: None,
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        let pending_empty = self.state["requests"].as_array().is_none_or(Vec::is_empty);
        if !pending_empty {
            return false;
        }
        if self.state["threadRuntimeStatus"]["type"] == "active" {
            return false;
        }
        !self.state["turns"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|turn| turn["status"] == "inProgress")
    }

    pub(super) fn apply_resume(&mut self, data: &Value, fallback_title: Option<&str>) {
        let thread = &data["thread"];
        let title = thread["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or(fallback_title)
            .or_else(|| thread["preview"].as_str().filter(|s| !s.trim().is_empty()))
            .unwrap_or("未命名会话");
        self.state["title"] = json!(title);
        if let Some(cwd) = data["cwd"].as_str().or_else(|| thread["cwd"].as_str()) {
            self.state["cwd"] = json!(cwd);
        }
        if let Some(ts) = thread["updatedAt"].as_i64() {
            self.state["updatedAt"] = json!(normalize_ms_i64(ts));
        }
        if thread["status"].is_object() {
            self.state["threadRuntimeStatus"] = thread["status"].clone();
        }
        if !data["model"].is_null() {
            self.state["latestModel"] = data["model"].clone();
        } else if !thread["model"].is_null() {
            self.state["latestModel"] = thread["model"].clone();
        }
        if !data["reasoningEffort"].is_null() {
            self.state["latestReasoningEffort"] = data["reasoningEffort"].clone();
        } else if !thread["reasoningEffort"].is_null() {
            self.state["latestReasoningEffort"] = thread["reasoningEffort"].clone();
        }
        if data["collaborationMode"].is_object() {
            self.state["latestCollaborationMode"] = data["collaborationMode"].clone();
        }
        self.apply_permission_resume(data);
        if !data["serviceTier"].is_null() {
            self.state["latestThreadSettings"]["serviceTier"] = data["serviceTier"].clone();
        }
        if data["disabledPluginIds"].is_array() {
            self.state["latestThreadSettings"]["disabledPluginIds"] =
                data["disabledPluginIds"].clone();
        }
        let mut turns: Vec<Value> = if let Some(page) = data["initialTurnsPage"]["data"].as_array()
        {
            page.iter().rev().map(normalize_turn).collect()
        } else if let Some(list) = thread["turns"].as_array() {
            let skip = list.len().saturating_sub(MAX_TURNS);
            list.iter().skip(skip).map(normalize_turn).collect()
        } else {
            Vec::new()
        };
        if turns.len() > MAX_TURNS {
            turns.drain(..turns.len() - MAX_TURNS);
        }
        self.state["turns"] = Value::Array(turns);
    }

    fn apply_permission_resume(&mut self, data: &Value) {
        let settings = self.state["latestThreadSettings"]
            .as_object_mut()
            .expect("latestThreadSettings object");
        if !data["activePermissionProfile"].is_null() {
            settings.insert(
                "activePermissionProfile".into(),
                data["activePermissionProfile"].clone(),
            );
        } else {
            let controls = app_server_tools::permission_from_resume(data);
            if let Some(id) = controls["permission"]
                .as_str()
                .filter(|p| p.starts_with(':'))
            {
                settings.insert("activePermissionProfile".into(), json!({"id": id}));
            } else {
                settings.remove("activePermissionProfile");
            }
        }
        if !data["sandbox"].is_null() {
            settings.insert("sandboxPolicy".into(), data["sandbox"].clone());
        }
        if !data["approvalPolicy"].is_null() {
            settings.insert("approvalPolicy".into(), data["approvalPolicy"].clone());
        }
        if !data["approvalsReviewer"].is_null() {
            settings.insert(
                "approvalsReviewer".into(),
                data["approvalsReviewer"].clone(),
            );
        }
    }

    pub(super) fn apply_thread_settings(&mut self, ts: &Value) {
        // Keep the actual event separate from the merged state so an old value
        // cannot confirm a change omitted from the incoming notification.
        self.last_settings = Some(ts.clone());
        if !ts["model"].is_null() {
            self.state["latestModel"] = ts["model"].clone();
        }
        if let Some(effort) = ts.get("effort").or_else(|| ts.get("reasoningEffort")) {
            self.state["latestReasoningEffort"] = effort.clone();
        }
        if ts.get("sandboxPolicy").is_some() && ts.get("activePermissionProfile").is_none() {
            self.state["latestThreadSettings"]["activePermissionProfile"] = Value::Null;
        }
        if ts["collaborationMode"].is_object() {
            self.state["latestCollaborationMode"] = ts["collaborationMode"].clone();
        }
        if let (Some(dst), Some(src)) = (
            self.state["latestThreadSettings"].as_object_mut(),
            ts.as_object(),
        ) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    }

    pub(super) fn has_pending_request(&self, target_id: &str) -> bool {
        self.state["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|req| requests::request_id(req).as_deref() == Some(target_id))
    }

    fn close(&mut self) -> IncomingEffect {
        // A close can arrive while a command is waiting for its RPC reply.
        self.closed = true;
        self.updates.send_replace(None);
        IncomingEffect::Closed
    }

    pub(super) fn handle_incoming(&mut self, msg: Value) -> IncomingEffect {
        let Some(method) = msg["method"].as_str() else {
            return IncomingEffect::None;
        };
        let params = &msg["params"];
        if params["threadId"].as_str() != Some(self.id_str.as_str()) {
            return IncomingEffect::None;
        }
        // Server-initiated request (has both `id` and `method`).
        if msg.get("id").is_some_and(|id| !id.is_null()) {
            let Some(req_id) = requests::request_id(&msg) else {
                return IncomingEffect::None;
            };
            let list = self.state["requests"]
                .as_array_mut()
                .expect("requests array");
            if let Some(slot) = list
                .iter_mut()
                .find(|existing| requests::request_id(existing).as_deref() == Some(&req_id))
            {
                *slot = msg;
            } else {
                list.push(msg);
            }
            return IncomingEffect::Immediate;
        }
        match method {
            "serverRequest/resolved" => {
                let target = &params["requestId"];
                let target_str = match target {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                };
                if let Some(target_str) = target_str
                    && let Some(list) = self.state["requests"].as_array_mut()
                {
                    let before = list.len();
                    list.retain(|req| requests::request_id(req).as_deref() != Some(&target_str));
                    if list.len() != before {
                        return IncomingEffect::Immediate;
                    }
                }
                IncomingEffect::None
            }
            "thread/status/changed" => {
                if params["status"]["type"] == "notLoaded" {
                    return self.close();
                }
                if params["status"].is_object() {
                    self.state["threadRuntimeStatus"] = params["status"].clone();
                    return IncomingEffect::Immediate;
                }
                IncomingEffect::None
            }
            "thread/name/updated" => {
                if let Some(name) = params["threadName"]
                    .as_str()
                    .or_else(|| params["name"].as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    self.state["title"] = json!(name);
                    return IncomingEffect::Immediate;
                }
                IncomingEffect::None
            }
            "thread/settings/updated" => {
                if params["threadSettings"].is_object() {
                    self.apply_thread_settings(&params["threadSettings"]);
                    return IncomingEffect::Immediate;
                }
                IncomingEffect::None
            }
            "turn/started" | "turn/completed" => {
                if params["turn"].is_object() {
                    self.upsert_turn(normalize_turn(&params["turn"]));
                    return IncomingEffect::Immediate;
                }
                IncomingEffect::None
            }
            "item/started" | "item/completed" => {
                if let (Some(turn_id), true) =
                    (params["turnId"].as_str(), params["item"].is_object())
                {
                    self.upsert_item(turn_id, params["item"].clone());
                    return IncomingEffect::Immediate;
                }
                IncomingEffect::None
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                if let (Some(turn_id), Some(item_id), Some(delta)) = (
                    params["turnId"].as_str(),
                    params["itemId"].as_str(),
                    params["delta"].as_str(),
                ) {
                    let kind = if method == "item/plan/delta" {
                        "plan"
                    } else {
                        "agentMessage"
                    };
                    self.append_item_text(turn_id, item_id, kind, "text", delta, None);
                    return IncomingEffect::Deferred;
                }
                IncomingEffect::None
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let (Some(turn_id), Some(item_id), Some(delta)) = (
                    params["turnId"].as_str(),
                    params["itemId"].as_str(),
                    params["delta"].as_str(),
                ) {
                    let field = if method == "item/reasoning/summaryTextDelta" {
                        "summary"
                    } else {
                        "content"
                    };
                    self.append_reasoning_text(turn_id, item_id, field, delta);
                    return IncomingEffect::Deferred;
                }
                IncomingEffect::None
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(turn_id), Some(item_id), Some(delta)) = (
                    params["turnId"].as_str(),
                    params["itemId"].as_str(),
                    params["delta"].as_str(),
                ) {
                    self.append_item_text(
                        turn_id,
                        item_id,
                        "commandExecution",
                        "aggregatedOutput",
                        delta,
                        Some(tool_activity::FIELD_LIMIT + 4),
                    );
                    return IncomingEffect::Deferred;
                }
                IncomingEffect::None
            }
            "thread/closed" | "thread/deleted" => self.close(),
            _ => IncomingEffect::None,
        }
    }

    fn upsert_turn(&mut self, mut incoming: Value) {
        let Some(turn_id) = incoming["id"].as_str().map(str::to_owned) else {
            return;
        };
        let turns = self.state["turns"].as_array_mut().expect("turns array");
        if let Some(existing) = turns.iter_mut().find(|t| t["id"] == turn_id) {
            // Completion notifications can contain just the final answer.
            // Only full snapshots own the item list. Older servers also send
            // empty status-only turns without an itemsView.
            let partial = match incoming["itemsView"].as_str() {
                Some("full") => false,
                Some(_) => true,
                None => incoming["items"].as_array().is_none_or(Vec::is_empty),
            };
            if partial {
                let summary = std::mem::replace(&mut incoming["items"], existing["items"].take());
                *existing = incoming;
                if let Value::Array(items) = summary {
                    for item in items {
                        self.upsert_item(&turn_id, item);
                    }
                }
            } else {
                *existing = incoming;
            }
        } else {
            turns.push(incoming);
            if turns.len() > MAX_TURNS {
                turns.drain(..turns.len() - MAX_TURNS);
            }
        }
    }

    fn upsert_item(&mut self, turn_id: &str, mut item: Value) {
        if let Some(text) = item["aggregatedOutput"].as_str()
            && text.len() > tool_activity::FIELD_LIMIT + 4
        {
            let limit = text.ceil_char_boundary(tool_activity::FIELD_LIMIT + 1);
            item["aggregatedOutput"] = Value::String(text[..limit].to_owned());
        }
        let turn = self.ensure_turn(turn_id);
        let items = turn["items"].as_array_mut().expect("turn items array");
        if let Some(item_id) = item["id"].as_str()
            && let Some(existing) = items.iter_mut().find(|entry| entry["id"] == item_id)
        {
            *existing = item;
        } else {
            items.push(item);
        }
    }

    fn append_item_text(
        &mut self,
        turn_id: &str,
        item_id: &str,
        default_type: &str,
        field: &str,
        delta: &str,
        cap: Option<usize>,
    ) {
        let turn = self.ensure_turn(turn_id);
        let items = turn["items"].as_array_mut().expect("turn items array");
        let entry = if let Some(existing) = items.iter_mut().find(|e| e["id"] == item_id) {
            existing
        } else {
            items.push(json!({"id": item_id, "type": default_type, field: ""}));
            items.last_mut().unwrap()
        };
        if let Some(existing) = entry[field].as_str() {
            if cap.is_some_and(|limit| existing.len() >= limit) {
                return;
            }
            let mut updated = String::with_capacity(existing.len() + delta.len());
            updated.push_str(existing);
            updated.push_str(delta);
            if let Some(limit) = cap
                && updated.len() > limit
            {
                let cut = updated.floor_char_boundary(limit);
                updated.truncate(cut);
            }
            entry[field] = Value::String(updated);
        } else {
            let mut text = delta.to_owned();
            if let Some(limit) = cap
                && text.len() > limit
            {
                let cut = text.floor_char_boundary(limit);
                text.truncate(cut);
            }
            entry[field] = Value::String(text);
        }
    }

    fn append_reasoning_text(&mut self, turn_id: &str, item_id: &str, field: &str, delta: &str) {
        let turn = self.ensure_turn(turn_id);
        let items = turn["items"].as_array_mut().expect("turn items array");
        let entry = if let Some(existing) = items.iter_mut().find(|e| e["id"] == item_id) {
            existing
        } else {
            items.push(json!({"id": item_id, "type": "reasoning", "summary": [], "content": []}));
            items.last_mut().unwrap()
        };
        if !entry[field].is_array() {
            entry[field] = json!([]);
        }
        let parts = entry[field].as_array_mut().expect("reasoning array");
        if let Some(Value::String(last)) = parts.last_mut() {
            if last.len() < 32 * 1024 {
                last.push_str(delta);
            }
        } else {
            parts.push(Value::String(delta.to_owned()));
        }
    }

    pub(super) fn note_start_reply(&mut self, turn: &Value) {
        // A successful reply can precede turn/started. Do not arm the idle
        // release timer in this gap or overwrite an earlier completion.
        if turn["status"] == "inProgress"
            && let Some(id) = turn["id"].as_str().filter(|id| !id.is_empty())
        {
            self.ensure_turn(id);
            self.needs_publish = true;
        }
    }

    fn ensure_turn(&mut self, turn_id: &str) -> &mut Value {
        let turns = self.state["turns"].as_array_mut().expect("turns array");
        if let Some(pos) = turns.iter().position(|t| t["id"] == turn_id) {
            return &mut turns[pos];
        }
        turns.push(json!({
            "id": turn_id,
            "status": "inProgress",
            "items": [],
        }));
        if turns.len() > MAX_TURNS {
            turns.drain(..turns.len() - MAX_TURNS);
        }
        turns.last_mut().unwrap()
    }

    pub(super) fn publish(&mut self) {
        if self.closed {
            return;
        }
        self.needs_publish = false;
        self.revision += 1;
        let mut view = project(self.id, &self.state, self.revision, self.epoch);
        view.app_tools = true;
        view.app_server = true;
        view.app_server_live = true;
        view.thread["controlSource"] = json!(if self.standalone {
            "standalone"
        } else {
            "shared"
        });
        view.thread["modelSettingControls"]["planMode"] = json!(self.plan_mode_supported);
        view.thread["canSendFileReferences"] = json!(true);
        view.thread["canSteer"] =
            json!(view.thread["activeTurnId"].is_string() && view.thread["pendingRequests"] == 0);
        self.updates.send_replace(Some(Arc::new(view)));
    }
}

fn normalize_ms_i64(value: i64) -> i64 {
    if value > 0 && value < 10_000_000_000 {
        value.saturating_mul(1000)
    } else {
        value
    }
}

fn normalize_turn(turn: &Value) -> Value {
    let mut normalized = turn.clone();
    if let Some(started) = normalized["startedAt"].as_u64()
        && started > 0
        && started < 10_000_000_000
    {
        normalized["startedAt"] = json!(started.saturating_mul(1000));
    }
    if normalized.get("items").is_none_or(|v| !v.is_array()) {
        normalized["items"] = json!([]);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_summaries_preserve_user_inputs_and_update_answers_in_place() {
        let id = Uuid::new_v4();
        let (updates, _) = watch::channel(None);
        let mut state = StreamState::new(id, &updates);
        let user =
            |i| json!({"type":"userMessage","id":i,"content":[{"type":"text","text":"same"}]});
        let answer = |text| json!({"type":"agentMessage","id":"a","text":text});
        for item in [user("u1"), answer("partial"), user("u2")] {
            state.handle_incoming(json!({"method":"item/completed",
                "params":{"threadId":id,"turnId":"t","item":item}}));
        }
        let complete = |view, items| {
            json!({"method":"turn/completed","params":{"threadId":id,
            "turn":{"id":"t","status":"completed","itemsView":view,"items":items}}})
        };
        for view in ["summary", "summary", "notLoaded"] {
            let items = if view == "summary" {
                vec![answer("done")]
            } else {
                vec![]
            };
            state.handle_incoming(complete(view, items));
            assert_eq!(
                state.state["turns"][0]["items"],
                json!([user("u1"), answer("done"), user("u2")])
            );
        }
        state.handle_incoming(complete("full", vec![user("u2")]));
        assert_eq!(state.state["turns"][0]["items"], json!([user("u2")]));
    }

    #[test]
    fn settings_notifications_are_scoped_and_explicit_null_clears_effort() {
        let id = Uuid::new_v4();
        let (updates, _) = watch::channel(None);
        let mut state = StreamState::new(id, &updates);
        let event = |thread, settings| {
            json!({"method":"thread/settings/updated",
            "params":{"threadId":thread,"threadSettings":settings}})
        };
        state.handle_incoming(event(Uuid::new_v4(), json!({"effort":"high"})));
        assert!(state.last_settings.is_none());
        state.handle_incoming(event(id, json!({"reasoningEffort":"low"})));
        assert_eq!(state.state["latestReasoningEffort"], "low");
        state.handle_incoming(event(id, json!({"effort":null,"reasoningEffort":"low"})));
        assert!(state.state["latestReasoningEffort"].is_null());
    }
}
