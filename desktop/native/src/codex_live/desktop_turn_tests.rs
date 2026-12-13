use super::*;
use crate::codex::History;
use std::{fs::File, io::Write, path::Path};

fn delegated(thread: Uuid, key: &str) -> Value {
    json!({"type":"functionCallOutput","id":key,"namespace":"codex_app",
        "name":"send_message_to_thread","output":format!(
        "<codex_delegation><source_thread_id>{thread}</source_thread_id><input>again</input></codex_delegation>")})
}

fn user(key: &str) -> Value {
    json!({"type":"userMessage","id":key,"content":[{"type":"text","text":"again"}]})
}

fn reply(key: &str, text: &str) -> Value {
    json!({"type":"agentMessage","id":key,"phase":"commentary","text":text})
}

fn overlay(thread: Uuid, messages: &mut Vec<Value>, items: &[Value]) {
    let live = json!({"id":"turn","status":"inProgress","items":items});
    merge_live_turn(thread, Uuid::nil(), &live, messages);
}

fn keys(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|m| m["nativeItemId"].as_str().unwrap_or("timing"))
        .collect()
}

#[test]
fn replay_desktop_steer_across_compaction_and_flush() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    rusqlite::Connection::open(home.path().join("state_5.sqlite"))?.execute_batch(
        "CREATE TABLE threads (id TEXT, title TEXT, cwd TEXT, archived INTEGER, rollout_path TEXT, updated_at INTEGER);"
    )?;
    let thread = Uuid::new_v4();
    let history = History::open(home.path())?;
    let path = Path::new("sessions/fixture.jsonl");
    std::fs::create_dir(home.path().join("sessions"))?;
    let mut file = File::create(home.path().join(path))?;
    let mut items = vec![
        delegated(thread, "input"),
        reply("first", "Checking"),
        json!({"type":"commandExecution","command":"echo test","id":"cmd"}),
        json!({"type":"contextCompaction","id":"comp"}),
        delegated(thread, "steer"),
        reply("second", "Checking again"),
    ];
    // Reproduce read_thread(includeOutputs=false) alongside the JSONL actually read by the plugin.
    for item in &mut items {
        let mut saved = item.clone();
        let record = if item["type"] == "agentMessage" {
            json!({"type":"response_item","payload":{"type":"message","role":"assistant",
                "id":item["id"],"phase":"commentary","internal_chat_message_metadata_passthrough":{"turn_id":"turn"},
                "content":[{"type":"output_text","text":item["text"]}]}})
        } else {
            saved["type"] = json!(match item["type"].as_str().unwrap() {
                "functionCallOutput" => "FunctionCallOutput",
                "commandExecution" => "CommandExecution",
                _ => "ContextCompaction",
            });
            item.as_object_mut().unwrap().remove("output");
            json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":"turn","item":saved}})
        };
        let mut record = record;
        record["timestamp"] = json!("2025-01-01T00:00:00Z");
        writeln!(file, "{record}")?;
    }
    let saved = history.read_latest_messages(thread, path)?;
    let live = json!({"id":"turn","startedAt":1735689600,"status":"inProgress","items":items});
    let mut merged = saved.clone();
    for _ in 0..2 {
        merge_live_turn(thread, Uuid::nil(), &live, &mut merged);
        assert_eq!(
            keys(&merged),
            ["input", "timing", "first", "cmd", "comp", "steer", "second"]
        );
        assert_eq!(merged[1]["codex"]["kind"], "turn-timing");
        assert_eq!(
            merged
                .iter()
                .filter(|m| m["createdAt"].is_number())
                .collect::<Vec<_>>(),
            saved.iter().collect::<Vec<_>>()
        );
    }
    let mut cut = saved[1..4].to_vec();
    overlay(thread, &mut cut, &items[1..4]);
    assert_eq!(cut, saved[1..4]);
    let mut earlier = saved[..5].to_vec();
    overlay(thread, &mut earlier, &items);
    assert_eq!(keys(&earlier), keys(&saved));
    assert_eq!(earlier[5]["id"], "live:second");
    Ok(())
}

#[test]
fn all_delegations_keep_their_positions_even_with_native_input() {
    let thread = Uuid::new_v4();
    let mut rows = vec![];
    overlay(
        thread,
        &mut rows,
        &[
            delegated(thread, "open"),
            reply("a", "A"),
            delegated(thread, "follow"),
            user("native"),
            delegated(Uuid::new_v4(), "foreign"),
            reply("b", "B"),
        ],
    );
    assert_eq!(keys(&rows), ["open", "a", "follow", "native", "b"]);
}

#[test]
fn same_text_is_not_identity_and_new_items_fill_gaps() {
    let thread = Uuid::new_v4();
    let mut rows = vec![
        json!({"id":"rollout-1","role":"user","text":"again","turnId":"turn","nativeItemId":"u","attachments":[]}),
        json!({"id":"rollout-2","role":"assistant","text":"same","turnId":"turn","nativeItemId":"a","createdAt":1}),
        json!({"id":"rollout-3","role":"assistant","text":"end","turnId":"turn","nativeItemId":"end"}),
    ];
    let items = [
        user("u"),
        reply("a", "same extended"),
        user("v"),
        reply("b", "same"),
        reply("end", "end"),
        reply("more", "end extended"),
    ];
    for _ in 0..2 {
        overlay(thread, &mut rows, &items);
        assert_eq!(keys(&rows), ["u", "a", "v", "b", "end", "more"]);
        assert_eq!(rows[1]["text"], "same extended");
        assert_eq!(rows[1]["createdAt"], 1);
        assert_eq!(rows[1]["id"], "rollout-2");
        assert_eq!(rows[4]["text"], "end");
    }
}

#[test]
fn provider_aliases_are_one_to_one_and_do_not_cross_a_reply() {
    let thread = Uuid::new_v4();
    let mut rows = vec![
        json!({"role":"user","id":"rollout-1","turnId":"turn","nativeItemId":"msg_open","text":"again","attachments":[]}),
        json!({"role":"assistant","id":"rollout-2","turnId":"turn","nativeItemId":"a","text":"ready"}),
    ];
    let next = Uuid::new_v4().to_string();
    overlay(
        thread,
        &mut rows,
        &[
            user(&Uuid::new_v4().to_string()),
            reply("a", "ready"),
            user(&next),
        ],
    );
    assert_eq!(keys(&rows), ["msg_open", "a", &next]);
    let mut partial = rows[..2].to_vec();
    overlay(thread, &mut partial, &[reply("a", "ready"), user(&next)]);
    assert_eq!(partial, rows);
}

#[test]
fn hidden_inputs_anchor_unflushed_replies_and_preserve_attachment_metadata() {
    let thread = Uuid::new_v4();
    let mut rows = vec![
        json!({"id":"rollout-1","turnId":"turn","role":"user","nativeItemId":"open","text":"again"}),
        json!({"id":"rollout-2","turnId":"turn","role":"user","nativeItemId":"steer","text":"",
               "attachments":[{"name":"sample","path":"/fixture/sample"}]}),
    ];
    let hidden = |id: &str| json!({"type":"functionCallOutput","id":id});
    let steer = rows[1].clone();
    overlay(
        thread,
        &mut rows,
        &[
            hidden("open"),
            reply("first", "A"),
            hidden("steer"),
            reply("second", "B"),
        ],
    );
    assert_eq!(keys(&rows), ["open", "first", "steer", "second"]);
    assert_eq!(rows[2], steer);
}

#[test]
fn stale_snapshots_do_not_regress_text_or_reopen_completed_turns() {
    let thread = Uuid::new_v4();
    let mut rows = vec![
        json!({"id":"rollout-2","turnId":"turn","role":"assistant","nativeItemId":"a","text":"ready"}),
        json!({"id":"comp","turnId":"turn","role":"tool","nativeItemId":"comp","text":"done",
               "codex":{"kind":"compaction","state":"completed"}}),
    ];
    let mut expected = rows.clone();
    expected[0]["phase"] = json!("commentary");
    overlay(
        thread,
        &mut rows,
        &[
            reply("a", "re"),
            json!({"id":"comp","type":"contextCompaction","status":"inProgress"}),
        ],
    );
    assert_eq!(rows, expected);
    rows.push(crate::tool_activity::turn_timing("turn", None, Some(200)).unwrap());
    let expected = rows.clone();
    overlay(thread, &mut rows, &[reply("old", "obsolete")]);
    assert_eq!(rows, expected);
}
