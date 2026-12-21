use super::{
    Action, Desktop, Outcome, Stream, Uuid, Value, View, json, read_status, send, settings,
};
use crate::{reply_fork::PresetOperation, state::hash};

pub(super) fn controls(
    epoch: Uuid,
    id: Uuid,
    updated: Option<u64>,
    saved: Option<&Value>,
) -> Value {
    let mut state = saved
        .cloned()
        .unwrap_or_else(|| settings::permission(&Value::Null));
    state["permissionPreset"] = json!(true);
    state["permissionRevision"] = json!(hash(
        &json!([epoch, id, updated, state["permissionRevision"]]).to_string()
    ));
    state["permissionDescription"] = json!(if saved.is_some() && state["permission"].is_null() {
        "上次保存的权限未能确认，请重新选择。"
    } else if saved.is_some() {
        "已复核保存的会话预设，代发前会再次检查。"
    } else {
        "尚未核对已保存的权限。选择后会修改此会话后续回合的权限。"
    });
    state
}

pub(super) struct Presets<'a> {
    pub desktop: &'a Desktop,
    pub stream: &'a mut Stream,
    pub anchor: &'a str,
    pub id: Uuid,
    pub updated: Option<u64>,
}

impl Presets<'_> {
    async fn available(&mut self) -> bool {
        read_status(self.stream, self.anchor, self.id, false)
            .await
            .is_ok_and(|a| a.status == "notLoaded" && a.can_send && a.updated_at == self.updated)
    }

    async fn apply(
        &mut self,
        view: &View,
        permission: &str,
        operation: PresetOperation,
    ) -> Result<Value, Outcome> {
        if !view.can_preset_permission()
            || !settings::valid_permission(permission)
            || !self.available().await
        {
            return Err(Outcome::Rejected(
                "会话已变化或已由桌面加载，无法预设权限".into(),
            ));
        }
        let state = self
            .desktop
            .reply_fork
            .preset(self.desktop.history.home(), self.id, permission, operation)
            .await
            .map_err(|_| Outcome::Uncertain)?;
        if operation == PresetOperation::Change
            && !read_status(self.stream, self.anchor, self.id, false)
                .await
                .is_ok_and(|a| a.status == "notLoaded" && a.can_send)
        {
            return Err(Outcome::Uncertain);
        }
        Ok(state)
    }

    pub(super) async fn change(
        &mut self,
        view: &View,
        input: &Value,
        saved: &mut Option<(Value, String)>,
    ) -> Outcome {
        let Ok(params) = settings::permission_request(view, input) else {
            return Outcome::Rejected("权限已变化，请重新打开权限面板".into());
        };
        let Some(permission) = params["permissions"].as_str() else {
            return Outcome::Rejected("权限选项无效".into());
        };
        if saved.as_ref().and_then(|(s, _)| s["permission"].as_str()) != input["expected"].as_str()
        {
            return Outcome::Rejected("权限已变化，请重新打开权限面板".into());
        }
        match self.apply(view, permission, PresetOperation::Change).await {
            Ok(state) => {
                *saved = Some((state, permission.to_owned()));
                Outcome::Completed(None)
            }
            Err(Outcome::Uncertain) => {
                *saved = Some((settings::permission(&Value::Null), permission.to_owned()));
                Outcome::Uncertain
            }
            Err(outcome) => outcome,
        }
    }

    pub(super) async fn verify_send(
        &mut self,
        view: &View,
        saved: &mut Option<(Value, String)>,
    ) -> bool {
        let Some((state, permission)) = saved else {
            return true;
        };
        if !view.can_preset_permission() || state["permission"].is_null() || !self.available().await
        {
            return false;
        }
        if self
            .desktop
            .reply_fork
            .preset(
                self.desktop.history.home(),
                self.id,
                permission,
                PresetOperation::Verify,
            )
            .await
            .is_err()
        {
            *state = settings::permission(&Value::Null);
            return false;
        }
        true
    }

    pub(super) async fn first(&mut self, view: &View, request: Uuid, action: Action) -> Outcome {
        let Action::DelegatedFirstSend {
            text,
            files,
            permission,
            model,
            thinking,
        } = action
        else {
            unreachable!()
        };
        if !view.messages.is_empty()
            || !view.turns.is_empty()
            || (thinking.is_some() && model.is_none())
            || super::attachment_prompt(&text, &files, false).is_err()
        {
            return Outcome::Rejected("首条消息或会话状态已变化".into());
        }
        if let Err(outcome) = self
            .apply(view, &permission, PresetOperation::Initialize)
            .await
        {
            return outcome;
        }
        send(
            self.stream,
            self.anchor,
            self.id,
            request,
            Action::Send {
                text,
                files,
                tools: vec![],
            },
            model.as_deref().map(|m| (m, thinking.as_deref())),
            true,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_live::desktop::project;

    #[test]
    fn bridge_offers_only_authorized_permissions_on_loaded_delegated_threads() {
        let mut view = project(Uuid::new_v4(), &json!({"turns":[]}), 1, Uuid::new_v4());
        view.app_tools = true;
        view.thread["controlSource"] = json!("delegated");
        view.thread["synchronized"] = json!(true);
        view.thread["controls"] = json!({"permissionBridge":true,"permission":":workspace"});
        for status in ["active", "idle"] {
            view.thread["runtimeStatus"] = json!(status);
            assert!(!view.supports_controls());
            assert!(!view.can_preset_permission());
            for full in [false, true] {
                view.thread["controls"]["bridgeFullAccess"] = json!(full);
                let catalog = settings::view_controls(Some(&view));
                assert_eq!(catalog["actions"], json!(["permission"]));
                let options = catalog["permissions"].as_array().unwrap();
                assert_eq!(
                    options.iter().any(|o| o["id"] == ":danger-full-access"),
                    full
                );
                assert_eq!(options.len(), if full { 3 } else { 2 });
            }
        }
        for status in ["notLoaded", "systemError"] {
            view.thread["runtimeStatus"] = json!(status);
            assert!(!view.can_bridge_permission());
        }
        view.thread["runtimeStatus"] = json!("idle");
        view.thread["synchronized"] = json!(false);
        assert!(!view.can_bridge_permission());
        view.thread["synchronized"] = json!(true);
        view.thread["controlSource"] = json!("observe");
        assert!(!view.can_bridge_permission());
    }

    #[test]
    fn only_unloaded_delegated_views_offer_presets_and_never_offer_native_controls() {
        let id = Uuid::new_v4();
        let epoch = Uuid::new_v4();
        let mut view = project(id, &json!({"turns":[]}), 1, epoch);
        view.app_tools = true;
        view.thread["controlSource"] = json!("delegated");
        view.thread["canSend"] = json!(true);
        view.thread["controls"] = controls(epoch, id, Some(1), None);
        for status in ["idle", "active", "systemError", "notLoaded"] {
            view.thread["runtimeStatus"] = json!(status);
            let catalog = settings::view_controls(Some(&view));
            assert!(!view.supports_controls());
            assert!(catalog["state"]["permission"].is_null());
            assert_eq!(
                catalog["actions"],
                if status == "notLoaded" {
                    json!(["permission"])
                } else {
                    json!([])
                }
            );
        }
        let revision = &view.thread["controls"]["permissionRevision"];
        assert_ne!(
            *revision,
            controls(epoch, id, Some(2), None)["permissionRevision"]
        );
        assert_ne!(
            *revision,
            controls(Uuid::new_v4(), id, Some(1), None)["permissionRevision"]
        );
        view.thread["canSend"] = json!(false);
        assert!(!view.can_preset_permission());
    }
}
