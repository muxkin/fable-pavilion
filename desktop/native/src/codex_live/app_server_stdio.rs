use crate::codex_goal::AppServer;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

const MAX_LINE: usize = 16 * 1024 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct StdioAppServer {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    buffer: Vec<u8>,
    next_id: u64,
}

impl StdioAppServer {
    pub(super) async fn connect(executable: &Path, home: &Path) -> Result<Self> {
        let mut command = Command::new(executable);
        command
            .args([
                "-c",
                "features.code_mode_host=true",
                "app-server",
                "--listen",
                "stdio://",
            ])
            .env("CODEX_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().context("无法启动本机 Codex App Server")?;
        let input = child.stdin.take().context("Codex App Server 缺少输入管道")?;
        let output = BufReader::new(
            child
                .stdout
                .take()
                .context("Codex App Server 缺少输出管道")?,
        );
        let mut server = Self {
            child,
            input: Some(input),
            output,
            buffer: Vec::with_capacity(4096),
            next_id: 1,
        };
        let init = timeout(INIT_TIMEOUT, async {
            let init_id = server
                .send_request(
                    "initialize",
                    json!({
                        "clientInfo": {
                            "name": "agent_space_live",
                            "title": "Agent Space",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "capabilities": {
                            "experimentalApi": true,
                            "requiredHumanApproval": true,
                        },
                    }),
                )
                .await?;
            while let Some(msg) = server.next_message().await? {
                if msg["id"] == init_id && msg.get("method").is_none() {
                    ensure!(msg["error"].is_null(), "Codex App Server 初始化失败");
                    server.send_notification("initialized", json!({})).await?;
                    return Ok::<_, anyhow::Error>(());
                }
            }
            anyhow::bail!("Codex App Server 在初始化期间退出")
        })
        .await;
        match init {
            Ok(Ok(())) => Ok(server),
            Ok(Err(error)) => {
                server.shutdown().await;
                Err(error)
            }
            Err(_) => {
                server.shutdown().await;
                anyhow::bail!("Codex App Server 初始化超时")
            }
        }
    }

    pub(super) async fn send_request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"id": id, "method": method, "params": params});
        self.write_json(&payload).await?;
        Ok(id)
    }

    pub(super) async fn send_response(&mut self, id: &Value, result: Value) -> Result<()> {
        let payload = json!({"id": id, "result": result});
        self.write_json(&payload).await
    }

    async fn send_notification(&mut self, method: &str, params: Value) -> Result<()> {
        let payload = json!({"method": method, "params": params});
        self.write_json(&payload).await
    }

    async fn write_json(&mut self, value: &Value) -> Result<()> {
        let input = self
            .input
            .as_mut()
            .context("Codex App Server 输入管道已关闭")?;
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        input.write_all(&line).await?;
        input.flush().await?;
        Ok(())
    }

    pub(super) async fn next_message(&mut self) -> Result<Option<Value>> {
        loop {
            // select! may cancel read_until after it appended part of a frame.
            // Preserve the prefix until the complete JSON message has been consumed.
            let read = (&mut self.output)
                .take((MAX_LINE + 1 - self.buffer.len()) as u64)
                .read_until(b'\n', &mut self.buffer)
                .await?;
            if read == 0 {
                return Ok(None);
            }
            ensure!(
                self.buffer.len() <= MAX_LINE,
                "Codex App Server 消息超过大小限制"
            );
            let trimmed = self
                .buffer
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .map(|start| &self.buffer[start..]);
            let Some(slice) = trimmed else {
                self.buffer.clear();
                continue;
            };
            let value: Value = serde_json::from_slice(slice)?;
            self.buffer.clear();
            return Ok(Some(value));
        }
    }

    /// Closes stdin and waits briefly for the child to exit cleanly, releasing
    /// any per-thread writer locks held by this `codex app-server` instance.
    pub(super) async fn shutdown(mut self) {
        drop(self.input.take());
        if timeout(SHUTDOWN_TIMEOUT, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
            let _ = timeout(Duration::from_secs(1), self.child.wait()).await;
        }
    }
}

pub(super) enum StreamTransport {
    WebSocket(AppServer),
    Stdio(StdioAppServer),
}

impl StreamTransport {
    pub(super) async fn send_request(&mut self, method: &str, params: Value) -> Result<u64> {
        match self {
            Self::WebSocket(server) => server.send_request(method, params).await,
            Self::Stdio(server) => server.send_request(method, params).await,
        }
    }

    pub(super) async fn send_response(&mut self, id: &Value, result: Value) -> Result<()> {
        match self {
            Self::WebSocket(server) => server.send_response(id, result).await,
            Self::Stdio(server) => server.send_response(id, result).await,
        }
    }

    pub(super) async fn next_message(&mut self) -> Result<Option<Value>> {
        match self {
            Self::WebSocket(server) => server.next_message().await,
            Self::Stdio(server) => server.next_message().await,
        }
    }

    pub(super) async fn shutdown(self, thread_id: uuid::Uuid) {
        match self {
            Self::WebSocket(mut server) => {
                let _ = timeout(
                    SHUTDOWN_TIMEOUT,
                    server.send_request("thread/unsubscribe", json!({"threadId": thread_id})),
                )
                .await;
            }
            Self::Stdio(server) => {
                server.shutdown().await;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resumes_a_partial_notification_after_select_cancels_the_read() -> Result<()> {
        let mut child = Command::new("sh")
            .args(["-c", r#"printf '%s\n' 'started"}' "#])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut server = StdioAppServer {
            child,
            input: None,
            output,
            // read_until has consumed this prefix before another branch won select!.
            buffer: br#"{"method":"turn/"#.to_vec(),
            next_id: 1,
        };
        let msg = server.next_message().await?.unwrap();
        assert_eq!(msg["method"], "turn/started");
        assert!(server.buffer.is_empty());
        server.shutdown().await;
        Ok(())
    }
}
