//! Drive CLI contract tests against a synthetic bearer-aware Jarvice server.

use std::process::{Command, Output};

use monocle_cli::credentials::{Credentials, CredentialsData};
use serde_json::{json, Value};
use tiny_http::{Request, Response, Server};

const CATALOG: &str = "/api/v1/knowledge/drive/read";
const DRIVE: &str = "private-drive";
const FOLDER: &str = "/Plans & Notes";
const CURSOR: &str = "bzo1MA==";

fn drive_response(req: &Request, addr: &str) -> (u16, Value) {
    let authorization = req
        .headers()
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .map(|header| header.value.as_str());
    let allowed = match authorization {
        Some("Bearer owner" | "Bearer member") => true,
        Some("Bearer nonmember" | "Bearer manager") => false,
        _ => return (401, json!({"detail": "missing synthetic identity"})),
    };
    if req.method() != &tiny_http::Method::Get {
        return (405, json!({"detail": "expected GET"}));
    }

    let url = reqwest::Url::parse(&format!("http://{addr}{}", req.url())).unwrap();
    if url.path() == CATALOG {
        let collections = if allowed {
            json!([{"id": DRIVE, "name": "Private Drive"}, {"id": "legacy", "name": "Legacy"}])
        } else {
            json!([])
        };
        return (200, json!({"collections": collections}));
    }
    if url.path() != format!("{CATALOG}/{DRIVE}") || !allowed {
        return (404, json!({"detail": "Not found"}));
    }

    let params = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    if params.is_empty() {
        return (
            200,
            json!({"collection_id": DRIVE, "parent_dir": "/", "entries": [
                {"id": "child", "kind": "folder", "name": "Plans & Notes", "path": FOLDER}
            ], "next": null}),
        );
    }
    if params.get("path").map(|value| value.as_ref()) != Some(FOLDER)
        && params.get("folder_id").map(|value| value.as_ref()) != Some("child")
    {
        return (404, json!({"detail": "Not found"}));
    }

    let (start, end, next) = match params.get("cursor").map(|value| value.as_ref()) {
        None => (0, 50, Some(CURSOR)),
        Some(CURSOR) => (50, 51, None),
        _ => return (400, json!({"detail": "invalid_cursor"})),
    };
    let entries = (start..end)
        .map(|i| json!({"id": format!("f{i}"), "kind": "file", "name": format!("Plan {i}")}))
        .collect::<Vec<_>>();
    (
        200,
        json!({"collection_id": DRIVE, "parent_dir": "/", "folder_id": "child",
               "path": FOLDER, "entries": entries, "next": next}),
    )
}

fn stub() -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap().to_string();
    let socket = addr.clone();
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let (status, body) = drive_response(&req, &socket);
            req.respond(Response::from_string(body.to_string()).with_status_code(status))
                .unwrap();
        }
    });
    addr
}

fn run(addr: &str, actor: &str, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Credentials::with_home(home.path())
        .write(&CredentialsData {
            tenant_domain: addr.into(),
            tenant_name: "test".into(),
            email: format!("{actor}@example.com"),
            access_token: actor.into(),
            refresh_token: "refresh".into(),
            id_token: "id".into(),
            access_token_expires_at: "2099-01-01T00:00:00Z".into(),
            refresh_token_expires_at: "2099-01-01T00:00:00Z".into(),
            router_url: Some(format!("http://{addr}")),
        })
        .unwrap();
    Command::new(env!("CARGO_BIN_EXE_monocle"))
        .arg("drive")
        .args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("MONOCLE_PROFILE")
        .current_dir(home.path())
        .output()
        .unwrap()
}

fn output_json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn owner_and_member_discover_and_browse_exact_drive_id() {
    let addr = stub();
    for actor in ["owner", "member"] {
        let list = output_json(run(&addr, actor, &["list", "--json"]));
        assert_eq!(list["collections"][0]["id"], DRIVE);
        assert_eq!(list["collections"][1]["id"], "legacy");

        let root = output_json(run(&addr, actor, &["ls", DRIVE, "--json"]));
        assert_eq!(root["entries"][0]["id"], "child");
        assert_eq!(root["next"], Value::Null);

        let page = output_json(run(
            &addr,
            actor,
            &["ls", DRIVE, "--path", FOLDER, "--json"],
        ));
        assert_eq!(page["entries"].as_array().unwrap().len(), 50);
        assert_eq!(page["next"], CURSOR);
        assert_eq!(
            page,
            output_json(run(
                &addr,
                actor,
                &["ls", DRIVE, "--folder-id", "child", "--json"]
            ))
        );
        let table = run(&addr, actor, &["ls", DRIVE, "--path", FOLDER]);
        assert!(table.status.success());
        assert!(String::from_utf8_lossy(&table.stdout).contains("Plan 0"));
        assert!(String::from_utf8_lossy(&table.stderr).contains(CURSOR));
        let last = output_json(run(
            &addr,
            actor,
            &["ls", DRIVE, "--path", FOLDER, "--cursor", CURSOR, "--json"],
        ));
        assert_eq!(last["entries"].as_array().unwrap().len(), 1);
        assert_eq!(last["entries"][0]["id"], "f50");
        assert_eq!(last["next"], Value::Null);
    }
}

#[test]
fn nonmember_and_manager_cannot_discover_or_browse_private_drive() {
    let addr = stub();
    for actor in ["nonmember", "manager"] {
        assert_eq!(
            output_json(run(&addr, actor, &["list", "--json"])),
            json!({"collections": []})
        );
        let missing = run(&addr, actor, &["ls", "absent-drive", "--json"]);
        let denied = run(&addr, actor, &["ls", DRIVE, "--json"]);
        let child = run(
            &addr,
            actor,
            &["ls", DRIVE, "--folder-id", "child", "--json"],
        );
        for failed in [&missing, &denied, &child] {
            assert!(!failed.status.success());
            assert!(failed.stdout.is_empty());
            assert!(String::from_utf8_lossy(&failed.stderr).contains("HTTP 404"));
        }
        assert_eq!(denied.stderr, missing.stderr);
        assert_eq!(child.stderr, missing.stderr);
    }
}
