//! Short-lived writers for persisted presets. Never submit a turn from this process.
use super::{AppServer, FIRST_TURN_CLIENT, PROBE_CLIENT, ReplyFork};
use crate::settings;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PresetOperation {
    Initialize,
    Change,
    Verify,
}

impl ReplyFork {
    pub(crate) fn supports_presets(&self) -> bool {
        self.capabilities().presets
    }

    pub(crate) async fn preset(
        &self,
        home: &Path,
        id: Uuid,
        permission: &str,
        operation: PresetOperation,
    ) -> Result<Value> {
        let (exe, _) = self
            .verified_executable()
            .await
            .filter(|(_, caps)| caps.presets)
            .context("本机 Codex 未通过权限预设验证")?;
        timeout(Duration::from_secs(15), async {
            let first = operation == PresetOperation::Initialize;
            if operation != PresetOperation::Verify {
                let mut server = resume(&exe, home, id, FIRST_TURN_CLIENT, first).await?.0;
                update(&mut server, id, permission).await?;
                release(server).await?;
            }
            verify(&exe, home, id, FIRST_TURN_CLIENT, permission, first).await
        })
        .await?
    }
}

// Exercise persistence in the existing disposable capability probe, without loading user threads.
pub(super) async fn probe(exe: &Path, home: &Path, id: Uuid) -> Result<()> {
    let (mut server, before) = resume(exe, home, id, PROBE_CLIENT, true).await?;
    let target = if before["sandbox"]["type"] == "readOnly" {
        ":workspace"
    } else {
        ":read-only"
    };
    update(&mut server, id, target).await?;
    release(server).await?;
    verify(exe, home, id, PROBE_CLIENT, target, true).await?;
    Ok(())
}

async fn resume(
    exe: &Path,
    home: &Path,
    id: Uuid,
    client: &str,
    first: bool,
) -> Result<(AppServer, Value)> {
    let mut server = AppServer::connect(exe, home, client).await?;
    let mut reply = server
        .request(
            2,
            "thread/resume",
            json!({"threadId":id,"excludeTurns":true}),
        )
        .await?;
    let result = reply["result"].take();
    ensure!(
        reply["error"].is_null() && idle(&result["thread"], id),
        "未取得空闲会话"
    );
    if first {
        // excludeTurns always produces an empty list. Require a separate, complete read.
        let read = server
            .request(3, "thread/read", json!({"threadId":id,"includeTurns":true}))
            .await?;
        let thread = &read["result"]["thread"];
        ensure!(
            read["error"].is_null()
                && idle(thread, id)
                && thread["turns"].as_array().is_some_and(Vec::is_empty),
            "未确认空会话"
        );
    }
    Ok((server, result))
}

fn idle(thread: &Value, id: Uuid) -> bool {
    thread["id"] == json!(id) && thread["status"]["type"] == "idle"
}

async fn update(server: &mut AppServer, id: Uuid, permission: &str) -> Result<()> {
    let mut params = settings::permission_params(permission)?;
    params["threadId"] = json!(id);
    let reply = server.request(4, "thread/settings/update", params).await?;
    ensure!(
        reply["error"].is_null() && reply["result"].is_object(),
        "未确认权限写入"
    );
    Ok(())
}

async fn release(server: AppServer) -> Result<()> {
    let AppServer {
        mut child, input, ..
    } = server;
    drop(input);
    ensure!(
        timeout(Duration::from_secs(3), child.wait())
            .await??
            .success(),
        "未确认会话写入端已退出"
    );
    Ok(())
}

async fn verify(
    exe: &Path,
    home: &Path,
    id: Uuid,
    client: &str,
    permission: &str,
    first: bool,
) -> Result<Value> {
    let (server, native) = resume(exe, home, id, client, first).await?;
    release(server).await?;
    confirmed(native, permission)
}

fn confirmed(mut native: Value, permission: &str) -> Result<Value> {
    native["sandboxPolicy"] = native["sandbox"].take();
    ensure!(
        native["approvalsReviewer"] == "user"
            && settings::permission_applied(&native, &json!({"value":permission})),
        "权限复核不一致"
    );
    Ok(settings::permission(&native))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_matching_named_profile_sandbox_and_both_approval_fields() {
        for (id, sandbox, policy) in [
            (":workspace", "workspaceWrite", "on-request"),
            (":read-only", "readOnly", "on-request"),
            (":danger-full-access", "dangerFullAccess", "never"),
        ] {
            let response = json!({"activePermissionProfile":{"id":id},"sandbox":{"type":sandbox},"approvalPolicy":policy,"approvalsReviewer":"user"});
            assert_eq!(confirmed(response.clone(), id).unwrap()["permission"], id);
            for field in [
                "activePermissionProfile",
                "sandbox",
                "approvalPolicy",
                "approvalsReviewer",
            ] {
                let mut bad = response.clone();
                bad[field] = Value::Null;
                assert!(confirmed(bad, id).is_err(), "{field}");
            }
            assert!(confirmed(response, ":custom").is_err());
        }
    }
}
