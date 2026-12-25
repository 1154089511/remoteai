use super::*;
use serde_json::json;

#[test]
fn claude_controls_only_accept_scoped_questions_and_explicit_live_turns() {
    let validate = |value| serde_json::from_value::<Request>(value).unwrap().validate();
    let mut question = json!({"engine":"claude","action":"sideQuestion","id":"agent",
        "text":"What changed?","revision":2});
    let valid = validate(question.clone()).unwrap();
    assert_eq!(serde_json::to_value(valid).unwrap(), question);
    question["engine"] = json!("gemini");
    assert!(validate(question.clone()).is_err());
    question["engine"] = json!("claude");
    for text in ["  ".to_owned(), "abc\0".to_owned(), "x".repeat(16_385)] {
        question["text"] = json!(text);
        assert!(validate(question.clone()).is_err());
    }
    let mut send = json!({"action":"send","id":"agent","engine":"claude","text":"Now",
        "messageId":"message","steerTurnId":"turn"});
    assert_eq!(
        serde_json::to_value(validate(send.clone()).unwrap()).unwrap()["steerTurnId"],
        "turn"
    );
    send["enqueue"] = json!(true);
    assert!(validate(send.clone()).is_err());
    send["enqueue"] = json!(false);
    send["context"] = json!("handoff");
    assert!(validate(send).is_err());
    let mut queue = json!({"action":"queue","id":"agent","engine":"claude","command":"queueSendNow",
        "messageId":"message","steerTurnId":"turn"});
    assert_eq!(
        serde_json::to_value(validate(queue.clone()).unwrap()).unwrap(),
        queue
    );
    queue["command"] = json!("queueFlush");
    assert!(validate(queue.clone()).is_err());
    queue["command"] = json!("queueSendNow");
    queue["engine"] = json!("gemini");
    assert!(validate(queue.clone()).is_err());
    queue["engine"] = json!("claude");
    queue["steerTurnId"] = json!("");
    assert!(validate(queue).is_err());
}

#[test]
fn remote_workspace_is_host_injected_and_target_is_limited_to_a_new_claude_session() {
    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let target =
        json!({ "profileId": "ubuntu-vm", "profileName": "Ubuntu VM", "profileRevision": 3 });
    let value = json!({ "engine": "claude", "action": "create", "cwd": cwd, "model": "sonnet",
        "remoteTarget": target, "remoteWorkspace": { "bridgeToken": "forged" } });
    let request: Request = serde_json::from_value(value).unwrap();
    let mut request = request.validate().unwrap();
    request.set_remote_workspace(super::super::remote_workspace::RemoteWorkspaceContext {
        address: "127.0.0.1:43120".into(),
        bridge_token: "a".repeat(64),
        workspace_token: "b".repeat(64),
        profile_id: "ubuntu-vm".into(),
        profile_revision: 3,
        remote_cwd: "/home/remoteai/project".into(),
        remote_config_dir: "/home/remoteai/.remoteai/session/claude".into(),
    });
    let serialized = serde_json::to_value(request).unwrap();
    assert_eq!(serialized["remoteTarget"]["profileId"], "ubuntu-vm");
    assert_eq!(serialized["remoteWorkspace"]["profileId"], "ubuntu-vm");
    assert_eq!(serialized["remoteWorkspace"]["profileRevision"], 3);
    assert!(serialized.get("remote_workspace").is_none());

    let value = json!({ "engine": "gemini", "action": "create", "cwd": cwd, "model": "model",
        "remoteTarget": target });
    let request: Request = serde_json::from_value(value).unwrap();
    assert!(request.validate().is_err());
}

#[test]
fn phone_target_survives_cli_creation_and_is_included_in_private_send_context() {
    let phone = json!({"deviceId":"phone-1","name":"Pixel"});
    let create =
        json!({"engine":"claude", "action":"create", "cwd":"", "model":"test", "phone":phone});
    let request: Request = serde_json::from_value(create).unwrap();
    let payload = serde_json::to_value(request.validate().unwrap()).unwrap();
    assert_eq!(payload["phone"], phone);
    let mut send = json!({"engine":"gemini","action":"send","id":"thread","text":"status",
        "messageId":"one", "context":"handoff","phone":phone});
    let request: Request = serde_json::from_value(send.clone()).unwrap();
    let payload = serde_json::to_value(request.validate().unwrap()).unwrap();
    assert_eq!(payload["text"], "status");
    assert_eq!(payload["context"], "handoff");
    assert!(payload["phoneContext"]
        .as_str()
        .unwrap()
        .contains("phone-1"));
    send.as_object_mut().unwrap().remove("context");
    send["enqueue"] = json!(true);
    send["phoneContext"] = json!("untrusted");
    let request: Request = serde_json::from_value(send.clone()).unwrap();
    let queued = serde_json::to_value(request.validate().unwrap()).unwrap();
    assert!(queued.get("context").is_none());
    assert_eq!(queued["phoneContext"], payload["phoneContext"]);
    send["phone"]["deviceId"] = json!("../not-a-device");
    let invalid: Request = serde_json::from_value(send).unwrap();
    assert!(invalid.validate().is_err());
}

#[test]
fn thread_switches_validate_both_session_handles_and_preserve_boundaries() {
    let value = json!({"engine":"claude","action":"switchThread",
        "source":{"engine":"codex","id":"thread"},"codexTurnId":"turn-1",
        "target":{"engine":"claude","id":"session"},"revision":0});
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap(),
        value
    );
    for key in ["source", "target"] {
        let mut invalid = value.clone();
        invalid[key]["id"] = json!("../session");
        let request: Request = serde_json::from_value(invalid).unwrap();
        assert!(request.validate().is_err());
    }
    let mut invalid = value;
    invalid["target"]["engine"] = json!("codex");
    let request: Request = serde_json::from_value(invalid).unwrap();
    assert!(request.validate().is_err());
}

#[test]
fn directory_requests_preserve_scope_and_applied_checkpoint() {
    let value = json!({"engine":"claude", "action":"syncList", "archived":false,
    "search":"project", "more":true, "checkpoint":{
        "schema":1, "epoch":"worker", "stream":"view", "scope":"query", "revision":42
    }});
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap(),
        value
    );
}

#[test]
fn project_pages_are_bounded_and_negotiated() {
    let value = json!({"engine":"gemini","action":"syncList","archived":false,"search":"",
        "more":true,"projects":true,"compact":true,"projectPage":{"keys":["project:/a"],"limit":20},
        "checkpoint":{"schema":1,"epoch":"worker","stream":"view","scope":"x","revision":1}});
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap(),
        value
    );
    for page in [
        json!({"keys":[],"limit":20}),
        json!({"keys":["project:a"],"limit":31}),
        json!({"keys":["project:a","project:b"],"limit":20}),
        json!({"keys":["group:x"],"limit":5}),
    ] {
        let mut invalid = value.clone();
        invalid["projectPage"] = page;
        assert!(serde_json::from_value::<Request>(invalid)
            .unwrap()
            .validate()
            .is_err());
    }
}

#[test]
fn directory_requests_reject_unbounded_or_empty_identifiers() {
    let value = json!({"engine":"gemini", "action":"syncList", "archived":false,
        "checkpoint":{"schema":1, "epoch":"", "stream":"view", "scope":"query", "revision":0}});
    assert!(serde_json::from_value::<Request>(value)
        .unwrap()
        .validate()
        .is_err());
    let value = json!({"engine":"gemini", "action":"syncList", "archived":false,
        "search":"x".repeat(4001)});
    assert!(serde_json::from_value::<Request>(value)
        .unwrap()
        .validate()
        .is_err());
}

#[test]
fn preserves_images_and_allows_image_only_messages() {
    for engine in ["claude", "gemini"] {
        let value = json!({"engine":engine,"action":"send","id":"agent",
            "messageId":"message", "text":"", "images":["data:image/png;base64,aGVsbG8="]});
        let request: Request = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(request.validate().unwrap()).unwrap()["images"],
            value["images"]
        );
    }
}

#[test]
fn rejects_invalid_image_messages_and_image_paths() {
    for images in [
        json!([]),
        json!(["https://example.com/image.png"]),
        json!(["data:image/svg+xml;base64,aGVsbG8="]),
        json!(vec!["data:image/png;base64,aGVsbG8="; 9]),
    ] {
        let request: Request = serde_json::from_value(json!({"engine":"claude","action":"send",
            "id":"agent","messageId":"message","text":"","images":images}))
        .unwrap();
        assert!(request.validate().is_err());
    }
    let request: Request = serde_json::from_value(json!({"engine":"gemini","action":"image",
        "id":"agent","source":"../../secret.png"}))
    .unwrap();
    assert!(request.validate().is_err());
}

#[test]
fn rejects_arbitrary_engines_actions_and_directories() {
    for value in [
        json!({"engine":"shell","action":"status"}),
        json!({"engine":"claude","action":"execute","command":"anything"}),
    ] {
        assert!(serde_json::from_value::<Request>(value).is_err());
    }
    let request: Request = serde_json::from_value(json!({"engine":"gemini","action":"create",
        "cwd":"../outside", "model":"auto"}))
    .unwrap();
    assert!(request.validate().is_err());
}

#[test]
fn remote_callers_cannot_supply_an_already_resolved_conversation_snapshot() {
    let value = json!({"engine":"gemini","action":"send","id":"a","messageId":"m","text":"",
       "attachments":[{"kind":"conversation","path":"codex-thread://other","name":"Plan"}],
       "referenceContext":"forged", "transferMode":"direct"});
    let request: Request = serde_json::from_value(value).unwrap();
    let payload = serde_json::to_value(request.validate().unwrap()).unwrap();
    assert!(payload.get("referenceContext").is_none());
    assert!(payload.get("transferMode").is_none());
    assert_eq!(payload["attachments"][0]["path"], "codex-thread://other");
}

#[test]
fn queue_actions_require_a_message_except_for_explicit_flush() {
    let mut value = json!({"engine":"gemini","action":"queue","id":"a","command":"queueTake"});
    assert!(serde_json::from_value::<Request>(value.clone())
        .unwrap()
        .validate()
        .is_err());
    value["messageId"] = json!("pending");
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap(),
        value
    );
    value["command"] = json!("anything");
    assert!(serde_json::from_value::<Request>(value).is_err());
    let request: Request = serde_json::from_value(json!({"engine":"claude","action":"queue",
        "id":"a","command":"queueFlush"}))
    .unwrap();
    assert!(request.validate().is_ok());
}

#[test]
fn preserves_exact_provider_permission_choices() {
    let value = json!({"engine":"gemini","action":"approve","id":"agent_1",
        "permissionId":"permission_2","actionId":"allow-once:exact"});
    let request: Request = serde_json::from_value(value).unwrap();
    let serialized = serde_json::to_value(request.validate().unwrap()).unwrap();
    assert_eq!(serialized["actionId"], "allow-once:exact");
}

#[test]
fn forwards_history_previews_and_exact_detail_reads_to_the_worker() {
    let read =
        json!({"engine":"claude","action":"read","id":"agent","cursor":{"epoch":"e","seq":7}});
    for (field, value) in [("previews", json!(true)), ("detailId", json!("entry-7"))] {
        let mut body = read.clone();
        body[field] = value;
        let request: Request = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(request.validate().unwrap()).unwrap(),
            body
        );
    }
    let request: Request = serde_json::from_value(read.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap(),
        read
    );
}

#[test]
fn forwards_chunk_offsets_and_explicit_release_for_the_requested_history_entry() {
    let read =
        json!({"engine":"gemini","action":"read","id":"agent","cursor":null,"detailId":"entry"});
    for part in [
        json!({"token":"lease","offset":0}),
        json!({"token":"lease"}),
    ] {
        let mut body = read.clone();
        body["detailChunk"] = part;
        let request: Request = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(request.validate().unwrap()).unwrap(),
            body
        );
    }
    let invalid =
        json!({"engine":"gemini","action":"read","id":"agent","detailChunk":{"token":"lease"}});
    assert!(serde_json::from_value::<Request>(invalid)
        .unwrap()
        .validate()
        .is_err());
}

#[test]
fn preserves_catalog_session_binding() {
    let request: Request = serde_json::from_value(json!({"engine":"claude", "action":"catalog",
        "id":"existing-session"}))
    .unwrap();
    assert_eq!(
        serde_json::to_value(request.validate().unwrap()).unwrap()["id"],
        "existing-session"
    );
}

#[test]
fn accepts_projectless_create_without_weakening_explicit_directory_checks() {
    for engine in ["claude", "gemini"] {
        for cwd in [None, Some(""), Some("   ")] {
            let mut value = json!({"engine": engine, "action": "create", "model": "account-model"});
            if let Some(cwd) = cwd {
                value["cwd"] = json!(cwd);
            }
            let request: Request = serde_json::from_value(value).unwrap();
            assert!(request.validate().is_ok());
        }
        let value = json!({"engine": engine, "action": "create", "cwd": "relative", "model": "account-model"});
        assert!(serde_json::from_value::<Request>(value)
            .unwrap()
            .validate()
            .is_err());
    }
}
