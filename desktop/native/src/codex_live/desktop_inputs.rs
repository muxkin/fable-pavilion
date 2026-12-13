use super::delegated_input;
use serde_json::Value;
use uuid::Uuid;

/// A turn can mix native prompts, desktop-delivered inputs and steers. Only the
/// opening prompt can replace the provisional input from the turn parameters.
pub(super) struct TurnInputs<'a> {
    thread: String,
    turn: &'a str,
    params: &'a Value,
    saved: &'a [Value],
}

impl<'a> TurnInputs<'a> {
    pub(super) fn new(thread: Uuid, turn: &'a str, params: &'a Value, saved: &'a [Value]) -> Self {
        Self {
            thread: thread.to_string(),
            turn,
            params,
            saved,
        }
    }

    fn app_continuation(&self) -> bool {
        matches!(
            self.params["turnTrigger"].as_str(),
            Some("app_tool_create_thread" | "app_tool_send_message")
        )
    }

    pub(super) fn provisional(&self) -> Option<String> {
        if !self.app_continuation() {
            return None;
        }
        delegated_input(&self.params["toolOutput"], &self.thread)
    }

    pub(super) fn delegated(&self, item: &Value) -> Option<String> {
        if item["type"] != "functionCallOutput"
            || !(self.params["turnTrigger"].is_null() || self.app_continuation())
        {
            return None;
        }
        if !item["output"].is_null() {
            return delegated_input(item, &self.thread);
        }
        // read_thread omits outputs. Only a user row already validated by the
        // rollout reader can supply a missing delegation at this exact position.
        let key = item["id"].as_str()?;
        let saved = self.saved.iter().find(|row| {
            row["role"] == "user" && row["turnId"] == self.turn && row["nativeItemId"] == key
        })?;
        saved["text"].as_str().map(str::to_owned)
    }

    pub(super) fn opening(
        &self,
        items: &[&Value],
        visible: impl Fn(&Value) -> bool,
    ) -> Option<usize> {
        for (index, item) in items.iter().enumerate() {
            match item["type"].as_str() {
                Some("userMessage") if visible(item) => return Some(index),
                Some("functionCallOutput") if self.delegated(item).is_some() => return Some(index),
                Some("agentMessage" | "steeringUserMessage") => break,
                _ => {}
            }
        }
        None
    }
}
