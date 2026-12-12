use super::projection::project;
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
    let projected = project(id, &synthetic, 1, epoch);
    if projected.messages.is_empty() {
        return;
    }
    // Find the boundary of the latest user turn in rollout messages to avoid duplicating
    // messages that rollout has already persisted for this turn.
    let tail_start = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .unwrap_or(messages.len());
    for mut live_msg in projected.messages {
        let role = live_msg["role"].as_str().unwrap_or_default();
        let text = live_msg["text"].as_str().unwrap_or_default();
        let summary = live_msg["activity"]["summary"].as_str();
        // Identical follow-ups in different turns are separate messages.
        let same_turn = |m: &Value| {
            m["turnId"].is_null()
                || live_msg["turnId"].is_null()
                || m["turnId"] == live_msg["turnId"]
        };
        if role == "user" {
            let already = messages[tail_start..].iter().any(|m| {
                same_turn(m)
                    && m["role"] == "user"
                    && m["text"].as_str().unwrap_or_default() == text
                    && m["attachments"] == live_msg["attachments"]
            });
            if already {
                continue;
            }
        } else {
            let duplicate = messages[tail_start..].iter().any(|m| {
                same_turn(m)
                    && m["role"] == role
                    && ((!text.is_empty() && m["text"].as_str() == Some(text))
                        || (summary.is_some() && m["activity"]["summary"].as_str() == summary))
            });
            if duplicate {
                continue;
            }
            if role == "assistant"
                && !text.is_empty()
                && let Some(last) = messages.last_mut()
                && same_turn(last)
                && last["role"] == "assistant"
                && last["activity"].is_null()
                && live_msg["activity"].is_null()
                && let Some(prev) = last["text"].as_str()
                && text.starts_with(prev)
                && text.len() > prev.len()
            {
                last["text"] = json!(text);
                continue;
            }
        }
        if let Some(raw_id) = live_msg["id"].as_str() {
            live_msg["id"] = json!(format!("live:{raw_id}"));
        }
        messages.push(live_msg);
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
