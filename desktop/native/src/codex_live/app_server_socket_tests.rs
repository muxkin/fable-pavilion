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
                "thread/settings/update" => {
                    let params = &msg["params"];
                    assert_eq!(params["threadId"], json!(thread));
                    assert!(params.get("sandbox").is_none());
                    if params["permissions"] == ":workspace" {
                        let error =
                            json!({"id":id,"error":{"code":-32601,"message":"unsupported"}});
                        ws.send(Message::Text(error.to_string().into()))
                            .await
                            .unwrap();
                        continue;
                    }
                    let permission = params.get("permissions").is_some();
                    if permission {
                        assert_eq!(params["permissions"], ":read-only");
                        assert_eq!(params["approvalsReviewer"], "user");
                    } else {
                        assert_eq!(params["effort"], "medium");
                    }
                    let reply = json!({"id":id,"result":{}});
                    let event = json!({"method":"thread/settings/updated","params":{
                        "threadId":thread,"threadSettings":{
                            "model":"gpt-5.4","effort":if permission {"high"} else {"medium"},
                            "activePermissionProfile":{"id":":read-only"},
                            "sandboxPolicy":{"type":"readOnly"},
                            "approvalPolicy":"on-request","approvalsReviewer":"user"
                        }
                    }});
                    let messages = if permission {
                        [reply, event]
                    } else {
                        [event, reply]
                    };
                    for value in messages {
                        ws.send(Message::Text(value.to_string().into()))
                            .await
                            .unwrap();
                    }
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
    assert_eq!(view.thread["controlSource"], "shared");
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
            epoch: view.epoch,
            owner: Default::default(),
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
        view_rx.borrow().as_ref().unwrap().thread["requests"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    for target in [":read-only", "medium", ":workspace"] {
        let current = view_rx.borrow().clone().unwrap();
        let controls = &current.thread["controls"];
        let kind = if target == "medium" {
            Action::Settings {
                input: json!({"model":"gpt-5.4","effort":"medium","expectedEffort":"high"}),
            }
        } else {
            Action::Permission {
                input: json!({"value":target,"expected":controls["permission"],
                "expectedRevision":controls["permissionRevision"]}),
            }
        };
        let (reply, result) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(Command {
                epoch: current.epoch,
                owner: Default::default(),
                kind,
                request: Uuid::new_v4(),
                reply,
            })
            .await
            .unwrap();
        let outcome = timeout(Duration::from_secs(3), result).await??;
        if target == ":workspace" {
            assert!(matches!(outcome, Outcome::Rejected(_)));
        } else {
            assert!(matches!(outcome, Outcome::Completed(None)), "{target}");
        }
        let updated = view_rx.borrow().clone().unwrap();
        assert_eq!(updated.thread["controls"]["permission"], ":read-only");
        if target != ":read-only" {
            assert_eq!(updated.thread["reasoningEffort"], "medium");
        }
    }
    drop(cmd_tx);
    assert!(timeout(Duration::from_secs(3), client_task).await???);
    server_task.abort();
    Ok(())
}
