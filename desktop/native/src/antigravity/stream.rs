use super::{Backend, Daemon, ResponseTooLarge, SERVICE};
use anyhow::{Result, ensure};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{ops::Range, time::Duration};
use uuid::Uuid;

pub(super) const MAX_JETBOX_STATE_BYTES: usize = 4 * 1024 * 1024;

/// Read just the first, complete update for a fresh native subscriber.
pub(super) async fn first_update(
    backend: &Backend,
    daemon: &Daemon,
    thread: &str,
    steps: Range<usize>,
    executors: Range<usize>,
    byte_limit: usize,
    timeout: Duration,
) -> Result<Value> {
    let empty = json!({"startIndex":0,"endIndexExclusive":0});
    let payload = json!({
        "conversationId":thread,"subscriberId":Uuid::new_v4(),
        "initialStepsPageBounds":{"startIndex":steps.start,"endIndexExclusive":steps.end},
        "initialGeneratorMetadatasPageBounds":empty,
        "initialExecutorMetadatasPageBounds":{"startIndex":executors.start,"endIndexExclusive":executors.end},
    });
    read_first_frame(
        backend,
        daemon,
        "StreamAgentStateUpdates",
        &payload,
        byte_limit,
        timeout,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("Antigravity 会话状态不可用"))
}

/// Read local user settings from Antigravity's Jetbox state stream snapshot.
/// Returns `Ok(None)` when an older Language Server does not expose `JetboxSubscribeToState`.
pub(super) async fn jetbox_user_settings(
    backend: &Backend,
    daemon: &Daemon,
    timeout: Duration,
) -> Result<Option<Value>> {
    let frame = read_first_frame(
        backend,
        daemon,
        "JetboxSubscribeToState",
        &json!({}),
        MAX_JETBOX_STATE_BYTES,
        timeout,
    )
    .await?;
    Ok(frame.map(|mut value| {
        if value["userConfig"]["userSettings"].is_object() {
            value["userConfig"]["userSettings"].take()
        } else {
            json!({})
        }
    }))
}

async fn read_first_frame(
    backend: &Backend,
    daemon: &Daemon,
    method: &str,
    payload: &Value,
    byte_limit: usize,
    timeout: Duration,
) -> Result<Option<Value>> {
    let payload = serde_json::to_vec(payload)?;
    let mut request = vec![0];
    request.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    request.extend_from_slice(&payload);
    let response = backend
        .client
        .post(format!(
            "http://127.0.0.1:{}/{SERVICE}/{method}",
            daemon.http_port
        ))
        .header("Content-Type", "application/connect+json")
        .header("Connect-Protocol-Version", "1")
        .header("x-codeium-csrf-token", &daemon.csrf_token)
        .timeout(timeout)
        .body(request)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Antigravity 会话状态连接失败"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND
        || response.status() == reqwest::StatusCode::NOT_IMPLEMENTED
    {
        return Ok(None);
    }
    ensure!(response.status().is_success(), "Antigravity 会话状态不可用");

    let mut bytes = response.bytes_stream();
    let mut header = Vec::with_capacity(5);
    let mut body = Vec::new();
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|_| anyhow::anyhow!("Antigravity 会话状态读取失败"))?;
        let mut remaining = chunk.as_ref();
        if header.len() < 5 {
            let count = (5 - header.len()).min(remaining.len());
            header.extend_from_slice(&remaining[..count]);
            remaining = &remaining[count..];
            if header.len() < 5 {
                continue;
            }
        }
        let flags = header[0];
        let length = u32::from_be_bytes(header[1..5].try_into()?) as usize;
        ensure!(length <= byte_limit, ResponseTooLarge);
        body.extend_from_slice(&remaining[..(length - body.len()).min(remaining.len())]);
        if body.len() == length {
            if (flags & 0b10) != 0 {
                return Ok(None);
            }
            ensure!(flags == 0, "Antigravity 会话状态格式不兼容");
            return Ok(Some(serde_json::from_slice(&body)?));
        }
    }
    Ok(None)
}
