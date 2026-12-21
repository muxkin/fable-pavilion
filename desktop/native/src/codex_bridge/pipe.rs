//! Private Chromium pipe. The only operation exposed to the plugin is a typed
//! permission request. Neither a TCP listener nor a generic CDP proxy is created.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::Command,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream as Socket,
};
use uuid::Uuid;

pub(super) struct Pipe {
    writer: Socket,
    reader: BufReader<Socket>,
    seq: u64,
}

pub(super) fn start(mut command: Command) -> Result<(tokio::process::Child, Pipe)> {
    let (writer, input) = UnixStream::pair()?;
    let (output, reader) = UnixStream::pair()?;
    writer.set_nonblocking(true)?;
    reader.set_nonblocking(true)?;
    let pipe = Pipe {
        writer: Socket::from_std(writer)?,
        reader: BufReader::new(Socket::from_std(reader)?),
        seq: 0,
    };
    command.arg("--remote-debugging-pipe");
    let mut cmd = tokio::process::Command::from(command);
    // Keep both sources above fd 4 even when the launcher has closed stdio.
    let input = rustix::io::fcntl_dupfd_cloexec(&input, 5)?;
    let output = rustix::io::fcntl_dupfd_cloexec(&output, 5)?;
    // SAFETY: only async-signal-safe dup2 and errno access between fork and exec.
    // The closure owns the source descriptors, which are closed on exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(input.as_raw_fd(), 3) < 0 || libc::dup2(output.as_raw_fd(), 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((cmd.spawn()?, pipe))
}

fn target(result: &Value) -> Result<&str> {
    let mut pages = result["targetInfos"]
        .as_array()
        .context("missing target list")?
        .iter()
        .filter(|x| {
            x["type"] == "page"
                && x["url"]
                    .as_str()
                    .is_some_and(|s| s.split(['?', '#']).next() == Some("app://-/index.html"))
        });
    let page = pages.next().context("no desktop window")?;
    ensure!(pages.next().is_none(), "ambiguous desktop window");
    page["targetId"].as_str().context("no desktop target")
}

impl Pipe {
    async fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        self.seq += 1;
        let mut frame = json!({"id":self.seq,"method":method,"params":params});
        if let Some(s) = session {
            frame["sessionId"] = json!(s)
        }
        let mut data = serde_json::to_vec(&frame)?;
        data.push(0);
        self.writer.write_all(&data).await?;
        loop {
            let mut buf = Vec::new();
            (&mut self.reader)
                .take(1024 * 1024)
                .read_until(0, &mut buf)
                .await?;
            ensure!(buf.pop() == Some(0), "invalid pipe frame");
            let mut reply: Value = serde_json::from_slice(&buf)?;
            if reply["id"].as_u64() != Some(self.seq) {
                continue;
            }
            ensure!(
                reply["sessionId"].as_str() == session && reply.get("error").is_none(),
                "desktop request rejected"
            );
            return Ok(reply["result"].take());
        }
    }

    pub(super) async fn permission(&mut self, id: Uuid, update: Option<Value>) -> Result<Value> {
        let list = self.call("Target.getTargets", json!({}), None).await?;
        let page = target(&list)?;
        let result = self
            .call(
                "Target.attachToTarget",
                json!({"targetId":page,"flatten":true}),
                None,
            )
            .await?;
        let session = result["sessionId"].as_str().context("no desktop session")?;
        let args = json!({"threadId":id,"update":update});
        let expression = format!("({})({args})", include_str!("permissions.js"));
        let response = self
            .call(
                "Runtime.evaluate",
                json!({"expression":expression,"awaitPromise":true,"returnByValue":true}),
                Some(session),
            )
            .await;
        self.call(
            "Target.detachFromTarget",
            json!({"sessionId":session}),
            None,
        )
        .await?;
        let mut result = response?;
        ensure!(
            result.get("exceptionDetails").is_none(),
            "desktop permission unavailable"
        );
        Ok(result["result"]["value"].take())
    }
}

#[test]
fn only_one_desktop_page() {
    let app = json!({"type":"page","url":"app://-/index.html?window=1","targetId":"test"});
    let other = json!({"type":"page","url":"https://example.test/index.html","targetId":"other"});
    assert_eq!(target(&json!({"targetInfos":[other,app]})).unwrap(), "test");
    assert!(target(&json!({"targetInfos":[other]})).is_err());
    assert!(target(&json!({"targetInfos":[app,app]})).is_err());
}
