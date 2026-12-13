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
