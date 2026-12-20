use super::*;
use crate::codex_service::{Local, Options};
use std::{fs, os::unix::fs::PermissionsExt};
use tokio::net::UnixListener;

#[tokio::test]
async fn desktop_without_owner_cannot_delegate_or_use_historical_permissions() -> Result<()> {
    verify_read_only(ControlMode::Desktop, true).await
}

#[tokio::test]
async fn default_without_send_tool_preserves_read_only_state() -> Result<()> {
    verify_read_only(ControlMode::default(), false).await
}

async fn verify_read_only(control_mode: ControlMode, advertise_send: bool) -> Result<()> {
    let dir = tempfile::tempdir_in("/tmp")?;
    let home = dir.path();
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))?;
    let id = Uuid::new_v4();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, archived INTEGER,
        rollout_path TEXT, updated_at_ms INTEGER, sandbox_policy TEXT, approval_mode TEXT,
        model TEXT, reasoning_effort TEXT);",
    )?;
    db.execute(
        "INSERT INTO threads VALUES (?1,'test','/tmp',0,'sessions/a.jsonl',1000,
        '{\"type\":\"disabled\"}','never','model','high')",
        [id.to_string()],
    )?;
    drop(db);
    let socket = home.join("tools.sock");
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let options = Options {
        control_mode,
        home: Some(home.into()),
        app_tools: Some(socket),
        executable: Some(std::env::current_exe()?),
        ..Default::default()
    };
    let local = Local::open(&options, false, true)?;
    let live = local.subscribe(id).unwrap();
    let server = tokio::spawn(async move {
        let (mut catalog, _) = listener.accept().await?;
        let request = read_frame(&mut catalog).await?;
        assert_eq!(request["method"], "tools/list");
        let mut tools = vec![json!({"namespace":"codex_app","name":"read_thread"})];
        if advertise_send {
            tools.push(json!({"namespace":"codex_app","name":"send_message_to_thread"}));
        }
        let reply = serde_json::to_vec(&json!({"id":request["id"],"result":{"tools":tools}}))?;
        catalog.write_u32_le(reply.len() as u32).await?;
        catalog.write_all(&reply).await?;
        let (mut stream, _) = listener.accept().await?;
        while let Ok(request) = read_frame(&mut stream).await {
            assert_eq!(request["params"]["tool"], "read_thread");
            let value = json!({"schemaVersion":1,"thread":{
                "kind":"codex","hostId":"local","id":id,"status":{"type":"idle"}
            }});
            let reply = serde_json::to_vec(&json!({"id":request["id"],"result":{
                "success":true,"contentItems":[{"type":"inputText","text":value.to_string()}]
            }}))?;
            stream.write_u32_le(reply.len() as u32).await?;
            stream.write_all(&reply).await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let mut rx = live.view.clone();
    let view = timeout(Duration::from_secs(4), rx.wait_for(Option::is_some))
        .await??
        .clone()
        .unwrap();
    assert!(view.observing());
    assert!(view.thread["model"].is_null());
    assert!(view.thread["reasoningEffort"].is_null());
    assert_eq!(view.thread["canSend"], false);
    assert_eq!(view.thread["canSteer"], false);
    assert!(!view.is_ready_to_continue());
    assert!(!view.supports_controls());
    assert!(view.thread["controls"]["permission"].is_null());
    let controls = local
        .read(
            "controls.read",
            &json!({"id":id}),
            &Value::Null,
            Some(&live),
        )
        .await?
        .unwrap();
    assert!(controls["state"]["permission"].is_null());
    assert_eq!(controls["actions"], json!([]));
    assert!(
        !controls["permissionUnavailableReason"]
            .as_str()
            .unwrap()
            .contains("占用")
    );
    for action in [
        Action::Send {
            text: "never sent".into(),
            files: vec![],
            tools: vec![],
        },
        Action::Permission { input: json!({}) },
        Action::Steer {
            text: "never sent".into(),
            files: vec![],
            expected: "stale".into(),
        },
    ] {
        let result = timeout(
            Duration::from_secs(2),
            live.execute(action, Uuid::new_v4(), view.epoch),
        )
        .await?;
        assert!(matches!(result, Outcome::Rejected(_)));
    }
    drop(live);
    timeout(Duration::from_secs(3), server).await???;
    Ok(())
}

#[tokio::test]
async fn queued_command_cannot_cross_connection_epochs() -> Result<()> {
    let (updates, _) = watch::channel(None);
    let view = project(Uuid::new_v4(), &json!({"turns":[]}), 1, Uuid::new_v4());
    updates.send_replace(Some(Arc::new(view)));
    let (reply, outcome) = oneshot::channel();
    let command = Command {
        epoch: Uuid::new_v4(),
        owner: Weak::new(),
        kind: Action::Send {
            text: "do not replay".into(),
            files: vec![],
            tools: vec![],
        },
        request: Uuid::new_v4(),
        reply,
    };
    assert!(command.for_view(&updates).is_none());
    assert!(matches!(outcome.await?, Outcome::Rejected(_)));
    Ok(())
}
