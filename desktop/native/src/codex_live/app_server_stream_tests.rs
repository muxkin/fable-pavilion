use super::*;
use crate::requests;
use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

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
        epoch: Uuid::new_v4(),
        owner: Default::default(),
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
    assert_eq!(view.thread["controlSource"], "standalone");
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
            epoch: view.epoch,
            owner: Default::default(),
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
        epoch: Uuid::new_v4(),
        owner: Default::default(),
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

#[tokio::test]
async fn stdio_survives_unwatch_before_input_and_during_approval() -> Result<()> {
    use crate::codex_live::Thread;
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let id = Uuid::new_v4();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER, rollout_path TEXT, updated_at_ms INTEGER);"
    )?;
    let history = History::open(home)?;
    let script = home.join("fake-codex");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
home = Path(os.environ["CODEX_HOME"])
def emit(obj):
    print(json.dumps(obj), flush=True)
def wait(name):
    end = time.monotonic()+6
    while not (home / name).exists():
        assert time.monotonic()<end
        time.sleep(.01)
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        emit({"id":msg["id"],"result":{}})
    elif method == "thread/resume":
        tid = msg["params"]["threadId"]
        emit({"id":msg["id"],"result":{"thread":{"id":tid,"cwd":"/tmp","status":{"type":"idle"},"turns":[]}}})
    elif method == "turn/start":
        emit({"id":msg["id"],"result":{"turn":{"id":"fresh","status":"inProgress"}}})
        wait("unwatched")
        emit({"method":"item/completed","params":{"threadId":tid,"turnId":"fresh","item":{"id":"prompt","type":"userMessage","content":msg["params"]["input"]}}})
        emit({"id":77,"method":"item/commandExecution/requestApproval","params":{"threadId":tid,"turnId":"fresh","itemId":"cmd","command":"ls","cwd":"/tmp"}})
    elif msg.get("id")==77:
        emit({"method":"serverRequest/resolved","params":{"threadId":tid,"requestId":77}})
        emit({"method":"turn/completed","params":{"threadId":tid,"turn":{"id":"fresh","status":"completed","items":[]}}})
        emit({"method":"thread/status/changed","params":{"threadId":tid,"status":{"type":"idle"}}})
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let (commands, mut inputs) = mpsc::channel(1);
    let (updates, view) = watch::channel(None);
    let (finished, done) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let first = inputs.recv().await.unwrap();
        let outcome = run_stdio_with_idle(
            &script,
            &history,
            id,
            first,
            None,
            None,
            Duration::from_millis(50),
            &mut inputs,
            &updates,
        )
        .await;
        let _ = finished.send(matches!(outcome, StdioHandoff::Completed));
    });
    let watcher = Arc::new(Thread {
        commands,
        view,
        task,
        stdio: Default::default(),
    });
    let weak = Arc::downgrade(&watcher);
    let send = Action::FirstSend {
        text: "example".into(),
        files: vec![],
        tools: vec![],
    };
    let result = timeout(
        Duration::from_secs(5),
        watcher.execute(send, Uuid::new_v4(), Uuid::new_v4()),
    )
    .await?;
    assert!(matches!(result,Outcome::Accepted(turn) if turn=="fresh"));
    drop(watcher);
    assert!(weak.strong_count() > 0);
    fs::write(home.join("unwatched"), b"")?;
    let mut view = weak.upgrade().expect("same worker").view.clone();
    let snapshot = timeout(
        Duration::from_secs(5),
        view.wait_for(|v| v.as_ref().is_some_and(|v| v.thread["pendingRequests"] == 1)),
    )
    .await??
    .clone()
    .unwrap();
    assert!(
        snapshot
            .messages
            .iter()
            .any(|m| m["role"] == "user" && m["turnId"] == "fresh")
    );
    let req = &snapshot.thread["requests"][0];
    let response: requests::Response = serde_json::from_value(json!({
        "requestId":Uuid::new_v4(),"targetRequestId":req["id"],"expectedTurnId":req["turnId"],
        "expectedFingerprint":req["fingerprint"],"decision":"accept",
    }))?;
    let reconnected = weak.upgrade().expect("approval stays actionable");
    assert!(reconnected.stdio.load(std::sync::atomic::Ordering::Acquire));
    let reply = reconnected
        .execute(Action::Respond { response }, Uuid::new_v4(), snapshot.epoch)
        .await;
    assert!(matches!(reply, Outcome::Completed(None)));
    drop(reconnected);
    assert!(timeout(Duration::from_secs(5), done).await??);
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[test]
fn start_reply_suppresses_idle_release_until_completion() {
    let id = Uuid::new_v4();
    let (updates, _) = watch::channel(None);
    let mut state = StreamState::new(id, &updates);
    let started = json!({"id":"t","status":"inProgress"});
    state.note_start_reply(&started);
    assert!(!state.is_idle());
    state.handle_incoming(json!({"method":"turn/completed","params":{"threadId":id,"turn":{"id":"t","status":"completed"}}}));
    state.note_start_reply(&started);
    assert!(state.is_idle());
}

#[test]
fn permission_must_be_confirmed_before_sending() {
    let mut result = json!({"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"on-request"});
    assert!(confirmed_permission(&result, None));
    assert!(confirmed_permission(&result, Some(":workspace")));
    assert!(!confirmed_permission(&result, Some(":danger-full-access")));
    result["activePermissionProfile"] = json!({"id":":read-only"});
    assert!(!confirmed_permission(&result, Some(":workspace")));
    assert!(!confirmed_permission(&Value::Null, Some(":workspace")));
}

#[test]
fn unloaded_thread_ends_the_control_session() {
    let id = Uuid::new_v4();
    let (updates, _) = watch::channel(None);
    let mut state = StreamState::new(id, &updates);
    state.publish();
    let notice = |thread: Uuid| {
        json!({
            "method":"thread/status/changed",
            "params":{"threadId":thread,"status":{"type":"notLoaded"}}
        })
    };
    assert!(matches!(
        state.handle_incoming(notice(Uuid::new_v4())),
        IncomingEffect::None
    ));
    assert!(updates.borrow().is_some());
    assert!(matches!(
        state.handle_incoming(notice(id)),
        IncomingEffect::Closed
    ));
    state.publish();
    assert!(state.closed);
    assert!(updates.borrow().is_none());
}
