mod common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use monocle_cli::credentials::{Credentials, CredentialsData};
use serde_json::{json, Value};

const ROOM: &str = "/api/v1/projects/p1/collaborative-chats/r1";
const POST: &str = "/api/v1/projects/p1/collaborative-chats/r1/messages";
const LIST: &str = "/api/v1/projects/p1/chats?include_collaborative=true";
const REQUEST: &str = "23456789-1234-4abc-8def-0123456789ab";
const CREATE: &str = "/api/v1/projects/p1/collaborative-chats";
const AUDIENCE: &str = "/api/v1/projects/p1/collaborative-chats/audience";

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_monocle"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("MONOCLE_NO_UPDATE_CHECK", "1")
        .env_remove("MONOCLE_PROFILE")
        .current_dir(home)
        .output()
        .unwrap()
}

fn logged_in_home(stub: &common::Stub) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    Credentials::with_home(home.path())
        .write(&CredentialsData {
            tenant_domain: stub.addr.clone(),
            tenant_name: "test".into(),
            email: "member@example.invalid".into(),
            access_token: "fixture-token".into(),
            refresh_token: "fixture-refresh".into(),
            id_token: "fixture-id".into(),
            access_token_expires_at: "2099-01-01T00:00:00Z".into(),
            refresh_token_expires_at: "2099-01-01T00:00:00Z".into(),
            router_url: None,
        })
        .unwrap();
    home
}

fn room() -> Value {
    json!({
        "id":"r1", "project_id":"p1", "project_name":"Project", "title":"Release",
        "members":[{"id":"bob","name":"Bob"},{"id":"alice","name":"Alice"}],
        "messages":[
            {"id":"z","author_id":"bob","role":"user","content":"Review Thursday"},
            {"id":"a","author_id":"alice","role":"user","content":"Works for me"}
        ]
    })
}

fn json_output(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn create_uses_the_selected_project_and_confirmed_readers_without_dm_context() {
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = writes.clone();
    let stub = common::stub(move |_, method, path, body| match (method, path) {
        ("GET", AUDIENCE) => {
            let mut result = room();
            result.as_object_mut().unwrap().remove("messages");
            (200, result.to_string())
        }
        ("POST", CREATE) => {
            observed
                .lock()
                .unwrap()
                .push(serde_json::from_str(body).unwrap());
            let mut result = room();
            result["messages"] = json!([]);
            (200, result.to_string())
        }
        _ => (404, "unexpected endpoint".into()),
    });
    let home = logged_in_home(&stub);
    let unconfirmed = run(home.path(), &["project-room", "create", "p1", "Release"]);
    assert!(!unconfirmed.status.success());
    assert!(writes.lock().unwrap().is_empty());
    let created = run(
        home.path(),
        &[
            "project-room",
            "create",
            "p1",
            "Release",
            "--json",
            "--request-id",
            REQUEST,
            "--confirm-audience",
            "alice",
            "--confirm-audience",
            "bob",
        ],
    );
    let result = json_output(&created);
    assert_eq!(result["messages"], json!([]));
    assert_eq!(result["id"], "r1");
    let stderr = String::from_utf8_lossy(&created.stderr);
    assert!(stderr.contains("Bob (bob)"));
    assert!(stderr.contains("read earlier room messages after joining"));
    assert_eq!(
        *writes.lock().unwrap(),
        vec![json!({
            "request_id": REQUEST, "title": "Release", "audience_ids": ["bob", "alice"]
        })]
    );
}

#[test]
fn list_reads_only_shared_cards_and_read_preserves_server_authors_and_order() {
    let stub = common::stub(|_, method, path, _| match (method, path) {
        ("GET", LIST) => (
            200,
            json!([
                {"id":"r1","title":"Release","project_collaborative":true},
                {"id":"old","title":"Legacy card"},
                {"id":"solo","title":"Personal card","project_collaborative":false}
            ])
            .to_string(),
        ),
        ("GET", ROOM) => (200, room().to_string()),
        ("GET", "/api/v1/chats/") => (
            200,
            json!([
                {"id":"dm","title":"Personal DM","updated_at":1,"created_at":1}
            ])
            .to_string(),
        ),
        _ => (404, "unexpected endpoint".into()),
    });
    let home = logged_in_home(&stub);
    let list = json_output(&run(home.path(), &["project-room", "list", "p1", "--json"]));
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], "r1");
    let view = json_output(&run(
        home.path(),
        &["project-room", "read", "p1", "r1", "--json"],
    ));
    assert_eq!(view["messages"][0]["id"], "z");
    assert_eq!(view["messages"][0]["author_id"], "bob");
    assert_eq!(view["messages"][1]["id"], "a");
    let text = run(home.path(), &["project-room", "read", "p1", "r1"]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Bob (bob)"));
    assert!(
        text.find("Bob:\n  Review Thursday").unwrap()
            < text.find("Alice:\n  Works for me").unwrap()
    );
    let personal = json_output(&run(home.path(), &["chat", "list", "--json"]));
    assert_eq!(personal[0]["id"], "dm");
}

#[test]
fn post_and_ask_send_only_confirmed_room_fields() {
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = writes.clone();
    let stub = common::stub(move |_, method, path, body| match (method, path) {
        ("GET", ROOM) => (200, room().to_string()),
        ("POST", POST) => {
            let payload: Value = serde_json::from_str(body).unwrap();
            observed.lock().unwrap().push(payload.clone());
            let mut result = room();
            let messages = result["messages"].as_array_mut().unwrap();
            let assistant_status = (payload["ask_assistant"] == true).then_some("answered");
            messages.push(json!({"id":payload["request_id"],"author_id":"alice","role":"user","content":payload["content"],"assistant_status":assistant_status}));
            if assistant_status.is_some() {
                messages.push(json!({"id":"reply","role":"assistant","content":"Thursday"}));
            }
            (200, result.to_string())
        }
        _ => (404, "unexpected endpoint".into()),
    });
    let home = logged_in_home(&stub);
    let base = [
        "p1",
        "r1",
        "--confirm-audience",
        "alice",
        "--confirm-audience",
        "bob",
        "--json",
    ];
    let post = run(
        home.path(),
        &[&["project-room", "post"][..], &base, &["New post"]].concat(),
    );
    let result = json_output(&post);
    assert_eq!(result["messages"][2]["author_id"], "alice");
    let post_stderr = String::from_utf8_lossy(&post.stderr);
    assert!(post_stderr.contains("Bob (bob)"));
    assert!(post_stderr.contains("without asking"));

    let ask = run(
        home.path(),
        &[
            &["project-room", "ask"][..],
            &base,
            &["--model", "chosen-model", "--request-id", REQUEST, "When?"],
        ]
        .concat(),
    );
    assert_eq!(json_output(&ask)["messages"][3]["role"], "assistant");
    assert!(String::from_utf8_lossy(&ask.stderr).contains("using chosen-model"));

    let mentions = [
        "@모노클 일정을 알려 주세요.",
        "Can you check this, @monocle?",
        "(@모노클), @monocle please check",
    ];
    for content in mentions {
        let result = run(
            home.path(),
            &[
                &["project-room", "post"][..],
                &base,
                &["--model", "chosen-model", content],
            ]
            .concat(),
        );
        assert_eq!(json_output(&result)["messages"][3]["role"], "assistant");
    }
    for literal in [
        "reviewer@monocle.ai and @monocle-team",
        "https://example.invalid/@monocle and @monocle.ai",
        "Write \\@monocle literally.",
    ] {
        let result = run(
            home.path(),
            &[&["project-room", "post"][..], &base, &[literal]].concat(),
        );
        assert_eq!(
            json_output(&result)["messages"].as_array().unwrap().len(),
            3
        );
    }
    let missing_model = run(
        home.path(),
        &[
            &["project-room", "post"][..],
            &base,
            &["@monocle please check"],
        ]
        .concat(),
    );
    assert!(!missing_model.status.success());
    assert!(String::from_utf8_lossy(&missing_model.stderr).contains("requires --model"));
    let model_without_mention = run(
        home.path(),
        &[
            &["project-room", "post"][..],
            &base,
            &["--model", "chosen-model", "Ordinary post"],
        ]
        .concat(),
    );
    assert!(!model_without_mention.status.success());

    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 8);
    let generated = writes[0]["request_id"].as_str().unwrap();
    assert!(post_stderr.contains(generated));
    assert_eq!(generated.len(), 36);
    assert_eq!(&generated[14..15], "4");
    assert_eq!(
        writes[0],
        json!({"request_id":generated,"audience_ids":["bob","alice"],"content":"New post","ask_assistant":false})
    );
    assert_eq!(
        writes[1],
        json!({"request_id":REQUEST,"audience_ids":["bob","alice"],"content":"When?","ask_assistant":true,"model":"chosen-model"})
    );
    for (payload, content) in writes[2..5].iter().zip(mentions) {
        assert_eq!(
            payload,
            &json!({"request_id":payload["request_id"],"audience_ids":["bob","alice"],"content":content,"ask_assistant":true,"model":"chosen-model"})
        );
    }
    for payload in &writes[5..] {
        assert_eq!(payload["ask_assistant"], false);
        assert!(payload.get("model").is_none());
    }
}

#[test]
fn a_changed_audience_is_shown_and_requires_new_confirmation() {
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = writes.clone();
    let stub = common::stub(move |_, method, path, body| match (method, path) {
        ("GET", ROOM) => {
            let mut result = room();
            if !observed.lock().unwrap().is_empty() {
                result["members"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":"eve","name":"New reader"}));
            }
            (200, result.to_string())
        }
        ("POST", POST) => {
            observed
                .lock()
                .unwrap()
                .push(serde_json::from_str(body).unwrap());
            (
                409,
                json!({"detail":{"code":"project_chat_audience_changed"}}).to_string(),
            )
        }
        _ => (404, "unexpected endpoint".into()),
    });
    let home = logged_in_home(&stub);
    let no_confirmation = run(home.path(), &["project-room", "post", "p1", "r1", "Draft"]);
    assert!(!no_confirmation.status.success());
    assert!(writes.lock().unwrap().is_empty());
    let stale = run(
        home.path(),
        &[
            "project-room",
            "post",
            "p1",
            "r1",
            "--request-id",
            REQUEST,
            "--confirm-audience",
            "alice",
            "--confirm-audience",
            "bob",
            "Draft",
        ],
    );
    assert!(!stale.status.success());
    assert!(stale.stdout.is_empty());
    let err = String::from_utf8_lossy(&stale.stderr);
    assert!(err.contains("New reader (eve)"), "{err}");
    assert!(err.contains("does not match"), "{err}");
    assert_eq!(writes.lock().unwrap().len(), 1);
}

#[test]
fn assistant_requires_a_model_and_unavailable_rooms_do_not_fall_back_to_dm() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let stub = common::stub(move |_, method, path, _| {
        observed
            .lock()
            .unwrap()
            .push((method.to_owned(), path.to_owned()));
        (404, "sensitive server body".into())
    });
    let home = logged_in_home(&stub);
    let missing_model = run(
        home.path(),
        &["project-room", "ask", "p1", "r1", "Question"],
    );
    assert_eq!(missing_model.status.code(), Some(2));
    assert!(calls.lock().unwrap().is_empty());
    let missing_room = run(home.path(), &["project-room", "read", "p1", "r1"]);
    assert!(!missing_room.status.success());
    let err = String::from_utf8_lossy(&missing_room.stderr);
    assert!(err.contains("unavailable to this profile"));
    assert!(!err.contains("sensitive server body"));
    assert_eq!(*calls.lock().unwrap(), vec![("GET".into(), ROOM.into())]);
}
