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

struct StdioOwner(Arc<super::Thread>);

impl StdioOwner {
    fn new(thread: Arc<super::Thread>) -> Self {
        thread
            .stdio
            .store(true, std::sync::atomic::Ordering::Release);
        Self(thread)
    }
}

impl Drop for StdioOwner {
    fn drop(&mut self) {
        self.0
            .stdio
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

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
    // The caller still owns its subscription while waiting for the command result.
    // Pin this exact worker across unwatch/reconnect until its child has shut down.
    let _owner = initial.owner.upgrade().map(StdioOwner::new);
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
                if method == "turn/start" && message["error"].is_null() {
                    state.note_start_reply(&message["result"]["turn"]);
                }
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
#[path = "app_server_stream_tests.rs"]
mod tests;
