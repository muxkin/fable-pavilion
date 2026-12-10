use super::super::projection::{MAX_ROWS, project};
use crate::{
    app_tools::{self, AppTools, Tool},
    codex_peer::Stream,
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::Instant};
use uuid::Uuid;

const PAGES_PER_BATCH: usize = 4;
const PAGE_SIZE: usize = 100;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const RETRY_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct ItemPages {
    turn: Option<String>,
    window: Option<Arc<Window>>,
    pending: JoinSet<(Window, bool)>,
    retry_after: Option<Instant>,
}

#[derive(Clone)]
struct Window {
    // Chronological visible older items followed by the unfiltered initial page. Keeping its
    // IDs lets new snapshots advance their boundary without restarting the continuation.
    items: Vec<Value>,
    initial_len: usize,
    next: Option<String>,
    visited: HashSet<String>,
}

impl ItemPages {
    pub(super) fn expand(
        &mut self,
        tools: &AppTools,
        anchor: &str,
        thread: Uuid,
        turn: Option<&mut Value>,
    ) {
        let Some(turn) = turn else {
            *self = Self::default();
            return;
        };
        let Some(id) = turn["id"].as_str() else {
            return;
        };
        if self.turn.as_deref() != Some(id) {
            *self = Self {
                turn: Some(id.to_owned()),
                ..Self::default()
            };
        }
        let Some(cursor) = turn["nextItemCursor"].as_str().filter(|c| valid_cursor(c)) else {
            return;
        };
        let Some(head) = turn["items"].as_array().filter(|items| !items.is_empty()) else {
            return;
        };
        if let Some(Ok((window, retry))) = self.pending.try_join_next() {
            self.window = Some(Arc::new(window));
            self.retry_after = retry.then(|| Instant::now() + RETRY_DELAY);
        }
        let mut window = self.window.as_ref().cloned();
        let mut expanded = None;
        if let Some(cached) = &window {
            if let Some(prefix) = matching_prefix(&cached.items, head) {
                if !prefix.is_empty() {
                    expanded = Some(prefix.iter().chain(head).cloned().collect());
                }
            } else {
                window = None;
            }
        }
        if self.pending.is_empty()
            && self.retry_after.is_none_or(|t| Instant::now() >= t)
            && window.as_ref().is_none_or(|w| w.next.is_some())
        {
            let window = window.unwrap_or_else(|| {
                Arc::new(Window {
                    items: head.clone(),
                    initial_len: head.len(),
                    next: Some(cursor.to_owned()),
                    visited: HashSet::new(),
                })
            });
            let tools = tools.clone();
            let anchor = anchor.to_owned();
            let turn_id = id.to_owned();
            // A separate connection keeps control/status requests responsive. Dropping the
            // subscription or changing turns also cancels an unfinished batch.
            self.pending.spawn(async move {
                let mut window = Arc::unwrap_or_clone(window);
                let retry = match tools.connect(Tool::ReadThread).await {
                    Ok(mut stream) => window
                        .read_batch(&mut stream, &anchor, thread, &turn_id)
                        .await
                        .is_err(),
                    Err(_) => true,
                };
                (window, retry)
            });
        }
        if let Some(items) = expanded {
            turn["items"] = Value::Array(items);
        }
    }
}

fn valid_cursor(value: &str) -> bool {
    (1..=4096).contains(&value.len())
}

// If the first-page boundary moved during a fetch, reuse older items only when the
// overlapping IDs still agree. The latest snapshot always wins for mutable streaming text.
fn matching_prefix<'a>(window: &'a [Value], head: &[Value]) -> Option<&'a [Value]> {
    let first = head.first()?["id"].as_str()?;
    let index = window
        .iter()
        .rposition(|item| item["id"].as_str() == Some(first))?;
    window[index..]
        .iter()
        .zip(head)
        .all(|(old, new)| {
            old["id"]
                .as_str()
                .is_some_and(|id| new["id"].as_str() == Some(id))
        })
        .then_some(&window[..index])
}

impl Window {
    async fn read_batch(
        &mut self,
        stream: &mut Stream,
        anchor: &str,
        thread: Uuid,
        turn: &str,
    ) -> anyhow::Result<()> {
        for _ in 0..PAGES_PER_BATCH {
            let Some(cursor) = self.next.clone() else {
                break;
            };
            // Cursors are opaque. Bound both cycles and storage for a peer that continually
            // issues distinct cursors without reaching the start or producing visible rows.
            if self.visited.contains(&cursor) || self.visited.len() >= 1024 {
                self.next = None;
                break;
            }
            let args = json!({
                "threadId": thread,
                "hostId": "local",
                "itemCursor": cursor,
                "itemLimit": PAGE_SIZE,
                "includeOutputs": false,
                "maxOutputCharsPerItem": 0,
            });
            let reply =
                app_tools::invoke(stream, anchor, Uuid::new_v4(), Tool::ReadThread, args).await?;
            let text = app_tools::tool_text(&reply)
                .filter(|_| reply["success"] == true)
                .ok_or_else(|| anyhow::anyhow!("无效的 Codex 条目续页"))?;
            if text.len() > MAX_BYTES {
                self.next = None;
                break;
            }
            let mut page: Value = serde_json::from_str(text)?;
            anyhow::ensure!(
                page["threadId"] == json!(thread) && page["turnId"] == turn,
                "Codex 条目续页与会话不符"
            );
            let next = match &page["nextItemCursor"] {
                Value::Null => None,
                Value::String(value) if valid_cursor(value) => Some(value.clone()),
                _ => anyhow::bail!("无效的 Codex 条目游标"),
            };
            let Value::Array(items) = page["items"].take() else {
                anyhow::bail!("无效的 Codex 条目续页")
            };
            anyhow::ensure!(items.len() <= PAGE_SIZE, "Codex 条目续页过大");
            // Commit cursor progress only after validating the response. A transient failure
            // retries this same cursor on a later poll without losing already verified pages.
            self.visited.insert(cursor);
            self.next = next;
            self.prepend(thread, turn, items);
        }
        Ok(())
    }

    fn prepend(&mut self, thread: Uuid, turn: &str, mut older: Vec<Value>) {
        if older.is_empty() {
            return;
        }
        let mut seen: HashSet<String> = self
            .items
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        older.retain(|v| v["id"].as_str().is_none_or(|id| seen.insert(id.to_owned())));
        older.append(&mut self.items);
        // Both parts are ordered oldest to newest. Project with the existing renderer so
        // internal tool records don't consume the 96 display rows or accumulate in memory.
        let mut state = json!({"turns":[{"id":turn,"status":"inProgress","items":null}]});
        state["turns"][0]["items"] = Value::Array(older);
        let projected = project(thread, &state, 0, Uuid::nil());
        let visible: HashSet<_> = projected
            .messages
            .iter()
            .filter_map(|r| r["nativeItemId"].as_str())
            .collect();
        if projected.messages.len() >= MAX_ROWS {
            self.next = None;
        }
        let Value::Array(items) = state["turns"][0]["items"].take() else {
            unreachable!()
        };
        let head_start = items.len() - self.initial_len;
        let mut retained = Vec::new();
        let mut size = 0;
        for (index, item) in items.into_iter().enumerate().rev() {
            if index < head_start {
                if item["id"].as_str().is_some_and(|id| !visible.contains(id)) {
                    continue;
                }
                size += item.to_string().len();
                if size > MAX_BYTES {
                    self.next = None;
                    break;
                }
            }
            retained.push(item);
        }
        retained.reverse();
        self.items = retained;
    }
}

#[cfg(test)]
#[path = "desktop_item_pages_tests.rs"]
mod tests;
