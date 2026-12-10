use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

fn item(id: usize) -> Value {
    json!({"id":id.to_string(),"type":"agentMessage","text":format!("message {id}")})
}

fn window(items: Vec<Value>) -> Window {
    Window {
        initial_len: items.len(),
        items,
        next: Some("first".into()),
        visited: HashSet::new(),
    }
}

async fn read_fixture(
    thread: Uuid,
    window: &mut Window,
    replies: Vec<(&'static str, Value)>,
) -> anyhow::Result<()> {
    let (client, mut desktop) = duplex(8192);
    let mut stream: Stream = Box::new(client);
    let server = tokio::spawn(async move {
        for (cursor, page) in replies {
            let size = desktop.read_u32_le().await.unwrap() as usize;
            let mut frame = vec![0; size];
            desktop.read_exact(&mut frame).await.unwrap();
            let request: Value = serde_json::from_slice(&frame).unwrap();
            assert_eq!(request["method"], "tools/call");
            assert_eq!(request["params"]["tool"], "read_thread");
            assert_eq!(
                request["params"]["arguments"],
                json!({
                    "threadId":thread,"hostId":"local","itemCursor":cursor,"itemLimit":100,
                    "includeOutputs":false,"maxOutputCharsPerItem":0
                })
            );
            let reply = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":request["id"],
                    "result":{"success":true,"contentItems":[{"type":"inputText","text":page.to_string()}]}
                })).unwrap();
            desktop.write_u32_le(reply.len() as u32).await.unwrap();
            desktop.write_all(&reply).await.unwrap();
        }
        let mut extra = [0; 1];
        assert_eq!(desktop.read(&mut extra).await.unwrap(), 0);
    });
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        window.read_batch(&mut stream, "local", thread, "turn"),
    )
    .await
    .unwrap();
    drop(stream);
    server.await.unwrap();
    result
}

#[tokio::test]
async fn older_pages_precede_the_head_and_overlapping_live_edits_win() {
    let thread = Uuid::new_v4();
    let first = json!({"threadId":thread,"turnId":"turn","items":[item(2),item(3),item(4)],"nextItemCursor":"second"});
    let second =
        json!({"threadId":thread,"turnId":"turn","items":[item(0),item(1)],"nextItemCursor":null});
    let observed = vec![item(4), item(5), item(6)];
    let mut state = window(observed);
    read_fixture(
        thread,
        &mut state,
        vec![("first", first), ("second", second)],
    )
    .await
    .unwrap();
    let window = state.items;
    assert_eq!(window, (0..7).map(item).collect::<Vec<_>>());

    let mut fresh = vec![item(5), item(6), item(7)];
    fresh[0]["text"] = json!("updated stream contents");
    let prefix = matching_prefix(&window, &fresh).unwrap();
    assert_eq!(prefix, &window[..5]);
    let combined: Vec<_> = prefix.iter().chain(&fresh).collect();
    assert_eq!(combined.len(), 8);
    assert_eq!(combined[5]["text"], "updated stream contents");
    assert!(matching_prefix(&window, &[item(5), item(9)]).is_none());
    assert!(matching_prefix(&window, &[item(9)]).is_none());
}

#[tokio::test]
async fn a_failed_response_retries_the_same_cursor_without_discarding_verified_pages() {
    let thread = Uuid::new_v4();
    for bad in [
        json!({"threadId":Uuid::new_v4(),"turnId":"turn","items":[item(7)]}),
        json!({"threadId":thread,"turnId":"foreign","items":[item(7)]}),
        json!({"threadId":thread,"turnId":"turn","items":[item(7)],"nextItemCursor":123}),
    ] {
        let one =
            json!({"threadId":thread,"turnId":"turn","items":[item(1)],"nextItemCursor":"second"});
        let mut state = window(vec![item(2)]);
        assert!(
            read_fixture(thread, &mut state, vec![("first", one), ("second", bad)])
                .await
                .is_err()
        );
        assert_eq!(state.items, vec![item(1), item(2)]);
        assert_eq!(state.next.as_deref(), Some("second"));
        let ok = json!({"threadId":thread,"turnId":"turn","items":[item(0)]});
        read_fixture(thread, &mut state, vec![("second", ok)])
            .await
            .unwrap();
        assert_eq!(state.items, vec![item(0), item(1), item(2)]);
    }
}

#[tokio::test]
async fn a_repeated_cursor_stops_without_a_second_request() {
    let thread = Uuid::new_v4();
    let mut state = window(vec![item(2)]);
    let one = json!({"threadId":thread,"turnId":"turn","items":[item(1)],"nextItemCursor":"first"});
    read_fixture(thread, &mut state, vec![("first", one)])
        .await
        .unwrap();
    assert_eq!(state.items, vec![item(1), item(2)]);
    assert!(state.next.is_none());
}

#[tokio::test]
async fn sparse_turns_continue_across_batches_until_the_display_window_is_full() {
    let thread = Uuid::new_v4();
    let mut state = window(vec![item(105)]);
    let cursors = ["first", "two", "three", "four", "five"];
    let replies = cursors
        .windows(2)
        .enumerate()
        .map(|(i, c)| {
            let hidden = json!({"id":format!("internal-{i}"),"type":"unknown"});
            (
                c[0],
                json!({"threadId":thread,"turnId":"turn","items":[hidden],"nextItemCursor":c[1]}),
            )
        })
        .collect();
    read_fixture(thread, &mut state, replies).await.unwrap();
    assert_eq!(state.items, vec![item(105)]);
    assert_eq!(state.next.as_deref(), Some("five"));
    let page = json!({"threadId":thread,"turnId":"turn","items":(5..105).map(item).collect::<Vec<_>>(),"nextItemCursor":"older"});
    read_fixture(thread, &mut state, vec![("five", page)])
        .await
        .unwrap();
    assert!(state.next.is_none());
    assert_eq!(state.items, (10..=105).map(item).collect::<Vec<_>>());
}
