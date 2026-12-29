//! The built binary: exit codes, stdout, stderr, and the help text.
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
    store.write_trace(&traces[0]).unwrap();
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
