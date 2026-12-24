use crate::{
    codex_live::{Action, Outcome, View},
    codex_service::{Availability, ControlMode, Options},
    conversations::{Change, FirstTurn},
    history_media::Source,
    migration::GatewayEnvironment,
    plugin_catalog::Catalog,
    plugin_host::Host,
    plugins::Adapter,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{OwnedRwLockReadGuard, mpsc, watch},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) const ID: &str = "codex-local";
pub(crate) const PACKAGE: &str = "@agent-remote/adapter-codex";
const READ: Duration = Duration::from_secs(12);
const VOICE_RPC_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LiveTransport {
    Observe,
    AppTools {
        supports_steer: bool,
        file_references: bool,
        app_server: bool,
        live_stream: bool,
    },
    Follower,
}

#[derive(Clone, Default)]
pub struct Backend {
    inner: Option<Arc<Hosted>>,
    name: Option<Arc<str>>,
}

#[derive(Clone)]
pub struct Group(Arc<BTreeMap<String, Backend>>);

impl Default for Group {
    fn default() -> Self {
        Self(Arc::new(BTreeMap::from([(
            ID.to_owned(),
            Backend::default(),
        )])))
    }
}

impl Group {
    pub(crate) fn load(
        directory: &Path,
        runtime: &tokio::runtime::Handle,
        selections: BTreeMap<String, Selection>,
        bundled: bool,
    ) -> Result<Self> {
        let backends = selections
            .into_iter()
            .map(|(id, selection)| {
                let backend = Backend::load(directory, runtime, &id, selection, bundled)?;
                Ok((id, backend))
            })
            .collect::<Result<_>>()?;
        Ok(Self(Arc::new(backends)))
    }

    pub(crate) fn update_hosts(&self) -> Vec<Arc<Host>> {
        self.0
            .values()
            .filter_map(|backend| backend.inner.as_ref().map(|remote| remote.host.clone()))
            .collect()
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Backend> {
        self.0.get(id)
    }

    pub(crate) fn main(&self) -> &Backend {
        self.0.get(ID).expect("default Codex instance")
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = (&str, &Backend)> {
        std::iter::once((ID, self.main())).chain(
            self.0
                .iter()
                .filter(|(id, _)| *id != ID)
                .map(|(id, backend)| (id.as_str(), backend)),
        )
    }

    pub(crate) fn has_history(&self) -> bool {
        self.0.values().any(Backend::has_history)
    }

    pub(crate) fn configured(&self) -> bool {
        self.0.values().any(Backend::configured)
    }

    pub(crate) async fn refresh(&self) {
        futures::future::join_all(self.0.values().map(Backend::refresh)).await;
    }
}

pub(crate) struct Selection {
    name: String,
    version: Option<String>,
    options: Options,
    read_only: bool,
}

impl Selection {
    pub(crate) fn resolve(
        id: &str,
        name: String,
        version: Option<String>,
        config: &Map<String, Value>,
        legacy: &GatewayEnvironment,
        read_only: bool,
    ) -> Result<Self> {
        let variable = |key: &str| {
            if id != ID {
                return None;
            }
            env::var_os(key)
                .or_else(|| legacy.get(key).map(Into::into))
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let configured = |key: &str| {
            config
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let absolute = |path: Option<PathBuf>| {
            path.map(|path| {
                if path.is_absolute() {
                    Ok(path)
                } else {
                    std::path::absolute(legacy.resolve(path))
                }
            })
            .transpose()
        };
        let control_mode = if let Some(mode) = variable("POCKET_NATIVE_CODEX_CONTROL_MODE") {
            serde_json::from_value(Value::String(mode.to_string_lossy().into_owned()))?
        } else if let Some(mode) = config.get("controlMode") {
            serde_json::from_value(mode.clone()).context("Codex controlMode 配置无效")?
        } else {
            ControlMode::default()
        };
        let explicit_home = variable("POCKET_NATIVE_CODEX_HOME").or_else(|| configured("home"));
        let explicit = explicit_home.is_some();
        let home = explicit_home
            .or_else(|| variable("CODEX_HOME"))
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")));
        Ok(Self {
            name,
            version,
            read_only,
            options: Options {
                control_mode,
                home: absolute(home)?,
                root: absolute(configured("root").or_else(|| variable("POCKET_CODEX_ROOT")))?,
                socket: absolute(
                    variable("POCKET_NATIVE_CODEX_SOCKET")
                        .or_else(|| configured("socket"))
                        .or_else(|| variable("POCKET_CODEX_SOCKET")),
                )?,
                executable: absolute(
                    variable("POCKET_NATIVE_CODEX_EXECUTABLE")
                        .or_else(|| configured("executable"))
                        .or_else(|| variable("POCKET_CODEX_EXECUTABLE")),
                )?,
                app_tools: absolute(
                    variable("POCKET_NATIVE_CODEX_APP_TOOLS")
                        .or_else(|| configured("appTools"))
                        .or_else(|| variable("POCKET_CODEX_APP_TOOLS")),
                )?,
                cli: absolute(variable("POCKET_NATIVE_CODEX_CLI").or_else(|| configured("cli")))?,
                explicit,
            },
        })
    }
}

struct Hosted {
    host: Arc<Host>,
    available: Mutex<Availability>,
    version: Mutex<Option<String>>,
    watches: Mutex<HashMap<Uuid, Weak<RemoteWatch>>>,
}

#[derive(Clone)]
pub(crate) struct Live(Arc<RemoteWatch>);

pub(crate) struct VoiceSession {
    pub(crate) thread: Uuid,
    pub(crate) id: Uuid,
    cancel: CancellationToken,
    events: mpsc::Receiver<Value>,
}

impl VoiceSession {
    pub(crate) async fn next(&mut self) -> Option<Value> {
        self.events.recv().await
    }
}

impl Drop for VoiceSession {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct RemoteWatch {
    id: Uuid,
    updates: watch::Receiver<Option<Arc<View>>>,
}

impl Live {
    pub(crate) fn view(&self) -> Option<Arc<View>> {
        self.0.updates.borrow().clone()
    }

    fn watch_id(&self) -> Uuid {
        self.0.id
    }
}

impl Backend {
    fn load(
        directory: &Path,
        runtime: &tokio::runtime::Handle,
        id: &str,
        selection: Selection,
        bundled: bool,
    ) -> Result<Self> {
        let Selection {
            name,
            version,
            options,
            read_only,
        } = selection;
        let package =
            Catalog::open(directory)?.bind_official(id, PACKAGE, version.as_deref(), bundled)?;
        let Some(package) = package else {
            return Ok(Self {
                inner: None,
                name: (id != ID).then(|| name.into()),
            });
        };
        ensure!(
            package.manifest.product == "codex",
            "官方 Codex 插件产品标识无效"
        );
        let availability = Availability {
            history: options.home.as_ref().is_some_and(|path| path.is_dir()),
            ..Availability::default()
        };
        let version = package.manifest.version.clone();
        let host = Arc::new(Host::new(
            id.into(),
            name.clone(),
            Some(package),
            serde_json::to_value(&options)?,
            directory.join("native-plugins").join("instances").join(id),
            read_only,
        ));
        runtime.spawn(host.clone().supervise(directory.to_owned()));
        Ok(Self {
            inner: Some(Arc::new(Hosted {
                host,
                available: Mutex::new(availability),
                version: Mutex::new(Some(version)),
                watches: Mutex::new(HashMap::new()),
            })),
            name: Some(name.into()),
        })
    }

    fn available(&self) -> Availability {
        match &self.inner {
            Some(remote) => *remote
                .available
                .lock()
                .expect("Codex availability mutex poisoned"),
            None => Availability::default(),
        }
    }

    pub(crate) fn has_history(&self) -> bool {
        self.available().history
    }
    pub(crate) fn has_desktop(&self) -> bool {
        self.available().desktop
    }

    pub(crate) fn has_creation_attachments(&self) -> bool {
        self.available().create_attachments
    }

    pub(crate) fn shared(&self) -> bool {
        self.available().control_mode == ControlMode::Shared
    }

    pub(crate) fn standalone(&self) -> bool {
        self.available().control_mode == ControlMode::Standalone
    }

    pub(crate) fn has_delegated_permissions(&self) -> bool {
        self.available().delegated_permissions
    }

    pub(crate) fn has_creation_tools(&self) -> bool {
        self.available().create_tools
    }

    pub(crate) fn configured(&self) -> bool {
        self.inner.is_some()
    }

    pub(crate) async fn connected(&self) -> bool {
        let Some(remote) = &self.inner else {
            return false;
        };
        let Ok(value) = remote
            .host
            .call(
                "codex/refresh",
                json!({"checkConnection":true}),
                Duration::from_secs(8),
            )
            .await
        else {
            return false;
        };
        if let Some(connected) = value["connected"].as_bool() {
            return connected;
        }
        // Older installed Codex plugins return their regular availability snapshot.
        serde_json::from_value::<Availability>(value["availability"].clone())
            .ok()
            .and_then(|available| info(available, None))
            .is_some_and(|info| info["connected"] == true)
    }

    pub(crate) async fn refresh(&self) {
        match &self.inner {
            Some(remote) => {
                if let Ok(value) = remote
                    .host
                    .call("codex/refresh", json!({}), Duration::from_secs(8))
                    .await
                    && let Ok(available) =
                        serde_json::from_value::<Availability>(value["availability"].clone())
                {
                    // An older plugin can silently change the sender after a lock failure.
                    let available = if value["availability"]["control_mode"].is_string() {
                        available
                    } else {
                        Availability {
                            history: available.history,
                            ..Default::default()
                        }
                    };
                    *remote
                        .available
                        .lock()
                        .expect("Codex availability mutex poisoned") = available;
                    *remote.version.lock().expect("Codex package mutex poisoned") =
                        value["adapterVersion"].as_str().map(str::to_owned);
                }
            }
            None => {}
        }
    }

    pub(crate) fn status(&self, transport: Option<LiveTransport>) -> Value {
        let mut result = status(self.available(), transport);
        if self.inner.is_none() {
            result["reason"] = json!("尚未安装 Codex 插件");
        }
        result
    }

    pub(crate) fn info(&self, id: &str, transport: Option<LiveTransport>) -> Option<Value> {
        let available = self.available();
        let mut info = match info(available, transport) {
            Some(info) => info,
            None if id != ID => json!({
                "product":"codex","connected":false,"version":null,
                "profile":"rust-native-plugin","capabilities":{},
            }),
            None => return None,
        };
        info["id"] = json!(id);
        if let Some(name) = &self.name {
            info["name"] = json!(name.as_ref());
        }
        if let Some(remote) = &self.inner {
            info["profile"] = json!("rust-native-plugin");
            info["adapterVersion"] =
                json!(*remote.version.lock().expect("Codex package mutex poisoned"));
        }
        Some(info)
    }

    pub(crate) fn watch(&self, thread: Uuid) -> Option<Live> {
        match &self.inner {
            Some(remote) if self.has_desktop() => {
                let mut watches = remote
                    .watches
                    .lock()
                    .expect("Codex subscriptions mutex poisoned");
                watches.retain(|_, live| live.strong_count() > 0);
                if let Some(watch) = watches.get(&thread).and_then(Weak::upgrade) {
                    return Some(Live(watch));
                }
                if watches.len() >= 24 {
                    return None;
                }
                let (publish, updates) = watch::channel(None);
                let id = Uuid::new_v4();
                let live = Arc::new(RemoteWatch { id, updates });
                watches.insert(thread, Arc::downgrade(&live));
                let host = remote.host.clone();
                tokio::spawn(async move {
                    follow(host, thread, id, publish).await;
                });
                Some(Live(live))
            }
            _ => None,
        }
    }

    pub(crate) fn admit_write(&self) -> Result<Option<OwnedRwLockReadGuard<()>>> {
        match &self.inner {
            Some(remote) => remote.host.admit_write(),
            _ => Ok(None),
        }
    }

    pub(crate) fn voice(
        &self,
        thread: Uuid,
        id: Uuid,
        sdp: String,
        admission: Option<OwnedRwLockReadGuard<()>>,
    ) -> Result<VoiceSession> {
        let remote = self.inner.as_ref().context("尚未连接 Codex")?;
        ensure!(self.available().voice, "Codex 语音尚未启用");
        let host = remote.host.clone();
        let cancel = CancellationToken::new();
        let canceled = cancel.clone();
        let (sender, events) = mpsc::channel(32);
        tokio::spawn(async move {
            let _admission = admission;
            let params = json!({"thread":thread,"session":id});
            let mut start = params.clone();
            start["sdp"] = json!(sdp);
            let started = host
                .call("codex/voice/start", start, VOICE_RPC_TIMEOUT)
                .await;
            match started {
                Ok(reply) if reply["ok"] == true => {
                    let result = poll_voice(&host, &params, &sender, &canceled).await;
                    let _ = host
                        .call("codex/voice/stop", params, VOICE_RPC_TIMEOUT)
                        .await;
                    if result.is_err() && !canceled.is_cancelled() {
                        let _ = sender.try_send(
                            json!({"type":"error","message":"本机 Codex 语音连接已中断"}),
                        );
                    }
                }
                result => {
                    let message = result
                        .as_ref()
                        .ok()
                        .and_then(|reply| reply["error"].as_str())
                        .filter(|message| {
                            matches!(
                                *message,
                                "另一台配对设备正在使用 Codex 语音，请稍后重试"
                                    | "手机未提供有效的语音连接信息"
                                    | "Codex 语音尚未启用"
                            )
                        })
                        .unwrap_or("Codex 语音无法启动，请重试");
                    let _ = sender.try_send(json!({"type":"error","message":message}));
                }
            }
        });
        Ok(VoiceSession {
            thread,
            id,
            cancel,
            events,
        })
    }

    pub(crate) async fn read(
        &self,
        method: &str,
        params: &Value,
        query: &Value,
        live: Option<&Live>,
    ) -> Result<Option<Value>> {
        match &self.inner {
            Some(remote) => {
                let mut value = remote.host.call("codex/read", json!({
                    "method":method,"params":params,"query":query,"watchId":live.map(Live::watch_id),
                }), READ).await?;
                if method == "usage.read"
                    && let Some(supported) = value["canReset"].as_bool()
                {
                    let writable = supported && !remote.host.is_read_only();
                    value["canReset"] = json!(writable);
                    remote
                        .available
                        .lock()
                        .expect("Codex availability mutex poisoned")
                        .usage_reset = writable;
                }
                Ok((!value.is_null()).then_some(value))
            }
            None if method == "usage.read" => {
                Ok(Some(crate::usage::unavailable("本机桌面用量暂不可用")))
            }
            None => Ok(None),
        }
    }

    pub(crate) fn has_usage_reset(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|remote| !remote.host.is_read_only())
            && self.available().usage_reset
    }

    pub(crate) async fn reset_usage(
        &self,
        thread: Option<Uuid>,
        request: Uuid,
    ) -> Result<crate::usage::ResetResult, crate::usage::ResetError> {
        use crate::usage::ResetError;
        let remote = self.inner.as_ref().ok_or(ResetError::Unavailable)?;
        let value = remote
            .host
            .call(
                "codex/usage/reset",
                json!({"thread":thread,"request":request}),
                Duration::from_secs(20),
            )
            .await
            .map_err(|_| ResetError::Uncertain)?;
        if value["reset"].is_object() {
            return serde_json::from_value(value["reset"].clone())
                .map_err(|_| ResetError::Uncertain);
        }
        let error = serde_json::from_value(value["error"].clone()).unwrap_or(ResetError::Uncertain);
        Err(error)
    }

    pub(crate) async fn select_tools(
        &self,
        thread: Uuid,
        live: Option<&Live>,
        skills: &[String],
        plugins: &[String],
    ) -> Result<Vec<Value>> {
        let remote = self.inner.as_ref().context("尚未安装 Codex 插件")?;
        let value = remote.host.call("codex/selectTools", json!({
                    "thread":thread,"watchId":live.map(Live::watch_id),"skills":skills,"plugins":plugins,
                }), READ).await?;
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) async fn media(
        &self,
        thread: Uuid,
        device: String,
        reference: String,
        from_document: Option<String>,
        live: Option<&Live>,
    ) -> Result<Source> {
        let remote = self.inner.as_ref().context("尚未安装 Codex 插件")?;
        let mut params = json!({
            "thread": thread,
            "device": device,
            "reference": reference,
            "watchId": live.map(Live::watch_id),
        });
        if let Some(doc) = from_document {
            params["fromDocument"] = json!(doc);
        }
        let value = remote
            .host
            .call("codex/media", params, Duration::from_secs(25))
            .await?;
        remote.host.source(value).await
    }

    pub(crate) async fn execute(
        &self,
        thread: Uuid,
        live: &Live,
        request: Uuid,
        action: Action,
    ) -> Outcome {
        let Some(view) = live.view() else {
            return Outcome::Rejected("尚未取得 Codex 会话状态，请稍后重试".into());
        };
        if view.observing() || view.thread["controlSource"].is_null() {
            return Outcome::Rejected("未确认当前会话的控制通道，操作未执行".into());
        }
        match &self.inner {
            Some(remote) => remote
                .outcome(
                    "codex/execute",
                    request,
                    json!({
                        "thread":thread,"watchId":live.watch_id(),"epoch":view.epoch,"request":request,"action":action,
                    }),
                    Duration::from_secs(40),
                )
                .await,
            None => Outcome::Rejected("尚未连接 Codex".into()),
        }
    }

    pub(crate) async fn manage(
        &self,
        thread: String,
        live: Option<&Live>,
        request: Uuid,
        change: Change,
    ) -> Outcome {
        match &self.inner {
            Some(_) if matches!(change, Change::Create { .. }) && !self.available().create => {
                Outcome::Rejected("当前模式不支持远程新建，请在 Codex 桌面创建会话".into())
            }
            Some(remote) => remote.outcome("codex/manage", request, json!({
                "thread":thread,"watchId":live.map(Live::watch_id),"request":request,"change":change,
            }), Duration::from_secs(75)).await,
            None => Outcome::Rejected("尚未连接 Codex".into()),
        }
    }

    pub(crate) async fn send_first_turn(
        &self,
        thread: Uuid,
        request: Uuid,
        first: FirstTurn,
    ) -> Outcome {
        let Some(live) = self.watch(thread) else {
            return Outcome::Uncertain;
        };
        // Opening in Desktop first would acquire the writer before the preset can be saved.
        if first.permission.is_none()
            && !matches!(
                self.manage(
                    thread.to_string(),
                    Some(&live),
                    Uuid::new_v4(),
                    Change::Open
                )
                .await,
                Outcome::Completed(None)
            )
        {
            return Outcome::Uncertain;
        }
        let mut updates = live.0.updates.clone();
        // The gateway can still hold an older snapshot after the plugin confirms Open.
        let ready = |snapshot: &Option<Arc<View>>| {
            snapshot.as_ref().is_some_and(|view| {
                view.is_ready_to_continue() && view.thread["canSend"] == true
            })
        };
        let view = match timeout(Duration::from_secs(12), updates.wait_for(ready)).await {
            Ok(Ok(view)) => view.clone(),
            _ => None,
        };
        let Some(view) = view else {
            return Outcome::Uncertain;
        };
        if !view.turns.is_empty() || !view.messages.is_empty() || view.thread["canSend"] != true {
            return Outcome::Uncertain;
        }
        if let Some(permission) = first.permission {
            if !view.can_preset_permission()
                || !first.skill_ids.is_empty()
                || !first.plugin_ids.is_empty()
            {
                return Outcome::Uncertain;
            }
            let action = Action::DelegatedFirstSend {
                text: first.text,
                files: first.files,
                permission,
                model: first.model,
                thinking: first.thinking,
            };
            return match self.execute(thread, &live, request, action).await {
                Outcome::Completed(None) => Outcome::Completed(Some(thread)),
                _ => Outcome::Uncertain,
            };
        }
        let Ok(tools) = self
            .select_tools(thread, Some(&live), &first.skill_ids, &first.plugin_ids)
            .await
        else {
            return Outcome::Uncertain;
        };
        if let Some(model) = first.model
            && (view.thread["model"] != model
                || first
                    .thinking
                    .as_ref()
                    .is_some_and(|effort| view.thread["reasoningEffort"] != *effort))
        {
            let effort = match first.thinking {
                Some(effort) => effort,
                None => {
                    let Ok(Some(catalog)) = self
                        .read("models.list", &Value::Null, &Value::Null, None)
                        .await
                    else {
                        return Outcome::Uncertain;
                    };
                    let Some(effort) = catalog["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|entry| entry["id"] == model)
                        .and_then(|entry| entry["defaultEffort"].as_str())
                    else {
                        return Outcome::Uncertain;
                    };
                    effort.to_owned()
                }
            };
            let input = json!({
                "model":model,"effort":effort,
                "expectedModel":view.thread["model"],"expectedEffort":view.thread["reasoningEffort"],
            });
            if !matches!(
                self.execute(thread, &live, Uuid::new_v4(), Action::Settings { input })
                    .await,
                Outcome::Completed(None)
            ) {
                return Outcome::Uncertain;
            }
        }
        let action = Action::FirstSend {
            text: first.text,
            files: first.files,
            tools,
        };
        match self.execute(thread, &live, request, action).await {
            Outcome::Accepted(_) => Outcome::Completed(Some(thread)),
            _ => Outcome::Uncertain,
        }
    }
}

impl Hosted {
    async fn outcome(
        &self,
        method: &'static str,
        id: Uuid,
        params: Value,
        limit: Duration,
    ) -> Outcome {
        const ACK: Duration = Duration::from_secs(5);
        // Keep waiting for the shared pipe separate from awaiting the write
        // acknowledgement. Never replay a command, including on a lost poll.
        let Some(started) = self.host.call_queued(method, params, READ, ACK).await else {
            return Outcome::Rejected("Codex 插件忙或尚未就绪，本次操作未提交，请稍后重试".into());
        };
        if started.is_err() {
            return Outcome::Uncertain;
        }
        let wait = async {
            loop {
                let result = self
                    .host
                    .call_queued("codex/result", json!({"request":id}), limit, ACK)
                    .await?
                    .ok()?;
                if !result.is_null() {
                    return serde_json::from_value(result).ok();
                }
                sleep(Duration::from_millis(90)).await;
            }
        };
        timeout(limit, wait)
            .await
            .ok()
            .flatten()
            .unwrap_or(Outcome::Uncertain)
    }
}

async fn poll_voice(
    host: &Host,
    params: &Value,
    events: &mpsc::Sender<Value>,
    cancel: &CancellationToken,
) -> Result<()> {
    // Keep a framed request in flight until it completes to preserve the shared plugin stream.
    while !cancel.is_cancelled() {
        let reply = host
            .call("codex/voice/poll", params.clone(), VOICE_RPC_TIMEOUT)
            .await?;
        let updates = reply["events"].as_array().context("invalid voice poll")?;
        ensure!(updates.len() <= 32, "invalid voice poll");
        for event in updates {
            tokio::select! {
                result = events.send(event.clone()) => result?,
                _ = cancel.cancelled() => return Ok(()),
            }
        }
        if reply["done"] == true {
            return Ok(());
        }
        tokio::select! {
            _ = sleep(Duration::from_millis(100)) => {}
            _ = cancel.cancelled() => break,
        }
    }
    Ok(())
}

async fn follow(
    host: Arc<Host>,
    thread: Uuid,
    id: Uuid,
    publish: watch::Sender<Option<Arc<View>>>,
) {
    let mut epochs = host.epochs();
    let mut known = None;
    while !publish.is_closed() {
        let epoch = *epochs.borrow_and_update();
        let reply = host
            .call(
                "codex/view",
                json!({"thread":thread,"watchId":id,"known":known}),
                Duration::from_secs(6),
            )
            .await;
        let current = reply.ok().filter(|_| *epochs.borrow() == epoch);
        if !current
            .as_ref()
            .is_some_and(|value| value["unchanged"] == true)
        {
            let view = current
                .and_then(|value| serde_json::from_value::<View>(value).ok())
                .filter(|view| view.thread["id"] == thread.to_string());
            if view.is_some() || known.is_some() {
                known = view.as_ref().map(View::mark);
                publish.send_replace(view.map(Arc::new));
            }
        }
        tokio::select! {
            _ = publish.closed() => break,
            _ = epochs.changed() => {
                publish.send_replace(None);
                known = None;
            }
            _ = sleep(Duration::from_millis(100)) => {}
        }
    }
    let _ = host
        .call(
            "codex/unwatch",
            json!({"thread":thread,"watchId":id}),
            Duration::from_secs(4),
        )
        .await;
}

pub(crate) fn status(available: Availability, transport: Option<LiveTransport>) -> Value {
    let observing = transport == Some(LiveTransport::Observe);
    let online = available.desktop && transport.is_some() && !observing;
    let full_control = online && transport == Some(LiveTransport::Follower);
    let live_app_server = online
        && matches!(
            transport,
            Some(LiveTransport::AppTools {
                live_stream: true,
                ..
            })
        );
    let interactive = full_control || live_app_server;
    let app_server = online
        && matches!(
            transport,
            Some(LiveTransport::AppTools {
                app_server: true,
                ..
            })
        );
    let steer = online
        && matches!(
            transport,
            Some(
                LiveTransport::Follower
                    | LiveTransport::AppTools {
                        supports_steer: true,
                        ..
                    }
                    | LiveTransport::AppTools {
                        app_server: true,
                        ..
                    }
            )
        );
    let interrupt = full_control || app_server;
    let model_settings = full_control || app_server;
    let open = available.control_mode != ControlMode::Shared && ((available.open && (available.ipc_online || full_control))
        || available.app_tool_messages
        || (online && matches!(transport, Some(LiveTransport::AppTools { .. }))));
    let connected =
        observing || online || open || available.create || available.rename || available.fork;
    let reason = match (connected, available.history) {
        (true, _) => None,
        (_, true) => Some("请先在本机 Codex 打开此会话。仍可查看已有历史。"),
        _ => Some("尚未配置 Codex 历史"),
    };
    json!({
        "connected":connected,"desktopIpcConnected":available.ipc_online,"desktopVersion":null,"supportedVersion":connected,
        "writesEnabled":connected && !observing,"reason":reason,
        "capabilities":{
            "send":online,"steer":steer,"interrupt":interrupt,"modelSettings":model_settings,
            "modelSettingControls":{"planMode":interactive,"serviceTier":interactive},
            "questions":online,"approvals":interactive,"permissionRequests":interactive,
            "openThread":open,"elicitationForms":interactive,
            "newThread":available.create,"queue":full_control,
            "renameThread":available.rename,"forkThread":available.fork,"forkFromTurn":available.fork_reply,
            "voice":available.voice,"voiceMode":available.voice.then_some("fork"),
        }
    })
}

pub(crate) fn info(available: Availability, transport: Option<LiveTransport>) -> Option<Value> {
    if !available.history {
        return None;
    }
    let status = status(available, transport);
    let online = status["capabilities"]["send"] == true;
    let full_control = online && transport == Some(LiveTransport::Follower);
    let attachments = full_control
        || (online
            && matches!(
                transport,
                Some(
                    LiveTransport::AppTools {
                        file_references: true,
                        ..
                    } | LiveTransport::AppTools {
                        app_server: true,
                        ..
                    }
                )
            ));
    let mut capabilities = serde_json::Map::new();
    for (name, supported) in [
        ("history", true),
        ("send", online),
        ("steer", status["capabilities"]["steer"] == true),
        ("interrupt", status["capabilities"]["interrupt"] == true),
        ("respond", full_control || status["capabilities"]["questions"] == true),
        ("settings", status["capabilities"]["modelSettings"] == true),
        ("queue", full_control),
        ("create", available.create),
        ("open", status["capabilities"]["openThread"] == true),
        ("attachments", attachments),
        ("skills", true),
        ("plugins", true),
        ("voice", available.voice),
    ] {
        capabilities.insert(
            name.into(),
            json!({"state":if supported { "supported" } else { "unavailable" }}),
        );
    }
    Some(json!({
        "id":ID,"product":"codex","name":"Codex","connected":available.ipc_online || status["connected"] == true,"version":null,"profile":"rust-native",
        "presentation":{"description":"Codex 桌面","creation":{"empty":true,"attachments":available.create_attachments,"tools":available.create_tools,"createProject":available.create_tools,"permission":if available.delegated_permissions {"select"} else {"native"},"preset":false,"plan":false,"notice":match available.control_mode {
            _ if available.delegated_permissions => "可预设会话权限，影响首条及后续消息。留空沿用桌面默认权限。",
            ControlMode::Auto | ControlMode::Delegated => "桌面工具代发首条消息，权限由 Codex 决定",
            ControlMode::Standalone => "由独立 App Server 创建和执行",
            ControlMode::Desktop | ControlMode::Shared => "请在 Codex 桌面新建会话",
        }},"plan":"settings","fileReferences":false,"exportLog":false,"nativeCommands":false},
        "capabilities":capabilities,
    }))
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn desktop_ipc_is_online_without_a_subscribed_thread() {
        let available = Availability {
            history: true,
            desktop: true,
            ipc_online: true,
            ..Default::default()
        };
        let backend = info(available, None).unwrap();
        assert_eq!(backend["connected"], true);
        assert_eq!(backend["capabilities"]["send"]["state"], "unavailable");
        assert_eq!(status(available, None)["writesEnabled"], false);
        let disconnected = Availability {
            ipc_online: false,
            ..available
        };
        assert_eq!(info(disconnected, None).unwrap()["connected"], false);
    }

    #[test]
    fn app_tools_advertise_verified_message_capabilities() {
        let available = Availability {
            history: true,
            desktop: true,
            app_tool_messages: true,
            ..Default::default()
        };
        let cold = status(available, None);
        assert_eq!(cold["capabilities"]["openThread"], true);
        assert_eq!(cold["capabilities"]["send"], false);
        let app_tools = LiveTransport::AppTools {
            supports_steer: true,
            file_references: true,
            app_server: false,
            live_stream: false,
        };
        let live = status(available, Some(app_tools));
        assert_eq!(live["capabilities"]["send"], true);
        assert_eq!(live["capabilities"]["steer"], true);
        assert_eq!(live["capabilities"]["interrupt"], false);
        assert_eq!(live["capabilities"]["queue"], false);
        assert_eq!(live["capabilities"]["modelSettings"], false);
        assert_eq!(live["capabilities"]["approvals"], false);
        assert_eq!(
            info(available, Some(app_tools)).unwrap()["capabilities"]["attachments"]["state"],
            "supported"
        );
        let app_server = LiveTransport::AppTools {
            supports_steer: true,
            file_references: true,
            app_server: true,
            live_stream: false,
        };
        assert_eq!(status(available, Some(app_server))["capabilities"]["interrupt"], true);
        assert_eq!(
            status(available, Some(app_server))["capabilities"]["modelSettings"],
            true
        );
        assert_eq!(
            status(available, Some(app_server))["capabilities"]["questions"],
            true
        );
        assert_eq!(
            status(available, Some(app_server))["capabilities"]["approvals"],
            false
        );
        let live_stream = LiveTransport::AppTools {
            supports_steer: true,
            file_references: true,
            app_server: true,
            live_stream: true,
        };
        assert_eq!(
            status(available, Some(live_stream))["capabilities"]["approvals"],
            true
        );
        assert_eq!(
            status(available, Some(live_stream))["capabilities"]["permissionRequests"],
            true
        );
        assert_eq!(
            status(available, Some(live_stream))["capabilities"]["elicitationForms"],
            true
        );
        assert_eq!(
            info(available, Some(app_server)).unwrap()["capabilities"]["respond"]["state"],
            "supported"
        );
        assert_eq!(
            [app_tools, app_server, live_stream, LiveTransport::Follower]
                .into_iter()
                .max(),
            Some(LiveTransport::Follower)
        );
        for (transport, supported) in [
            (app_tools, false),
            (app_server, false),
            (live_stream, true),
            (LiveTransport::Follower, true),
        ] {
            let controls = &status(available, Some(transport))["capabilities"]["modelSettingControls"];
            assert_eq!(controls["planMode"], supported);
            assert_eq!(controls["serviceTier"], supported);
        }
        assert_eq!(status(available, Some(live_stream))["capabilities"]["queue"], false);
        let older_plugin = Some(LiveTransport::AppTools {
            supports_steer: false,
            file_references: false,
            app_server: false,
            live_stream: false,
        });
        assert_eq!(
            status(available, older_plugin)["capabilities"]["steer"],
            false
        );
        assert_eq!(
            info(available, older_plugin).unwrap()["capabilities"]["attachments"]["state"],
            "unavailable"
        );
    }
}
