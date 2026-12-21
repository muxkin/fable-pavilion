use super::*;
use serde_json::json;

fn create(options: serde_json::Value) -> Change {
    let mut request = json!({"requestId":Uuid::new_v4(),"prompt":"first"});
    request
        .as_object_mut()
        .unwrap()
        .extend(options.as_object().unwrap().clone());
    serde_json::from_value::<Request>(request)
        .unwrap()
        .parse("thread.create")
        .unwrap()
        .1
}

#[test]
fn desktop_owns_ordinary_first_turn_even_with_bundled_server() {
    for options in [
        json!({}),
        json!({"projectId":"native","model":"example","thinking":"high"}),
    ] {
        let mut change = create(options);
        for native in [true, false] {
            change.prepare_images(native);
            assert!(change.first_turn().is_none());
            let wire = serde_json::to_value(&change).unwrap();
            assert!(
                !serde_json::from_value::<Change>(wire)
                    .unwrap()
                    .separate_first_turn()
            );
        }
    }
}

#[test]
fn separate_send_requires_a_capability_missing_from_desktop_create() {
    for options in [
        json!({"skillIds":["skill"]}),
        json!({"pluginIds":["plugin"]}),
        json!({"projectPath":"/work"}),
    ] {
        let change = create(options);
        assert_eq!(change.first_turn().unwrap().text, "first");
    }
    for (filename, native, separate) in [
        ("note.txt", true, false),
        ("plot.png", true, true),
        ("plot.png", false, false),
    ] {
        let mut change = create(json!({"projectId":"native"}));
        let Change::Create { files, .. } = &mut change else {
            unreachable!()
        };
        files.push(Attachment {
            name: filename.into(),
            path: filename.into(),
        });
        change.prepare_images(native);
        assert_eq!(change.first_turn().is_some(), separate);
        let wire = serde_json::to_value(&change).unwrap();
        assert_eq!(
            serde_json::from_value::<Change>(wire)
                .unwrap()
                .separate_first_turn(),
            separate
        );
    }
}

#[test]
fn delegated_permission_survives_the_creation_journal_and_plugin_wire() {
    for id in [":workspace", ":read-only", ":danger-full-access"] {
        let change =
            create(json!({"permission":id,"projectId":"native","model":"test","thinking":"high"}));
        let wire = serde_json::to_value(&change).unwrap();
        assert_eq!(wire["Create"]["permission"], id);
        let recovered: Change = serde_json::from_value(wire).unwrap();
        let first = recovered.first_turn().unwrap();
        assert_eq!(first.permission.as_deref(), Some(id));
        assert_eq!(first.model.as_deref(), Some("test"));
        assert_eq!(first.thinking.as_deref(), Some("high"));
        assert_eq!(first.text, "first");
    }
    let ordinary = serde_json::to_value(create(json!({}))).unwrap();
    assert!(ordinary["Create"].get("permission").is_none());
}

#[test]
fn refuses_unrecognized_and_incompatible_creation_permissions() {
    for options in [
        json!({"permission":"custom"}),
        json!({"skillIds":["s"]}),
        json!({"pluginIds":["p"]}),
        json!({"projectPath":"/work"}),
    ] {
        let mut body =
            json!({"requestId":Uuid::new_v4(),"prompt":"first","permission":":workspace"});
        body.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        assert!(
            serde_json::from_value::<Request>(body)
                .unwrap()
                .parse("thread.create")
                .is_err()
        );
    }
}
