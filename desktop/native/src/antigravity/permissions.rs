use super::{Backend, Daemon, Duration, stream, valid_id};
use crate::plugins::Delivery;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const INHERIT: &str = "antigravity:inherit";
const UNSPECIFIED: &str = "AGENT_PERMISSION_PRESET_UNSPECIFIED";
const NONE_PRESET: &str = "AGENT_PERMISSION_PRESET_NONE";
const VETTED_PRESET: &str = "AGENT_PERMISSION_PRESET_VETTED";

#[derive(Clone, Copy)]
struct Preset {
    id: &'static str,
    native: &'static str,
    name: &'static str,
    description: &'static str,
}

const REQUEST_REVIEW: Preset = Preset {
    id: "antigravity:request-review",
    native: "AGENT_PERMISSION_PRESET_REQUEST_REVIEW",
    name: "逐次审批",
    description: "每条终端命令都需要审批，工作区外的文件操作也需要审批",
};
const DEFAULT: Preset = Preset {
    id: "antigravity:default",
    native: "AGENT_PERMISSION_PRESET_DEFAULT",
    name: "默认权限",
    description: "终端命令在沙箱内运行，敏感操作需要审批",
};
const AUTO: Preset = Preset {
    id: "antigravity:auto",
    native: "AGENT_PERMISSION_PRESET_AUTO",
    name: "自动审查",
    description: "Antigravity 自动审查部分审批请求",
};
const TURBO: Preset = Preset {
    id: "antigravity:turbo",
    native: "AGENT_PERMISSION_PRESET_TURBO",
    name: "Turbo",
    description: "取消沙箱隔离，允许终端和文件操作；已有权限规则仍优先",
};

const PRESETS: &[Preset] = &[REQUEST_REVIEW, DEFAULT, AUTO, TURBO];

pub(super) fn preset_id(value: &Value) -> Option<&'static str> {
    read_conversation_preset(value)
        .ok()
        .flatten()
        .map(|preset| preset.id)
}

fn read_conversation_preset(value: &Value) -> Result<Option<&'static Preset>> {
    match value {
        Value::Null => Ok(None),
        Value::String(name)
            if name.is_empty()
                || name == UNSPECIFIED
                || name == NONE_PRESET
                || name == VETTED_PRESET =>
        {
            Ok(None)
        }
        Value::String(name) => Ok(Some(
            PRESETS
                .iter()
                .find(|preset| preset.native == name)
                .context("Antigravity 权限预设不兼容")?,
        )),
        _ => anyhow::bail!("Antigravity 权限预设不兼容"),
    }
}

fn resolve_preset(
    explicit: &Value,
    auto_execution_policy: &Value,
    supports_sandbox: bool,
    auto_enabled: bool,
) -> Result<&'static Preset> {
    let fallback = if supports_sandbox {
        &DEFAULT
    } else {
        &REQUEST_REVIEW
    };
    let auto_or_fallback = if supports_sandbox && auto_enabled {
        &AUTO
    } else {
        fallback
    };
    match explicit {
        Value::Null => {}
        Value::String(name)
            if name.is_empty() || name == UNSPECIFIED || name == NONE_PRESET => {}
        Value::String(name) if name == REQUEST_REVIEW.native => return Ok(&REQUEST_REVIEW),
        Value::String(name) if name == DEFAULT.native => return Ok(fallback),
        Value::String(name) if name == AUTO.native || name == VETTED_PRESET => {
            return Ok(auto_or_fallback);
        }
        Value::String(name) if name == TURBO.native => return Ok(&TURBO),
        _ => anyhow::bail!("Antigravity 权限预设不兼容"),
    }
    match auto_execution_policy.as_str() {
        Some("CASCADE_COMMANDS_AUTO_EXECUTION_EAGER") => Ok(&TURBO),
        Some("CASCADE_COMMANDS_AUTO_EXECUTION_AUTO") => Ok(auto_or_fallback),
        _ => Ok(fallback),
    }
}

fn resolve_project_preset(
    project: &Value,
    supports_sandbox: bool,
    auto_enabled: bool,
) -> Result<Option<&'static Preset>> {
    if !project.is_object() {
        return Ok(None);
    }
    let has_override = project["sandboxMode"].is_boolean()
        || has_setting(&project["permissionPreset"])
        || has_setting(&project["autoExecutionPolicy"])
        || has_setting(&project["fileAccessPolicy"]);
    if !has_override {
        return Ok(None);
    }
    resolve_preset(
        &project["permissionPreset"],
        &project["autoExecutionPolicy"],
        supports_sandbox,
        auto_enabled,
    )
    .map(Some)
}

fn enabled(flags: &Value, name: &str) -> bool {
    flags["experimentConfig"]["experiments"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|flag| {
            flag["keyString"] == name && (flag["disabled"].is_null() || flag["disabled"] == false)
        })
}

fn unavailable() -> Value {
    json!({"product":"antigravity","permissions":[],"presets":[],"actions":[],
        "state":{"permission":null}})
}

struct PermissionView {
    current: &'static Preset,
    default_preset: &'static Preset,
    options: Vec<&'static Preset>,
    revision: String,
    unavailable_reason: Option<&'static str>,
}

impl PermissionView {
    fn catalog(self) -> Value {
        let permissions = self
            .options
            .iter()
            .map(|preset| json!({"id":preset.id,"name":preset.name,"description":preset.description}))
            .collect::<Vec<_>>();
        let state = json!({"permission":self.current.id,"permissionRevision":self.revision});
        json!({"product":"antigravity","permissions":permissions,"presets":[],
            "actions":if self.unavailable_reason.is_none() { vec!["permission"] } else { vec![] },
            "state":state,
            "permissionUnavailableReason":self.unavailable_reason})
    }
}

impl Backend {
    async fn permission_view(
        &self,
        daemon: &Daemon,
        thread: &str,
        summary: &Value,
    ) -> Result<PermissionView> {
        let project_id = summary["trajectoryMetadata"]["projectId"]
            .as_str()
            .filter(|id| !matches!(*id, "" | "outside-of-project"));
        if let Some(id) = project_id {
            valid_id(id)?;
        }
        let flags_request = json!({});
        let admin_request = json!({});
        let configuration_request = json!({});
        let project = async {
            let Some(id) = project_id else {
                return Ok(Value::Null);
            };
            let value = self
                .call_at(daemon, "ReadProject", &json!({"id":id}), false)
                .await?;
            ensure!(
                value["project"]["id"] == id
                    && value["notFoundOnDisk"] != true
                    && value["project"]["archived"] != true
                    && (value["project"]["backendType"].is_null()
                        || matches!(
                            value["project"]["backendType"].as_str(),
                            Some("BACKEND_TYPE_UNSPECIFIED" | "BACKEND_TYPE_LOCAL")
                        )),
                "Antigravity 本地项目已变化"
            );
            Ok::<_, anyhow::Error>(value["project"]["settings"].clone())
        };
        let (flags, local_user_settings, admin, configuration, project) = tokio::try_join!(
            self.call_at(daemon, "GetMendelFlags", &flags_request, false),
            stream::jetbox_user_settings(self, daemon, Duration::from_secs(4)),
            self.call_at(daemon, "FetchAdminControls", &admin_request, false),
            self.call_at(
                daemon,
                "GetServerConfiguration",
                &configuration_request,
                false
            ),
            project
        )?;
        ensure!(admin.is_object(), "Antigravity 权限设置不可用");

        let (global_preset_raw, global_auto_exec) = if let Some(user_settings) = local_user_settings
        {
            (
                user_settings["permissionPreset"].clone(),
                user_settings["autoExecutionPolicy"].clone(),
            )
        } else {
            // Legacy Language Server fallback when JetboxSubscribeToState is unavailable.
            let settings = self
                .call_at(daemon, "GetPermissionSettings", &json!({}), false)
                .await?;
            ensure!(settings.is_object(), "Antigravity 权限设置不可用");
            (settings["globalPreset"].clone(), Value::Null)
        };

        let supports_sandbox = configuration["config"]["sandboxAvailable"] == true;
        let auto_enabled = enabled(&flags, "enable-auto-permission-preset");
        let conversation_preset = enabled(&flags, "permission-v2")
            && enabled(&flags, "enable-conversation-scoped-permissions");
        let admin_allows = (admin["adminControlsApplicable"].is_null()
            || admin["adminControlsApplicable"] == false)
            && admin["agentControls"]["permissionPresetLocked"] != true;
        let options = PRESETS
            .iter()
            .filter(|preset| match preset.id {
                "antigravity:auto" => supports_sandbox && auto_enabled,
                "antigravity:default" => supports_sandbox,
                _ => true,
            })
            .collect::<Vec<_>>();

        let global = resolve_preset(
            &global_preset_raw,
            &global_auto_exec,
            supports_sandbox,
            auto_enabled,
        )?;
        let project_preset = resolve_project_preset(&project, supports_sandbox, auto_enabled)?;
        let default_preset = project_preset.unwrap_or(global);
        let conversation_override = if conversation_preset {
            read_conversation_preset(&summary["annotations"]["permissionPreset"])?
                .filter(|preset| options.iter().any(|opt| opt.id == preset.id))
        } else {
            None
        };
        let current = conversation_override.unwrap_or(default_preset);

        let revision = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&json!([
                thread,
                summary["trajectoryId"],
                project_id,
                summary["annotations"]["permissionPreset"],
                project["permissionPreset"],
                project["sandboxMode"],
                project["autoExecutionPolicy"],
                project["fileAccessPolicy"],
                global_preset_raw,
                global_auto_exec,
                default_preset.id,
                current.id,
                conversation_preset,
                admin_allows,
                options.iter().map(|preset| preset.id).collect::<Vec<_>>()
            ]))?)
        );
        let unavailable_reason = if self.read_only {
            Some("Antigravity 当前为只读模式。")
        } else if !admin_allows {
            Some("此 Antigravity 账号的权限受组织策略管理，请在电脑上查看。")
        } else if !conversation_preset {
            Some("此 Antigravity 暂未启用会话权限，请在电脑上调整项目或全局权限。")
        } else {
            None
        };
        Ok(PermissionView {
            current,
            default_preset,
            options,
            revision,
            unavailable_reason,
        })
    }

    pub(super) async fn permission_catalog(&self, thread: &str) -> Value {
        let result = tokio::time::timeout(Duration::from_secs(8), async {
            let (daemon, summary) = self.conversation(thread).await?;
            self.permission_view(&daemon, thread, &summary).await
        })
        .await;
        match result {
            Ok(Ok(view)) => view.catalog(),
            Ok(Err(error)) => {
                eprintln!("[antigravity] 无法读取会话 {thread} 的权限配置：{error:#}");
                unavailable()
            }
            Err(_) => {
                eprintln!("[antigravity] 读取会话 {thread} 的权限配置超时");
                unavailable()
            }
        }
    }

    pub(super) async fn set_permission(
        &self,
        thread: &str,
        value: &str,
        expected: Option<&str>,
        expected_revision: Option<&str>,
    ) -> Delivery {
        let _write = self.permission_write.lock().await;
        let Ok((daemon, summary)) = self.conversation(thread).await else {
            return Delivery::Rejected("找不到此 Antigravity 会话");
        };
        let Ok(view) = self.permission_view(&daemon, thread, &summary).await else {
            return Delivery::Rejected("无法确认此 Antigravity 会话的权限");
        };
        if let Some(reason) = view.unavailable_reason {
            return Delivery::Rejected(reason);
        }
        if expected != Some(view.current.id) || expected_revision != Some(view.revision.as_str()) {
            return Delivery::Rejected("Antigravity 会话权限已变化，请重新选择");
        }
        let Some(requested) = requested_preset(value, &view.options) else {
            return Delivery::Rejected("此 Antigravity 会话不支持所选权限");
        };
        let target_native = if value == INHERIT || value == view.default_preset.id {
            UNSPECIFIED
        } else {
            requested
        };
        let current_annotation_native =
            read_conversation_preset(&summary["annotations"]["permissionPreset"])
                .ok()
                .flatten()
                .map_or(UNSPECIFIED, |preset| preset.native);
        if value == view.current.id && current_annotation_native == target_native {
            return Delivery::Completed(None);
        }
        let unchanged = self.summaries_at(&daemon).await.is_ok_and(|summaries| {
            summaries.get(thread).is_some_and(|current| {
                current["trajectoryId"] == summary["trajectoryId"]
                    && current["trajectoryMetadata"]["projectId"]
                        == summary["trajectoryMetadata"]["projectId"]
                    && current["annotations"]["permissionPreset"]
                        == summary["annotations"]["permissionPreset"]
            })
        });
        if !unchanged {
            return Delivery::Rejected("Antigravity 会话权限已变化，请重新选择");
        }
        let result = self
            .call_at(
                &daemon,
                "UpdateConversationAnnotations",
                &json!({"cascadeIds":[thread],"annotations":{"permissionPreset":target_native},"mergeAnnotations":true}),
                true,
            )
            .await;
        if result.is_err() {
            return Delivery::Uncertain;
        }
        let confirmed = self.summaries_at(&daemon).await.ok().and_then(|summaries| {
            let summary = summaries.get(thread)?;
            read_conversation_preset(&summary["annotations"]["permissionPreset"]).ok()
        });
        if confirmed
            .is_some_and(|preset| preset.map_or(UNSPECIFIED, |p| p.native) == target_native)
        {
            Delivery::Completed(None)
        } else {
            Delivery::Uncertain
        }
    }
}

fn requested_preset(value: &str, options: &[&Preset]) -> Option<&'static str> {
    if value == INHERIT {
        Some(UNSPECIFIED)
    } else {
        options
            .iter()
            .find(|preset| preset.id == value)
            .map(|preset| preset.native)
    }
}

fn has_setting(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|setting| !setting.is_empty() && !setting.ends_with("_UNSPECIFIED"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
    use hyper::{
        Request, Response, StatusCode, body::Incoming, service::service_fn,
    };
    use hyper_util::rt::TokioIo;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    fn connect_frame(value: &Value) -> Bytes {
        let payload = serde_json::to_vec(value).unwrap();
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(0);
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        Bytes::from(frame)
    }

    #[test]
    fn resolve_preset_matches_antigravity_client_semantics() {
        assert_eq!(
            resolve_preset(&Value::Null, &Value::Null, true, true)
                .unwrap()
                .id,
            "antigravity:default"
        );
        assert_eq!(
            resolve_preset(&Value::Null, &Value::Null, false, true)
                .unwrap()
                .id,
            "antigravity:request-review"
        );
        assert_eq!(
            resolve_preset(
                &json!("AGENT_PERMISSION_PRESET_VETTED"),
                &Value::Null,
                true,
                true
            )
            .unwrap()
            .id,
            "antigravity:auto"
        );
        assert_eq!(
            resolve_preset(
                &json!("AGENT_PERMISSION_PRESET_AUTO"),
                &Value::Null,
                true,
                false
            )
            .unwrap()
            .id,
            "antigravity:default"
        );
        assert_eq!(
            resolve_preset(
                &json!("AGENT_PERMISSION_PRESET_UNSPECIFIED"),
                &json!("CASCADE_COMMANDS_AUTO_EXECUTION_EAGER"),
                true,
                true
            )
            .unwrap()
            .id,
            "antigravity:turbo"
        );
        assert_eq!(
            resolve_preset(
                &Value::Null,
                &json!("CASCADE_COMMANDS_AUTO_EXECUTION_AUTO"),
                true,
                true
            )
            .unwrap()
            .id,
            "antigravity:auto"
        );
        assert!(resolve_preset(&json!("AGENT_PERMISSION_PRESET_FUTURE"), &Value::Null, true, true).is_err());
    }

    #[test]
    fn resolve_project_preset_handles_inherit_and_legacy_settings() {
        assert!(resolve_project_preset(&json!({}), true, true).unwrap().is_none());
        assert_eq!(
            resolve_project_preset(
                &json!({"autoExecutionPolicy":"CASCADE_COMMANDS_AUTO_EXECUTION_EAGER"}),
                true,
                true
            )
            .unwrap()
            .unwrap()
            .id,
            "antigravity:turbo"
        );
        assert_eq!(
            resolve_project_preset(&json!({"sandboxMode":true}), true, true)
                .unwrap()
                .unwrap()
                .id,
            "antigravity:default"
        );
    }

    #[tokio::test]
    async fn local_permission_prefers_jetbox_user_settings_over_cloud_settings() {
        const CONVO_ID: &str = "11111111-1111-4111-8111-111111111111";
        const PROJ_ID: &str = "22222222-2222-4222-8222-222222222222";
        const TRAJ_ID: &str = "33333333-3333-4333-8333-333333333333";

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let annotation = Arc::new(Mutex::new(Option::<String>::None));
        let annotation_srv = annotation.clone();
        let written = Arc::new(Mutex::new(Vec::<Value>::new()));
        let written_srv = written.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let annotation = annotation_srv.clone();
                let written = written_srv.clone();
                tokio::spawn(async move {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: Request<Incoming>| {
                                let annotation = annotation.clone();
                                let written = written.clone();
                                async move {
                                    let method = req
                                        .uri()
                                        .path()
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or("")
                                        .to_owned();
                                    let body_bytes = req
                                        .into_body()
                                        .collect()
                                        .await
                                        .map(|c| c.to_bytes())
                                        .unwrap_or_default();
                                    let body: Value =
                                        serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                                    let resp: Response<UnsyncBoxBody<Bytes, std::io::Error>> =
                                        match method.as_str() {
                                            "GetCapabilities" => Response::new(
                                                Full::new(Bytes::from("{}"))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                            ),
                                            "GetAllCascadeTrajectories" => {
                                                let mut ann = json!({"title":"Local convo"});
                                                if let Some(p) = annotation.lock().unwrap().as_ref()
                                                {
                                                    ann["permissionPreset"] = json!(p);
                                                }
                                                let payload = json!({
                                                    "trajectorySummaries": {
                                                        CONVO_ID: {
                                                            "summary": "Local convo",
                                                            "trajectoryId": TRAJ_ID,
                                                            "annotations": ann,
                                                            "trajectoryMetadata": {
                                                                "projectId": PROJ_ID
                                                            }
                                                        }
                                                    }
                                                });
                                                Response::new(
                                                    Full::new(Bytes::from(
                                                        serde_json::to_vec(&payload).unwrap(),
                                                    ))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                                )
                                            }
                                            "GetMendelFlags" => {
                                                let payload = json!({
                                                    "experimentConfig": {
                                                        "experiments": [
                                                            {"keyString": "permission-v2"},
                                                            {"keyString": "enable-conversation-scoped-permissions"},
                                                            {"keyString": "enable-auto-permission-preset"}
                                                        ]
                                                    }
                                                });
                                                Response::new(
                                                    Full::new(Bytes::from(
                                                        serde_json::to_vec(&payload).unwrap(),
                                                    ))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                                )
                                            }
                                            "JetboxSubscribeToState" => {
                                                let frame = connect_frame(&json!({
                                                    "userConfig": {
                                                        "userSettings": {
                                                            "permissionPreset": "AGENT_PERMISSION_PRESET_AUTO",
                                                            "autoExecutionPolicy": "CASCADE_COMMANDS_AUTO_EXECUTION_AUTO"
                                                        }
                                                    }
                                                }));
                                                let body = StreamBody::new(futures::stream::iter(
                                                    vec![Ok::<_, std::io::Error>(
                                                        hyper::body::Frame::data(frame),
                                                    )],
                                                ))
                                                .boxed_unsync();
                                                Response::builder()
                                                    .status(StatusCode::OK)
                                                    .header(
                                                        "Content-Type",
                                                        "application/connect+json",
                                                    )
                                                    .body(body)
                                                    .unwrap()
                                            }
                                            "GetPermissionSettings" => {
                                                // Stale cloud setting must NOT be used for local projects.
                                                let payload = json!({
                                                    "globalPreset": "AGENT_PERMISSION_PRESET_TURBO"
                                                });
                                                Response::new(
                                                    Full::new(Bytes::from(
                                                        serde_json::to_vec(&payload).unwrap(),
                                                    ))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                                )
                                            }
                                            "FetchAdminControls" => Response::new(
                                                Full::new(Bytes::from("{}"))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                            ),
                                            "GetServerConfiguration" => Response::new(
                                                Full::new(Bytes::from(
                                                    r#"{"config":{"sandboxAvailable":true}}"#,
                                                ))
                                                .map_err(|never| match never {})
                                                .boxed_unsync(),
                                            ),
                                            "ReadProject" => {
                                                let payload = json!({
                                                    "project": {
                                                        "id": PROJ_ID,
                                                        "settings": {}
                                                    }
                                                });
                                                Response::new(
                                                    Full::new(Bytes::from(
                                                        serde_json::to_vec(&payload).unwrap(),
                                                    ))
                                                    .map_err(|never| match never {})
                                                    .boxed_unsync(),
                                                )
                                            }
                                            "UpdateConversationAnnotations" => {
                                                written.lock().unwrap().push(body.clone());
                                                let next = body["annotations"]["permissionPreset"]
                                                    .as_str()
                                                    .map(str::to_owned);
                                                *annotation.lock().unwrap() = match next.as_deref()
                                                {
                                                    None | Some(UNSPECIFIED) => None,
                                                    Some(other) => Some(other.to_owned()),
                                                };
                                                Response::new(
                                                    Full::new(Bytes::from("{}"))
                                                        .map_err(|never| match never {})
                                                        .boxed_unsync(),
                                                )
                                            }
                                            _ => Response::builder()
                                                .status(StatusCode::NOT_FOUND)
                                                .body(
                                                    Full::new(Bytes::new())
                                                        .map_err(|never| match never {})
                                                        .boxed_unsync(),
                                                )
                                                .unwrap(),
                                        };
                                    Ok::<_, std::convert::Infallible>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let root = tempfile::tempdir().unwrap();
        let daemon_dir = root.path().join("daemon");
        std::fs::create_dir_all(&daemon_dir).unwrap();
        std::fs::write(
            daemon_dir.join(format!("hub_{port}.json")),
            serde_json::to_vec(&json!({
                "pid": std::process::id(),
                "httpPort": port,
                "csrfToken": "fixture-token"
            }))
            .unwrap(),
        )
        .unwrap();

        let backend = Backend::from_config(
            "antigravity".into(),
            "Antigravity".into(),
            &json!({"home": root.path()}),
            false,
            &Value::Null,
        )
        .unwrap();

        // Inherited conversation must display local Jetbox setting (auto), NOT cloud setting (turbo).
        let catalog = backend.permission_catalog(CONVO_ID).await;
        assert_eq!(catalog["state"]["permission"], "antigravity:auto");
        let rev1 = catalog["state"]["permissionRevision"]
            .as_str()
            .unwrap()
            .to_owned();

        // Override conversation to turbo.
        let outcome = backend
            .set_permission(CONVO_ID, "antigravity:turbo", Some("antigravity:auto"), Some(&rev1))
            .await;
        assert!(matches!(outcome, Delivery::Completed(None)));
        assert_eq!(
            written.lock().unwrap().last().unwrap()["annotations"]["permissionPreset"],
            "AGENT_PERMISSION_PRESET_TURBO"
        );

        let catalog2 = backend.permission_catalog(CONVO_ID).await;
        assert_eq!(catalog2["state"]["permission"], "antigravity:turbo");
        let rev2 = catalog2["state"]["permissionRevision"]
            .as_str()
            .unwrap()
            .to_owned();

        // Selecting the inherited default (auto) clears the conversation override to UNSPECIFIED.
        let outcome2 = backend
            .set_permission(CONVO_ID, "antigravity:auto", Some("antigravity:turbo"), Some(&rev2))
            .await;
        assert!(matches!(outcome2, Delivery::Completed(None)));
        assert_eq!(
            written.lock().unwrap().last().unwrap()["annotations"]["permissionPreset"],
            UNSPECIFIED
        );
        let catalog3 = backend.permission_catalog(CONVO_ID).await;
        assert_eq!(catalog3["state"]["permission"], "antigravity:auto");

        server.abort();
    }
}
