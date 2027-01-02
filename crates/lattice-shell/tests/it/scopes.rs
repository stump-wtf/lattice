//! Scoped, namespaced tokens: the router's 401 against 403, the default
//! scope a deployed token keeps, and `check-config` through the built binary.
//!
//! @joestump 01/01/2027 - Added with issue #39.
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use lattice_shell::config::{Config, WriterToken};
use lattice_shell::http::App;
use lattice_shell::store::Store;
use serde_json::Value;
use tower::ServiceExt;

use super::common;

/// A token that may only read memories, in the namespace `joe`.
const MEMORY_TOKEN: &str = "test-memory-token";

/// An app with the default test writer (no `scopes`, so `traces:write`) and
/// a memory-only token that may not write traces.
fn app() -> App {
    let mut config = Config::default();
    config.auth.writer_tokens = vec![
        WriterToken {
            name: common::WRITER.to_string(),
            value: common::TOKEN.to_string(),
            scopes: None,
            namespace: None,
        },
        WriterToken {
            name: "memory-reader".to_string(),
            value: MEMORY_TOKEN.to_string(),
            scopes: Some(vec!["memories:read".to_string()]),
            namespace: Some("joe".to_string()),
        },
    ];
    App::new(config, Store::open(None).unwrap()).unwrap()
}

async fn post_traces(app: App, token: Option<&str>) -> (StatusCode, Option<String>, Value) {
    let mut request = Request::post("/v1/traces").header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request.body(Body::from(common::export("success"))).unwrap();
    let response = lattice_shell::http::router(app)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let challenge = response
        .headers()
        .get("www-authenticate")
        .map(|value| value.to_str().unwrap().to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        challenge,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_token_with_no_scopes_still_writes_traces() {
    let app = app();
    let (status, _, body) = post_traces(app.clone(), Some(common::TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = app
        .store
        .query("MATCH (r:Run) RETURN r.writer_name")
        .unwrap();
    assert_eq!(rows[0][0], common::WRITER, "attributed by the token's name");
}

#[tokio::test]
async fn a_valid_token_without_traces_write_is_forbidden_and_nothing_is_stored() {
    let app = app();
    let (status, challenge, body) = post_traces(app.clone(), Some(MEMORY_TOKEN)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "forbidden", "{body}");
    assert_eq!(
        challenge.as_deref(),
        Some("Bearer error=\"insufficient_scope\"")
    );
    let rows = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(rows[0][0], "0");
}

/// The scope is checked before the body is read: a body that is not OTLP
/// still answers 403 for a valid token without the scope, not 400.
#[tokio::test]
async fn the_scope_is_refused_before_the_body_is_read() {
    let request = Request::post("/v1/traces")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {MEMORY_TOKEN}"))
        .body(Body::from("not an OTLP export"))
        .unwrap();
    let response = lattice_shell::http::router(app())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_missing_or_wrong_token_is_still_unauthorized() {
    for token in [None, Some("not-a-configured-token")] {
        let (status, challenge, body) = post_traces(app(), token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized", "{body}");
        assert_eq!(challenge.as_deref(), Some("Bearer"));
    }
}

/// The binary cargo built, with none of the developer's own settings.
fn lattice(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lattice"));
    command.args(args);
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("LATTICE_")) {
        command.env_remove(name);
    }
    command
}

#[test]
fn check_config_gives_an_unscoped_token_traces_write_and_prints_nothing_new() {
    let out = lattice(&["check-config"])
        .env(
            "LATTICE_AUTH__WRITER_TOKENS",
            r#"[{"name":"alpha","value":"raw-alpha-token"}]"#,
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(!stdout.contains("scopes"), "unchanged output: {stdout}");
    assert!(stderr.is_empty(), "no note without a namespace: {stderr}");
}

#[test]
fn check_config_refuses_a_memory_scope_without_a_namespace_naming_only_the_token() {
    let out = lattice(&["check-config"])
        .env(
            "LATTICE_AUTH__WRITER_TOKENS",
            r#"[{"name":"alpha","value":"raw-alpha-token","scopes":["memories:write"]}]"#,
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("\"alpha\""), "{stderr}");
    assert!(stderr.contains("needs a namespace"), "{stderr}");
    assert!(!stderr.contains("raw-alpha-token"), "{stderr}");
    assert!(!stdout.contains("raw-alpha-token"), "{stdout}");
}

#[test]
fn check_config_refuses_an_unknown_scope_without_echoing_it() {
    let dir = std::env::temp_dir().join(format!("lattice-scopes-unknown-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scopes.toml");
    std::fs::write(
        &path,
        "[[auth.writer_tokens]]\nname = \"alpha\"\nvalue = \"raw-alpha-token\"\nnamespace = \"joe\"\nscopes = [\"raw-pasted-secret\"]\n",
    )
    .unwrap();
    let out = lattice(&["--config", path.to_str().unwrap(), "check-config"])
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("unknown scope"), "{stderr}");
    assert!(stderr.contains("\"alpha\""), "{stderr}");
    for secret in ["raw-alpha-token", "raw-pasted-secret"] {
        assert!(!stderr.contains(secret), "{stderr}");
        assert!(!stdout.contains(secret), "{stdout}");
    }
}

#[test]
fn check_config_notes_that_the_embedded_graph_isolates_namespaces_alone() {
    let out = lattice(&["check-config"])
        .env(
            "LATTICE_AUTH__WRITER_TOKENS",
            r#"[{"name":"alpha","value":"raw-alpha-token","scopes":["memories:read","skills:read"],"namespace":"joe"}]"#,
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("Lattice alone"), "{stderr}");
    assert!(stderr.contains("ADR-0009"), "{stderr}");
    assert!(!stdout.contains("raw-alpha-token"), "{stdout}");
    let parsed: toml::Value =
        toml::from_str(&stdout).unwrap_or_else(|e| panic!("not TOML: {e}: {stdout}"));
    let token = &parsed["auth"]["writer_tokens"][0];
    assert_eq!(token["namespace"].as_str(), Some("joe"));
    assert_eq!(token["value"].as_str(), Some("***"));
    assert_eq!(
        token["scopes"].as_array().unwrap().len(),
        2,
        "the scopes are printed: {stdout}"
    );

    let quiet = lattice(&["check-config", "--quiet"])
        .env(
            "LATTICE_AUTH__WRITER_TOKENS",
            r#"[{"name":"alpha","value":"raw-alpha-token","scopes":["memories:read"],"namespace":"joe"}]"#,
        )
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(0));
    assert!(
        quiet.stdout.is_empty() && quiet.stderr.is_empty(),
        "--quiet prints nothing"
    );
}
