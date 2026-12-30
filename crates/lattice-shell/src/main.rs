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
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use lattice_shell::config::Config;
use lattice_shell::error::{ConfigError, Error};
use lattice_shell::http::{self, App};
use lattice_shell::store::Store;

#[derive(Parser)]
#[command(name = "lattice", version, about)]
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
        /// Print JSON instead of TSV
        #[arg(long)]
        json: bool,
        /// How many runs to return
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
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
        Err(error) => return fail(error),
    };
    match cli.command {
        Command::CheckConfig { quiet } => match toml::to_string_pretty(&config) {
            Ok(text) => {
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
            json,
        } => {
            let Some(path) = data_dir.or(config.db.path) else {
                return fail(Error::NoDatabase);
            };
            let store = match Store::open(Some(&path)) {
                Ok(store) => store,
                Err(error) => return fail(Error::Database(error)),
            };
            match show(&store, &trace, json) {
                Ok(text) => {
                    let code = if let Err(error) = emit(&text) {
                        pipe(error)
                    } else {
                        ExitCode::SUCCESS
                    };
                    if let Err(error) = store.close() {
                        return fail(Error::Database(error));
                    }
                    code
                }
                Err(error) => {
                    let _ = store.close();
                    return fail(error);
                }
            }
        }
        Command::Similar {
            trace,
            data_dir,
            json,
            limit,
        } => {
            let Some(path) = data_dir.or(config.db.path) else {
                return fail(Error::NoDatabase);
            };
            let store = match Store::open(Some(&path)) {
                Ok(store) => store,
                Err(error) => return fail(Error::Database(error)),
            };
            match similar(&store, &trace, limit, json) {
                Ok(text) => {
                    let code = if let Err(error) = emit(&text) {
                        pipe(error)
                    } else {
                        ExitCode::SUCCESS
                    };
                    if let Err(error) = store.close() {
                        return fail(Error::Database(error));
                    }
                    code
                }
                Err(error) => {
                    let _ = store.close();
                    return fail(error);
                }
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
    let result = http::serve(listener, app.clone(), Box::pin(signal)).await;
    let close = app.store.close().map_err(Error::Database);
    result.map_err(|_| Error::Listen("accept".to_string()))?;
    close?;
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
    // The client message is `error`; the cause is why, and only stderr sees it.
    eprint!("lattice: {error}");
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        eprint!(": {cause}");
        source = cause.source();
    }
    eprintln!();
    u8::try_from(error.exit()).map_or(ExitCode::FAILURE, ExitCode::from)
}
