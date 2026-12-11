use super::{
    Action, Command, Outcome, View,
    app_server_state::{IncomingEffect, StreamState},
    app_server_stdio::{StdioAppServer, StreamTransport},
    app_server_tools, native_input,
};
use crate::{
    codex::History,
    codex_goal::{AppServer, thread_loaded},
    settings,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

const DELTA_FLUSH_DELAY: Duration = Duration::from_millis(45);
const RPC_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(25);
const STDIO_IDLE_RELEASE: Duration = Duration::from_secs(8);

pub(super) enum StdioHandoff {
    /// The stdio session ran and exited cleanly (idle release or unwatch).
    Completed,
    /// Another writer (e.g. Codex Desktop's private stdio app-server) holds the
    /// thread writer lock. Caller should fall back to `codex-app-tools` with
    /// the untouched `Command`.
    WriterLocked(Command),
    /// Could not start or attach the bundled stdio app-server before sending
    /// the command. Caller may fall back safely with the untouched `Command`.
    Failed(Command),
}

pub(super) async fn try_run(
    history: &History,
    id: Uuid,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> Result<bool> {
    if !AppServer::available(history.home()) {
        return Ok(false);
    }
    let connected = timeout(Duration::from_secs(3), async {
        let mut server = AppServer::connect_stream(history.home()).await?;
        let loaded = thread_loaded(&mut server, id).await.unwrap_or(false);
        Ok::<_, anyhow::Error>(loaded.then_some(server))
    })
    .await;
    let Some(server) = connected.ok().and_then(Result::ok).flatten() else {
        return Ok(false);
    };
    let mut transport = StreamTransport::WebSocket(server);
    let result = run_loop(
        &mut transport,
        history,
        id,
        None,
        None,
        None,
        None,
        commands,
        updates,
    )
    .await;
    transport.shutdown(id).await;
    result.map(|()| true)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_stdio(
    executable: &Path,
    history: &History,
    id: Uuid,
    initial: Command,
    pending_settings: Option<(String, String)>,
    pending_permission: Option<String>,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> StdioHandoff {
    run_stdio_with_idle(
        executable,
        history,
        id,
        initial,
        pending_settings,
        pending_permission,
        STDIO_IDLE_RELEASE,
        commands,
        updates,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_stdio_with_idle(
    executable: &Path,
    history: &History,
    id: Uuid,
    initial: Command,
    pending_settings: Option<(String, String)>,
    pending_permission: Option<String>,
    idle_release: Duration,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> StdioHandoff {
    let Ok(server) = StdioAppServer::connect(executable, history.home()).await else {
        return StdioHandoff::Failed(initial);
    };
    let mut transport = StreamTransport::Stdio(server);
    let mut state = StreamState::new(id, updates);
    match resume_thread(&mut transport, &mut state, id, pending_permission.as_deref()).await {
        ResumeResult::Ok(reply) => {
            let fallback_title = lookup_fallback_title(history, id).await;
            state.apply_resume(&reply["result"], fallback_title.as_deref());
            state.publish();
        }
        ResumeResult::WriterLocked => {
            transport.shutdown(id).await;
            return StdioHandoff::WriterLocked(initial);
        }
        ResumeResult::Failed => {
            transport.shutdown(id).await;
            return StdioHandoff::Failed(initial);
        }
    }
    let outcome = execute_command(
        &mut transport,
        &mut state,
        initial.request,
        initial.kind,
        pending_settings.as_ref(),
    )
    .await;
    let _ = initial.reply.send(outcome);
    if state.needs_publish {
        state.publish();
    }
    let _ = pump_loop(&mut transport, &mut state, Some(idle_release), commands).await;
    transport.shutdown(id).await;
    StdioHandoff::Completed
}

pub(super) async fn is_thread_loaded(home: &Path, id: Uuid) -> bool {
    if !AppServer::available(home) {
        return false;
    }
    timeout(Duration::from_secs(2), async {
        let mut server = AppServer::connect(home).await?;
        thread_loaded(&mut server, id).await
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    transport: &mut StreamTransport,
    history: &History,
    id: Uuid,
    initial: Option<Command>,
    pending_settings: Option<(String, String)>,
    pending_permission: Option<&str>,
    idle_release: Option<Duration>,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> Result<()> {
    let mut state = StreamState::new(id, updates);
    let resume = match resume_thread(transport, &mut state, id, pending_permission).await {
        ResumeResult::Ok(reply) => reply,
        ResumeResult::WriterLocked => anyhow::bail!("Codex 会话正由其他进程占用"),
        ResumeResult::Failed => anyhow::bail!("Codex App Server 无法加入会话"),
    };
    let fallback_title = lookup_fallback_title(history, id).await;
    state.apply_resume(&resume["result"], fallback_title.as_deref());
    state.publish();
    if let Some(command) = initial {
        let outcome = execute_command(
            transport,
            &mut state,
            command.request,
            command.kind,
            pending_settings.as_ref(),
        )
        .await;
        let _ = command.reply.send(outcome);
        if state.needs_publish {
            state.publish();
        }
    }
    pump_loop(transport, &mut state, idle_release, commands).await
}

async fn pump_loop(
    transport: &mut StreamTransport,
    state: &mut StreamState<'_>,
    idle_release: Option<Duration>,
    commands: &mut mpsc::Receiver<Command>,
) -> Result<()> {
    let mut dirty_since: Option<Instant> = None;
    let mut idle_since: Option<Instant> = state.is_idle().then(Instant::now);
    loop {
        let flush_at = dirty_since
            .map(|since| since + DELTA_FLUSH_DELAY)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        let release_at = idle_release
            .zip(idle_since)
            .map(|(delay, since)| since + delay)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        tokio::select! {
            _ = sleep_until(flush_at), if dirty_since.is_some() => {
                dirty_since = None;
                state.publish();
            }
            _ = sleep_until(release_at), if idle_release.is_some() && idle_since.is_some() => {
                if dirty_since.take().is_some() {
                    state.publish();
                }
                return Ok(());
            }
            message = transport.next_message() => {
                let Some(message) = message? else {
                    anyhow::bail!("Codex App Server 已断开");
                };
                match state.handle_incoming(message) {
                    IncomingEffect::Immediate => {
                        dirty_since = None;
                        state.publish();
                    }
                    IncomingEffect::Deferred => {
                        dirty_since.get_or_insert_with(Instant::now);
                    }
                    IncomingEffect::Closed => {
                        anyhow::bail!("Codex 会话已关闭");
                    }
                    IncomingEffect::None => {}
                }
                idle_since = if state.is_idle() {
                    Some(idle_since.unwrap_or_else(Instant::now))
                } else {
                    None
                };
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    return Ok(());
                };
                if dirty_since.take().is_some() {
                    state.publish();
                }
                let outcome = execute_command(
                    transport,
                    state,
                    command.request,
                    command.kind,
                    None,
                )
                .await;
                let _ = command.reply.send(outcome);
                if dirty_since.take().is_some() || state.needs_publish {
                    state.publish();
                }
                idle_since = state.is_idle().then(Instant::now);
            }
        }
    }
}

enum ResumeResult {
    Ok(Value),
    WriterLocked,
    Failed,
}

async fn resume_thread(
    transport: &mut StreamTransport,
    state: &mut StreamState<'_>,
    id: Uuid,
    pending_permission: Option<&str>,
) -> ResumeResult {
    let mut primary = json!({
        "threadId": id,
        "initialTurnsPage": {
            "limit": 30,
            "sortDirection": "desc",
            "itemsView": "full",
        },
    });
    if let Some((sandbox_mode, _, approval_policy)) =
        pending_permission.and_then(app_server_tools::permission_wire)
    {
        primary["sandbox"] = json!(sandbox_mode);
        primary["approvalPolicy"] = json!(approval_policy);
        primary["approvalsReviewer"] = json!("user");
    }
    match call_and_drain(
        transport,
        "thread/resume",
        primary,
        state,
        Duration::from_secs(8),
    )
    .await
    {
        Ok(reply) if reply["error"].is_null() => return ResumeResult::Ok(reply),
        Ok(reply) if is_writer_lock_error(&reply["error"]) => return ResumeResult::WriterLocked,
        _ => {}
    }
    let mut fallback = json!({"threadId": id, "excludeTurns": false});
    if let Some((sandbox_mode, _, approval_policy)) =
        pending_permission.and_then(app_server_tools::permission_wire)
    {
        fallback["sandbox"] = json!(sandbox_mode);
        fallback["approvalPolicy"] = json!(approval_policy);
        fallback["approvalsReviewer"] = json!("user");
    }
    match call_and_drain(
        transport,
        "thread/resume",
        fallback,
        state,
        Duration::from_secs(8),
    )
    .await
    {
        Ok(reply) if reply["error"].is_null() => ResumeResult::Ok(reply),
        Ok(reply) if is_writer_lock_error(&reply["error"]) => ResumeResult::WriterLocked,
        _ => ResumeResult::Failed,
    }
}

fn is_writer_lock_error(error: &Value) -> bool {
    let Some(message) = error["message"].as_str() else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    lower.contains("active writer")
        || lower.contains("already running")
        || lower.contains("is closing")
        || lower.contains("writer lock")
}

async fn lookup_fallback_title(history: &History, id: Uuid) -> Option<String> {
    let store = history.clone();
    tokio::task::spawn_blocking(move || {
        store
            .thread_session_defaults(id)
            .and_then(|d| d["title"].as_str().map(str::to_owned))
    })
    .await
    .ok()
    .flatten()
}

async fn call_and_drain(
    transport: &mut StreamTransport,
    method: &str,
    params: Value,
    state: &mut StreamState<'_>,
    limit: Duration,
) -> Result<Value> {
    let request_id = transport.send_request(method, params).await?;
    timeout(limit, async {
        while let Some(message) = transport.next_message().await? {
            if message["id"] == request_id && message.get("method").is_none() {
                return Ok(message);
            }
            if !matches!(state.handle_incoming(message), IncomingEffect::None) {
                state.needs_publish = true;
            }
        }
        anyhow::bail!("Codex App Server 已断开")
    })
    .await?
}

async fn execute_command(
    transport: &mut StreamTransport,
    state: &mut StreamState<'_>,
    request: Uuid,
    action: Action,
    model_override: Option<&(String, String)>,
) -> Outcome {
    let Some(view) = state.updates.borrow().clone() else {
        return Outcome::Rejected("桌面会话暂未同步".into());
    };
    let id = state.id;
    let first_send = matches!(action, Action::FirstSend { .. });
    match action {
        Action::Respond { response } => {
            if response.target_request_id.starts_with("async:") {
                let reply_text = match response.async_reply_text(&view) {
                    Ok(text) => text,
                    Err(error) => return Outcome::Rejected(error.to_string()),
                };
                let input = json!([{"type": "text", "text": reply_text, "text_elements": []}]);
                if let Some(active_turn) = view.thread["activeTurnId"].as_str() {
                    let reply = call_and_drain(
                        transport,
                        "turn/steer",
                        json!({
                            "threadId": id,
                            "expectedTurnId": active_turn,
                            "input": input,
                            "clientUserMessageId": request,
                        }),
                        state,
                        SEND_TIMEOUT,
                    )
                    .await;
                    return match reply {
                        Ok(reply) if reply["error"].is_null() => Outcome::Completed(None),
                        Ok(_) => Outcome::Rejected("当前任务已变化，无法回复问题".into()),
                        Err(_) => Outcome::Uncertain,
                    };
                }
                if view.thread["canSend"] != true {
                    return Outcome::Rejected("当前 Codex 会话暂不可回复问题，请刷新后重试".into());
                }
                let reply = call_and_drain(
                    transport,
                    "turn/start",
                    json!({
                        "threadId": id,
                        "input": input,
                        "clientUserMessageId": request,
                    }),
                    state,
                    SEND_TIMEOUT,
                )
                .await;
                return match reply {
                    Ok(reply) if reply["error"].is_null() => Outcome::Completed(None),
                    Ok(_) => Outcome::Rejected("Codex 拒绝接收此回复，请刷新后重试".into()),
                    Err(_) => Outcome::Uncertain,
                };
            }
            let (raw_id, payload) = match response.app_server_response(&view) {
                Ok(pair) => pair,
                Err(error) => return Outcome::Rejected(error.to_string()),
            };
            if transport.send_response(&raw_id, payload).await.is_err() {
                return Outcome::Uncertain;
            }
            let target_id = response.target_request_id.clone();
            let observed = timeout(Duration::from_secs(5), async {
                while state.has_pending_request(&target_id) {
                    let Some(message) = transport.next_message().await? else {
                        anyhow::bail!("Codex App Server 已断开");
                    };
                    if !matches!(state.handle_incoming(message), IncomingEffect::None) {
                        state.publish();
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            if observed.is_ok_and(|result| result.is_ok()) {
                state.publish();
                Outcome::Completed(None)
            } else {
                Outcome::Uncertain
            }
        }
        Action::Send { text, files, tools } | Action::FirstSend { text, files, tools } => {
            if first_send && (!view.turns.is_empty() || !view.messages.is_empty()) {
                return Outcome::Rejected("桌面会话状态已变化".into());
            }
            if view.thread["canSend"] != true {
                return Outcome::Rejected("当前 Codex 会话暂不可发送".into());
            }
            let Ok((mut input, _)) = native_input(&text, &files) else {
                return Outcome::Rejected("无法读取附件路径，请重新上传".into());
            };
            input.extend(tools);
            let mut params = json!({
                "threadId": id,
                "input": input,
                "clientUserMessageId": request,
            });
            if let Some((model, effort)) = model_override {
                params["model"] = json!(model);
                params["effort"] = json!(effort);
            }
            let reply = call_and_drain(transport, "turn/start", params, state, SEND_TIMEOUT).await;
            match reply {
                Ok(reply) if reply["error"]["code"].as_i64().is_some() => {
                    Outcome::Rejected("Codex 拒绝发送此消息，请刷新后重试".into())
                }
                Ok(reply) => reply["result"]["turn"]["id"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map_or(Outcome::Uncertain, |turn| Outcome::Accepted(turn.to_owned())),
                Err(_) => Outcome::Uncertain,
            }
        }
        Action::Steer {
            text,
            expected,
            files,
        } => {
            if view.thread["activeTurnId"].as_str() != Some(expected.as_str())
                || view.thread["pendingRequests"].as_u64().unwrap_or(1) != 0
            {
                return Outcome::Rejected("当前任务已变化，无法追加指令".into());
            }
            let Ok((input, _)) = native_input(&text, &files) else {
                return Outcome::Rejected("无法读取附件路径，请重新上传".into());
            };
            let reply = call_and_drain(
                transport,
                "turn/steer",
                json!({
                    "threadId": id,
                    "expectedTurnId": expected,
                    "input": input,
                    "clientUserMessageId": request,
                }),
                state,
                SEND_TIMEOUT,
            )
            .await;
            match reply {
                Ok(reply) if reply["error"]["code"].as_i64().is_some() => {
                    Outcome::Rejected("当前任务已变化，无法追加指令".into())
                }
                Ok(reply) => {
                    let turn = reply["result"]["turnId"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&expected)
                        .to_owned();
                    Outcome::Accepted(turn)
                }
                Err(_) => Outcome::Uncertain,
            }
        }
        Action::Interrupt { expected } => {
            if view.thread["activeTurnId"].as_str() != Some(expected.as_str()) {
                return Outcome::Rejected("当前任务已结束或已变化".into());
            }
            let reply = call_and_drain(
                transport,
                "turn/interrupt",
                json!({"threadId": id, "turnId": expected}),
                state,
                RPC_TIMEOUT,
            )
            .await;
            match reply {
                Ok(reply) if reply["error"]["code"].as_i64().is_some() => {
                    Outcome::Rejected("当前任务已结束或无法中断".into())
                }
                Ok(_) => Outcome::Interrupted(expected),
                Err(_) => Outcome::Uncertain,
            }
        }
        Action::Settings { input } => {
            if settings::model_request(&view, &input).is_err() {
                return Outcome::Rejected("桌面设置已变化，请刷新后重试".into());
            }
            let mut params = json!({
                "threadId": id,
                "model": input["model"],
                "effort": input["effort"],
            });
            if let Some(tier) = input.get("serviceTier") {
                params["serviceTier"] = if tier == "default" {
                    Value::Null
                } else {
                    tier.clone()
                };
            }
            if let Some(mode) = input["mode"].as_str() {
                params["collaborationMode"] = json!({
                    "mode": mode,
                    "settings": {
                        "model": input["model"],
                        "reasoning_effort": input["effort"],
                        "developer_instructions": null,
                    }
                });
            }
            let reply =
                call_and_drain(transport, "thread/settings/update", params, state, RPC_TIMEOUT)
                    .await;
            let reply = match reply {
                Ok(reply) if reply["error"]["code"].as_i64() == Some(-32601) => {
                    state.plan_mode_supported = false;
                    state.publish();
                    if input
                        .get("mode")
                        .is_some_and(|mode| *mode != view.thread["mode"])
                    {
                        return Outcome::Rejected("此版本的 Codex 不支持切换计划模式".into());
                    }
                    let mut params = json!({
                        "threadId": id,
                        "excludeTurns": true,
                        "model": input["model"],
                        "config": {"model_reasoning_effort": input["effort"]},
                    });
                    if let Some(tier) = input.get("serviceTier") {
                        params["serviceTier"] = if tier == "default" {
                            Value::Null
                        } else {
                            tier.clone()
                        };
                    }
                    let reply =
                        call_and_drain(transport, "thread/resume", params, state, RPC_TIMEOUT).await;
                    if let Ok(response) = &reply
                        && response["error"].is_null()
                        && !settings::resume_confirms_model(&input, &view.thread, &response["result"])
                    {
                        return Outcome::Uncertain;
                    }
                    reply
                }
                other => other,
            };
            match reply {
                Ok(reply) if reply["error"]["code"].as_i64().is_some() => {
                    Outcome::Rejected("Codex 拒绝更新模型设置，请刷新后重试".into())
                }
                Ok(reply) => {
                    state.apply_settings_change(&input, &reply["result"]);
                    state.publish();
                    Outcome::Completed(None)
                }
                Err(_) => Outcome::Uncertain,
            }
        }
        Action::Permission { input } => {
            if settings::permission_request(&view, &input).is_err() {
                return Outcome::Rejected("会话权限已变化，请重新打开权限面板".into());
            }
            let Some(permission_id) = input["value"].as_str() else {
                return Outcome::Rejected("权限选项无效".into());
            };
            let Some((sandbox_mode, sandbox_type, approval_policy)) =
                app_server_tools::permission_wire(permission_id)
            else {
                return Outcome::Rejected("权限选项无效".into());
            };
            let reply = call_and_drain(
                transport,
                "thread/resume",
                json!({
                    "threadId": id,
                    "excludeTurns": true,
                    "sandbox": sandbox_mode,
                    "approvalPolicy": approval_policy,
                    "approvalsReviewer": "user",
                }),
                state,
                RPC_TIMEOUT,
            )
            .await;
            match reply {
                Ok(reply) if reply["error"]["code"].as_i64().is_some() => {
                    Outcome::Rejected("Codex 拒绝更新会话权限，请刷新后重试".into())
                }
                Ok(reply) => {
                    let data = &reply["result"];
                    if data["sandbox"]["type"] == sandbox_type
                        && data["approvalPolicy"] == approval_policy
                    {
                        state.apply_permission_resume(data);
                        state.publish();
                        Outcome::Completed(None)
                    } else {
                        Outcome::Uncertain
                    }
                }
                Err(_) => Outcome::Uncertain,
            }
        }
        _ => Outcome::Rejected("Codex 桌面接口不支持此操作".into()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::requests;
    use futures::{SinkExt, StreamExt};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
    };
    use tokio::net::UnixListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    #[tokio::test]
    async fn streams_live_messages_and_approves_commands_over_app_server_socket() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("s-").tempdir_in("/tmp")?;
        let home = dir.path().join("h");
        let control = home.join("app-server-control");
        fs::create_dir_all(&control)?;
        fs::set_permissions(&control, fs::Permissions::from_mode(0o700))?;
        let sock = control.join("app-server-control.sock");
        let listener = UnixListener::bind(&sock)?;
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;

        let thread = Uuid::new_v4();
        let db = rusqlite::Connection::open(home.join("state_5.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER DEFAULT 0, rollout_path TEXT, updated_at_ms INTEGER);",
        )?;
        db.execute(
            "INSERT INTO threads VALUES (?1, 'Live Test', '/tmp', 0, '', 1000)",
            [thread.to_string()],
        )?;
        drop(db);
        let history = History::open(&home)?;
        let canonical_home = home.canonicalize()?;

        let approval_reply = Arc::new(Mutex::new(None::<Value>));
        let recorded_reply = approval_reply.clone();
        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let msg: Value = serde_json::from_str(&text).unwrap();
                if msg.get("method").is_none() && msg["id"] == 99 {
                    *recorded_reply.lock().unwrap() = Some(msg["result"].clone());
                    let resolved = json!({
                        "method": "serverRequest/resolved",
                        "params": {"threadId": thread, "requestId": 99},
                    });
                    ws.send(Message::Text(resolved.to_string().into()))
                        .await
                        .unwrap();
                    continue;
                }
                let Some(method) = msg["method"].as_str() else {
                    continue;
                };
                let id = msg["id"].clone();
                if id.is_null() {
                    continue;
                }
                match method {
                    "initialize" => {
                        ws.send(Message::Text(
                            json!({"id": id, "result": {"codexHome": canonical_home}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/loaded/list" => {
                        ws.send(Message::Text(
                            json!({"id": id, "result": {"data": [thread]}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/resume" => {
                        ws.send(Message::Text(
                            json!({
                                "id": id,
                                "result": {
                                    "thread": {
                                        "id": thread,
                                        "name": "Live Test",
                                        "cwd": "/tmp",
                                        "updatedAt": 1700000000,
                                        "status": {"type": "active", "activeFlags": ["waitingOnApproval"]},
                                    },
                                    "model": "gpt-5.4",
                                    "reasoningEffort": "high",
                                    "sandbox": {"type": "workspaceWrite"},
                                    "approvalPolicy": "on-request",
                                    "approvalsReviewer": "user",
                                    "initialTurnsPage": {
                                        "data": [{
                                            "id": "turn-1",
                                            "status": "inProgress",
                                            "items": [{
                                                "type": "agentMessage",
                                                "id": "msg-1",
                                                "text": "Working..."
                                            }]
                                        }]
                                    }
                                }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await
                        .unwrap();
                        ws.send(Message::Text(
                            json!({
                                "id": 99,
                                "method": "item/commandExecution/requestApproval",
                                "params": {
                                    "threadId": thread,
                                    "turnId": "turn-1",
                                    "itemId": "cmd-1",
                                    "kind": "command",
                                    "command": "echo ok",
                                    "cwd": "/tmp",
                                    "availableDecisions": ["accept", "decline"]
                                }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    _ => {}
                }
            }
        });

        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (view_tx, mut view_rx) = watch::channel(None);
        let client_task =
            tokio::spawn(async move { try_run(&history, thread, &mut cmd_rx, &view_tx).await });

        let view = timeout(Duration::from_secs(3), async {
            loop {
                view_rx.changed().await.unwrap();
                if let Some(view) = view_rx.borrow().clone()
                    && view.thread["requests"]
                        .as_array()
                        .is_some_and(|r| !r.is_empty())
                {
                    return view;
                }
            }
        })
        .await?;
        assert!(view.app_server_live);
        let req = &view.thread["requests"][0];
        assert_eq!(req["kind"], "command");
        assert_eq!(req["actionable"], true);

        let response: requests::Response = serde_json::from_value(json!({
            "requestId": Uuid::new_v4(),
            "targetRequestId": req["id"],
            "expectedTurnId": req["turnId"],
            "expectedFingerprint": req["fingerprint"],
            "decision": "accept",
        }))?;
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(Command {
                kind: Action::Respond { response },
                request: Uuid::new_v4(),
                reply: reply_tx,
            })
            .await
            .unwrap();
        let outcome = timeout(Duration::from_secs(3), reply_rx).await??;
        assert!(matches!(outcome, Outcome::Completed(None)));
        assert_eq!(
            *approval_reply.lock().unwrap(),
            Some(json!({"decision": "accept"}))
        );
        assert!(
            view_rx
                .borrow()
                .as_ref()
                .unwrap()
                .thread["requests"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        drop(cmd_tx);
        assert!(timeout(Duration::from_secs(3), client_task).await???);
        server_task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn stdio_app_server_runs_turn_approves_command_and_releases_on_idle() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("st-").tempdir_in("/tmp")?;
        let home = dir.path().join("home");
        fs::create_dir_all(&home)?;
        let thread = Uuid::new_v4();
        let db = rusqlite::Connection::open(home.join("state_5.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER DEFAULT 0, rollout_path TEXT, updated_at_ms INTEGER);",
        )?;
        db.execute(
            "INSERT INTO threads VALUES (?1, 'Stdio Test', '/tmp', 0, '', 1000)",
            [thread.to_string()],
        )?;
        drop(db);
        let history = History::open(&home)?;
        let log_path = dir.path().join("decision.json");
        let script = dir.path().join("fake-codex");
        fs::write(
            &script,
            format!(
                r#"#!/bin/sh
exec python3 -u -c '
import json, sys
tid = "{thread}"
log_path = "{log}"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if "method" not in msg and msg.get("id") == 77:
        open(log_path, "w").write(json.dumps(msg["result"]))
        print(json.dumps({{"method": "serverRequest/resolved", "params": {{"threadId": tid, "requestId": 77}}}}))
        print(json.dumps({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "turnId": "turn-9", "itemId": "msg-9", "delta": "All done"}}}}))
        print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "turn-9", "status": "completed", "items": []}}}}}}))
        print(json.dumps({{"method": "thread/status/changed", "params": {{"threadId": tid, "status": {{"type": "idle"}}}}}}))
        continue
    m = msg.get("method")
    req_id = msg.get("id")
    if req_id is None:
        continue
    if m == "initialize":
        print(json.dumps({{"id": req_id, "result": {{}}}}))
    elif m == "thread/resume":
        print(json.dumps({{"id": req_id, "result": {{
            "thread": {{"id": tid, "name": "Stdio Test", "cwd": "/tmp", "updatedAt": 1700000000, "status": {{"type": "idle"}}}},
            "model": "gpt-5.4",
            "reasoningEffort": "high",
            "sandbox": {{"type": "workspaceWrite"}},
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "initialTurnsPage": {{"data": []}}
        }}}}))
    elif m == "turn/start":
        content = msg["params"]["input"]
        assert msg["params"]["threadId"] == tid
        assert [part["text"] for part in content] == ["run ls"]
        print(json.dumps({{"method": "thread/status/changed", "params": {{"threadId": tid, "status": {{"type": "active", "activeFlags": ["waitingOnApproval"]}}}}}}))
        print(json.dumps({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "turn-9", "status": "inProgress", "items": []}}}}}}))
        print(json.dumps({{"method": "item/completed", "params": {{"threadId": tid, "turnId": "turn-9", "item": {{"id": "prompt-9", "type": "userMessage", "content": content}}}}}}))
        print(json.dumps({{"id": req_id, "result": {{"turn": {{"id": "turn-9", "status": "inProgress"}}}}}}))
        print(json.dumps({{
            "id": 77,
            "method": "item/commandExecution/requestApproval",
            "params": {{
                "threadId": tid, "turnId": "turn-9", "itemId": "cmd-9",
                "kind": "command", "command": "ls -la", "cwd": "/tmp",
                "availableDecisions": ["accept", "decline"]
            }}
        }}))
'
"#,
                thread = thread,
                log = log_path.display()
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;

        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (view_tx, mut view_rx) = watch::channel(None);
        let (send_reply_tx, send_reply_rx) = tokio::sync::oneshot::channel();
        let initial = Command {
            kind: Action::FirstSend {
                text: "run ls".into(),
                files: Vec::new(),
                tools: Vec::new(),
            },
            request: Uuid::new_v4(),
            reply: send_reply_tx,
        };
        let task = tokio::spawn(async move {
            run_stdio_with_idle(
                &script,
                &history,
                thread,
                initial,
                None,
                None,
                Duration::from_millis(120),
                &mut cmd_rx,
                &view_tx,
            )
            .await
        });

        let send_outcome = timeout(Duration::from_secs(5), send_reply_rx).await??;
        assert!(matches!(send_outcome, Outcome::Accepted(ref t) if t == "turn-9"));

        let view = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(view) = view_rx.borrow().clone()
                    && view.thread["requests"]
                        .as_array()
                        .is_some_and(|r| !r.is_empty())
                {
                    return view;
                }
                view_rx.changed().await.unwrap();
            }
        })
        .await?;
        assert!(view.app_server_live);
        let req = &view.thread["requests"][0];
        assert_eq!(req["kind"], "command");
        assert_eq!(req["actionable"], true);

        let response: requests::Response = serde_json::from_value(json!({
            "requestId": Uuid::new_v4(),
            "targetRequestId": req["id"],
            "expectedTurnId": req["turnId"],
            "expectedFingerprint": req["fingerprint"],
            "decision": "accept",
        }))?;
        let (approve_tx, approve_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(Command {
                kind: Action::Respond { response },
                request: Uuid::new_v4(),
                reply: approve_tx,
            })
            .await
            .unwrap();
        let outcome = timeout(Duration::from_secs(5), approve_rx).await??;
        assert!(matches!(outcome, Outcome::Completed(None)));

        // After turn completes, stdio app-server auto-releases after idle_release.
        let handoff = timeout(Duration::from_secs(5), task).await??;
        assert!(matches!(handoff, StdioHandoff::Completed));
        let recorded: Value = serde_json::from_str(&fs::read_to_string(&log_path)?)?;
        assert_eq!(recorded, json!({"decision": "accept"}));
        let final_view = view_rx.borrow().clone().unwrap();
        let transcript: Vec<_> = final_view
            .messages
            .iter()
            .filter(|message| matches!(message["role"].as_str(), Some("user" | "assistant")))
            .map(|message| (&message["role"], &message["text"]))
            .collect();
        assert_eq!(
            transcript,
            vec![
                (&json!("user"), &json!("run ls")),
                (&json!("assistant"), &json!("All done"))
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn stdio_app_server_returns_writer_locked_without_consuming_command() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("wl-").tempdir_in("/tmp")?;
        let home = dir.path().join("home");
        fs::create_dir_all(&home)?;
        let thread = Uuid::new_v4();
        let db = rusqlite::Connection::open(home.join("state_5.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER DEFAULT 0, rollout_path TEXT, updated_at_ms INTEGER);",
        )?;
        db.execute(
            "INSERT INTO threads VALUES (?1, 'Locked Test', '/tmp', 0, '', 1000)",
            [thread.to_string()],
        )?;
        drop(db);
        let history = History::open(&home)?;
        let script = dir.path().join("fake-codex-locked");
        fs::write(
            &script,
            r#"#!/bin/sh
exec python3 -u -c '
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    m = msg.get("method")
    req_id = msg.get("id")
    if req_id is None: continue
    if m == "initialize":
        print(json.dumps({"id": req_id, "result": {}}))
    elif m == "thread/resume":
        print(json.dumps({"id": req_id, "error": {"code": -32600, "message": "thread already has an active writer"}}))
'
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;

        let (_cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (view_tx, _view_rx) = watch::channel(None);
        let (reply_tx, _reply_rx) = tokio::sync::oneshot::channel();
        let initial = Command {
            kind: Action::Send {
                text: "hello".into(),
                files: Vec::new(),
                tools: Vec::new(),
            },
            request: Uuid::new_v4(),
            reply: reply_tx,
        };
        let handoff = run_stdio_with_idle(
            &script,
            &history,
            thread,
            initial,
            None,
            None,
            Duration::from_millis(100),
            &mut cmd_rx,
            &view_tx,
        )
        .await;
        assert!(matches!(handoff, StdioHandoff::WriterLocked(_)));
        Ok(())
    }
}
