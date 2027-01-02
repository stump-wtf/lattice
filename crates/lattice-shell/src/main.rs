//! The binary: set up logs, parse, call one function, return an exit code.
//! No logic.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Returns an `ExitCode` from `main` so
//!   destructors run, uses the `tracing` crate with JSON to stderr, and
//!   treats a closed stdout pipe as success.
//!
//! @joestump 12/26/2026 - `serve` stops on SIGINT or SIGTERM, whichever comes
//!   first. It waited for both, so `docker stop` always ended in SIGKILL with
//!   the database open. `show` takes `--data-dir`, and refuses to run without
//!   a database instead of reading an empty in-memory one.
//!
//! @joestump 12/29/2026 - `serve` refuses a non-loopback listen address when
//!   no writer token is configured. `check-config` still accepts that file.
//!
//! @joestump-agent 12/30/2026 - Added with issue #8: `similar <trace-id>`
//!   runs the graph's hybrid search over the run's own vector and text and
//!   prints the nearest runs, so a trajectory can be found by what it looks
//!   like, not only by its identifier.
//! @joestump 01/01/2027 - Added with issue #26: `hook`, the first producer
//!   of the run outcome marker, reading a Claude Code Stop or SessionEnd
//!   event from stdin and posting one terminal `agent.run` span.
//! @joestump 01/01/2027 - Review of #28: `outcome <run-id> <result>` posts
//!   the outcome external evidence gives a run — a Switchboard complete, a
//!   merged PR, CI green — through the same terminal span.
//! @joestump-agent 01/01/2027 - Added with issue #40: `check-config` lists
//!   the scrubbers with `egress = "hosted"` in a comment above the TOML.
//!   Help is no longer wrapped to the terminal, which a dependency of the
//!   `kingfisher` scrubber had switched on.
//!
//! @review-agent 01/01/2027 - Review of #28: `hook` leaves through
//!   `fail_hook`, because Claude Code takes exit code 2 from a Stop hook as
//!   orders to block the stop and show the message to the agent.
//!
//! @joestump 1/1/2027 - Added with issue #24: `show` and `similar` take
//!   `--url`, so they read a run back over HTTP from a running server instead
//!   of opening the data directory, which serve holds while it runs.
//!
//! @joestump 01/01/2027 - Added with issue #25: `serve` sweeps every run the
//!   graph holds without a vector once at startup — the retry for a run whose
//!   embedding failed — and `lattice embed` runs that sweep on demand, with
//!   `--all` re-embedding every run.
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use lattice_decision_core::outcome::TaskResult;
use lattice_shell::config::Config;
use lattice_shell::embedding::Embedder;
use lattice_shell::error::{ConfigError, Error};
use lattice_shell::http::{self, App};
use lattice_shell::store::Store;

#[derive(Parser)]
// `term_width = 0` keeps help as written: Kingfisher's dependencies turn on
// clap's `wrap_help`, which would wrap it to the terminal.
#[command(name = "lattice", version, about, term_width = 0)]
struct Cli {
    /// Path to a TOML config file. Without it, configuration comes from
    /// `LATTICE_CONFIG`, the environment and defaults alone.
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Run the OTLP receiver
    Serve {
        /// Address to listen on [env: LATTICE_LISTEN] [default: 127.0.0.1:4318]
        #[arg(long)]
        listen: Option<String>,
        /// Engram data directory. Omit for in-memory [env: LATTICE_DB__PATH]
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Resolve the configuration, print it as TOML and exit
    CheckConfig {
        /// Print nothing, only signal by exit code whether the configuration is valid
        #[arg(long)]
        quiet: bool,
    },
    /// Read one run back from the graph
    Show {
        /// The trace identifier, as 32 hex characters
        trace: String,
        /// Engram data directory [env: LATTICE_DB__PATH]
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Base URL of a running server; read over HTTP instead of opening
        /// the data directory, which serve holds while it runs
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Reader token to present to the server [env: LATTICE_AUTH__READER_TOKEN]
        #[arg(long)]
        token: Option<String>,
        /// Print JSON instead of TSV
        #[arg(long)]
        json: bool,
    },
    /// Find the runs nearest one trace, by its vector and text
    Similar {
        /// The trace identifier to search from, as 32 hex characters
        trace: String,
        /// Engram data directory [env: LATTICE_DB__PATH]
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Base URL of a running server; read over HTTP instead of opening
        /// the data directory, which serve holds while it runs
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Reader token to present to the server [env: LATTICE_AUTH__READER_TOKEN]
        #[arg(long)]
        token: Option<String>,
        /// Print JSON instead of TSV
        #[arg(long)]
        json: bool,
        /// How many runs to return
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Embed runs that carry no vector, or every run with --all
    Embed {
        /// Engram data directory [env: LATTICE_DB__PATH]
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Re-embed every run, not only those without a vector
        #[arg(long)]
        all: bool,
    },
    /// Post one run-outcome marker for a Claude Code Stop or SessionEnd hook
    /// event read from stdin
    Hook,
    /// Post the task outcome external evidence gives a run
    Outcome {
        /// The run's identifier: the session the hook named it by
        run_id: String,
        /// The outcome the evidence supports
        #[arg(value_enum)]
        result: ResultArg,
    },
}

/// The three outcomes external evidence can give a run. `unknown` is the
/// hook's own honest default and has nothing to post.
#[derive(clap::ValueEnum, Clone, Copy)]
enum ResultArg {
    Success,
    Partial,
    Failure,
}

impl From<ResultArg> for TaskResult {
    fn from(value: ResultArg) -> Self {
        match value {
            ResultArg::Success => TaskResult::Success,
            ResultArg::Partial => TaskResult::Partial,
            ResultArg::Failure => TaskResult::Failure,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let cli = Cli::parse();
    let env = |name: &str| std::env::var(name).ok();
    let mut config = match Config::resolve(cli.config.as_ref(), env) {
        Ok(config) => config,
        // A broken config file is exit 2, which a `Stop` hook must not use.
        Err(error) => {
            return match &cli.command {
                Command::Hook => fail_hook(error),
                _ => fail(error),
            };
        }
    };
    match cli.command {
        Command::CheckConfig { quiet } => match toml::to_string_pretty(&config) {
            Ok(text) => {
                // Governing: ADR-0010 (`check-config` lists every hosted
                // scrubber). A comment, so stdout stays TOML.
                let hosted = config.scrub.hosted();
                let text = if hosted.is_empty() {
                    text
                } else {
                    format!(
                        "# Scrubbers that send content off the fleet (egress = \"hosted\"): {}\n{text}",
                        hosted.join(", ")
                    )
                };
                if !quiet && let Err(error) = emit(&text) {
                    return pipe(error);
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("lattice: could not render config: {error}");
                ExitCode::FAILURE
            }
        },
        Command::Show {
            trace,
            data_dir,
            url,
            token,
            json,
        } => {
            let reader = token.or_else(|| config.auth.reader_token.clone());
            let text = if let Some(url) = url {
                match show_over_http(&url, &trace, reader.as_deref(), json).await {
                    Ok(text) => text,
                    Err(error) => return fail(error),
                }
            } else {
                let Some(path) = data_dir.or(config.db.path) else {
                    return fail(Error::NoDatabase);
                };
                let store = match Store::open(Some(&path)) {
                    Ok(store) => store,
                    Err(error) => return fail(Error::Database(error)),
                };
                let text = match show(&store, &trace, json) {
                    Ok(text) => text,
                    Err(error) => {
                        let _ = store.close();
                        return fail(error);
                    }
                };
                if let Err(error) = store.close() {
                    return fail(Error::Database(error));
                }
                text
            };
            match emit(&text) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => pipe(error),
            }
        }
        Command::Similar {
            trace,
            data_dir,
            url,
            token,
            json,
            limit,
        } => {
            let reader = token.or_else(|| config.auth.reader_token.clone());
            let text = if let Some(url) = url {
                match similar_over_http(&url, &trace, limit, reader.as_deref(), json).await {
                    Ok(text) => text,
                    Err(error) => return fail(error),
                }
            } else {
                let Some(path) = data_dir.or(config.db.path) else {
                    return fail(Error::NoDatabase);
                };
                let store = match Store::open(Some(&path)) {
                    Ok(store) => store,
                    Err(error) => return fail(Error::Database(error)),
                };
                let text = match similar(&store, &trace, limit, json) {
                    Ok(text) => text,
                    Err(error) => {
                        let _ = store.close();
                        return fail(error);
                    }
                };
                if let Err(error) = store.close() {
                    return fail(Error::Database(error));
                }
                text
            };
            match emit(&text) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => pipe(error),
            }
        }
        Command::Embed { data_dir, all } => {
            if let Some(data_dir) = data_dir {
                config.db.path = Some(data_dir);
            }
            match embed(config, all).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(error),
            }
        }
        Command::Serve { listen, data_dir } => {
            if let Some(listen) = listen {
                config.listen = listen;
            }
            if let Some(data_dir) = data_dir {
                config.db.path = Some(data_dir);
            }
            match run(config).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(error),
            }
        }
        Command::Hook => {
            let mut input = Vec::new();
            if let Err(error) = io::stdin().read_to_end(&mut input) {
                return fail(Error::Upstream(format!("stdin: {error}")));
            }
            match lattice_shell::hook::run(&input, &config).await {
                Ok(summary) => match serde_json::to_string(&summary) {
                    Ok(text) => {
                        if let Err(error) = emit(&format!("{text}\n")) {
                            return pipe(error);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("lattice: could not render the summary: {error}");
                        ExitCode::FAILURE
                    }
                },
                Err(error) => fail_hook(error),
            }
        }
        Command::Outcome { run_id, result } => {
            match lattice_shell::hook::post_outcome(&run_id, result.into(), &config).await {
                Ok(summary) => match serde_json::to_string(&summary) {
                    Ok(text) => {
                        if let Err(error) = emit(&format!("{text}\n")) {
                            return pipe(error);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("lattice: could not render the summary: {error}");
                        ExitCode::FAILURE
                    }
                },
                Err(error) => fail(error),
            }
        }
    }
}

async fn run(config: Config) -> Result<(), Error> {
    let listener = tokio::net::TcpListener::bind(&config.listen)
        .await
        .map_err(|_| Error::Listen(config.listen.clone()))?;
    let addr = listener
        .local_addr()
        .map_err(|_| Error::Listen(config.listen.clone()))?;
    // Governing: ADR-0004, REQ-002
    if config.auth.writer_tokens.is_empty() && !addr.ip().is_loopback() {
        return Err(Error::Config {
            source: ConfigError::Invalid {
                setting: "listen",
                message:
                    "a non-loopback address requires at least one writer token (auth.writer_tokens)"
                        .to_string(),
            },
        });
    }
    let store = Store::open(config.db.path.as_deref())?;
    // Installed before the log line, so a signal sent as soon as it appears
    // is handled rather than killing the process.
    let signal = shutdown_signal().map_err(Error::Signals)?;
    tracing::info!(listen = %addr, "serving");
    let app = App::new(config, store).map_err(|error| Error::Config {
        source: ConfigError::Invalid {
            setting: "embedding",
            message: error.to_string(),
        },
    })?;
    // The retry for runs whose embedding failed while the endpoint was down:
    // the sweep runs beside serving, so a slow or dead endpoint does not
    // hold the listener up. Only runs without a vector are retried, and an
    // unchanged run is skipped by the hash, so the sweep is cheap when it
    // has nothing to do.
    if let Some(embedder) = app.embedder().cloned() {
        let store = app.store.clone();
        let stop = app.stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                sweep = http::sweep(&store, &embedder, false) => match sweep {
                    Ok(sweep) => tracing::info!(
                        embedded = sweep.embedded,
                        skipped = sweep.skipped,
                        failed = sweep.failed,
                        vectorless = sweep.vectorless,
                        "startup embedding sweep"
                    ),
                    Err(error) => tracing::warn!(error = %error, "startup embedding sweep failed"),
                },
                _ = stop.cancelled() => {}
            }
        });
    }
    let result = http::serve(listener, app.clone(), Box::pin(signal)).await;
    let close = app.store.close().map_err(Error::Database);
    result.map_err(|_| Error::Listen("accept".to_string()))?;
    close?;
    Ok(())
}

/// Embeds the runs the graph holds without a vector — or every run, with
/// `all` — and prints what the sweep did. The sweep is the retry path for a
/// run whose embedding failed: the run was kept, only its vector is missing.
async fn embed(config: Config, all: bool) -> Result<(), Error> {
    let embedder = Embedder::from_config(&config.embedding).map_err(|error| Error::Config {
        source: ConfigError::Invalid {
            setting: "embedding",
            message: error.to_string(),
        },
    })?;
    let Some(embedder) = embedder else {
        eprintln!("lattice: no embedding endpoint is configured");
        return Ok(());
    };
    let store = Store::open(config.db.path.as_deref())?;
    let sweep = http::sweep(&store, &embedder, all).await?;
    store.close().map_err(Error::Database)?;
    println!(
        "embedded {} skipped {} failed {} vectorless {}",
        sweep.embedded, sweep.skipped, sweep.failed, sweep.vectorless
    );
    Ok(())
}

/// Resolves on SIGINT or SIGTERM, whichever comes first. Ctrl-C sends only
/// the one, and `docker stop` only the other.
#[cfg(unix)]
fn shutdown_signal() -> io::Result<impl Future<Output = ()> + Send> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> io::Result<impl Future<Output = ()> + Send> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

fn show(store: &Store, trace: &str, json: bool) -> Result<String, Error> {
    let rows = store
        .run_for_trace(
            trace,
            "MATCH (r:Run {trace_id: $trace}) RETURN r.trace_id, r.run_id, r.task_outcome",
        )
        .map_err(Error::Database)?;
    if json {
        let runs: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "trace_id": row.first(),
                    "run_id": row.get(1),
                    "task_outcome": row.get(2),
                })
            })
            .collect();
        return serde_json::to_string_pretty(&runs)
            .map_err(|error| Error::InvalidEvaluation(error.to_string()));
    }
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.join("\t"));
        out.push('\n');
    }
    Ok(out)
}

/// The runs nearest one trace, by the graph's own hybrid search: the run's
/// vector through the vector index and its text through the fulltext index,
/// fused by ranked reciprocal fusion, nearest first. An unknown trace and a
/// run without a vector are errors, not an empty list: the search was asked
/// for and the graph could not serve it.
fn similar(store: &Store, trace: &str, limit: usize, json: bool) -> Result<String, Error> {
    let runs = store
        .run_for_trace(trace, "MATCH (r:Run {trace_id: $trace}) RETURN count(r)")
        .map_err(Error::Database)?;
    let count = runs
        .first()
        .and_then(|row| row.first())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or_default();
    if count == 0 {
        return Err(Error::Search(format!("no run for trace {trace}")));
    }
    let vectorless = store
        .run_for_trace(
            trace,
            "MATCH (r:Run {trace_id: $trace}) WHERE r.embedding IS NULL RETURN count(r)",
        )
        .map_err(Error::Database)?;
    let vectorless = vectorless
        .first()
        .and_then(|row| row.first())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or_default();
    if vectorless > 0 {
        return Err(Error::Search(
            "the run carries no vector: nothing has embedded it yet".to_string(),
        ));
    }
    let rows = store
        .run_for_trace(
            trace,
            &format!(
                "MATCH (r:Run {{trace_id: $trace}})
                 WITH r.embedding AS vec, coalesce(r.search_text, '') AS text
                 CALL engram.search.hybrid({{sources: [
                     {{name: 'dense', vector: {{index: 'run_embedding', query: vec, k: {limit}}}}},
                     {{name: 'lexical', fulltext: {{index: 'run_text', query: text, k: {limit}}}}}
                 ], limit: {limit}}})
                 YIELD node, score
                 RETURN node.trace_id, score"
            ),
        )
        .map_err(Error::Database)?;
    if json {
        let runs: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "trace_id": row.first(),
                    "score": row.get(1),
                })
            })
            .collect();
        return serde_json::to_string_pretty(&runs)
            .map_err(|error| Error::InvalidEvaluation(error.to_string()));
    }
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.join("\t"));
        out.push('\n');
    }
    Ok(out)
}

/// GETs a URL with an optional bearer token and returns the parsed JSON body.
/// A non-success status surfaces the error envelope's message, so an operator
/// sees why the read was refused.
async fn get_json(url: &str, token: Option<&str>) -> Result<serde_json::Value, Error> {
    // A little past the server's own request timeout, so a stuck read is
    // answered by the server's envelope rather than hanging the CLI.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(35))
        .build()
        .map_err(|error| Error::Search(error.to_string()))?;
    let mut request = client.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| Error::Search(error.to_string()))?;
    let status = response.status();
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|error| Error::Search(error.to_string()))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the server refused the read");
        return Err(Error::Search(message.to_string()));
    }
    Ok(value)
}

/// Reads one run over HTTP and renders it as TSV or JSON, the shape the
/// data-directory path produces: `trace_id`, `run_id` and `task_outcome`.
async fn show_over_http(
    url: &str,
    trace: &str,
    token: Option<&str>,
    json: bool,
) -> Result<String, Error> {
    let url = format!("{}/v1/runs/{trace}", url.trim_end_matches('/'));
    let value = get_json(&url, token).await?;
    if json {
        return serde_json::to_string_pretty(&value)
            .map_err(|error| Error::InvalidEvaluation(error.to_string()));
    }
    let cell = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    Ok(format!(
        "{}\t{}\t{}\n",
        cell("trace_id"),
        cell("run_id"),
        cell("task_outcome")
    ))
}

/// Finds the runs nearest one trace over HTTP and renders them as TSV or
/// JSON, the shape the data-directory path produces: `trace_id` and `score`,
/// nearest first.
async fn similar_over_http(
    url: &str,
    trace: &str,
    limit: usize,
    token: Option<&str>,
    json: bool,
) -> Result<String, Error> {
    let url = format!(
        "{}/v1/runs/{trace}/similar?limit={limit}",
        url.trim_end_matches('/')
    );
    let value = get_json(&url, token).await?;
    let runs = value
        .get("runs")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    if json {
        return serde_json::to_string_pretty(&runs)
            .map_err(|error| Error::InvalidEvaluation(error.to_string()));
    }
    let mut out = String::new();
    if let Some(rows) = runs.as_array() {
        for row in rows {
            let trace_id = row
                .get("trace_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let score = row
                .get("score")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            out.push_str(&format!("{trace_id}\t{score}\n"));
        }
    }
    Ok(out)
}

/// Writes text that already carries its line endings to a locked stdout,
/// then flushes. `println!` panics when the pipe closes.
fn emit(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

/// `lattice check-config | head` closed the pipe. That is not a failure.
fn pipe(error: io::Error) -> ExitCode {
    if error.kind() == io::ErrorKind::BrokenPipe {
        ExitCode::SUCCESS
    } else {
        eprintln!("lattice: {error}");
        ExitCode::FAILURE
    }
}

fn fail(error: Error) -> ExitCode {
    report(&error);
    u8::try_from(error.exit()).map_or(ExitCode::FAILURE, ExitCode::from)
}

/// Writes the same message as `fail`, then exits the way a hook may.
///
/// Claude Code reads exit code 2 from a `Stop` hook as a blocking error: the
/// stderr goes to the agent and the stop is refused, so the agent works,
/// stops, and is blocked again on the same message. Telemetry must not wedge
/// a session, so a failure the table maps to 2 — a bad config file, an event
/// this build cannot parse — leaves as 1: still non-zero for whoever wired
/// the hook up, never a block.
fn fail_hook(error: Error) -> ExitCode {
    report(&error);
    match error.exit() {
        2 => ExitCode::FAILURE,
        code => u8::try_from(code).map_or(ExitCode::FAILURE, ExitCode::from),
    }
}

/// The client message is `error`; the cause is why, and only stderr sees it.
fn report(error: &Error) {
    eprint!("lattice: {error}");
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        eprint!(": {cause}");
        source = cause.source();
    }
    eprintln!();
}
