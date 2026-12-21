//! Local Linux desktop action. Intentionally unreachable from the plugin RPC surface.
use crate::{codex_goal::AppServer, codex_peer::Endpoint, codex_service::Options};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    env, fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::time::timeout;

pub(crate) fn launch(bridge: bool, full: bool) -> Result<()> {
    let result = prepare(bridge).and_then(|(mut command, home)| {
        if bridge {
            return tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(crate::codex_bridge::launch(command, &home, full));
        }
        // Replace this launcher, so the normal desktop lifetime and profile are preserved.
        Err(command.exec()).context("无法启动 ChatGPT")
    });
    if let Err(error) = &result {
        let _ = Command::new("/usr/bin/notify-send")
            .args(["--", "Codex 桌面启动失败", &error.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    result
}

fn prepare(bridge: bool) -> Result<(Command, PathBuf)> {
    ensure!(
        bridge || env::var_os("CODEX_APP_SERVER_FORCE_CLI").as_deref() != Some("1".as_ref()),
        "已强制指定私有 CLI，请取消该设置后再共享启动"
    );
    let user = dirs::home_dir().context("找不到用户主目录")?;
    let setting = |name| env::var_os(name).filter(|s| !s.is_empty());
    let home = setting("POCKET_NATIVE_CODEX_HOME")
        .or_else(|| setting("CODEX_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| user.join(".codex"));
    ensure!(home.is_absolute(), "Codex 主目录必须使用绝对路径");
    let options = Options {
        executable: setting("POCKET_NATIVE_CODEX_EXECUTABLE")
            .or_else(|| setting("POCKET_CODEX_EXECUTABLE"))
            .map(PathBuf::from),
        root: setting("POCKET_CODEX_ROOT").map(PathBuf::from),
        ..Default::default()
    };
    let endpoint = Endpoint::discover(&home, &options, false).context("未找到桌面程序")?;
    let desktop = endpoint.executable().context("未找到桌面程序")?;
    ensure!(
        desktop.is_absolute() && desktop.is_file(),
        "未找到 ChatGPT 桌面程序"
    );
    let desktop = desktop.canonicalize()?;
    ensure!(
        !running(&desktop)?,
        "请先在 ChatGPT 中保存工作并完全退出，再从适配器启动"
    );
    let mut command = Command::new(desktop);
    command.env("CODEX_HOME", &home);
    if bridge {
        ensure!(
            home.is_dir(),
            "未找到 Codex 主目录，请先正常启动并设置 ChatGPT"
        );
        return Ok((command, home));
    }
    let cli = setting("POCKET_NATIVE_CODEX_CLI")
        .map(PathBuf::from)
        .or_else(|| {
            env::split_paths(&env::var_os("PATH").unwrap_or_default())
                .chain([user.join(".local/bin")])
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("codex"))
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
                })
        });
    let url = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(shared_url(&home, cli.as_deref()))?;
    command.env("CODEX_APP_SERVER_WS_URL", url);
    Ok((command, home))
}

fn running(desktop: &Path) -> Result<bool> {
    let uid = rustix::process::geteuid().as_raw();
    for entry in fs::read_dir("/proc")?.flatten() {
        if entry.file_name().to_string_lossy().parse::<u32>().is_err()
            || !entry.metadata().is_ok_and(|m| m.uid() == uid)
        {
            continue;
        }
        if let Ok(exe) = fs::read_link(entry.path().join("exe"))
            && (exe == desktop
                || exe
                    .to_str()
                    .and_then(|s| s.strip_suffix(" (deleted)"))
                    .map(Path::new)
                    == Some(desktop))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn shared_url(home: &Path, cli: Option<&Path>) -> Result<String> {
    // Let the official CLI recover a missing endpoint (including a dangling
    // daemon link). Never restart a live server after a failed handshake.
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    let kind = |e: &anyhow::Error| e.downcast_ref::<std::io::Error>().map(|io| io.kind());
    match AppServer::control_socket(home) {
        Ok(socket) => match probe(home, socket).await {
            Err(e) if kind(&e) == Some(ConnectionRefused) => {}
            result => return result,
        },
        Err(e) if kind(&e) == Some(NotFound) => {}
        Err(e) => return Err(e),
    }
    let cli = cli.context("未找到共享服务。请安装完整的 Codex CLI 后重试")?;
    ensure!(cli.is_absolute(), "Codex CLI 必须使用绝对路径");
    let status = timeout(
        Duration::from_secs(45),
        tokio::process::Command::new(cli)
            .args(["app-server", "daemon", "start"])
            .env("CODEX_HOME", home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .context("启动共享服务超时，请检查 Codex CLI")?
    .context("无法运行 Codex CLI")?;
    ensure!(
        status.success(),
        "无法启动共享服务，请检查 codex app-server daemon start"
    );
    probe(home, AppServer::control_socket(home)?).await
}

async fn probe(home: &Path, socket: PathBuf) -> Result<String> {
    let url = socket_url(&socket)?;
    timeout(Duration::from_secs(5), async {
        let mut server = AppServer::connect_stream(home).await?;
        let reply = server.request("thread/loaded/list", json!({})).await?;
        ensure!(reply["result"]["data"].is_array(), "共享服务不支持会话查询");
        ensure!(
            AppServer::control_socket(home)? == socket,
            "共享服务地址发生变化"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("共享服务响应超时")?
    .context("无法确认共享服务与 Codex 主目录，请检查守护进程")?;
    Ok(url)
}

// Desktop's ws+unix convention uses ':' to separate the socket and HTTP path.
// Do not silently reinterpret paths with reserved URL characters.
fn socket_url(socket: &Path) -> Result<String> {
    let path = socket.to_str().context("无法解析共享服务路径")?;
    ensure!(
        socket.is_absolute()
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-~".contains(&b)),
        "共享服务路径含不支持的字符"
    );
    Ok(format!("ws+unix://localhost{path}:/rpc"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use serde_json::Value;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tokio::net::UnixListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    fn fixture() -> Result<(tempfile::TempDir, PathBuf)> {
        let home = tempfile::tempdir_in("/tmp")?;
        let dir = home.path().join("app-server-control");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok((home, dir.join("app-server-control.sock")))
    }

    #[test]
    fn rejects_ambiguous_urls_and_detects_running_executable() -> Result<()> {
        for path in ["relative", "/a:/rpc", "/a?b", "/a#b", "/a%2Fb", "/a b"] {
            assert!(socket_url(Path::new(path)).is_err());
        }
        assert!(running(&env::current_exe()?.canonicalize()?)?);
        Ok(())
    }

    #[tokio::test]
    async fn missing_target_needs_cli_but_bad_endpoint_is_never_replaced() -> Result<()> {
        let (home, link) = fixture()?;
        symlink("missing", &link)?;
        let err = shared_url(home.path(), None).await.unwrap_err();
        assert!(err.to_string().contains("Codex CLI"));
        fs::write(link.with_file_name("missing"), "fixture")?;
        let err = shared_url(home.path(), None).await.unwrap_err();
        assert!(err.to_string().contains("权限无效"));
        assert_eq!(fs::read_to_string(link)?, "fixture");
        Ok(())
    }

    #[tokio::test]
    async fn reuses_only_matching_server_without_loading_any_thread() -> Result<()> {
        for matches in [true, false] {
            let (home, link) = fixture()?;
            let target = link.with_file_name("private.sock");
            let listener = UnixListener::bind(&target)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
            symlink("private.sock", &link)?;
            let reported = if matches {
                home.path().to_owned()
            } else {
                home.path().join("other")
            };
            let server = async {
                let mut ws = accept_async(listener.accept().await?.0).await?;
                for method in ["initialize", "initialized", "thread/loaded/list"] {
                    let msg = ws.next().await.context("missing request")??;
                    let req: Value = serde_json::from_str(msg.to_text()?)?;
                    assert_eq!(req["method"], method);
                    let result = match method {
                        "initialize" => json!({"codexHome":reported}),
                        "initialized" => continue,
                        _ => json!({"data":[]}),
                    };
                    ws.send(Message::text(
                        json!({"id":req["id"],"result":result}).to_string(),
                    ))
                    .await?;
                    if !matches {
                        break;
                    }
                }
                Ok::<_, anyhow::Error>(())
            };
            let (url, result) = timeout(Duration::from_secs(3), async {
                tokio::join!(shared_url(home.path(), None), server)
            })
            .await?;
            result?;
            if matches {
                assert_eq!(
                    url?,
                    format!("ws+unix://localhost{}:/rpc", target.display())
                );
            } else {
                assert!(url.unwrap_err().to_string().contains("无法确认共享服务"));
            }
        }
        Ok(())
    }
}
