#[cfg(feature = "official-plugins")]
use crate::{
    app_tools::Tool,
    codex::History,
    codex_live::{Action, Desktop, Outcome, Thread},
    codex_peer::Endpoint,
    codex_voice::{Session, Voice},
    conversations, history_media, settings,
};
#[cfg(feature = "official-plugins")]
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[cfg(feature = "official-plugins")]
use serde_json::Value;
#[cfg(feature = "official-plugins")]
use serde_json::json;
use std::path::PathBuf;
#[cfg(feature = "official-plugins")]
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
#[cfg(feature = "official-plugins")]
use uuid::Uuid;

/// Instance policy, never selected by a remote request or a connection failure.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ControlMode {
    /// Prefer a verified native owner and otherwise use advertised desktop tools.
    #[default]
    Auto,
    Desktop,
    /// The host explicitly designates its local App Server as the session owner.
    Shared,
    Delegated,
    Standalone,
}

impl ControlMode {
    fn is_auto(&self) -> bool {
        *self == Self::Auto
    }

    #[cfg(feature = "official-plugins")]
    pub(crate) fn follows_desktop(self) -> bool {
        matches!(self, Self::Auto | Self::Desktop)
    }

    #[cfg(feature = "official-plugins")]
    pub(crate) fn allows_delegation(self) -> bool {
        matches!(self, Self::Auto | Self::Delegated)
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(crate) struct Availability {
    #[serde(default)]
    pub control_mode: ControlMode,
    pub history: bool,
    pub desktop: bool,
    #[serde(default)]
    pub ipc_online: bool,
    #[serde(default)]
    pub app_tool_messages: bool,
    pub open: bool,
    pub create: bool,
    #[serde(default)]
    pub create_attachments: bool,
    #[serde(default)]
    pub create_tools: bool,
    #[serde(default)]
    pub bundled_app_server: bool,
    #[serde(default)]
    pub delegated_permissions: bool,
    pub rename: bool,
    pub fork: bool,
    pub fork_reply: bool,
    #[serde(default)]
    pub voice: bool,
    #[serde(default)]
    pub usage_reset: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Options {
    #[serde(default, skip_serializing_if = "ControlMode::is_auto")]
    pub control_mode: ControlMode,
    pub home: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub executable: Option<PathBuf>,
    pub app_tools: Option<PathBuf>,
    pub cli: Option<PathBuf>,
    pub explicit: bool,
}

pub(crate) fn voice_sdp(sdp: &str) -> bool {
    if sdp.len() > 64 * 1024 || sdp.lines().next() != Some("v=0") {
        return false;
    }
    let mut audio_tracks = 0;
    let mut data_channels = 0;
    for media in sdp.lines().filter_map(|line| line.strip_prefix("m=")) {
        match media.split_ascii_whitespace().next() {
            Some("audio") => audio_tracks += 1,
            Some("application") => data_channels += 1,
            _ => return false,
        }
    }
    audio_tracks == 1 && data_channels <= 1
}

#[cfg(feature = "official-plugins")]
const IPC_MISS_COOLDOWN: Duration = Duration::from_secs(30);

#[cfg(feature = "official-plugins")]
pub(crate) struct Local {
    history: History,
    desktop: Option<Desktop>,
    voice: Option<Voice>,
    ipc_online: Arc<AtomicBool>,
    refreshing: Arc<AtomicBool>,
    refreshed_once: Arc<AtomicBool>,
    last_ipc_miss: Arc<Mutex<Option<Instant>>>,
}

#[cfg(feature = "official-plugins")]
impl Local {
    pub(crate) fn open(options: &Options, read_only: bool, named: bool) -> Result<Self> {
        let home = options.home.as_deref().context("尚未配置 Codex 目录")?;
        let history = History::open(home)?;
        let endpoint = if read_only {
            None
        } else {
            Endpoint::discover(home, options, named)
        };
        let voice = if read_only {
            None
        } else {
            Voice::new(
                endpoint.as_ref().and_then(Endpoint::executable),
                options.cli.as_deref(),
                history.clone(),
                named,
            )
        };
        let desktop = endpoint.map(|endpoint| {
            Desktop::new(
                endpoint,
                history.clone(),
                options.cli.as_deref(),
                options.control_mode,
            )
        });
        Ok(Self {
            history,
            desktop,
            voice,
            ipc_online: Arc::new(AtomicBool::new(false)),
            refreshing: Arc::new(AtomicBool::new(false)),
            refreshed_once: Arc::new(AtomicBool::new(false)),
            last_ipc_miss: Arc::new(Mutex::new(None)),
        })
    }

    pub(crate) fn availability(&self) -> Availability {
        let catalog = self
            .desktop
            .as_ref()
            .map(|desktop| desktop.tools.catalog())
            .unwrap_or_default();
        let ipc_online = self.ipc_online.load(Ordering::Relaxed);
        let bundled_app_server = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.reply_fork.supports_blank());
        let control_mode = self.desktop.as_ref().map(|d| d.mode).unwrap_or_default();
        let delegated = control_mode.allows_delegation() && catalog.can_message();
        let standalone = control_mode == ControlMode::Standalone
            && bundled_app_server
            && catalog.has(Tool::ReadThread);
        let create =
            (delegated && catalog.can_create()) || (standalone && catalog.has(Tool::Projects));
        Availability {
            control_mode,
            history: true,
            desktop: self.desktop.is_some(),
            ipc_online,
            app_tool_messages: delegated,
            open: catalog.has(Tool::Open),
            create,
            create_attachments: create,
            create_tools: standalone && create,
            bundled_app_server,
            delegated_permissions: delegated
                && self
                    .desktop
                    .as_ref()
                    .is_some_and(|d| d.reply_fork.supports_presets()),
            rename: catalog.has(Tool::Rename),
            fork: catalog.has(Tool::Fork),
            fork_reply: self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.reply_fork.supported()),
            voice: self.voice.is_some(),
            usage_reset: catalog.has(Tool::UsageReset),
        }
    }

    pub(crate) async fn connected(&self) -> bool {
        let Some(desktop) = &self.desktop else {
            return false;
        };
        let (ipc, tools, server) = tokio::join!(
            desktop.ipc_available(),
            desktop.tools.connected(),
            tokio::time::timeout(
                Duration::from_secs(2),
                crate::codex_goal::AppServer::connect(self.history.home()),
            ),
        );
        ipc || tools || server.is_ok_and(|result| result.is_ok())
    }

    pub(crate) async fn refresh(&self) -> Availability {
        let Some(desktop) = self.desktop.clone() else {
            return self.availability();
        };
        if !self.refreshed_once.swap(true, Ordering::AcqRel) {
            self.run_refresh_probes(desktop).await;
            return self.availability();
        }
        // Periodic refreshes run in the background so slow probes never block
        // live `codex/view` or `codex/execute` calls on the single stdio pipe.
        if !self.refreshing.swap(true, Ordering::AcqRel) {
            let ipc_online = self.ipc_online.clone();
            let refreshing = self.refreshing.clone();
            let last_ipc_miss = self.last_ipc_miss.clone();
            tokio::spawn(async move {
                run_probes(&desktop, &ipc_online, &last_ipc_miss).await;
                refreshing.store(false, Ordering::Release);
            });
        }
        self.availability()
    }

    async fn run_refresh_probes(&self, desktop: Desktop) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        run_probes(&desktop, &self.ipc_online, &self.last_ipc_miss).await;
        self.refreshing.store(false, Ordering::Release);
    }

    pub(crate) fn owns_stdio(&self) -> bool {
        self.desktop.as_ref().is_some_and(Desktop::owns_stdio)
    }

    pub(crate) fn subscribe(&self, id: Uuid) -> Option<Arc<Thread>> {
        self.desktop.as_ref()?.subscribe(id)
    }

    pub(crate) fn start_voice(&self, thread: Uuid, session: Uuid, sdp: &str) -> Result<Session> {
        self.voice
            .as_ref()
            .context(crate::codex_voice::Failure("Codex 语音尚未启用"))?
            .start(thread, session, sdp)
    }

    pub(crate) async fn read(
        &self,
        method: &str,
        params: &Value,
        query: &Value,
        live: Option<&Thread>,
    ) -> Result<Option<Value>> {
        match method {
            "models.list" => {
                if let Some(desktop) = &self.desktop {
                    return desktop.models().await.map(Some);
                }
                let history = self.history.clone();
                tokio::task::spawn_blocking(move || history.models().map(Some)).await?
            }
            "content.read" => {
                let id = thread_id(&params["id"])?;
                let message_id = query["messageId"]
                    .as_str()
                    .filter(|value| !value.is_empty() && value.encode_utf16().count() <= 500)
                    .context("消息 ID 无效")?;
                if let Some(view) = live.and_then(|live| live.view.borrow().clone())
                    && let Some(mut message) = view
                        .messages
                        .iter()
                        .find(|message| message["id"] == message_id)
                        .cloned()
                {
                    if let Some(text) = view.expanded.get(message_id) {
                        message["text"] = json!(text);
                        message["truncated"] = json!(false);
                    }
                    if let Some(details) = view.activities.get(message_id) {
                        crate::tool_activity::apply_details(&mut message, details);
                    }
                    return Ok(Some(json!({"message":message})));
                }
                let history = self.history.clone();
                let message_id = message_id.to_owned();
                tokio::task::spawn_blocking(move || history.content(id, &message_id)).await?
            }
            "skills.list" | "plugins.list" => {
                let catalog = if query["creation"] == "1" {
                    let desktop = self.desktop.as_ref().context("尚未连接 Codex")?;
                    ensure!(
                        self.availability().create_tools,
                        "此 Codex 桌面版本不支持新会话工具"
                    );
                    let cwd = if let Some(raw_path) = query["projectPath"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        let raw = raw_path.to_owned();
                        tokio::task::spawn_blocking(move || {
                            let canonical = std::fs::canonicalize(&raw)
                                .context("所选电脑文件夹不存在或不可访问")?;
                            ensure!(canonical.is_dir(), "所选路径不是文件夹");
                            Ok::<_, anyhow::Error>(canonical)
                        })
                        .await??
                    } else {
                        let id = params["id"].as_str().context("会话 ID 无效")?.to_owned();
                        let lookup = self.history.clone();
                        let anchor = tokio::task::spawn_blocking(move || lookup.anchor(&id)).await??;
                        let project = query["projectId"]
                            .as_str()
                            .filter(|value| !value.is_empty());
                        let (cwd, _) =
                            conversations::destination(&desktop.tools, &self.history, &anchor, project)
                                .await?;
                        cwd
                    };
                    let home = self.history.home().to_owned();
                    tokio::task::spawn_blocking(move || {
                        crate::tools_catalog::Catalog::scan(&home, &cwd, &[])
                    })
                    .await??
                } else {
                    self.tools(thread_id(&params["id"])?, live).await?
                };
                let skills = method == "skills.list";
                let name = if skills { "skills" } else { "plugins" };
                Ok(Some(json!({name:catalog.list(skills)})))
            }
            "controls.read" => {
                let id = params["id"].as_str().context("会话 ID 无效")?;
                let live_view = live.and_then(|live| live.view.borrow().clone());
                let writable_view = live_view.as_ref().filter(|view| view.supports_controls());
                let mut controls = settings::view_controls(live_view.as_deref());
                if let (Some(desktop), Some(view), Ok(thread)) =
                    (&self.desktop, writable_view, Uuid::parse_str(id))
                {
                    desktop.goals.enrich(&mut controls, thread, view).await;
                }
                Ok(Some(controls))
            }
            "creation.projects" => {
                let desktop = self.desktop.as_ref().context("尚未连接 Codex")?;
                let id = params["id"].as_str().context("会话 ID 无效")?.to_owned();
                let lookup = self.history.clone();
                let anchor = tokio::task::spawn_blocking(move || lookup.anchor(&id)).await??;
                let projects =
                    conversations::projects(&desktop.tools, self.history.clone(), &anchor).await?;
                Ok(Some(json!({"projects":projects})))
            }
            "usage.read" => {
                let refresh = query["refresh"].as_str() == Some("1");
                let value = if let Some(desktop) = &self.desktop {
                    let anchor = self.usage_anchor(&params["id"]).await?.unwrap_or_else(Uuid::nil);
                    desktop.usage.read(anchor, refresh).await
                } else {
                    crate::usage::unavailable("本机桌面用量暂不可用")
                };
                Ok(Some(value))
            }
            _ => {
                if matches!(
                    method,
                    "projects.list" | "threads.list" | "thread.read" | "history.read"
                ) && let Some(desktop) = &self.desktop
                {
                    self.history.refresh_sidebar(&desktop.tools).await;
                }
                let history = self.history.clone();
                let method = method.to_owned();
                let params = params.clone();
                let query = query.clone();
                tokio::task::spawn_blocking(move || history.rpc(&method, &params, &query)).await?
            }
        }
    }

    async fn usage_anchor(&self, thread: &Value) -> Result<Option<Uuid>> {
        if let Some(id) = thread.as_str().and_then(|id| Uuid::parse_str(id).ok()) {
            return Ok(Some(id));
        }
        let history = self.history.clone();
        tokio::task::spawn_blocking(move || history.latest_thread()).await?
    }

    pub(crate) async fn reset_usage(
        &self,
        thread: &Value,
        request: Uuid,
    ) -> Result<crate::usage::ResetResult, crate::usage::ResetError> {
        use crate::usage::ResetError;
        let desktop = self.desktop.as_ref().ok_or(ResetError::Unavailable)?;
        let anchor = self
            .usage_anchor(thread)
            .await
            .map_err(|_| ResetError::Unavailable)?
            .unwrap_or_else(Uuid::nil);
        desktop.usage.reset(anchor, request).await
    }

    async fn tools(
        &self,
        id: Uuid,
        live: Option<&Thread>,
    ) -> Result<crate::tools_catalog::Catalog> {
        let history = self.history.clone();
        let disabled = live
            .and_then(|live| {
                live.view
                    .borrow()
                    .as_ref()
                    .map(|view| view.disabled_plugins.clone())
            })
            .unwrap_or_default();
        tokio::task::spawn_blocking(move || history.tools(id, &disabled)).await?
    }

    pub(crate) async fn select_tools(
        &self,
        id: Uuid,
        live: Option<&Thread>,
        skills: &[String],
        plugins: &[String],
    ) -> Result<Vec<Value>> {
        self.tools(id, live).await?.select(skills, plugins)
    }

    pub(crate) async fn media(
        &self,
        backend: String,
        thread: Uuid,
        device: String,
        reference: String,
        from_document: Option<String>,
        live: Option<&Thread>,
    ) -> Result<history_media::Source> {
        let history = self.history.clone();
        let view = live.and_then(|live| live.view.borrow().clone());
        tokio::task::spawn_blocking(move || {
            history_media::description_with_document(
                &history,
                &backend,
                thread,
                &device,
                &reference,
                from_document.as_deref(),
                view.as_deref(),
            )
        })
        .await?
    }

    pub(crate) async fn manage(
        &self,
        request: Uuid,
        change: conversations::Change,
        thread: String,
        live: Option<Arc<Thread>>,
    ) -> Outcome {
        let Some(desktop) = &self.desktop else {
            return Outcome::Rejected("尚未连接 Codex".into());
        };
        if matches!(change, conversations::Change::Create { .. }) {
            let allowed = match desktop.mode {
                ControlMode::Desktop | ControlMode::Shared => false,
                ControlMode::Auto | ControlMode::Delegated => {
                    !change.separate_first_turn()
                        || (change.delegated_preset() && self.availability().delegated_permissions)
                }
                ControlMode::Standalone => {
                    change.separate_first_turn() && !change.delegated_preset()
                }
            };
            if !allowed {
                return Outcome::Rejected(
                    "当前控制模式不支持这种首发方式，请在 Codex 桌面新建会话".into(),
                );
            }
        }
        let result = change
            .execute(desktop.clone(), self.history.clone(), thread, live, request)
            .await;
        if matches!(result, Outcome::Completed(Some(_))) {
            self.history.invalidate_sidebar();
        }
        result
    }

    pub(crate) async fn execute(
        &self,
        thread: Uuid,
        live: Option<&Arc<Thread>>,
        epoch: Uuid,
        request: Uuid,
        action: Action,
    ) -> Outcome {
        let Some(live) = live else {
            return Outcome::Rejected("请先打开会话".into());
        };
        if live.view.borrow().as_ref().map(|v| v.epoch) != Some(epoch) {
            return Outcome::Rejected("会话连接已变化，请确认状态后重试".into());
        }
        if let Action::Goal { change } = action {
            let Some(desktop) = &self.desktop else {
                return Outcome::Rejected("尚未连接 Codex".into());
            };
            if !live
                .view
                .borrow()
                .as_ref()
                .is_some_and(|view| view.supports_controls())
            {
                return Outcome::Rejected("请先打开 Codex 会话".into());
            }
            return desktop.goals.change(thread, change).await;
        }
        // Desktop owns follower turns. It can acknowledge a normal send before
        // publishing any snapshot, so let the operation journal track that turn.
        // Require proof of input for first sends and App Server turns, including
        // when the transport changes or disconnects during the request.
        let follower = || {
            let view = live.view.borrow();
            let view = view.as_ref()?;
            (!view.app_tools && !view.app_server && view.is_open()).then_some(view.epoch)
        };
        let first = matches!(action, Action::FirstSend { .. });
        let sending = first || matches!(action, Action::Send { .. });
        let before = follower();
        let outcome = live.execute(action, request, epoch).await;
        if sending
            && let Outcome::Accepted(turn) = &outcome
            && (first || before.is_none() || before != follower())
            && !self
                .history
                .confirm_user_input(thread, turn, live.view.clone())
                .await
        {
            return Outcome::Uncertain;
        }
        outcome
    }
}

#[cfg(feature = "official-plugins")]
async fn run_probes(
    desktop: &Desktop,
    ipc_online: &AtomicBool,
    last_ipc_miss: &Mutex<Option<Instant>>,
) {
    let skip_ipc = last_ipc_miss
        .lock()
        .expect("ipc miss mutex poisoned")
        .is_some_and(|when| when.elapsed() < IPC_MISS_COOLDOWN);
    let ipc_probe = async {
        if skip_ipc {
            false
        } else {
            let ok = desktop.ipc_available().await;
            let mut miss = last_ipc_miss.lock().expect("ipc miss mutex poisoned");
            *miss = (!ok).then(Instant::now);
            ok
        }
    };
    let (ipc, _, _) = tokio::join!(
        ipc_probe,
        desktop.tools.refresh(),
        desktop.reply_fork.probe()
    );
    ipc_online.store(ipc, Ordering::Relaxed);
}

#[cfg(feature = "official-plugins")]
pub(crate) fn thread_id(value: &Value) -> Result<Uuid> {
    Ok(Uuid::parse_str(value.as_str().context("会话 ID 无效")?)?)
}
