use super::{
    Action, Command, ControlMode, Desktop, Outcome, View,
    app_server_stream::{self, StdioHandoff},
    app_server_tools,
    control::Route,
    desktop_turn::merge_live_turn,
};
use crate::{
    app_tools::{self, Tool},
    codex::{History, LiveThreadState},
    codex_peer::Stream,
    files::attachment_prompt,
    requests::RolloutQuestionScanner,
    settings,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, sleep_until, timeout},
};
use uuid::Uuid;

#[path = "delegated_permissions.rs"]
mod presets;

#[path = "desktop_item_pages.rs"]
mod item_pages;

const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1200);
const APP_SERVER_CHECK_INTERVAL: Duration = Duration::from_secs(6);
const LEGACY_IPC_CHECK_INTERVAL: Duration = Duration::from_secs(30);

// A daemon sharing CODEX_HOME may be unrelated to Desktop. Require Desktop's
// own local thread identity and loaded status before asking the daemon to join.
pub(super) async fn desktop_loaded(desktop: &Desktop, id: Uuid) -> bool {
    if !crate::codex_goal::AppServer::available(desktop.history.home()) {
        return false;
    }
    let probe = async {
        let history = desktop.history.clone();
        let anchor = tokio::task::spawn_blocking(move || history.anchor(&id.to_string())).await??;
        let mut stream = desktop.tools.connect(Tool::ReadThread).await?;
        let activity = read_status(&mut stream, &anchor, id, false).await?;
        Ok::<_, anyhow::Error>(matches!(activity.status.as_str(), "active" | "idle"))
    };
    matches!(timeout(Duration::from_secs(3), probe).await, Ok(Ok(true)))
}

pub(super) async fn run(
    desktop: &Desktop,
    id: Uuid,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> Result<()> {
    let tools = &desktop.tools;
    let history = &desktop.history;
    let mode = desktop.mode;
    let lookup = history.clone();
    let anchor = tokio::task::spawn_blocking(move || lookup.anchor(&id.to_string())).await??;
    let bundled_cli = if mode == ControlMode::Standalone {
        desktop.reply_fork.cli_path().await
    } else {
        None
    };
    let mut stream = tools.connect(Tool::ReadThread).await?;
    #[cfg(target_os = "linux")]
    let mut bridge = crate::codex_bridge::Session::new(&stream, history.home(), id);
    let mut epoch = Uuid::new_v4();
    let mut revision = 0;
    let mut next_refresh = tokio::time::Instant::now();
    let mut check_app_server = interval(APP_SERVER_CHECK_INTERVAL);
    check_app_server.set_missed_tick_behavior(MissedTickBehavior::Delay);
    check_app_server.reset();
    let mut check_legacy = interval(LEGACY_IPC_CHECK_INTERVAL);
    check_legacy.set_missed_tick_behavior(MissedTickBehavior::Delay);
    check_legacy.reset();
    let question_scanner = Arc::new(Mutex::new(RolloutQuestionScanner::default()));
    let mut previous = None;
    let mut route = Route::Observe;
    let mut desktop_active = false;
    let mut last_active = false;
    let mut pages = item_pages::ItemPages::default();
    let mut force_refresh = false;
    let mut pending_settings: Option<(String, String, Option<Instant>)> = None;
    let mut preset_available = false;
    let mut updated = None;
    let mut pending_controls: Option<(Value, String)> = None;
    loop {
        tokio::select! {
            _ = sleep_until(next_refresh) => {
                let mut activity = read_status(&mut stream, &anchor, id, last_active).await?;
                if !last_active
                    && activity.status == "active"
                    && let Ok(latest) = read_status(&mut stream, &anchor, id, true).await
                {
                    activity = latest;
                }
                pages.expand(tools, &anchor, id, activity.active_turn.as_ref().and(activity.live_turn.as_mut()));
                desktop_active = matches!(activity.status.as_str(), "idle" | "active");
                last_active = activity.status == "active";
                let poll_delay = if last_active || activity.pending {
                    ACTIVE_POLL_INTERVAL
                } else {
                    IDLE_POLL_INTERVAL
                };
                next_refresh = tokio::time::Instant::now() + poll_delay;
                let selected = Route::select(mode, &activity.status, bundled_cli.is_some(), tools.catalog().can_message());
                let can_preset = selected == Route::Delegate
                    && activity.can_send && activity.status == "notLoaded"
                    && desktop.reply_fork.supports_presets();
                updated = activity.updated_at;
                if route != selected || can_preset != preset_available {
                    if route != selected { pending_settings = None; }
                    preset_available = can_preset;
                    force_refresh = true;
                    route = selected;
                    epoch = Uuid::new_v4();
                    pending_controls = None;
                }
                #[cfg(target_os = "linux")]
                let bridge_controls = bridge.refresh(
                    selected == Route::Delegate && desktop_active, &mut epoch, last_active, force_refresh,
                ).await;
                #[cfg(not(target_os = "linux"))]
                let bridge_controls: Option<Value> = None;
                let store = history.clone();
                let scanner = question_scanner.clone();
                let prior = previous.take();
                let force = std::mem::take(&mut force_refresh);
                let active_settings = pending_settings.as_ref().map(|(m, e, _)| (m.clone(), e.clone()));
                let active_controls = pending_controls.as_ref().map(|(c, _)| c.clone());
                let (view, stamp, defaults_snapshot) = tokio::task::spawn_blocking(move || {
                    let live_state = store.live_thread_state(id);
                    let defaults = live_state.as_ref().map(|s| s.defaults.clone());
                    let file_stamp = live_state
                        .as_ref()
                        .and_then(|s| rollout_stamp_for_path(store.home(), &s.rollout_path));
                    let stamp = file_stamp.map(|file| {
                        (
                            activity.clone(),
                            route,
                            active_settings.clone(),
                            active_controls.clone(),
                            bridge_controls.clone(),
                            defaults.clone(),
                            file,
                        )
                    });
                    let view = if !force && stamp.is_some() && stamp == prior {
                        None
                    } else {
                        let mut scanner = scanner.lock().expect("question scanner mutex poisoned");
                        let mut view = read_view(
                            &store,
                            id,
                            activity,
                            route,
                            live_state.as_ref(),
                            &mut scanner,
                            active_settings.as_ref(),
                            active_controls.as_ref(),
                            can_preset,
                            epoch,
                        )?;
                        if let Some(controls) = bridge_controls {
                            view.thread["controls"] = controls;
                        }
                        Some(view)
                    };
                    Ok::<_, anyhow::Error>((view, stamp, defaults))
                }).await??;
                if let Some((model, effort, Some(sent_at))) = &pending_settings {
                    let matched = defaults_snapshot.as_ref().is_some_and(|d| {
                        d["model"].as_str() == Some(model.as_str())
                            && d["reasoningEffort"].as_str() == Some(effort.as_str())
                    });
                    if matched || sent_at.elapsed() >= Duration::from_secs(15) {
                        pending_settings = None;
                    }
                }
                previous = stamp;
                let Some(mut view) = view else { continue };
                view.thread["revision"] = json!(revision);
                if !updates.borrow().as_ref().is_some_and(|last| {
                    last.epoch == epoch
                        && last.app_server == view.app_server
                        && last.disabled_plugins == view.disabled_plugins
                        && last.thread == view.thread
                        && last.messages == view.messages
                }) {
                    revision += 1;
                    view.thread["revision"] = json!(revision);
                    updates.send_replace(Some(Arc::new(view)));
                }
            }
            _ = check_app_server.tick(), if mode.follows_desktop() && desktop_active => {
                if app_server_stream::is_thread_loaded(history.home(), id).await {
                    bail!("Codex 共享 App Server 实时通道已就绪");
                }
            }
            _ = check_legacy.tick(), if mode.follows_desktop() => {
                if timeout(Duration::from_secs(2), super::discover_owner(desktop, id)).await.is_ok_and(|result| result.is_ok()) {
                    bail!("Codex 实时 IPC 已恢复");
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { return Ok(()) };
                let Some(command) = command.for_view(updates) else { continue };
                let current = updates.borrow().clone().filter(|view| view.epoch == epoch);
                if route == Route::Observe || current.is_none() {
                    let _ = command.reply.send(Outcome::Rejected("当前仅可查看，未连接可控制此会话的 Codex 服务".into()));
                    continue;
                }
                if route == Route::Standalone && matches!(command.kind, Action::Send { .. } | Action::FirstSend { .. }) {
                    let Some(cli) = bundled_cli.as_deref() else {
                        let _ = command.reply.send(Outcome::Rejected("独立执行服务不可用".into()));
                        continue;
                    };
                    if !read_status(&mut stream, &anchor, id, false).await.is_ok_and(|a| a.status == "notLoaded" && a.can_send) {
                        let _ = command.reply.send(Outcome::Rejected("会话状态已变化，未启动独立执行".into()));
                        next_refresh = tokio::time::Instant::now();
                        continue;
                    }
                    let staged_settings = pending_settings.as_ref().map(|(m, e, _)| (m.clone(), e.clone()));
                    let staged_permission = pending_controls.as_ref().map(|(_, perm)| perm.clone());
                    match app_server_stream::run_stdio(
                        cli,
                        history,
                        id,
                        command,
                        staged_settings,
                        staged_permission,
                        commands,
                        updates,
                    )
                    .await
                    {
                        StdioHandoff::Completed => {
                            pending_settings = None;
                            pending_controls = None;
                            epoch = Uuid::new_v4();
                            updates.send_replace(None);
                            previous = None;
                            force_refresh = true;
                            next_refresh = tokio::time::Instant::now();
                            continue;
                        }
                        StdioHandoff::WriterLocked(returned) => {
                            let _ = returned.reply.send(Outcome::Rejected("会话已有其他写入进程，消息未发送".into()));
                        }
                        StdioHandoff::Failed(returned) => {
                            let _ = returned.reply.send(Outcome::Rejected("无法建立独立执行连接，消息未发送".into()));
                        }
                    }
                    next_refresh = tokio::time::Instant::now();
                    continue;
                }
                if route != Route::Delegate && !matches!(command.kind, Action::Permission { .. } | Action::Settings { .. }) {
                    let _ = command.reply.send(Outcome::Rejected("当前模式无法通过桌面工具代发".into()));
                    continue;
                }
                #[cfg(target_os = "linux")]
                if let Some(view) = current.as_deref().filter(|v| v.can_bridge_permission())
                    && let Some(outcome) = bridge.before(view, &command.kind).await
                {
                    let _ = command.reply.send(outcome);
                    force_refresh = true;
                    next_refresh = tokio::time::Instant::now();
                    continue;
                }
                let outcome = match current.as_deref() {
                    Some(view) => execute_desktop_tools(
                        presets::Presets { desktop, stream: &mut stream, anchor: &anchor, id, updated },
                        view,
                        command.request,
                        command.kind,
                        &mut pending_settings,
                        &mut pending_controls,
                    )
                    .await,
                    None => Outcome::Rejected("当前 Codex 会话暂不可发送".into()),
                };
                let _ = command.reply.send(outcome);
                force_refresh = true;
                next_refresh = tokio::time::Instant::now();
            }
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Activity {
    status: String,
    can_send: bool,
    active_turn: Option<String>,
    pending: bool,
    updated_at: Option<u64>,
    live_turn: Option<Value>,
}

impl Activity {
    fn can_steer(&self) -> bool {
        self.active_turn.is_some() && !self.pending
    }
}

async fn read_status(
    stream: &mut Stream,
    anchor: &str,
    id: Uuid,
    include_turn: bool,
) -> Result<Activity> {
    let mut args = json!({"threadId":id,"hostId":"local","includeTurns":include_turn});
    if include_turn {
        args["turnLimit"] = json!(1);
        args["includeOutputs"] = json!(false);
        args["maxOutputCharsPerItem"] = json!(0);
    }
    let value = app_tools::call(stream, anchor, Uuid::new_v4(), Tool::ReadThread, args).await?;
    let thread = &value["thread"];
    ensure!(
        value["schemaVersion"] == 1
            && thread["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                == Some(id)
            && thread["kind"] == "codex"
            && thread["hostId"] == "local",
        "未确认本机 Codex 会话身份"
    );
    let status = thread["status"]["type"]
        .as_str()
        .filter(|status| matches!(*status, "notLoaded" | "idle" | "active" | "systemError"))
        .context("桌面会话状态无效")?;
    let flags = &thread["status"]["activeFlags"];
    let empty_flags = flags.as_array().is_some_and(Vec::is_empty);
    let live_turn =
        if status == "active" && include_turn && value["page"]["order"] == "newest_first" {
            value["turns"]
                .as_array()
                .and_then(|turns| match turns.as_slice() {
                    [turn] if turn["status"] == "inProgress" => Some(turn.clone()),
                    _ => None,
                })
        } else {
            None
        };
    let active_turn = live_turn
        .as_ref()
        .and_then(|turn| turn["id"].as_str())
        .filter(|turn| {
            (1..=200).contains(&turn.encode_utf16().count()) && !turn.chars().any(char::is_control)
        })
        .map(str::to_owned);
    Ok(Activity {
        status: status.to_owned(),
        can_send: matches!(status, "notLoaded" | "idle") && (flags.is_null() || empty_flags),
        active_turn,
        pending: status == "active" && !empty_flags,
        updated_at: thread["updatedAt"].as_u64(),
        live_turn,
    })
}

fn rollout_stamp_for_path(home: &Path, relative: &Path) -> Option<(PathBuf, u64, SystemTime)> {
    if relative.as_os_str().is_empty() {
        return None;
    }
    let path = home.join(relative);
    let (path, metadata) = match fs::metadata(&path) {
        Ok(metadata) => (path, metadata),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl")) =>
        {
            let path = path.with_extension("jsonl.zst");
            let metadata = fs::metadata(&path).ok()?;
            (path, metadata)
        }
        _ => return None,
    };
    if metadata.is_file() {
        Some((path, metadata.len(), metadata.modified().ok()?))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn read_view(
    history: &History,
    id: Uuid,
    activity: Activity,
    route: Route,
    live_state: Option<&LiveThreadState>,
    scanner: &mut RolloutQuestionScanner,
    pending_settings: Option<&(String, String)>,
    pending_controls: Option<&Value>,
    can_preset: bool,
    epoch: Uuid,
) -> Result<View> {
    let (mut thread, mut messages, requests, defaults) = if let Some(live_state) = live_state {
        let messages = history
            .read_latest_messages(id, &live_state.rollout_path)
            .unwrap_or_default();
        let requests =
            history.rollout_async_questions_incremental(id, &live_state.rollout_path, scanner);
        let thread = json!({
            "id": id,
            "title": live_state.title,
            "cwd": live_state.cwd,
            "updatedAt": live_state.updated_at,
        });
        (thread, messages, requests, Some(&live_state.defaults))
    } else {
        let params = json!({"id":id});
        let page = history
            .rpc("history.read", &params, &Value::Null)
            .or_else(|_| history.rpc("thread.read", &params, &Value::Null))?
            .context("找不到本机会话")?;
        let thread = page["thread"].clone();
        ensure!(thread["id"] == json!(id), "历史会话与桌面会话不匹配");
        let messages = page["messages"].as_array().cloned().unwrap_or_default();
        let requests = history.rollout_async_questions(id);
        (thread, messages, requests, None)
    };
    if let Some(live_turn) = activity.live_turn.as_ref() {
        merge_live_turn(id, epoch, live_turn, &mut messages);
    }
    let local_stdio = route == Route::Standalone;
    let delegated = route == Route::Delegate;
    let requests = if delegated { requests } else { Vec::new() };
    let owner = local_stdio || !requests.is_empty();
    thread["controlSource"] = json!(match route {
        Route::Observe => "observe",
        Route::Delegate => "delegated",
        Route::Standalone => "standalone",
    });
    thread["owner"] = json!(owner);
    thread["synchronized"] = json!(true);
    thread["runtimeStatus"] = json!(activity.status);
    thread["canSend"] = json!(route != Route::Observe && activity.can_send);
    thread["canSteer"] = json!(delegated && activity.can_steer());
    thread["activeTurnId"] = json!(activity.active_turn);
    thread["canResumeForSend"] = json!(route != Route::Observe && activity.can_send);
    thread["textOnlySend"] = json!(!local_stdio);
    thread["modelSettingControls"] = json!({"planMode":false,"serviceTier":false});
    thread["canSendFileReferences"] = json!(route != Route::Observe);
    thread["pendingRequests"] = json!(usize::from(activity.pending));
    thread["requests"] = json!(requests);
    thread["canInterrupt"] = json!(false);
    if thread.get("mode").is_none_or(Value::is_null) {
        thread["mode"] = json!("default");
    }
    if route == Route::Observe || thread.get("model").is_none() {
        thread["model"] = Value::Null;
    }
    if route == Route::Observe || thread.get("reasoningEffort").is_none() {
        thread["reasoningEffort"] = Value::Null;
    }
    if let Some((model, effort)) = pending_settings {
        thread["model"] = json!(model);
        thread["reasoningEffort"] = json!(effort);
    } else if route != Route::Observe
        && let Some(defaults) = defaults
    {
        if let Some(model) = defaults["model"].as_str() {
            thread["model"] = json!(model);
        }
        if let Some(effort) = defaults["reasoningEffort"].as_str() {
            thread["reasoningEffort"] = json!(effort);
        }
    }
    thread["controls"] = if can_preset {
        presets::controls(epoch, id, activity.updated_at, pending_controls)
    } else if local_stdio {
        pending_controls.cloned().unwrap_or_else(|| {
            let mut controls = defaults
                .map(app_server_tools::permission_from_resume)
                .unwrap_or_else(|| settings::permission(&Value::Null));
            controls["permissionDescription"] = json!(format!(
                "独立执行，已保存的设置为{}",
                controls["permissionDescription"].as_str().unwrap_or("未知")
            ));
            controls
        })
    } else {
        settings::unconfirmed_permission(delegated)
    };
    if route == Route::Observe {
        thread["reason"] = json!("仅可查看。未连接此会话的原生控制通道，请在 Codex 桌面操作。");
    } else if activity.pending {
        thread["reason"] = json!("Codex 正在等待审批或交互确认，请在桌面处理。");
    } else if !activity.can_send && !activity.can_steer() {
        thread["reason"] = json!("请等待 Codex 当前操作结束，或在本机查看会话状态。");
    }
    Ok(View {
        thread,
        messages,
        epoch,
        app_tools: true,
        app_server: local_stdio,
        app_server_live: false,
        turns: Vec::new(),
        native_goal: None,
        expanded: Default::default(),
        activities: Default::default(),
        pending: Default::default(),
        inline: Default::default(),
        reply_turns: Default::default(),
        disabled_plugins: Vec::new(),
    })
}

async fn execute_desktop_tools(
    mut context: presets::Presets<'_>,
    view: &View,
    request: Uuid,
    action: Action,
    pending_settings: &mut Option<(String, String, Option<Instant>)>,
    pending_controls: &mut Option<(Value, String)>,
) -> Outcome {
    let id = context.id;
    let anchor = context.anchor;
    match action {
        Action::DelegatedFirstSend { .. } => context.first(view, request, action).await,
        Action::Permission { input } if !view.app_server => {
            context.change(view, &input, pending_controls).await
        }
        Action::Permission { input } => {
            if settings::permission_request(view, &input).is_err() {
                return Outcome::Rejected("会话权限已变化，请重新打开权限面板".into());
            }
            let Some(permission_id) = input["value"].as_str() else {
                return Outcome::Rejected("权限选项无效".into());
            };
            let Some((_, sandbox_type, approval_policy)) =
                app_server_tools::permission_wire(permission_id)
            else {
                return Outcome::Rejected("权限选项无效".into());
            };
            let controls = app_server_tools::permission_from_resume(&json!({
                "sandbox": {"type": sandbox_type},
                "approvalPolicy": approval_policy,
                "approvalsReviewer": "user",
            }));
            *pending_controls = Some((controls, permission_id.to_owned()));
            Outcome::Completed(None)
        }
        Action::Settings { input } => {
            if settings::model_request(view, &input).is_err() {
                return Outcome::Rejected("桌面设置已变化，请刷新后重试".into());
            }
            if input
                .get("mode")
                .is_some_and(|mode| *mode != view.thread["mode"])
            {
                return Outcome::Rejected("当前 Codex 会话暂不支持切换计划模式".into());
            }
            if input
                .get("serviceTier")
                .and_then(Value::as_str)
                .is_some_and(|tier| tier != "default")
            {
                return Outcome::Rejected("当前 Codex 会话暂不支持切换速度档位".into());
            }
            let (Some(model), Some(effort)) = (input["model"].as_str(), input["effort"].as_str())
            else {
                return Outcome::Rejected("模型设置无效".into());
            };
            *pending_settings = Some((model.to_owned(), effort.to_owned(), None));
            Outcome::Completed(None)
        }
        Action::Respond { response } => {
            respond_async(context.stream, anchor, id, view, request, response).await
        }
        Action::Send { text, files, tools } => {
            if !tools.is_empty() {
                return Outcome::Rejected("工具代发不支持随消息发送技能或插件".into());
            }
            if view.thread["canSend"] != true {
                return Outcome::Rejected("当前 Codex 会话暂不可发送".into());
            }
            if !context.verify_send(view, pending_controls).await {
                return Outcome::Rejected("无法复核会话预设，消息未发送，请重新确认权限".into());
            }
            let model_override = pending_settings
                .as_ref()
                .map(|(m, e, _)| (m.as_str(), Some(e.as_str())));
            let outcome = send(
                context.stream,
                anchor,
                id,
                request,
                Action::Send { text, files, tools },
                model_override,
                pending_controls.is_some(),
            )
            .await;
            if matches!(outcome, Outcome::Completed(_)) {
                let now = Instant::now();
                if let Some((_, _, sent_at)) = pending_settings {
                    *sent_at = Some(now);
                }
            }
            outcome
        }
        Action::Steer { .. } => {
            if view.thread["canSteer"] == true {
                send(context.stream, anchor, id, request, action, None, false).await
            } else {
                Outcome::Rejected("当前 Codex 会话暂不可追加指令".into())
            }
        }
        Action::FirstSend { .. } => {
            Outcome::Rejected("无法通过本机 Codex 服务发送首条消息，请重试".into())
        }
        _ => Outcome::Rejected("Codex 桌面接口不支持此操作".into()),
    }
}

async fn respond_async(
    stream: &mut Stream,
    anchor: &str,
    id: Uuid,
    view: &View,
    request: Uuid,
    response: crate::requests::Response,
) -> Outcome {
    let reply_text = match response.async_reply_text(view) {
        Ok(text) => text,
        Err(error) => return Outcome::Rejected(error.to_string()),
    };
    let Ok(activity) = read_status(stream, anchor, id, true).await else {
        return Outcome::Rejected("未确认 Codex 当前会话可以回复，请刷新后重试".into());
    };
    if activity.pending || (!activity.can_send && !activity.can_steer()) {
        return Outcome::Rejected("当前 Codex 会话暂不可回复问题，请刷新后重试".into());
    }
    let args = json!({"threadId": id, "hostId": "local", "prompt": reply_text});
    let result = app_tools::call(stream, anchor, request, Tool::SendMessage, args).await;
    if result.is_ok_and(|value| value["threadId"] == json!(id)) {
        Outcome::Completed(None)
    } else {
        Outcome::Uncertain
    }
}

async fn send(
    stream: &mut Stream,
    anchor: &str,
    id: Uuid,
    request: Uuid,
    action: Action,
    model_override: Option<(&str, Option<&str>)>,
    require_unloaded: bool,
) -> Outcome {
    let (text, files, expected) = match action {
        Action::Send { text, files, tools } if tools.is_empty() => (text, files, None),
        Action::Steer {
            text,
            expected,
            files,
        } => (text, files, Some(expected)),
        Action::Send { .. } => {
            return Outcome::Rejected("Codex 桌面接口不支持随此消息发送技能或插件".into());
        }
        _ => return Outcome::Rejected("Codex 桌面接口不支持此操作".into()),
    };
    if text.trim().is_empty() && files.is_empty() {
        return Outcome::Rejected("请输入消息或选择附件".into());
    }
    // The desktop message tool takes a string. Reuse the same verified local file
    // references as Desktop's app-tool creation path.
    let Ok(prompt) = attachment_prompt(&text, &files, false) else {
        return Outcome::Rejected("无法读取附件路径，请重新上传".into());
    };
    if !read_status(stream, anchor, id, expected.is_some())
        .await
        .is_ok_and(|activity| match expected.as_deref() {
            Some(turn) => activity.can_steer() && activity.active_turn.as_deref() == Some(turn),
            None => activity.can_send && (!require_unloaded || activity.status == "notLoaded"),
        })
    {
        return Outcome::Rejected("未确认 Codex 当前会话可以发送，请刷新后重试".into());
    }
    let mut args = json!({"threadId":id,"hostId":"local","prompt":prompt});
    if expected.is_none()
        && let Some((model, effort)) = model_override
    {
        args["model"] = json!(model);
        if let Some(effort) = effort {
            args["thinking"] = json!(effort);
        }
    }
    let result = app_tools::call(stream, anchor, request, Tool::SendMessage, args).await;
    if result.is_ok_and(|value| value["threadId"] == json!(id)) {
        Outcome::Completed(None)
    } else {
        Outcome::Uncertain
    }
}
