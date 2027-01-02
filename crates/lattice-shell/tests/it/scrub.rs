//! The scrubber pipeline, end to end: fake `http` scrubbers and a fake
//! Presidio analyzer on real listeners, the union and the single redaction,
//! `unavailable` from required and optional scrubbers, the order they run
//! in, a hosted scrubber that only sees redacted text, and Kingfisher
//! removing a fake token in process.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40.
//! @review-agent 01/02/2027 - Review of #52: Presidio is asked at
//!   `{endpoint}/analyze` with the endpoint's query kept, through the
//!   settings and a padded endpoint.
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::routing::post;
use lattice_decision_core::outcome::TaskResult;
use lattice_decision_core::scrub::Source;
use lattice_shell::scrub::{
    Context, Destination, Egress, Pipeline, ScrubberSettings, Settings, Stage, http::Http,
    kingfisher::Kingfisher, presidio::Presidio,
};
use serde_json::{Value, json};

/// What a fake scrubber answers, and every text it was sent.
#[derive(Clone)]
struct Fake {
    answer: Value,
    status: u16,
    seen: Arc<Mutex<Vec<String>>>,
    order: Arc<Mutex<Vec<String>>>,
    name: String,
}

async fn answer(
    State(fake): State<Fake>,
    Json(body): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    let text = body["text"].as_str().unwrap_or_default().to_string();
    fake.seen.lock().unwrap().push(text);
    fake.order.lock().unwrap().push(fake.name.clone());
    (
        axum::http::StatusCode::from_u16(fake.status).unwrap(),
        Json(fake.answer.clone()),
    )
}

/// Serves a fake scrubber on port 0 and returns its URL and what it saw.
async fn serve(
    name: &str,
    path: &str,
    status: u16,
    answer_with: Value,
    order: &Arc<Mutex<Vec<String>>>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake {
        answer: answer_with,
        status,
        seen: seen.clone(),
        order: order.clone(),
        name: name.to_string(),
    };
    let router = axum::Router::new()
        .route(path, post(answer))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (format!("http://{address}{path}"), seen)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap()
}

fn stage(name: &str, url: &str, required: bool, egress: Egress) -> Stage {
    Stage {
        name: name.to_string(),
        applies_to: vec![Destination::Store, Destination::Serve, Destination::Egress],
        required,
        egress,
        scrubber: Box::new(Http::new(client(), url.to_string())),
    }
}

fn context(destination: Destination) -> Context {
    Context {
        namespace: "joe".to_string(),
        source: "run".to_string(),
        destination,
    }
}

const SUCCESS: Source = Source::Run {
    task: TaskResult::Success,
};

fn findings(list: &[(usize, usize, &str)]) -> Value {
    json!({
        "findings": list
            .iter()
            .map(|(start, end, category)| json!({"start": start, "end": end, "category": category, "confidence": 0.9}))
            .collect::<Vec<_>>()
    })
}

#[tokio::test]
async fn the_union_of_two_scrubbers_is_redacted_once() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let text = "call alice at 555-0100 today";
    let (names, _) = serve("names", "/scrub", 200, findings(&[(5, 10, "name")]), &order).await;
    // Overlaps the first finding and adds the phone number.
    let (phones, _) = serve(
        "phones",
        "/scrub",
        200,
        findings(&[(8, 10, "fragment"), (14, 22, "phone")]),
        &order,
    )
    .await;
    let pipeline = Pipeline::new(vec![
        stage("names", &names, true, Egress::Local),
        stage("phones", &phones, true, Egress::Local),
    ]);
    let got = pipeline.run(text, &context(Destination::Serve)).await;
    assert_eq!(got.text, "call [REDACTED:name] at [REDACTED:phone] today");
    assert_eq!(got.findings.len(), 3);
    assert_eq!(got.findings[0].scrubber, "names");
    assert_eq!(got.findings[2].scrubber, "phones");
    assert!(got.servable(SUCCESS, 800));
}

#[tokio::test]
async fn a_required_scrubber_that_is_unavailable_withholds_the_content() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (clean, _) = serve("clean", "/scrub", 200, findings(&[]), &order).await;
    let (down, _) = serve(
        "down",
        "/scrub",
        200,
        json!({"unavailable": "model loading"}),
        &order,
    )
    .await;
    let (broken, _) = serve("broken", "/scrub", 503, json!({}), &order).await;
    for failing in [&down, &broken, &"http://127.0.0.1:9/scrub".to_string()] {
        let pipeline = Pipeline::new(vec![
            stage("clean", &clean, true, Egress::Local),
            stage("failing", failing, true, Egress::Local),
        ]);
        let got = pipeline.run("hello", &context(Destination::Serve)).await;
        assert!(got.verdicts[1].unavailable.is_some(), "{failing}");
        assert!(!got.servable(SUCCESS, 800), "{failing}");
    }
}

#[tokio::test]
async fn an_optional_scrubber_that_is_unavailable_is_recorded_and_passed() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (clean, _) = serve("clean", "/scrub", 200, findings(&[(0, 5, "x")]), &order).await;
    let (down, _) = serve(
        "down",
        "/scrub",
        200,
        json!({"unavailable": "busy"}),
        &order,
    )
    .await;
    let pipeline = Pipeline::new(vec![
        stage("clean", &clean, true, Egress::Local),
        stage("down", &down, false, Egress::Local),
    ]);
    let got = pipeline
        .run("hello world", &context(Destination::Serve))
        .await;
    assert_eq!(got.text, "[REDACTED:x] world");
    assert_eq!(got.verdicts[1].unavailable.as_deref(), Some("busy"));
    assert!(got.servable(SUCCESS, 800));

    // With no required scrubber answering, the optional one cannot stand in.
    let only_optional = Pipeline::new(vec![stage("down", &down, false, Egress::Local)]);
    let got = only_optional
        .run("hello", &context(Destination::Serve))
        .await;
    assert!(!got.servable(SUCCESS, 800));
}

#[tokio::test]
async fn the_source_must_qualify() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (clean, _) = serve("clean", "/scrub", 200, findings(&[]), &order).await;
    let pipeline = Pipeline::new(vec![stage("clean", &clean, true, Egress::Local)]);
    let got = pipeline.run("hello", &context(Destination::Serve)).await;
    let failed = Source::Run {
        task: TaskResult::Failure,
    };
    let unsure = Source::File {
        confidence_milli: 799,
        owner_confirmed: false,
    };
    let confident = Source::File {
        confidence_milli: 800,
        owner_confirmed: false,
    };
    let confirmed = Source::File {
        confidence_milli: 0,
        owner_confirmed: true,
    };
    assert!(!got.servable(failed, 800));
    assert!(!got.servable(unsure, 800));
    assert!(got.servable(confident, 800));
    assert!(got.servable(confirmed, 800));
}

#[tokio::test]
async fn scrubbers_run_in_order_and_only_for_their_destinations() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (first, _) = serve("first", "/scrub", 200, findings(&[]), &order).await;
    let (second, _) = serve("second", "/scrub", 200, findings(&[]), &order).await;
    let (egress_only, _) = serve("egress-only", "/scrub", 200, findings(&[]), &order).await;
    let mut only_egress = stage("egress-only", &egress_only, true, Egress::Local);
    only_egress.applies_to = vec![Destination::Egress];
    let pipeline = Pipeline::new(vec![
        stage("second", &second, true, Egress::Local),
        only_egress,
        stage("first", &first, true, Egress::Local),
    ]);
    let got = pipeline.run("hello", &context(Destination::Serve)).await;
    assert_eq!(*order.lock().unwrap(), vec!["second", "first"]);
    let names: Vec<_> = got.verdicts.iter().map(|v| v.scrubber.as_str()).collect();
    assert_eq!(names, vec!["second", "first"]);
}

#[tokio::test]
async fn a_hosted_scrubber_sees_text_the_local_ones_already_redacted() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let text = "token sk-local-1234 and a diagnosis of flu";
    let (local, local_seen) = serve(
        "local",
        "/scrub",
        200,
        findings(&[(6, 19, "secret")]),
        &order,
    )
    .await;
    // The hosted scrubber's offsets are into the text it was sent.
    let sent = "token [REDACTED:secret] and a diagnosis of flu";
    let flu = sent.find("flu").unwrap();
    let (hosted, hosted_seen) = serve(
        "hosted",
        "/scrub",
        200,
        findings(&[(flu, flu + 3, "health")]),
        &order,
    )
    .await;
    let pipeline = Pipeline::new(vec![
        stage("local", &local, true, Egress::Local),
        stage("hosted", &hosted, false, Egress::Hosted),
    ]);
    let got = pipeline.run(text, &context(Destination::Egress)).await;
    assert_eq!(*local_seen.lock().unwrap(), vec![text.to_string()]);
    assert_eq!(*hosted_seen.lock().unwrap(), vec![sent.to_string()]);
    assert!(!hosted_seen.lock().unwrap()[0].contains("sk-local-1234"));
    assert_eq!(
        got.text,
        "token [REDACTED:secret] and a diagnosis of [REDACTED:health]"
    );
}

#[tokio::test]
async fn an_answer_that_does_not_parse_is_unavailable() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (odd, _) = serve("odd", "/scrub", 200, json!({"text": "rewritten"}), &order).await;
    let pipeline = Pipeline::new(vec![stage("odd", &odd, true, Egress::Local)]);
    let got = pipeline.run("hello", &context(Destination::Serve)).await;
    assert_eq!(got.text, "hello", "a scrubber never rewrites text");
    assert!(got.verdicts[0].unavailable.is_some());
    assert!(!got.servable(SUCCESS, 800));
}

#[tokio::test]
async fn presidio_character_offsets_are_redacted_as_bytes() {
    let order = Arc::new(Mutex::new(Vec::new()));
    // "Zoë" is three characters and four bytes, before the name.
    let text = "Zoë met Alice";
    let (base, _) = serve(
        "presidio",
        "/analyze",
        200,
        json!([{"entity_type": "PERSON", "start": 8, "end": 13, "score": 0.85}]),
        &order,
    )
    .await;
    let endpoint = base.trim_end_matches("/analyze").to_string();
    let pipeline = Pipeline::new(vec![Stage {
        name: "pii".to_string(),
        applies_to: vec![Destination::Egress, Destination::Serve],
        required: true,
        egress: Egress::Local,
        scrubber: Box::new(Presidio::new(client(), endpoint)),
    }]);
    let got = pipeline.run(text, &context(Destination::Egress)).await;
    assert_eq!(got.text, "Zoë met [REDACTED:PERSON]");
}

/// A fake Presidio analyzer that records the target it was asked for.
async fn analyze(
    State(targets): State<Arc<Mutex<Vec<String>>>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    targets
        .lock()
        .unwrap()
        .push(format!("{}?{}", uri.path(), uri.query().unwrap_or("")));
    Json(json!([{"entity_type": "PERSON", "start": 0, "end": 5, "score": 0.9}]))
}

#[tokio::test]
async fn presidio_appends_analyze_to_the_path_and_keeps_the_query() {
    // A hosted scrubber's credential can only sit in its endpoint, so this
    // one carries a query key, and it is padded, which `validate` accepts.
    // Built as a string, `{endpoint}/analyze` put `/analyze` inside the key.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let targets = Arc::new(Mutex::new(Vec::new()));
    let router = axum::Router::new()
        .route("/v1/analyze", post(analyze))
        .with_state(targets.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let settings = Settings {
        pipeline: vec![ScrubberSettings {
            name: "pii".to_string(),
            kind: lattice_shell::scrub::Kind::Presidio,
            applies_to: vec![Destination::Egress, Destination::Serve],
            required: true,
            egress: Egress::Local,
            endpoint: Some(format!(" http://{address}/v1?key=k ")),
        }],
    };
    settings.validate().unwrap();
    let pipeline = Pipeline::from_settings(&settings).unwrap();
    let got = pipeline
        .run("Alice met Bob", &context(Destination::Egress))
        .await;
    assert_eq!(got.verdicts[0].unavailable, None, "{:?}", got.verdicts);
    assert_eq!(*targets.lock().unwrap(), vec!["/v1/analyze?key=k"]);
    assert_eq!(got.text, "[REDACTED:PERSON] met Bob");
}

#[tokio::test]
async fn pipeline_settings_build_every_adapter_kind() {
    let settings = Settings {
        pipeline: vec![
            ScrubberSettings {
                name: "secrets".to_string(),
                kind: lattice_shell::scrub::Kind::Kingfisher,
                applies_to: vec![Destination::Serve],
                required: true,
                egress: Egress::Local,
                endpoint: None,
            },
            ScrubberSettings {
                name: "pii".to_string(),
                kind: lattice_shell::scrub::Kind::Presidio,
                applies_to: vec![Destination::Egress],
                required: true,
                egress: Egress::Local,
                endpoint: Some("http://127.0.0.1:9".to_string()),
            },
        ],
    };
    settings.validate().unwrap();
    let pipeline = Pipeline::from_settings(&settings).unwrap();
    // Presidio is not there, so a required egress scrubber is unavailable.
    let got = pipeline.run("hello", &context(Destination::Egress)).await;
    assert_eq!(got.verdicts.len(), 1);
    assert!(!got.servable(SUCCESS, 800));
}

/// A Slack bot token shaped like a real one, put together at run time so the
/// repository's own secret scan does not flag this file.
fn fake_slack_token() -> String {
    [
        "xoxb",
        "263594206564",
        "2343594206574",
        "FGqddMF8t08v8N7Oq4i57vs1",
    ]
    .join("-")
}

#[tokio::test]
async fn kingfisher_removes_a_fake_token_in_process() {
    let token = fake_slack_token();
    let text = format!("export SLACK_TOKEN={token}\necho done");
    let pipeline = Pipeline::new(vec![Stage {
        name: "secrets".to_string(),
        applies_to: vec![Destination::Store, Destination::Serve],
        required: true,
        egress: Egress::Local,
        scrubber: Box::new(Kingfisher::new()),
    }]);
    let got = pipeline.run(&text, &context(Destination::Store)).await;
    assert!(got.verdicts[0].unavailable.is_none(), "{:?}", got.verdicts);
    assert!(!got.text.contains(&token), "{}", got.text);
    assert!(!got.text.contains("FGqddMF8"), "{}", got.text);
    assert!(got.text.contains("[REDACTED:"), "{}", got.text);
    assert!(got.text.ends_with("\necho done"), "{}", got.text);
    assert_eq!(got.findings[0].scrubber, "secrets");
    assert!(got.servable(SUCCESS, 800));
}

#[tokio::test]
async fn a_hosted_scrubber_after_one_that_did_not_answer_is_not_called() {
    // An optional local scrubber that is down has cleaned nothing, so the
    // hosted one after it would read raw text. It is skipped instead, and
    // counts as unavailable, whether it is required or not.
    let order = Arc::new(Mutex::new(Vec::new()));
    let text = "token sk-local-1234";
    let (down, _) = serve(
        "down",
        "/scrub",
        200,
        json!({"unavailable": "busy"}),
        &order,
    )
    .await;
    let (clean, _) = serve("clean", "/scrub", 200, findings(&[]), &order).await;
    let (hosted, hosted_seen) = serve("hosted", "/scrub", 200, findings(&[]), &order).await;
    for required in [false, true] {
        let pipeline = Pipeline::new(vec![
            stage("clean", &clean, true, Egress::Local),
            stage("down", &down, false, Egress::Local),
            stage("hosted", &hosted, required, Egress::Hosted),
        ]);
        let got = pipeline.run(text, &context(Destination::Egress)).await;
        assert!(
            hosted_seen.lock().unwrap().is_empty(),
            "required={required}"
        );
        assert_eq!(
            got.verdicts[2].unavailable.as_deref(),
            Some(lattice_shell::scrub::NOT_CLEANED)
        );
        assert_eq!(got.servable(SUCCESS, 800), !required);
    }
    // A required local scrubber that is down withholds it too.
    let pipeline = Pipeline::new(vec![
        stage("down", &down, true, Egress::Local),
        stage("hosted", &hosted, false, Egress::Hosted),
    ]);
    let got = pipeline.run(text, &context(Destination::Egress)).await;
    assert!(hosted_seen.lock().unwrap().is_empty());
    assert!(!got.servable(SUCCESS, 800));
}

#[tokio::test]
async fn a_scrubber_that_never_answers_times_out_as_unavailable() {
    // Accepts the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let quick = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(200))
        .build()
        .unwrap();
    let pipeline = Pipeline::new(vec![Stage {
        name: "silent".to_string(),
        applies_to: vec![Destination::Serve],
        required: true,
        egress: Egress::Local,
        scrubber: Box::new(Http::new(quick, format!("http://{address}/scrub"))),
    }]);
    let got = pipeline.run("hello", &context(Destination::Serve)).await;
    assert_eq!(got.verdicts[0].unavailable.as_deref(), Some("timed out"));
    assert!(!got.servable(SUCCESS, 800));
}
