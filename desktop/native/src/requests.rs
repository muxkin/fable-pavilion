#[cfg(feature = "official-plugins")]
use crate::{
    codex_live::{View, native_text, ordered},
    state::hash,
};
#[cfg(feature = "official-plugins")]
use anyhow::{Context, bail};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
#[cfg(feature = "official-plugins")]
use serde_json::json;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
#[cfg(feature = "official-plugins")]
use url::Url;
use uuid::Uuid;

#[cfg(feature = "official-plugins")]
const DECISIONS: &[&str] = &["accept", "acceptForSession", "decline", "cancel"];
#[cfg(feature = "official-plugins")]
const PREFIX: &str = "<send_user_message_question_reply>\n";
#[cfg(feature = "official-plugins")]
const SUFFIX: &str = "\n</send_user_message_question_reply>";

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Response {
    pub request_id: Uuid,
    pub target_request_id: String,
    pub expected_turn_id: Value,
    pub expected_fingerprint: String,
    pub(crate) decision: Option<String>,
    answers: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    write_in_question_ids: Option<Vec<String>>,
    permission_ids: Option<Vec<String>>,
    scope: Option<String>,
    action: Option<String>,
    content: Option<Map<String, Value>>,
    plan_decision: Option<String>,
    feedback: Option<String>,
}

impl Response {
    pub(crate) fn matches_question(&self, shown: &Value) -> bool {
        self.answers.is_some()
            && shown["kind"] == "question"
            && shown["actionable"] == true
            && shown["id"] == self.target_request_id
            && shown["turnId"] == self.expected_turn_id
            && shown["fingerprint"] == self.expected_fingerprint
    }

    #[cfg(feature = "official-plugins")]
    pub(crate) fn dsh_value(&self, shown: &Value) -> Result<Value> {
        self.validate()?;
        ensure!(
            shown["id"] == self.target_request_id
                && shown["turnId"] == self.expected_turn_id
                && shown["fingerprint"] == self.expected_fingerprint
                && shown["actionable"] == true,
            "DSH 请求已处理或内容已变化"
        );
        if shown["kind"] == "command" {
            return Ok(json!(match self.decision.as_deref() {
                Some("accept") => "allowed-once",
                Some("decline") => "rejected",
                Some("cancel") => "cancelled",
                _ => bail!("不支持此 DSH 审批选项"),
            }));
        }
        ensure!(
            matches!(shown["kind"].as_str(), Some("question" | "async-question")),
            "DSH 问题不可用"
        );
        ensure!(
            self.write_in_question_ids.is_none() || shown["acceptsWriteInQuestionIds"] == true,
            "当前 DSH 卡片不支持标记自定义回答"
        );
        let answers = self.checked_answers_with_limit(shown, 20)?;
        let questions = shown["questions"].as_array().context("DSH 问题不可用")?;
        let mut rows = Vec::with_capacity(answers.len());
        for ((id, values), question) in answers.into_iter().zip(questions) {
            ensure!(
                question["multiSelect"] == true || values.len() == 1,
                "此问题只接受一项回答"
            );
            let write_in = self.is_write_in(id);
            if write_in == Some(true) {
                rows.push(json!({"id":id,"selected":[],"custom":values[0]}));
                continue;
            }
            let options = question["options"].as_array().context("DSH 问题选项无效")?;
            let (selected, custom): (Vec<_>, Vec<_>) = values.iter().partition(|value| {
                options
                    .iter()
                    .any(|option| option["label"].as_str() == Some(value.as_str()))
            });
            ensure!(
                write_in.is_none() || custom.is_empty(),
                "回答选项不在当前 DSH 问题中"
            );
            rows.push(json!({
                "id":id, "selected":selected,
                "custom":custom.into_iter().map(String::as_str).collect::<Vec<_>>().join("\n")
            }));
        }
        Ok(json!({"answers":rows}))
    }

    pub fn validate(&self) -> Result<()> {
        let forms = [
            self.decision.is_some(),
            self.answers.is_some(),
            self.permission_ids.is_some(),
            self.action.is_some(),
            self.plan_decision.is_some(),
        ];
        ensure!(
            forms.into_iter().filter(|active| *active).count() == 1
                && bounded(&self.target_request_id, 500)
                && (self.expected_turn_id.is_null()
                    || self
                        .expected_turn_id
                        .as_str()
                        .is_some_and(|id| bounded(id, 200)))
                && self.expected_fingerprint.len() == 64
                && self
                    .expected_fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()),
            "交互响应参数无效"
        );
        ensure!(
            self.scope.is_none()
                || (self.permission_ids.is_some()
                    && matches!(self.scope.as_deref(), Some("turn" | "session"))),
            "授权范围无效"
        );
        ensure!(
            self.feedback.is_none() || self.plan_decision.as_deref() == Some("revise"),
            "计划反馈参数无效"
        );
        ensure!(
            self.content.is_none() || self.action.as_deref() == Some("accept"),
            "表单响应无效"
        );
        if let Some(ids) = &self.write_in_question_ids {
            ensure!(
                self.answers.as_ref().is_some_and(|answers| {
                    ids.len() <= 20
                        && ids.iter().collect::<HashSet<_>>().len() == ids.len()
                        && ids.iter().all(|id| {
                            bounded(id, 200)
                                && answers.get(id).is_some_and(|values| {
                                    values.len() == 1 && bounded(values[0].trim(), 16_000)
                                })
                        })
                }),
                "自定义回答标识无效"
            );
        }
        Ok(())
    }

    #[cfg(feature = "official-plugins")]
    fn build_permissions_payload(&self, params: &Value) -> Result<Value> {
        let ids = self.permission_ids.as_deref().context("缺少权限选择")?;
        let choices = permission_options(&params["permissions"]);
        ensure!(
            ids.len() <= 100
                && ids
                    .iter()
                    .all(|id| choices.iter().any(|choice| &choice.id == id)),
            "不能授予未请求的权限"
        );
        let mut permissions = json!({});
        for choice in choices
            .into_iter()
            .filter(|choice| ids.contains(&choice.id))
        {
            if let Some(child) = choice.child {
                let list = &mut permissions[choice.key][child];
                if list.is_null() {
                    *list = json!([]);
                }
                list.as_array_mut().unwrap().push(choice.value);
            } else {
                permissions[choice.key] = choice.value;
            }
        }
        Ok(json!({"permissions":permissions,"scope":self.scope.as_deref().unwrap_or("turn")}))
    }

    #[cfg(feature = "official-plugins")]
    fn build_elicitation_payload(&self, params: &Value) -> Result<Value> {
        let action = self
            .action
            .as_deref()
            .filter(|value| matches!(*value, "accept" | "decline" | "cancel"))
            .context("表单选择无效")?;
        let content = if action == "accept" && params["mode"] != "url" {
            let content = json!(self.content.as_ref().context("缺少表单内容")?);
            ensure!(content.to_string().len() <= 100_000, "表单内容过大");
            let validator = jsonschema::options()
                .should_validate_formats(true)
                .build(&params["requestedSchema"])
                .map_err(|_| anyhow::anyhow!("无法验证此表单，请在桌面完成"))?;
            ensure!(validator.is_valid(&content), "表单内容与请求格式不符");
            content
        } else {
            ensure!(self.content.is_none(), "该操作不接受表单数据");
            Value::Null
        };
        Ok(json!({"action":action,"content":content}))
    }

    #[cfg(feature = "official-plugins")]
    pub fn app_server_response(&self, view: &View) -> Result<(Value, Value)> {
        let shown = view.thread["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|request| request["id"] == self.target_request_id)
            .context("此请求已处理或过期")?;
        ensure!(
            shown["turnId"] == self.expected_turn_id
                && shown["fingerprint"] == self.expected_fingerprint
                && shown["actionable"] == true,
            "请求内容已变化，请重新核对"
        );
        let request = view
            .pending
            .iter()
            .find(|raw| request_id(raw).as_deref() == Some(&self.target_request_id))
            .context("此请求已处理或过期")?;
        let params = &request["params"];
        let payload = match request["method"].as_str() {
            Some("item/tool/requestUserInput") => {
                let answers = self.checked_answers(shown)?;
                json!({"answers": answers.into_iter().map(|(id, values)| (id.to_owned(), json!({"answers":values}))).collect::<Map<_,_>>()})
            }
            Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval") => {
                let decision = self.decision.as_deref().context("缺少审批决定")?;
                ensure!(
                    shown["decisions"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item == decision)),
                    "当前审批不允许此选择"
                );
                json!({"decision": decision})
            }
            Some("item/permissions/requestApproval") => self.build_permissions_payload(params)?,
            Some("mcpServer/elicitation/request") => {
                let mut payload = self.build_elicitation_payload(params)?;
                payload["_meta"] = Value::Null;
                payload
            }
            _ => bail!("请在桌面处理此请求"),
        };
        Ok((request["id"].clone(), payload))
    }

    #[cfg(feature = "official-plugins")]
    pub fn native(&self, id: Uuid, view: &View) -> Result<(&'static str, u32, Value)> {
        let shown = view.thread["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|request| request["id"] == self.target_request_id)
            .context("此请求已处理或过期")?;
        ensure!(
            shown["turnId"] == self.expected_turn_id
                && shown["fingerprint"] == self.expected_fingerprint
                && shown["actionable"] == true,
            "请求内容已变化，请重新核对"
        );
        if shown["kind"] == "async-question" {
            ensure!(
                view.thread["pendingRequests"] == 0,
                "桌面正在等待另一项交互"
            );
            let text = self.async_reply(shown)?;
            if view.thread["activeTurnId"].is_string() {
                return Ok((
                    "thread-follower-steer-turn",
                    1,
                    json!({
                        "conversationId":id,"input":text_input(&text),"attachments":[],
                        "clientUserMessageId":self.request_id,
                        "restoreMessage":{"id":self.request_id,"text":text,"cwd":view.thread["cwd"],"context":{"fileAttachments":[]}},
                    }),
                ));
            }
            ensure!(view.thread["canSend"] == true, "当前不能发送回答");
            return Ok(self.follow_up(id, &text, None));
        }
        let request = view
            .pending
            .iter()
            .find(|raw| request_id(raw).as_deref() == Some(&self.target_request_id))
            .context("此请求已处理或过期")?;
        let params = &request["params"];
        let mut body = json!({"conversationId":id,"requestId":request["id"]});
        let method = match request["method"].as_str() {
            Some("item/tool/requestUserInput") => {
                let answers = self.checked_answers(shown)?;
                body["response"] = json!({"answers": answers.into_iter().map(|(id, values)| (id.to_owned(), json!({"answers":values}))).collect::<Map<_,_>>()});
                "thread-follower-submit-user-input"
            }
            Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval") => {
                let decision = self.decision.as_deref().context("缺少审批决定")?;
                ensure!(
                    shown["decisions"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item == decision)),
                    "当前审批不允许此选择"
                );
                body["decision"] = json!(decision);
                if shown["kind"] == "command" {
                    "thread-follower-command-approval-decision"
                } else {
                    "thread-follower-file-approval-decision"
                }
            }
            Some("item/permissions/requestApproval") => {
                body["response"] = self.build_permissions_payload(params)?;
                "thread-follower-permissions-request-approval-response"
            }
            Some("mcpServer/elicitation/request") => {
                body["response"] = self.build_elicitation_payload(params)?;
                "thread-follower-submit-mcp-server-elicitation-response"
            }
            Some("item/plan/requestImplementation") => {
                ensure!(
                    view.thread["activeTurnId"].is_null()
                        && view.thread["runtimeStatus"] == "idle"
                        && view.thread["model"].is_string()
                        && view.pending.len() == 1
                        && params["threadId"] == id.to_string()
                        && view
                            .turns
                            .last()
                            .is_some_and(|turn| params["turnId"] == turn.id),
                    "计划已变化或当前正在执行"
                );
                let (text, mode) = match self.plan_decision.as_deref() {
                    Some("implement") => (
                        format!(
                            "PLEASE IMPLEMENT THIS PLAN:\n{}",
                            params["planContent"].as_str().unwrap_or_default()
                        ),
                        "default",
                    ),
                    Some("revise") => (
                        self.feedback
                            .as_deref()
                            .map(str::trim)
                            .filter(|text| bounded(text, 16_000))
                            .context("请填写计划反馈")?
                            .to_owned(),
                        "plan",
                    ),
                    _ => bail!("计划响应无效"),
                };
                return Ok(self.follow_up(id, &text, Some(json!({"mode":mode,"settings":{
                    "model":view.thread["model"],"reasoning_effort":view.thread["reasoningEffort"],"developer_instructions":null,
                }}))));
            }
            _ => bail!("请在桌面处理此请求"),
        };
        Ok((method, 1, body))
    }

    #[cfg(feature = "official-plugins")]
    fn follow_up(&self, id: Uuid, text: &str, mode: Option<Value>) -> (&'static str, u32, Value) {
        let mut request =
            json!({"threadId":id,"input":text_input(text),"clientUserMessageId":self.request_id});
        if let Some(mode) = mode {
            request["collaborationMode"] = mode;
        }
        (
            "thread-follower-start-turn",
            2,
            json!({"conversationId":id,
                "turnStart":{"request":request,"context":{"inheritThreadSettings":true,"attachments":[]}},
            }),
        )
    }

    #[cfg(feature = "official-plugins")]
    fn checked_answers<'a>(&'a self, shown: &'a Value) -> Result<Vec<(&'a str, &'a Vec<String>)>> {
        ensure!(
            self.write_in_question_ids.is_none(),
            "当前请求不支持标记自定义回答"
        );
        self.checked_answers_with_limit(shown, 20)
    }

    #[cfg(feature = "official-plugins")]
    pub(crate) fn checked_answers_with_limit<'a>(
        &'a self,
        shown: &'a Value,
        max_selections: usize,
    ) -> Result<Vec<(&'a str, &'a Vec<String>)>> {
        let questions = shown["questions"].as_array().context("问题已过期")?;
        let answers = self.answers.as_ref().context("缺少回答")?;
        ensure!(
            answers.len() == questions.len() && !answers.is_empty(),
            "请回答所有当前问题"
        );
        questions
            .iter()
            .map(|question| {
                let id = question["id"].as_str().context("问题 ID 无效")?;
                let values = answers.get(id).context("缺少回答")?;
                ensure!(
                    (1..=max_selections).contains(&values.len())
                        && values.iter().all(|value| bounded(value.trim(), 16_000)),
                    "回答格式无效"
                );
                Ok((id, values))
            })
            .collect()
    }

    #[cfg(feature = "official-plugins")]
    pub(crate) fn is_write_in(&self, question: &str) -> Option<bool> {
        self.write_in_question_ids
            .as_ref()
            .map(|ids| ids.iter().any(|id| id == question))
    }

    #[cfg(feature = "official-plugins")]
    pub fn async_reply_text(&self, view: &View) -> Result<String> {
        let shown = view.thread["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|request| request["id"] == self.target_request_id)
            .context("此请求已处理或过期")?;
        ensure!(
            shown["kind"] == "async-question"
                && shown["turnId"] == self.expected_turn_id
                && shown["fingerprint"] == self.expected_fingerprint
                && shown["actionable"] == true,
            "请求内容已变化，请重新核对"
        );
        ensure!(
            view.thread["pendingRequests"] == 0,
            "桌面正在等待另一项交互"
        );
        self.async_reply(shown)
    }

    #[cfg(feature = "official-plugins")]
    fn async_reply(&self, shown: &Value) -> Result<String> {
        let answers = self.checked_answers(shown)?;
        ensure!(
            answers.iter().all(|(_, values)| values.len() == 1),
            "每个问题只接受一项回答"
        );
        let rows: Vec<_> = answers.into_iter().zip(shown["questions"].as_array().unwrap())
            .map(|((id, answer), question)| json!({"questionItemId":id,"question":question["question"],"answer":answer[0]}))
            .collect();
        Ok(format!("{PREFIX}{}{SUFFIX}", json!(rows)))
    }
}

#[cfg(feature = "official-plugins")]
fn text_input(text: &str) -> Value {
    json!([{"type":"text","text":text,"text_elements":[]}])
}

fn bounded(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.encode_utf16().count() <= limit
}

#[cfg(all(test, feature = "official-plugins"))]
mod approval_tests {
    use super::*;

    #[test]
    fn approvals_remain_bound_to_the_reviewed_item() -> Result<()> {
        let id = Uuid::new_v4();
        for (method, field, before, after, follower_method) in [
            (
                "commandExecution",
                "command",
                json!("printf first"),
                json!("printf second"),
                "thread-follower-command-approval-decision",
            ),
            (
                "fileChange",
                "changes",
                json!([{"path":"/fixture/a.txt","diff":"+first"}]),
                json!([{"path":"/fixture/a.txt","diff":"+second"}]),
                "thread-follower-file-approval-decision",
            ),
        ] {
            let request = json!({"id":42,"method":format!("item/{method}/requestApproval"),
                "params":{"itemId":"review-item","turnId":"turn","availableDecisions":["accept","decline"]}});
            let mut item = json!({"id":"review-item"});
            item[field] = before;
            let shown = normalize(&request, &[&item]);
            let mut view: View = serde_json::from_value(json!({
                "thread":{"requests":[shown]},"messages":[],"turns":[],"epoch":id,
            }))?;
            view.pending.push(request.clone());
            for decision in ["accept", "decline"] {
                let response: Response = serde_json::from_value(json!({
                    "requestId":Uuid::new_v4(),"targetRequestId":"42","expectedTurnId":"turn",
                    "expectedFingerprint":shown["fingerprint"],"decision":decision,
                }))?;
                let (actual_method, _, payload) = response.native(id, &view)?;
                assert_eq!(actual_method, follower_method);
                assert_eq!(
                    payload,
                    json!({"conversationId":id,"requestId":42,"decision":decision})
                );
                let mut changed = view.clone();
                item[field] = after.clone();
                changed.thread["requests"][0] = normalize(&request, &[&item]);
                assert!(response.native(id, &changed).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn commands_use_request_context_or_bind_the_regular_item_context() {
        let mut request = json!({"id":42,"method":"item/commandExecution/requestApproval",
            "params":{"itemId":"review","turnId":"turn"}});
        let first = json!({"id":"review","command":"printf fixture","cwd":"/fixture/first"});
        let second = json!({"id":"review","command":"printf fixture","cwd":"/fixture/second"});
        let original = normalize(&request, &[&first]);
        assert!(
            original["description"]
                .as_str()
                .unwrap()
                .contains("/fixture/first")
        );
        assert_ne!(
            original["fingerprint"],
            normalize(&request, &[&second])["fingerprint"]
        );

        request["params"]["approvalId"] = json!("specific-callback");
        assert_eq!(normalize(&request, &[&first])["actionable"], false);
        request["params"]["command"] = json!("printf requested");
        request["params"]["cwd"] = json!("/fixture/requested");
        let explicit = normalize(&request, &[&first]);
        assert_eq!(explicit["actionable"], true);
        assert_eq!(
            explicit["description"],
            "工作目录 /fixture/requested\nprintf requested"
        );
        assert_eq!(
            explicit["fingerprint"],
            normalize(&request, &[&second])["fingerprint"]
        );
    }

    #[test]
    fn app_server_response_maps_command_file_and_human_command_approvals() -> Result<()> {
        let id = Uuid::new_v4();
        let request = json!({
            "id": 77,
            "method": "item/commandExecution/requestApproval",
            "params": {
                "kind": "humanCommand",
                "itemId": "cmd-human",
                "turnId": "turn-1",
                "command": "rm -rf build",
                "cwd": "/work",
                "availableDecisions": ["accept", "decline", "cancel"]
            }
        });
        let shown = normalize(&request, &[]);
        assert_eq!(shown["actionable"], true);
        let mut view: View = serde_json::from_value(json!({
            "thread": {"requests": [shown]},
            "messages": [],
            "turns": [],
            "epoch": id,
        }))?;
        view.pending.push(request);
        let response: Response = serde_json::from_value(json!({
            "requestId": Uuid::new_v4(),
            "targetRequestId": "77",
            "expectedTurnId": "turn-1",
            "expectedFingerprint": shown["fingerprint"],
            "decision": "accept",
        }))?;
        let (raw_id, payload) = response.app_server_response(&view)?;
        assert_eq!(raw_id, json!(77));
        assert_eq!(payload, json!({"decision": "accept"}));
        Ok(())
    }
}

#[cfg(feature = "official-plugins")]
pub fn pending(state: &Value) -> Vec<Value> {
    let rows = &state["requests"];
    let values: Vec<_> = match rows {
        Value::Array(items) => items.iter().collect(),
        Value::Object(items) => items.values().collect(),
        _ => Vec::new(),
    };
    values
        .into_iter()
        .filter(|value| {
            value.is_object() && (value["completed"].is_null() || value["completed"] == false)
        })
        .cloned()
        .collect()
}

#[cfg(feature = "official-plugins")]
pub(crate) fn request_id(request: &Value) -> Option<String> {
    match &request["id"] {
        Value::String(id) if bounded(id, 500) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

#[cfg(feature = "official-plugins")]
struct Permission {
    id: String,
    key: &'static str,
    child: Option<&'static str>,
    label: String,
    value: Value,
}

#[cfg(feature = "official-plugins")]
fn permission_options(permissions: &Value) -> Vec<Permission> {
    let mut choices = Vec::new();
    for key in ["network", "fileSystem"] {
        let value = &permissions[key];
        let Some(fields) = value.as_object() else {
            continue;
        };
        if key == "fileSystem"
            && fields
                .keys()
                .all(|key| matches!(key.as_str(), "read" | "write"))
        {
            for (child, verb) in [("read", "读取"), ("write", "写入")] {
                for (index, path) in value[child].as_array().into_iter().flatten().enumerate() {
                    if let Some(path) = path.as_str() {
                        choices.push(Permission {
                            id: format!("{key}.{child}.{index}"),
                            key,
                            child: Some(child),
                            label: format!("{verb} {path}"),
                            value: json!(path),
                        });
                    }
                }
            }
        } else {
            choices.push(Permission {
                id: key.to_owned(),
                key,
                child: None,
                label: if key == "network" {
                    "请求的网络访问权限"
                } else {
                    "请求的文件权限"
                }
                .into(),
                value: value.clone(),
            });
        }
    }
    choices
}

#[cfg(feature = "official-plugins")]
pub fn normalize(request: &Value, items: &[&Value]) -> Value {
    let p = &request["params"];
    let method = request["method"].as_str();
    let item = items
        .iter()
        .find(|item| p["itemId"].is_string() && item["id"] == p["itemId"]);
    let param = |field: &str| p.get(field).filter(|value| !value.is_null());
    let item_value = |field: &str| {
        item.and_then(|item| item.get(field))
            .filter(|value| !value.is_null())
    };
    // A callback can approve a subcommand or terminal input, not the whole item.
    let use_command_item = method == Some("item/commandExecution/requestApproval")
        && p["approvalId"].is_null()
        && (p["kind"].is_null()
            || matches!(p["kind"].as_str(), Some("command" | "humanCommand")));
    let review_field = match method {
        Some("item/commandExecution/requestApproval") => Some("command"),
        Some("item/fileChange/requestApproval") => Some("changes"),
        _ => None,
    };
    let item_review = review_field
        .filter(|field| param(field).is_none() && (*field == "changes" || use_command_item))
        .and_then(item_value);
    let review = review_field.and_then(param).or(item_review);
    let item_cwd = (use_command_item && param("cwd").is_none())
        .then(|| item_value("cwd").filter(|value| value.is_string()))
        .flatten();
    let mut details: Vec<_> = [p["reason"].as_str(), p["message"].as_str()]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect();
    for (field, label) in [
        ("cwd", "工作目录"),
        ("networkApprovalContext", "网络请求"),
        ("additionalPermissions", "附加权限"),
        ("grantRoot", "授权目录"),
    ] {
        let value = param(field).or(item_cwd.filter(|_| field == "cwd"));
        if let Some(value) = value {
            details.push(format!(
                "{label} {}",
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            ));
        }
    }
    let mut options = Map::new();
    let (kind, title, eligible) = match method {
        Some("item/commandExecution/requestApproval") => {
            let command = review.filter(|value| {
                value.as_str().is_some_and(|s| !s.trim().is_empty())
                    || value.as_array().is_some_and(|items| {
                        !items.is_empty() && items.iter().all(Value::is_string)
                    })
            });
            if let Some(command) = command {
                details.push(
                    command
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| command.to_string()),
                );
            }
            (
                "command",
                if p["networkApprovalContext"].is_object() {
                    "网络访问审批"
                } else {
                    "命令执行审批"
                },
                command.is_some() || p["networkApprovalContext"].is_object(),
            )
        }
        Some("item/fileChange/requestApproval") => {
            let changes: Vec<_> = review.and_then(Value::as_array).into_iter().flatten()
                .filter(|entry| entry["path"].is_string() && entry["diff"].is_string())
                .map(|entry| json!({"path":entry["path"],"diff":entry["diff"],
                    "kind":entry["kind"]["type"].as_str().or_else(|| entry["kind"].as_str()).unwrap_or("update")}))
                .collect();
            let complete = !changes.is_empty()
                && review.and_then(Value::as_array).map(Vec::len) == Some(changes.len())
                && json!(changes).to_string().len() <= 500_000;
            if complete {
                options.insert("changes".into(), json!(changes));
            }
            ("file", "文件修改审批", complete)
        }
        Some("item/permissions/requestApproval") => {
            let choices = permission_options(&p["permissions"]);
            let complete = (1..=100).contains(&choices.len());
            if complete {
                options.insert("permissionOptions".into(), json!(choices.into_iter().map(|choice| json!({
                    "id":choice.id,"label":choice.label,"details":choice.value.as_str().map(str::to_owned).unwrap_or_else(|| choice.value.to_string())
                })).collect::<Vec<_>>()));
            }
            ("permissions", "权限申请", complete)
        }
        Some("item/tool/requestUserInput") => {
            let questions: Vec<_> = p["questions"].as_array().into_iter().flatten().filter(|q| q["id"].is_string())
                .map(|q| json!({"id":q["id"],"header":q["header"].as_str().unwrap_or_default(),
                    "question":q["question"].as_str().unwrap_or_default(),"secret":q["isSecret"] == true,
                    "options":q["options"].as_array().into_iter().flatten().filter(|o| o["label"].is_string())
                        .map(|o| json!({"label":o["label"],"description":o["description"].as_str().unwrap_or_default()}))
                        .collect::<Vec<_>>()})).collect();
            let complete = (1..=20).contains(&questions.len())
                && p["questions"].as_array().map(Vec::len) == Some(questions.len());
            if complete {
                options.insert("questions".into(), json!(questions));
            }
            ("question", "Codex 需要你的回答", complete)
        }
        Some("mcpServer/elicitation/request") => {
            let form = matches!(p["mode"].as_str(), Some("form" | "openai/form"))
                && p["requestedSchema"].is_object()
                && p["requestedSchema"].to_string().len() <= 50_000;
            if form {
                options.insert(
                    "form".into(),
                    json!({"mode":p["mode"],"schema":p["requestedSchema"]}),
                );
            }
            let url = (p["mode"] == "url")
                .then(|| Url::parse(p["url"].as_str().unwrap_or_default()).ok())
                .flatten()
                .filter(|url| {
                    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
                });
            let eligible = form || url.is_some();
            if let Some(url) = url {
                options.insert("url".into(), json!(url.as_str()));
            }
            ("elicitation", "连接器需要确认", eligible)
        }
        Some("item/plan/requestImplementation") => {
            let plan = p["planContent"]
                .as_str()
                .filter(|value| !value.trim().is_empty());
            if let Some(plan) = plan {
                details.insert(0, plan.to_owned());
            }
            (
                "plan",
                "计划等待批准",
                plan.is_some() && p["turnId"].is_string(),
            )
        }
        _ => ("unsupported", "桌面交互请求", false),
    };
    if matches!(kind, "command" | "file") {
        let decisions: Vec<_> = DECISIONS
            .iter()
            .filter(|decision| {
                p["availableDecisions"]
                    .as_array()
                    .is_none_or(|items| items.iter().any(|value| value == **decision))
            })
            .collect();
        options.insert("decisions".into(), json!(decisions));
    }
    let mut description = details.join("\n");
    let mut complete = description.len() <= 100_000 && json!(options).to_string().len() <= 550_000;
    if !complete {
        description.truncate(description.floor_char_boundary(100_000));
        description.push_str("\n请在桌面核对完整请求。");
        options.clear();
    }
    let id = request_id(request);
    complete &= id.is_some() && (p["turnId"].is_null() || p["turnId"].is_string());
    // The desktop may carry review text on the matching item instead of in the
    // request. Keep an old decision from applying after that text changes.
    let binding = if item_review.is_some() || item_cwd.is_some() {
        json!([request["id"], request["method"], p, {"review":item_review,"cwd":item_cwd}])
    } else {
        json!([request["id"], request["method"], p])
    };
    options.extend([
        (
            "id".into(),
            json!(id.unwrap_or_else(|| format!("unsupported:{}", hash(&request.to_string())))),
        ),
        ("fingerprint".into(), json!(hash(&binding.to_string()))),
        ("kind".into(), json!(kind)),
        ("title".into(), json!(title)),
        ("description".into(), json!(description)),
        ("turnId".into(), p["turnId"].clone()),
        ("actionable".into(), json!(complete && eligible)),
    ]);
    Value::Object(options)
}

#[cfg(feature = "official-plugins")]
fn replies(raw: &str) -> Vec<Value> {
    let Some(body) = raw
        .trim()
        .strip_prefix(PREFIX)
        .and_then(|raw| raw.strip_suffix(SUFFIX))
    else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Array(rows)) => rows,
        Ok(Value::Object(row)) => vec![Value::Object(row)],
        _ => Vec::new(),
    }
}

#[cfg(feature = "official-plugins")]
pub fn display_reply(text: String) -> String {
    let rows = replies(&text);
    if rows.is_empty() {
        text
    } else {
        rows.iter()
            .filter_map(|row| {
                Some(format!(
                    "{}\n{}",
                    row["question"].as_str()?,
                    row["answer"].as_str()?
                ))
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[cfg(feature = "official-plugins")]
pub fn asynchronous(turns: &[&Value]) -> Vec<Value> {
    let mut pending = BTreeMap::new();
    let mut answered = HashSet::new();
    let mut record = |text: &str| {
        let replies = replies(text);
        for row in &replies {
            if let Some(id) = row["questionItemId"].as_str() {
                answered.insert(id.to_owned());
            }
        }
        !replies.is_empty()
    };
    for turn in turns {
        let Some(id) = turn["turnId"].as_str().or_else(|| turn["id"].as_str()) else {
            continue;
        };
        let items = ordered(&turn["items"]);
        let mut opening = native_text(&turn["params"]["input"]);
        if opening.is_empty()
            && let Some(item) = items.iter().find(|item| item["type"] == "userMessage")
        {
            opening = native_text(&item["content"]);
        }
        if !opening.trim().is_empty() && !record(&opening) {
            pending.clear();
        }
        for item in items {
            if item["type"] == "userMessage"
                || (item["type"] == "steeringUserMessage" && item["status"] == "accepted")
            {
                record(&native_text(
                    item.get("content")
                        .or_else(|| item.get("input"))
                        .unwrap_or(&item["text"]),
                ));
            }
            if item["type"] != "agentMessage" {
                continue;
            }
            let Some(item_id) = item["id"].as_str() else {
                continue;
            };
            let Some(rows) = item["questions"]
                .as_array()
                .filter(|rows| (1..=20).contains(&rows.len()))
            else {
                continue;
            };
            let questions: Vec<_> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| {
                    let title = row["title"].as_str().filter(|text| bounded(text, 16_000))?;
                    let options: Vec<_> = row["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|label| json!({"label":label,"description":""}))
                        .collect();
                    Some(
                        json!({"id":json!(["request_user_input_async",item_id,index]).to_string(),
                    "header":format!("问题 {}",index+1),"question":title,"options":options}),
                    )
                })
                .collect();
            if questions.len() == rows.len() {
                pending.insert(item_id, (id, questions));
            }
        }
    }
    pending.into_iter().filter_map(|(item, (turn, mut questions))| {
        questions.retain(|question| question["id"].as_str().is_some_and(|id| !answered.contains(id)));
        if questions.is_empty() || json!(questions).to_string().len() > 100_000 { return None; }
        Some(json!({"id":format!("async:{item}"),"turnId":turn,"kind":"async-question","title":"Codex 需要你的回答",
            "description":"","actionable":true,"questions":questions,"fingerprint":hash(&json!([turn,item,questions]).to_string())}))
    }).collect()
}

#[cfg(feature = "official-plugins")]
#[derive(Default)]
pub struct RolloutQuestionScanner {
    path: Option<std::path::PathBuf>,
    offset: u64,
    pending: BTreeMap<String, (String, Vec<Value>)>,
    answered: HashSet<String>,
    seen_turns: HashSet<String>,
}

#[cfg(feature = "official-plugins")]
impl RolloutQuestionScanner {
    pub fn scan_file(
        &mut self,
        thread: &str,
        path: &std::path::Path,
        mut file: std::fs::File,
    ) -> Vec<Value> {
        use std::io::{Seek, SeekFrom};
        let Ok(len) = file.metadata().map(|meta| meta.len()) else {
            return Vec::new();
        };
        let same_file = self.path.as_deref() == Some(path) && len >= self.offset;
        if !same_file {
            self.path = Some(path.to_path_buf());
            self.offset = 0;
            self.pending.clear();
            self.answered.clear();
            self.seen_turns.clear();
        }
        if len > self.offset && file.seek(SeekFrom::Start(self.offset)).is_ok() {
            let mut reader = std::io::BufReader::new(file);
            self.offset += self.scan_reader(thread, &mut reader);
        }
        self.snapshot()
    }

    fn scan_reader(&mut self, thread: &str, reader: &mut impl std::io::BufRead) -> u64 {
        let mut consumed = 0u64;
        let mut line = Vec::new();
        loop {
            line.clear();
            let Ok(read) = reader.read_until(b'\n', &mut line) else {
                break;
            };
            if read == 0 {
                break;
            }
            if !line.ends_with(b"\n") {
                // Leave incomplete trailing line for the next incremental scan.
                break;
            }
            consumed += read as u64;
            let Ok(raw) = std::str::from_utf8(&line) else {
                continue;
            };
            if !raw.contains("\"questions\"")
                && !raw.contains("send_user_message_question_reply")
                && !raw.contains("\"UserMessage\"")
                && !raw.contains("\"FunctionCallOutput\"")
                && !raw.contains("codex_delegation")
            {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            self.ingest_entry(thread, &entry);
        }
        consumed
    }

    fn record_replies(&mut self, text: &str) -> bool {
        let rows = replies(text);
        for row in &rows {
            if let Some(id) = row["questionItemId"].as_str() {
                self.answered.insert(id.to_owned());
            }
        }
        !rows.is_empty()
    }

    fn ingest_entry(&mut self, thread: &str, entry: &Value) {
        if entry["type"] == "response_item"
            && entry["payload"]["type"] == "message"
            && entry["payload"]["role"] == "user"
        {
            if let Some(parts) = entry["payload"]["content"].as_array() {
                for part in parts {
                    if let Some(text) = part["text"].as_str() {
                        self.record_replies(text);
                    }
                }
            }
            return;
        }
        if entry["type"] != "event_msg" || entry["payload"]["type"] != "item_completed" {
            return;
        }
        let turn_id = entry["payload"]["turn_id"].as_str().unwrap_or_default();
        let item = &entry["payload"]["item"];
        match item["type"].as_str() {
            Some("UserMessage") => {
                let text = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let had_reply = self.record_replies(&text);
                if !had_reply
                    && !text.trim().is_empty()
                    && !turn_id.is_empty()
                    && self.seen_turns.insert(turn_id.to_owned())
                {
                    self.pending.clear();
                }
            }
            Some("FunctionCallOutput") => {
                if let Some(text) = crate::codex_live::delegated_input(item, thread) {
                    let had_reply = self.record_replies(&text);
                    if !had_reply
                        && !text.trim().is_empty()
                        && !turn_id.is_empty()
                        && self.seen_turns.insert(turn_id.to_owned())
                    {
                        self.pending.clear();
                    }
                }
            }
            Some("AgentMessage") => {
                if !turn_id.is_empty() {
                    self.seen_turns.insert(turn_id.to_owned());
                }
                let Some(item_id) = item["id"].as_str() else {
                    return;
                };
                let Some(rows) = item["questions"]
                    .as_array()
                    .filter(|rows| (1..=20).contains(&rows.len()))
                else {
                    return;
                };
                let questions: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| {
                        let title = row["title"].as_str().filter(|text| bounded(text, 16_000))?;
                        let options: Vec<_> = row["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(|label| json!({"label":label,"description":""}))
                            .collect();
                        Some(json!({
                            "id": json!(["request_user_input_async", item_id, index]).to_string(),
                            "header": format!("问题 {}", index + 1),
                            "question": title,
                            "options": options,
                        }))
                    })
                    .collect();
                if questions.len() == rows.len() {
                    self.pending
                        .insert(item_id.to_owned(), (turn_id.to_owned(), questions));
                }
            }
            _ => {}
        }
    }

    fn snapshot(&self) -> Vec<Value> {
        self.pending
            .iter()
            .filter_map(|(item, (turn, questions))| {
                let remaining: Vec<_> = questions
                    .iter()
                    .filter(|question| {
                        question["id"]
                            .as_str()
                            .is_some_and(|id| !self.answered.contains(id))
                    })
                    .cloned()
                    .collect();
                if remaining.is_empty() || json!(remaining).to_string().len() > 100_000 {
                    return None;
                }
                Some(json!({
                    "id": format!("async:{item}"),
                    "turnId": turn,
                    "kind": "async-question",
                    "title": "Codex 需要你的回答",
                    "description": "",
                    "actionable": true,
                    "questions": remaining,
                    "fingerprint": hash(&json!([turn, item, remaining]).to_string()),
                }))
            })
            .collect()
    }
}

#[cfg(feature = "official-plugins")]
pub fn rollout_async_questions(thread: &str, mut reader: impl std::io::BufRead) -> Vec<Value> {
    let mut scanner = RolloutQuestionScanner::default();
    scanner.scan_reader(thread, &mut reader);
    scanner.snapshot()
}

#[cfg(all(test, feature = "official-plugins"))]
mod rollout_question_tests {
    use super::*;

    #[test]
    fn rollout_async_questions_surfaces_unanswered_and_clears_on_reply_or_new_turn() {
        let ask = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "AgentMessage",
                    "id": "call_abc",
                    "delivery": "async",
                    "questions": [{
                        "title": "Include hard queue?",
                        "options": ["Keep to standard steps", "Include hard problems"]
                    }]
                }
            }
        });
        let steer_same_turn = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "UserMessage",
                    "content": [{"type": "text", "text": "still running?"}]
                }
            }
        });
        let pending_rollout = format!("{ask}\n{steer_same_turn}\n");
        let found = rollout_async_questions("thread-1", pending_rollout.as_bytes());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["id"], "async:call_abc");
        assert_eq!(found[0]["kind"], "async-question");
        assert_eq!(found[0]["turnId"], "turn-1");
        assert_eq!(found[0]["questions"][0]["question"], "Include hard queue?");
        assert_eq!(
            found[0]["questions"][0]["id"],
            json!(["request_user_input_async", "call_abc", 0]).to_string()
        );

        let reply_text = format!(
            "{PREFIX}{}{SUFFIX}",
            json!([{
                "questionItemId": json!(["request_user_input_async", "call_abc", 0]).to_string(),
                "question": "Include hard queue?",
                "answer": "Keep to standard steps"
            }])
        );
        let reply = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "UserMessage",
                    "content": [{"type": "text", "text": reply_text}]
                }
            }
        });
        let answered_rollout = format!("{ask}\n{reply}\n");
        assert!(rollout_async_questions("thread-1", answered_rollout.as_bytes()).is_empty());

        let escaped_reply = reply_text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let delegated_reply = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "FunctionCallOutput",
                    "namespace": "codex_app",
                    "name": "send_message_to_thread",
                    "output": format!("<codex_delegation><source_thread_id>thread-1</source_thread_id><input>{escaped_reply}</input></codex_delegation>")
                }
            }
        });
        let delegated_answered = format!("{ask}\n{delegated_reply}\n");
        assert!(rollout_async_questions("thread-1", delegated_answered.as_bytes()).is_empty());

        let next_turn = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-2",
                "item": {
                    "type": "UserMessage",
                    "content": [{"type": "text", "text": "new task"}]
                }
            }
        });
        let next_turn_rollout = format!("{ask}\n{next_turn}\n");
        assert!(rollout_async_questions("thread-1", next_turn_rollout.as_bytes()).is_empty());

        let delegated_next_turn = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-2",
                "item": {
                    "type": "FunctionCallOutput",
                    "namespace": "codex_app",
                    "name": "send_message_to_thread",
                    "output": "<codex_delegation><source_thread_id>thread-1</source_thread_id><input>follow-up task</input></codex_delegation>"
                }
            }
        });
        let delegated_next_rollout = format!("{ask}\n{delegated_next_turn}\n");
        assert!(rollout_async_questions("thread-1", delegated_next_rollout.as_bytes()).is_empty());
    }

    #[test]
    fn incremental_rollout_scanner_tracks_appends_and_resets_on_truncation() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let ask = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "AgentMessage",
                    "id": "call_inc",
                    "delivery": "async",
                    "questions": [{"title": "Proceed?", "options": ["Yes", "No"]}]
                }
            }
        });
        std::fs::write(&path, format!("{ask}\n")).unwrap();
        let mut scanner = RolloutQuestionScanner::default();
        let first = scanner.scan_file("thread-1", &path, std::fs::File::open(&path).unwrap());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["id"], "async:call_inc");

        // Appending a reply clears the question incrementally without re-reading earlier bytes.
        let reply_text = format!(
            "{PREFIX}{}{SUFFIX}",
            json!([{
                "questionItemId": json!(["request_user_input_async", "call_inc", 0]).to_string(),
                "question": "Proceed?",
                "answer": "Yes"
            }])
        );
        let reply = json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": "turn-1",
                "item": {
                    "type": "UserMessage",
                    "content": [{"type": "text", "text": reply_text}]
                }
            }
        });
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{reply}").unwrap();
        drop(file);
        let second = scanner.scan_file("thread-1", &path, std::fs::File::open(&path).unwrap());
        assert!(second.is_empty());

        // Truncating back to only the question resets the scanner offset and re-surfaces it.
        std::fs::write(&path, format!("{ask}\n")).unwrap();
        let third = scanner.scan_file("thread-1", &path, std::fs::File::open(&path).unwrap());
        assert_eq!(third.len(), 1);
    }
}
