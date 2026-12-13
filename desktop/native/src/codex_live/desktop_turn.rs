use super::projection::project_with_history;
use serde_json::{Value, json};
use uuid::Uuid;

/// Overlays live in-progress items from Desktop's `read_thread` onto the
/// rollout-backed message list so streaming replies and tool activity appear
/// immediately without waiting for rollout JSONL flush.
pub(super) fn merge_live_turn(id: Uuid, epoch: Uuid, live_turn: &Value, messages: &mut Vec<Value>) {
    let mut normalized = live_turn.clone();
    if let Some(items) = normalized["items"].as_array_mut() {
        for item in items.iter_mut() {
            if item["type"] == "commandExecution"
                && item.get("aggregatedOutput").is_none()
                && !item["output"].is_null()
            {
                item["aggregatedOutput"] = item["output"].clone();
            }
        }
    }
    let synthetic = json!({
        "id": id,
        "hostId": "local",
        "title": "",
        "cwd": "",
        "updatedAt": 0,
        "threadRuntimeStatus": {"type": "active"},
        "turns": [normalized],
        "requests": [],
    });
    let projected = project_with_history(id, &synthetic, 1, epoch, messages);
    reconcile(messages, projected.messages);
}

fn timing(row: &Value) -> bool {
    row["codex"]["kind"] == "turn-timing"
}

fn same_item(saved: &Value, live: &Value) -> bool {
    if saved["role"] != live["role"] || saved["codex"]["kind"] != live["codex"]["kind"] {
        return false;
    }
    if saved["codex"]["kind"] == "subagent" && saved["codex"]["state"] != live["codex"]["state"] {
        return false;
    }
    if let Some(native) = live["nativeItemId"].as_str().filter(|id| !id.is_empty()) {
        return saved["nativeItemId"] == native;
    }
    // Synthetic rows (e.g. a pending opening input) may already be in a replayed view.
    saved["nativeItemId"].is_null()
        && saved["id"].as_str().and_then(|id| id.strip_prefix("live:")) == live["id"].as_str()
}

fn alias(saved: &Value, live: &Value) -> bool {
    if saved["turnId"] != live["turnId"]
        || saved["role"] != live["role"]
        || !saved["codex"].is_null()
        || !live["codex"].is_null()
        || saved["text"] != live["text"]
        || saved["attachments"] != live["attachments"]
        || (!saved["phase"].is_null()
            && !live["phase"].is_null()
            && saved["phase"] != live["phase"])
    {
        return false;
    }
    if saved["nativeItemId"].is_null()
        && saved["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("rollout-"))
    {
        return saved["text"].as_str().is_some_and(|s| !s.is_empty());
    }
    if live["role"] != "user" {
        return false;
    }
    // Provider user messages and Desktop user items can use different ID namespaces.
    let provider_echo = saved["nativeItemId"]
        .as_str()
        .is_some_and(|id| id.starts_with("msg_"))
        && live["nativeItemId"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok());
    let opening = live["nativeItemId"].is_null()
        && live["id"].as_str().is_some_and(|id| id.ends_with(":input"));
    provider_echo || opening
}

// Both inputs are bounded pages (100 saved and 96 live). Reserve exact identities before
// matching older formats. A saved row can account for at most one live occurrence.
fn match_items(saved: &[Value], live: &[Value]) -> Vec<Option<usize>> {
    let mut used = vec![false; saved.len()];
    let mut pairs = vec![None; live.len()];
    for (index, row) in live.iter().enumerate() {
        if let Some(pos) = (0..saved.len()).find(|&pos| !used[pos] && same_item(&saved[pos], row)) {
            used[pos] = true;
            pairs[index] = Some(pos);
        }
    }
    // Aliases may only match in the gap between their surrounding known items.
    let mut lower = 0;
    for index in 0..live.len() {
        if let Some(pos) = pairs[index] {
            lower = lower.max(pos + 1);
            continue;
        }
        let upper = pairs[index + 1..]
            .iter()
            .flatten()
            .next()
            .copied()
            .unwrap_or(saved.len());
        if let Some(pos) =
            (lower..upper).find(|&pos| !used[pos] && alias(&saved[pos], &live[index]))
        {
            pairs[index] = Some(pos);
            used[pos] = true;
            lower = pos + 1;
        }
    }
    pairs
}

fn refresh(saved: &mut Value, live: &Value) {
    // The saved ID is a byte offset used for full text, attachments and tool details.
    // A stale snapshot must not shorten a reply or regress a completed activity.
    if saved["role"] == "assistant"
        && saved["truncated"] != true
        && let (Some(old), Some(new)) = (saved["text"].as_str(), live["text"].as_str())
        && new.len() > old.len()
        && new.starts_with(old)
    {
        saved["text"] = live["text"].clone();
    }
    if saved["codex"]["state"] == "running" && live["codex"]["state"].is_string() {
        saved["codex"] = live["codex"].clone();
        saved["text"] = live["text"].clone();
    }
    for field in ["clientMessageId", "toolActions", "phase"] {
        if saved[field].is_null() && !live[field].is_null() {
            saved[field] = live[field].clone();
        }
    }
}

fn live_row(mut row: Value) -> Value {
    if let Some(raw_id) = row["id"].as_str() {
        row["id"] = json!(format!("live:{raw_id}"));
    }
    row
}

fn reconcile(messages: &mut Vec<Value>, mut live: Vec<Value>) {
    let Some(turn) = live
        .first()
        .and_then(|row| row["turnId"].as_str())
        .map(str::to_owned)
    else {
        return;
    };
    // A steer does not start a turn. Include the whole current turn, even on a page
    // without any user input. Never reopen a turn already closed by the rollout.
    if messages
        .iter()
        .any(|m| m["turnId"] == turn && timing(m) && m["codex"]["state"] == "completed")
    {
        return;
    }
    let start = messages
        .iter()
        .rposition(|m| m["turnId"].as_str().is_some_and(|id| id != turn))
        .map_or(0, |i| i + 1);
    let clock = live.iter().position(timing).map(|i| live.remove(i));
    let mut saved = messages.split_off(start);
    let pairs = match_items(&saved, &live);

    // Keep persisted events in file order, including rollout-only input and media.
    // Place each new run before its next shared item. Parallel tools can finish
    // out of order, so never move the insertion point backwards.
    for (item, pair) in live.iter().zip(&pairs) {
        if let Some(pos) = pair {
            refresh(&mut saved[*pos], item);
        }
    }
    let mut cursor = 0;
    let mut pending = Vec::new();
    for (item, pair) in live.into_iter().zip(pairs) {
        if let Some(pos) = pair {
            if pos >= cursor {
                messages.extend(saved[cursor..pos].iter_mut().map(Value::take));
                messages.append(&mut pending);
                messages.push(saved[pos].take());
                cursor = pos + 1;
            }
        } else {
            pending.push(live_row(item));
        }
    }
    messages.extend(saved.into_iter().skip(cursor));
    messages.append(&mut pending);

    if let Some(clock) = clock
        && !messages[start..].iter().any(timing)
    {
        let pos = messages[start..]
            .iter()
            .position(|m| m["turnId"] == turn && m["role"] != "user")
            .map_or(messages.len(), |i| start + i);
        messages.insert(pos, live_row(clock));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_prompts_in_distinct_turns_are_not_duplicates() {
        let thread = Uuid::new_v4();
        let mut messages =
            vec![json!({"role":"user","turnId":"first","text":"again","attachments":[]})];
        let live = json!({"id":"second","status":"inProgress","items":[
            {"type":"userMessage","id":"input","content":[{"type":"text","text":"again"}]}
        ]});
        merge_live_turn(thread, Uuid::nil(), &live, &mut messages);
        merge_live_turn(thread, Uuid::nil(), &live, &mut messages);
        assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 2);
        assert_eq!(messages[1]["turnId"], "second");
    }
}

#[cfg(test)]
#[path = "desktop_turn_tests.rs"]
mod replay;
