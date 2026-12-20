use super::{
    IncomingEffect, Outcome, RPC_TIMEOUT, StreamState, StreamTransport, View, call_and_drain,
};
use crate::settings;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

fn matches_update(actual: &Value, input: &Value, permission: bool) -> bool {
    if permission {
        return settings::permission_applied(actual, input)
            && actual
                .get("approvalsReviewer")
                .is_none_or(|reviewer| reviewer == "user");
    }
    actual["model"] == input["model"]
        && actual
            .get("effort")
            .or_else(|| actual.get("reasoningEffort"))
            == input.get("effort")
        && input
            .get("mode")
            .is_none_or(|mode| *mode == actual["collaborationMode"]["mode"])
        && input.get("serviceTier").is_none_or(|tier| {
            actual
                .get("serviceTier")
                .is_some_and(|value| tier == value || (tier == "default" && value.is_null()))
        })
}

// A successful update normally returns {}. The server can broadcast the
// authoritative settings before or after replying on the same connection.
pub(super) async fn update(
    transport: &mut StreamTransport,
    state: &mut StreamState<'_>,
    view: &View,
    input: &Value,
    permission: bool,
) -> Outcome {
    let request = if permission {
        settings::permission_request(view, input)
    } else {
        settings::model_request(view, input)
    };
    let Ok(mut params) = request else {
        return Outcome::Rejected("会话设置已变化，请重新打开面板".into());
    };
    params["threadId"] = json!(state.id);
    if params["serviceTier"] == "default" {
        params["serviceTier"] = Value::Null;
    }
    state.last_settings = None;
    let Ok(reply) = call_and_drain(
        transport,
        "thread/settings/update",
        params,
        state,
        RPC_TIMEOUT,
    )
    .await
    else {
        return Outcome::Uncertain;
    };
    if reply["error"]["code"].as_i64() == Some(-32601) {
        if permission {
            return Outcome::Rejected("此版本的 Codex 不支持更新会话权限，请在桌面操作".into());
        }
        return legacy_model(transport, state, view, input).await;
    }
    if !reply["error"].is_null() {
        return Outcome::Rejected("Codex 拒绝更新会话设置，请刷新后重试".into());
    }
    if state.last_settings.is_none() && reply["result"]["threadSettings"].is_object() {
        state.apply_thread_settings(&reply["result"]["threadSettings"]);
        state.needs_publish = true;
    }
    let confirmed = timeout(CONFIRM_TIMEOUT, async {
        loop {
            if state.needs_publish {
                state.publish();
            }
            if state
                .last_settings
                .as_ref()
                .is_some_and(|ts| matches_update(ts, input, permission))
            {
                return true;
            }
            let Ok(Some(message)) = transport.next_message().await else {
                return false;
            };
            match state.handle_incoming(message) {
                IncomingEffect::Closed => return false,
                IncomingEffect::None => {}
                _ => state.needs_publish = true,
            }
        }
    })
    .await
    .unwrap_or(false);
    if confirmed {
        Outcome::Completed(None)
    } else {
        Outcome::Uncertain
    }
}

// Older servers only support model changes via resume. Never use resume as
// the permission setter for an already loaded thread.
async fn legacy_model(
    transport: &mut StreamTransport,
    state: &mut StreamState<'_>,
    view: &View,
    input: &Value,
) -> Outcome {
    state.plan_mode_supported = false;
    state.publish();
    if input
        .get("mode")
        .is_some_and(|mode| *mode != view.thread["mode"])
    {
        return Outcome::Rejected("此版本的 Codex 不支持切换计划模式".into());
    }
    let mut params = json!({
        "threadId":state.id, "excludeTurns":true, "model":input["model"],
        "config":{"model_reasoning_effort":input["effort"]},
    });
    if let Some(tier) = input.get("serviceTier") {
        params["serviceTier"] = if tier == "default" {
            Value::Null
        } else {
            tier.clone()
        };
    }
    let Ok(reply) = call_and_drain(transport, "thread/resume", params, state, RPC_TIMEOUT).await
    else {
        return Outcome::Uncertain;
    };
    if !reply["error"].is_null() {
        return Outcome::Rejected("Codex 拒绝更新模型设置，请刷新后重试".into());
    }
    let data = &reply["result"];
    if data["thread"]["id"] != json!(state.id)
        || !settings::resume_confirms_model(input, &view.thread, data)
    {
        return Outcome::Uncertain;
    }
    let mut actual = json!({"model":input["model"], "effort":input["effort"]});
    if input.get("serviceTier").is_some() {
        actual["serviceTier"] = if input["serviceTier"] == "default" {
            Value::Null
        } else {
            input["serviceTier"].clone()
        };
    }
    state.apply_thread_settings(&actual);
    state.publish();
    Outcome::Completed(None)
}
