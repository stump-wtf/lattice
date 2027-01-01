//! The built binary: exit codes, stdout, stderr, and the help text.
//!
//! @joestump 12/29/2026 - Added writer-token configuration checks, the
//!   loopback startup rule, and a captured-output secret test.
//!
//! @joestump-agent 12/30/2026 - Added with issue #8: the `similar` command,
//!   run through the built binary against a directory on disk.
use std::process::{Command, Output};

/// The binary cargo built, with none of the developer's own settings.
fn lattice(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lattice"));
    command.args(args);
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("LATTICE_")) {
        command.env_remove(name);
    }
    command
}

fn run(args: &[&str]) -> Output {
    lattice(args).output().unwrap()
}

// name, args, exit, stdout has, stderr has
static EXIT_CODES: &[(&str, &[&str], i32, &str, &str)] = &[
    ("check-config", &["check-config"], 0, "listen", ""),
    (
        "a config file that is not there",
        &["--config", "/nonexistent/lattice.toml", "check-config"],
        2,
        "",
        "could not read",
    ),
    ("a bad flag", &["--nope"], 2, "", "unexpected"),
    ("no subcommand", &[], 2, "", "command"),
    (
        "an address that does not parse",
        &["serve", "--listen", "999.0.0.1:1"],
        2,
        "",
        "could not listen",
    ),
    (
        "show with no database",
        &["show", "0102030405060708090a0b0c0d0e0f10"],
        2,
        "",
        "--data-dir",
    ),
    (
        "a non-loopback listen without a token",
        &["serve", "--listen", "0.0.0.0:0"],
        2,
        "",
        "writer token",
    ),
];

#[test]
fn exit_codes_and_streams() {
    for (name, args, exit, stdout_has, stderr_has) in EXIT_CODES {
        let out = run(args);
        assert_eq!(
            out.status.code(),
            Some(*exit),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains(stdout_has), "{name}: stdout was {stdout:?}");
        assert!(stderr.contains(stderr_has), "{name}: stderr was {stderr:?}");
        if *exit == 0 {
            assert!(
                stderr.is_empty(),
                "{name}: a success printed to stderr: {stderr:?}"
            );
        }
    }
}

#[test]
fn check_config_prints_only_toml_on_stdout() {
    let out = run(&["check-config"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: toml::Value =
        toml::from_str(&stdout).unwrap_or_else(|e| panic!("not TOML: {e}: {stdout}"));
    assert_eq!(parsed["listen"].as_str(), Some("127.0.0.1:4318"));
}

#[test]
fn check_config_prints_the_message_content_policy() {
    let out = run(&["check-config"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: toml::Value = toml::from_str(&stdout).unwrap();
    assert_eq!(parsed["otel"]["message_content"].as_str(), Some("keep"));
    let out = lattice(&["check-config"])
        .env("LATTICE_OTEL__MESSAGE_CONTENT", "strip")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: toml::Value = toml::from_str(&stdout).unwrap();
    assert_eq!(parsed["otel"]["message_content"].as_str(), Some("strip"));
}

#[test]
fn an_unknown_message_content_policy_fails_at_startup() {
    let out = lattice(&["serve"])
        .env("LATTICE_OTEL__MESSAGE_CONTENT", "bananas")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("expected keep or strip"), "{stderr}");
    assert!(!stderr.contains("bananas"), "{stderr}");
    assert!(out.stdout.is_empty());
}

#[test]
fn an_environment_variable_reaches_check_config() {
    let out = lattice(&["check-config"])
        .env("LATTICE_LISTEN", "127.0.0.1:9")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("127.0.0.1:9"), "{stdout}");
}

#[test]
fn check_config_hides_every_writer_token() {
    let tokens =
        r#"[{"name":"alpha","value":"raw-alpha-token"},{"name":"beta","value":"raw-beta-token"}]"#;
    let out = lattice(&["check-config"])
        .env("LATTICE_AUTH__WRITER_TOKENS", tokens)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("raw-alpha-token"), "{stdout}");
    assert!(!stdout.contains("raw-beta-token"), "{stdout}");
    let parsed: toml::Value =
        toml::from_str(&stdout).unwrap_or_else(|e| panic!("not TOML: {e}: {stdout}"));
    let tokens = parsed["auth"]["writer_tokens"].as_array().unwrap();
    assert_eq!(tokens.len(), 2, "{stdout}");
    assert_eq!(tokens[0]["name"].as_str(), Some("alpha"));
    assert_eq!(tokens[0]["value"].as_str(), Some("***"));
    assert_eq!(tokens[1]["name"].as_str(), Some("beta"));
    assert_eq!(tokens[1]["value"].as_str(), Some("***"));
}

#[test]
fn check_config_accepts_a_non_loopback_listen_without_tokens() {
    let out = lattice(&["check-config"])
        .env("LATTICE_LISTEN", "0.0.0.0:4318")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("0.0.0.0:4318"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn writer_token_values_never_appear_in_captured_output() {
    use std::io::{BufRead, Read};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const TOKEN: &str = "raw-alpha-token-never-logged";
    const OTHER: &str = "raw-beta-token-never-logged";
    let tokens = format!(
        "[{{\"name\":\"alpha\",\"value\":\"{TOKEN}\"}},{{\"name\":\"beta\",\"value\":\"{OTHER}\"}}]"
    );
    let mut child = lattice(&["serve", "--listen", "127.0.0.1:0"])
        .env("LATTICE_AUTH__WRITER_TOKENS", tokens)
        .env("RUST_LOG", "trace")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let stderr_thread = std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if line.contains("\"serving\"") {
                let _ = tx.send(line.clone());
            }
            lines.push(line);
        }
        lines
    });
    let stdout_thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut out = stdout;
        out.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let serving = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("a serving line within 20 s");
    let line: serde_json::Value = serde_json::from_str(&serving).unwrap();
    let addr: std::net::SocketAddr = line["fields"]["listen"].as_str().unwrap().parse().unwrap();

    let body = super::common::export("success");
    let accepted = send_http(addr, Some(TOKEN), "POST", "/v1/traces", &body);
    let refused = send_http(addr, Some("wrong-token"), "POST", "/v1/traces", &body);
    let health = send_http(addr, None, "GET", "/healthz", b"");

    child.kill().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if child.try_wait().unwrap().is_none() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let stderr_lines = stderr_thread.join().unwrap();
    let stdout_bytes = stdout_thread.join().unwrap();
    let captured = format!(
        "{}\n{}",
        String::from_utf8_lossy(&stdout_bytes),
        stderr_lines.join("\n")
    );

    assert_eq!(accepted, 200, "{captured}");
    assert_eq!(refused, 401, "{captured}");
    assert_eq!(health, 200, "{captured}");
    assert!(!captured.contains(TOKEN), "raw token in captured output");
    assert!(!captured.contains(OTHER), "raw token in captured output");
    assert!(captured.contains("\"ingested\""), "{captured}");
    assert!(captured.contains("\"writer\":\"alpha\""), "{captured}");
}

#[cfg(unix)]
fn send_http(
    addr: std::net::SocketAddr,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: &[u8],
) -> u16 {
    use std::io::{Read, Write};
    use std::time::Duration;
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n");
    if method == "POST" {
        head.push_str("content-type: application/json\r\n");
        head.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    if let Some(token) = token {
        head.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let text = String::from_utf8(response).unwrap();
    text.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn an_empty_variable_is_unset() {
    let out = lattice(&["check-config"])
        .env("LATTICE_LISTEN", "")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("127.0.0.1:4318"), "{stdout}");
}

#[test]
fn logs_never_reach_stdout() {
    // With the noisiest log level, stdout must still be only the data, and
    // the one log line a startup emits must be on stderr.
    let out = lattice(&["check-config"])
        .env("RUST_LOG", "trace")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    toml::from_str::<toml::Value>(&stdout)
        .unwrap_or_else(|e| panic!("stdout was not only TOML: {e}: {stdout:?}"));
    assert!(
        stderr.is_empty(),
        "check-config has nothing to log: {stderr:?}"
    );
}

#[cfg(unix)]
#[test]
fn the_serve_log_line_is_json_on_stderr() {
    // Start it and read stderr line by line until the tracing line arrives,
    // with a deadline: under a parallel test run a cold binary can take
    // seconds to open its store, so a fixed sleep either flakes or wastes
    // time. Engram prints its own `[engram-server]` banner first; that line
    // is the library's, not ours. Ours are JSON.
    let mut child = lattice(&["serve", "--listen", "127.0.0.1:0"])
        .env("RUST_LOG", "info")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if line.starts_with('{') && tx.send(line).is_err() {
                return;
            }
        }
    });
    let first = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("a tracing line on stderr within 20 s");
    child.kill().unwrap();
    let _ = child.wait();
    let line: serde_json::Value = serde_json::from_str(&first)
        .unwrap_or_else(|e| panic!("the log line was not JSON: {e}: {first:?}"));
    assert_eq!(line["fields"]["message"], "serving", "{line}");
    assert!(line["fields"]["listen"].is_string(), "{line}");
}

#[test]
fn a_closed_pipe_is_not_a_failure() {
    // `lattice check-config | head -1`: the writer gets EPIPE after one line.
    let mut child = lattice(&["check-config"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = String::new();
    let _ = std::io::Read::read_to_string(&mut stdout, &mut first);
    drop(stdout);
    let status = child.wait().unwrap();
    assert_eq!(
        status.code(),
        Some(0),
        "a closed pipe exits 0, got {status}"
    );
}

#[test]
fn show_prints_a_run_as_tsv_and_json() {
    // Write one run through the library into a directory on disk, close
    // the store, then read it back with the built binary pointed at the
    // same directory, the way an operator would.
    let dir = std::env::temp_dir().join(format!("lattice-show-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = lattice_shell::store::Store::open(Some(&dir)).unwrap();
    let body = super::common::export("success");
    let decoded = lattice_shell::otel::decode(&body).unwrap();
    let traces = lattice_shell::otel::group(&decoded, &Default::default());
    store.write_trace(&traces[0], None).unwrap();
    store.close().unwrap();

    let trace = "0102030405060708090a0b0c0d0e0f10";
    let tsv = lattice(&["show", trace])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(
        tsv.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&tsv.stderr)
    );
    let text = String::from_utf8_lossy(&tsv.stdout);
    assert_eq!(text, format!("{trace}\trun-1\tsuccess\n"), "TSV");

    let json = lattice(&["show", trace, "--json", "--data-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(json.status.code(), Some(0));
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value[0]["run_id"], "run-1", "{value}");
    assert_eq!(value[0]["task_outcome"], "success", "{value}");

    let missing = lattice(&["show", "ffffffffffffffffffffffffffffffff"])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(
        missing.status.code(),
        Some(0),
        "an unknown trace is empty, not an error"
    );
    assert!(missing.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn similar_prints_nearest_runs_with_score_and_trace_id() {
    // Write four runs through the library into a directory on disk: the
    // query's, a near neighbour, a far one, and one carrying no vector.
    // Close the store, then read it back with the built binary, the way an
    // operator would.
    let dir = std::env::temp_dir().join(format!("lattice-similar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = lattice_shell::store::Store::open(Some(&dir)).unwrap();
    let export = |trace: &str, error: &str| {
        format!(
            r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
                {{"traceId":"{trace}","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900"}},
                {{"traceId":"{trace}","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{{"key":"error.type","value":{{"stringValue":"{error}"}}}}]}}
            ]}}]}}]}}"#
        )
    };
    const QUERY: &str = "0102030405060708090a0b0c0d0e0f10";
    const NEAR: &str = "ff02030405060708090a0b0c0d0e0f10";
    const FAR: &str = "0002030405060708090a0b0c0d0e0f10";
    const VECTORLESS: &str = "1102030405060708090a0b0c0d0e0f10";
    for (trace, error) in [
        (QUERY, "timeout"),
        (NEAR, "timeout"),
        (FAR, "quota"),
        (VECTORLESS, "quota"),
    ] {
        let decoded = lattice_shell::otel::decode(export(trace, error).as_bytes()).unwrap();
        for trace_grouped in lattice_shell::otel::group(&decoded, &Default::default()) {
            store.write_trace(&trace_grouped, None).unwrap();
        }
    }
    store
        .query(
            "MATCH (r:Run {trace_id: '0102030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [1.0, 0.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    store
        .query(
            "MATCH (r:Run {trace_id: 'ff02030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [0.9, 0.1, 0.0]) RETURN count(r)",
        )
        .unwrap();
    store
        .query(
            "MATCH (r:Run {trace_id: '0002030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [0.0, 1.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    store.close().unwrap();

    // TSV: trace id and score, nearest first. The query's own run leads.
    let tsv = lattice(&["similar", QUERY])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(
        tsv.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&tsv.stderr)
    );
    let text = String::from_utf8_lossy(&tsv.stdout);
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), 4, "{text}");
    assert_eq!(rows[0][0], QUERY, "{text}");
    let position = |trace: &str| rows.iter().position(|row| row[0] == trace);
    assert!(
        position(NEAR).unwrap() < position(FAR).unwrap(),
        "the near neighbour before the far one: {text}"
    );
    for row in &rows {
        assert!(!row[1].is_empty(), "{text}");
        row[1]
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("score {:?}: {e}", row[1]));
    }

    // --limit keeps the nearest only.
    let limited = lattice(&["similar", QUERY, "--limit", "1"])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(limited.status.code(), Some(0));
    let text = String::from_utf8_lossy(&limited.stdout);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.starts_with(QUERY), "{text}");

    // --json as for show.
    let json = lattice(&["similar", QUERY, "--json", "--data-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(json.status.code(), Some(0));
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value[0]["trace_id"], QUERY, "{value}");
    assert!(value[0]["score"].is_string(), "{value}");

    // An unknown trace is an error, not an empty list.
    let missing = lattice(&["similar", "ffffffffffffffffffffffffffffffff"])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(
        missing.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("no run for trace ffffffffffffffffffffffffffffffff"),
        "{stderr}"
    );

    // A run without a vector is an error, not an empty list.
    let vectorless = lattice(&["similar", VECTORLESS])
        .env("LATTICE_DB__PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(vectorless.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&vectorless.stderr);
    assert!(stderr.contains("no vector"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_and_similar_read_over_http_from_a_running_server() {
    // Build an app with a writer and a reader token, write two runs with
    // vectors into its store, then serve it. The CLI reads over HTTP the way
    // an operator would when serve holds the data directory.
    let app = super::common::app_with_reader();
    let export = |trace: &str, error: &str| {
        format!(
            r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
                {{"traceId":"{trace}","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900","attributes":[{{"key":"lattice.eval.run_id","value":{{"stringValue":"run-{trace}"}}}},{{"key":"lattice.eval.task_outcome","value":{{"stringValue":"success"}}}}]}},
                {{"traceId":"{trace}","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{{"key":"error.type","value":{{"stringValue":"{error}"}}}}]}}
            ]}}]}}]}}"#
        )
    };
    const QUERY: &str = "0102030405060708090a0b0c0d0e0f10";
    const NEAR: &str = "ff02030405060708090a0b0c0d0e0f10";
    for (trace, error) in [(QUERY, "timeout"), (NEAR, "timeout")] {
        let decoded = lattice_shell::otel::decode(export(trace, error).as_bytes()).unwrap();
        for grouped in lattice_shell::otel::group(&decoded, &Default::default()) {
            app.store.write_trace(&grouped, None).unwrap();
        }
    }
    app.store
        .query(
            "MATCH (r:Run {trace_id: '0102030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [1.0, 0.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    app.store
        .query(
            "MATCH (r:Run {trace_id: 'ff02030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [0.9, 0.1, 0.0]) RETURN count(r)",
        )
        .unwrap();
    let server = super::common::start_with(app).await;
    let url = format!("http://{}", server.addr);

    // show over HTTP: TSV is trace_id, run_id and task_outcome.
    let show = lattice(&[
        "show",
        QUERY,
        "--url",
        &url,
        "--token",
        super::common::READER_TOKEN,
    ])
    .output()
    .unwrap();
    assert_eq!(
        show.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.starts_with(QUERY), "{text}");
    assert!(text.contains(&format!("run-{QUERY}")), "{text}");
    assert!(text.contains("success"), "{text}");

    // similar over HTTP: trace_id and score, nearest first.
    let similar = lattice(&[
        "similar",
        QUERY,
        "--url",
        &url,
        "--token",
        super::common::READER_TOKEN,
    ])
    .output()
    .unwrap();
    assert_eq!(
        similar.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&similar.stderr)
    );
    let text = String::from_utf8_lossy(&similar.stdout);
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), 2, "{text}");
    assert_eq!(rows[0][0], QUERY, "{text}");

    // show --json over HTTP returns the run object.
    let json = lattice(&[
        "show",
        QUERY,
        "--url",
        &url,
        "--token",
        super::common::READER_TOKEN,
        "--json",
    ])
    .output()
    .unwrap();
    assert_eq!(json.status.code(), Some(0));
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["trace_id"], QUERY, "{value}");

    server.stop().await;
}

#[test]
fn help_text_is_stable() {
    let out = run(&["--help"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    insta::assert_snapshot!("help", stdout);
    let out = run(&["serve", "--help"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    insta::assert_snapshot!("serve_help", stdout);
}

#[cfg(unix)]
#[test]
fn either_stop_signal_alone_ends_serve_cleanly() {
    use std::io::BufRead;
    use std::time::{Duration, Instant};
    for signal in ["-TERM", "-INT"] {
        let mut child = lattice(&["serve", "--listen", "127.0.0.1:0"])
            .env("RUST_LOG", "info")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        // Reads to the end, so the child never blocks on a full pipe.
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                if line.contains("\"serving\"") {
                    let _ = tx.send(());
                }
            }
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("serving within 20 s");
        let sent = Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success(), "{signal}: kill failed");
        let deadline = Instant::now() + Duration::from_secs(9);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let status = status.unwrap_or_else(|| panic!("{signal} alone did not stop serve"));
        assert_eq!(status.code(), Some(0), "{signal}: {status}");
    }
}
