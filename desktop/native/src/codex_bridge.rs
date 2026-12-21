//! Opt-in Linux Desktop permission bridge. The launcher owns the private pipe.
//! A plugin may talk only to the launcher for its authenticated App Tools peer.
mod pipe;
use crate::{
    codex_live::{Action, Outcome, View},
    codex_peer::Stream,
    settings,
    state::hash,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    any::Any,
    fs,
    os::{
        linux::net::SocketAddrExt,
        unix::{fs::MetadataExt, net::SocketAddr},
    },
    path::Path,
    process::Command,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::{Instant, timeout},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: Uuid,
    epoch: Uuid,
    change: Option<Change>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    revision: String,
    permission: String,
}
#[derive(Serialize, Deserialize)]
enum Reply {
    State(Value),
    Conflict,
    Uncertain,
}

fn address(pid: u32, home: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(home.canonicalize()?.as_os_str().as_encoded_bytes());
    Ok(format!("fp-codex-permission-{pid}-{digest:x}"))
}

fn same_plugin(socket: &UnixStream) -> Result<()> {
    let cred = socket.peer_cred()?;
    ensure!(
        cred.uid() == rustix::process::geteuid().as_raw(),
        "different user"
    );
    let pid = cred.pid().context("missing peer")?;
    let meta = fs::metadata(format!("/proc/{pid}/exe"))?;
    let own = fs::metadata("/proc/self/exe")?;
    ensure!(
        (meta.dev(), meta.ino()) == (own.dev(), own.ino()),
        "different plugin"
    );
    Ok(())
}

async fn receive<R: serde::de::DeserializeOwned>(socket: &mut UnixStream) -> Result<R> {
    let len = socket.read_u16().await? as usize;
    ensure!((1..=4096).contains(&len), "invalid permission frame");
    let mut data = vec![0; len];
    socket.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}
async fn send(socket: &mut UnixStream, msg: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(msg)?;
    ensure!(data.len() <= 4096, "permission frame too large");
    socket.write_u16(data.len() as u16).await?;
    socket.write_all(&data).await?;
    Ok(())
}

fn controls(req: &Request, native: &Value, full: bool) -> Result<Value> {
    let profile = native["activePermissionProfile"]["id"]
        .as_str()
        .context("missing profile")?;
    let sandbox = native["sandboxPolicy"]["type"]
        .as_str()
        .context("missing sandbox")?;
    ensure!(
        matches!(
            (profile, sandbox),
            (":workspace", "workspaceWrite")
                | (":read-only", "readOnly")
                | (":danger-full-access", "dangerFullAccess")
        ) && !native["approvalPolicy"].is_null()
            && !native["approvalsReviewer"].is_null(),
        "unrecognized permissions"
    );
    let mut state = settings::permission(native);
    state["permissionRevision"] = json!(hash(
        &json!([req.id, req.epoch, full, state["permissionRevision"]]).to_string()
    ));
    state["permissionBridge"] = json!(true);
    state["bridgeFullAccess"] = json!(full);
    Ok(state)
}

fn allowed(change: &Change, before: &Value, full: bool) -> bool {
    (full || change.permission != ":danger-full-access")
        && before["permissionRevision"] == change.revision
        && settings::valid_permission(&change.permission)
}

async fn serve(pipe: &mut pipe::Pipe, req: &Request, full: bool) -> Result<Reply> {
    let before = controls(req, &pipe.permission(req.id, None).await?, full)?;
    let Some(change) = &req.change else {
        return Ok(Reply::State(before));
    };
    if !allowed(change, &before, full) {
        return Ok(Reply::Conflict);
    }
    let permission = &change.permission;
    let params = settings::permission_params(permission)?;
    let confirmed = pipe.permission(req.id, Some(params)).await?;
    let actual = pipe.permission(req.id, None).await?;
    for state in [&confirmed, &actual] {
        ensure!(
            settings::permission_applied(state, &json!({"value":permission}))
                && state["approvalsReviewer"] == "user",
            "permission not confirmed"
        );
    }
    Ok(Reply::State(controls(req, &actual, full)?))
}

pub(crate) async fn launch(command: Command, home: &Path, full: bool) -> Result<()> {
    let (mut child, mut pipe) = pipe::start(command)?;
    let pid = child.id().context("desktop not running")?;
    let addr = SocketAddr::from_abstract_name(address(pid, home)?)?;
    let listener = std::os::unix::net::UnixListener::bind_addr(&addr)?;
    listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(listener)?;
    loop {
        let mut client = tokio::select! {
            status=child.wait()=>{ensure!(status?.success(),"桌面已异常退出");return Ok(())}
            r=listener.accept()=>r?.0,
        };
        if same_plugin(&client).is_err() {
            continue;
        }
        let Ok(Ok(request)) =
            timeout(Duration::from_millis(500), receive::<Request>(&mut client)).await
        else {
            continue;
        };
        let result = timeout(Duration::from_secs(9), serve(&mut pipe, &request, full)).await;
        let response = match result {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Reply::Uncertain,
            // A partially read pipe is unsafe to reuse. Keep Desktop alive until
            // the user exits, without accepting any more permission requests.
            Err(_) => {
                drop(listener);
                child.wait().await?;
                return Ok(());
            }
        };
        let _ = timeout(Duration::from_secs(1), send(&mut client, &response)).await;
    }
}

#[derive(Clone)]
pub(crate) struct Client(String);
impl Client {
    pub(crate) fn for_peer(stream: &Stream, home: &Path) -> Option<Self> {
        let socket = (&**stream as &dyn Any).downcast_ref::<UnixStream>()?;
        let pid = socket.peer_cred().ok()?.pid()?;
        Some(Self(format!(
            "\0{}",
            address(pid.try_into().ok()?, home).ok()?
        )))
    }
    async fn request(&self, req: Request) -> Result<Reply> {
        let mut socket = UnixStream::connect(&self.0).await?;
        same_plugin(&socket)?;
        send(&mut socket, &req).await?;
        receive(&mut socket).await
    }
    pub(crate) async fn read(&self, id: Uuid, epoch: Uuid) -> Option<Value> {
        match timeout(
            Duration::from_secs(3),
            self.request(Request {
                id,
                epoch,
                change: None,
            }),
        )
        .await
        {
            Ok(Ok(Reply::State(state))) => Some(state),
            _ => None,
        }
    }
    pub(crate) async fn change(&self, id: Uuid, epoch: Uuid, input: &Value) -> Outcome {
        let change = Some(Change {
            permission: input["value"].as_str().unwrap_or_default().to_owned(),
            revision: input["expectedRevision"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        });
        match timeout(
            Duration::from_secs(11),
            self.request(Request { id, epoch, change }),
        )
        .await
        {
            Ok(Ok(Reply::State(state))) if state["permission"] == input["value"] => {
                Outcome::Completed(None)
            }
            Ok(Ok(Reply::Conflict)) => {
                Outcome::Rejected("会话权限或桌面授权已变化，请刷新后重试".into())
            }
            _ => Outcome::Uncertain,
        }
    }
}

pub(crate) struct Session {
    client: Option<Client>,
    id: Uuid,
    last: Option<(Uuid, bool, Instant)>,
    state: Option<Value>,
}

impl Session {
    pub(crate) fn new(stream: &Stream, home: &Path, id: Uuid) -> Self {
        Self {
            client: Client::for_peer(stream, home),
            id,
            last: None,
            state: None,
        }
    }
    pub(crate) async fn refresh(
        &mut self,
        eligible: bool,
        epoch: &mut Uuid,
        active: bool,
        force: bool,
    ) -> Option<Value> {
        // A stream of assistant deltas can advance updated_at every 250 ms.
        // Refresh on turn boundaries and explicit actions, not on each delta.
        if eligible
            && !force
            && self.last.is_some_and(|(e, running, t)| {
                e == *epoch && running == active && t.elapsed() < Duration::from_secs(8)
            })
        {
            return self.state.clone();
        }
        let next = match (&self.client, eligible) {
            (Some(client), true) => client.read(self.id, *epoch).await,
            _ => None,
        };
        if self.state.is_some() && next.is_none() {
            // Never execute queued commands from a verified session after
            // falling back to unmanaged delegation, even on the same socket.
            *epoch = Uuid::new_v4();
        }
        self.state = next;
        self.last = eligible.then(|| (*epoch, active, Instant::now()));
        self.state.clone()
    }

    pub(crate) async fn before(&self, view: &View, action: &Action) -> Option<Outcome> {
        let stale = || Outcome::Rejected("无法复核桌面会话权限，请刷新后重试".into());
        let Some(client) = self.client.as_ref() else {
            return Some(stale());
        };
        match action {
            Action::Permission { input } => {
                if settings::permission_request(view, input).is_err() {
                    return Some(stale());
                }
                Some(client.change(self.id, view.epoch, input).await)
            }
            Action::Send { .. } | Action::Steer { .. } | Action::Respond { .. } => {
                let verified = client.read(self.id, view.epoch).await.is_some_and(|s| {
                    s["permissionRevision"] == view.thread["controls"]["permissionRevision"]
                });
                (!verified).then(stale)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_revision_binds_thread_connection_authorization_and_policy() -> Result<()> {
        let mut req = Request {
            id: Uuid::new_v4(),
            epoch: Uuid::new_v4(),
            change: None,
        };
        let mut native = json!({
            "activePermissionProfile":{"id":":workspace"},
            "sandboxPolicy":{"type":"workspaceWrite"},
            "approvalPolicy":"on-request", "approvalsReviewer":"user"
        });
        let initial = controls(&req, &native, false)?;
        let mut change = Change {
            permission: ":read-only".into(),
            revision: initial["permissionRevision"].as_str().unwrap().to_owned(),
        };
        assert!(allowed(&change, &initial, false));
        change.permission = ":danger-full-access".into();
        assert!(!allowed(&change, &initial, false));
        let full = controls(&req, &native, true)?;
        assert!(!allowed(&change, &full, true));
        change.revision = full["permissionRevision"].as_str().unwrap().to_owned();
        assert!(allowed(&change, &full, true));
        change.permission = "unknown".into();
        assert!(!allowed(&change, &full, true));
        change.permission = ":workspace".into();
        let id = req.id;
        req.id = Uuid::new_v4();
        assert!(!allowed(&change, &controls(&req, &native, true)?, true));
        req.id = id;
        native["sandboxPolicy"]["networkAccess"] = json!(true);
        assert!(!allowed(&change, &controls(&req, &native, true)?, true));
        native["sandboxPolicy"] = json!({"type":"workspaceWrite"});
        req.epoch = Uuid::new_v4();
        assert!(!allowed(&change, &controls(&req, &native, true)?, true));
        native["sandboxPolicy"]["type"] = json!("readOnly");
        assert!(controls(&req, &native, false).is_err());
        assert!(controls(&req, &Value::Null, false).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn same_executable_peer_refresh_drops_cached_state_on_disconnect() -> Result<()> {
        let home = tempfile::tempdir()?;
        let (local, _remote) = UnixStream::pair()?;
        let stream: Stream = Box::new(local);
        let id = Uuid::new_v4();
        let mut epoch = Uuid::new_v4();
        let original = epoch;
        let mut session = Session::new(&stream, home.path(), id);
        let addr = SocketAddr::from_abstract_name(address(std::process::id(), home.path())?)?;
        let listener = std::os::unix::net::UnixListener::bind_addr(&addr)?;
        listener.set_nonblocking(true)?;
        let listener = UnixListener::from_std(listener)?;
        let server = async move {
            let (mut client, _) = listener.accept().await?;
            same_plugin(&client)?;
            let request: Request = receive(&mut client).await?;
            assert_eq!((request.id, request.epoch), (id, epoch));
            assert!(request.change.is_none());
            send(&mut client, &Reply::State(json!({"permissionBridge":true}))).await
        };
        let (state, result) = tokio::join!(session.refresh(true, &mut epoch, false, false), server);
        result?;
        assert_eq!(state, Some(json!({"permissionBridge":true})));
        assert_eq!(session.refresh(true, &mut epoch, false, false).await, state);
        assert!(
            session
                .refresh(true, &mut epoch, false, true)
                .await
                .is_none()
        );
        assert!(
            session
                .refresh(false, &mut epoch, false, false)
                .await
                .is_none()
        );
        assert!(session.last.is_none());
        assert_ne!(original, epoch);
        Ok(())
    }
}
