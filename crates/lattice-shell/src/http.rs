//! The OTLP receiver: one route, `POST /v1/traces`, which decodes, groups,
//! projects into the graph and acknowledges. Acknowledgement is not
//! end-to-end delivery, so the write is idempotent on `(trace_id, span_id)`
//! and a repeat costs one lookup per span.
//!
//! Governing: ADR-0001 (the graph is a projection, rebuilt by re-export).
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Rewritten from a blocking hand-rolled loop
//!   onto axum: a header timeout, a body limit, `CatchPanicLayer`, the
//!   cairn error envelope, and a shutdown that is a signal, a cancelled
//!   token and a deadline. The hand-rolled loop had none of them.
//! @joestump 12/26/2026 - An oversized body and a panic answer the error
//!   envelope too. Both fell through to a plain-text default.
//! @joestump 12/29/2026 - The receiver decodes with the configured message
//!   content policy instead of an unconditional strip.
//! @joestump 12/29/2026 - Every route except `/healthz` requires a named
//!   writer token in `Authorization: Bearer`. Digests are compared in
//!   constant time, and the writer's name is logged and stored on the run.
//! @joestump 12/29/2026 - Content-Type selects JSON or protobuf decoding;
//!   both share the policy and projection, and other media types get 415.
//!
//! @joestump-agent 12/30/2026 - Added with issue #7: when the embedding
//!   endpoint is configured, every run just written gets its vector from
//!   the run's own text. The endpoint's breaker and the client timeout are
//!   why a failing endpoint keeps the run and the request still answers;
//!   unconfigured, nothing embeds and no error.
//!
//! @joestump 1/1/2027 - Added with issue #24: `GET /v1/runs/{trace}` and
//!   `GET /v1/runs/{trace}/similar` read runs back over HTTP. The read routes
//!   take a reader token that is distinct from the writer tokens, so `lattice
//!   show` and `similar` can answer while serve holds the data directory.
//!
//! @joestump 01/01/2027 - Added with issue #25: the embedding pass now
//!   de-duplicates by the hash of the text it embedded, so a repeat export
//!   of an unchanged run costs no call; a run whose embedding failed is
//!   kept vectorless and counted, and the startup sweep retries it. The
//!   response, the `ingested` log line and `/healthz` all carry the counts,
//!   and an empty `search_text` no longer goes out as an empty input.
//!
//! @joestump 1/1/2027 - Added on top of issue #24: `GET /v1/runs?limit=N`
//!   lists runs newest first, so a read-only UI can enumerate them without a
//!   trace id. The route was reserved by `is_read_route` but unregistered.
//! @joestump 01/01/2027 - Added with issue #27: `GET
//!   /v1/runs/{trace}/spans` reads a run's spans back, in start order, so a
//!   reader can walk the trace the graph projected.
//!
//! @joestump 01/01/2027 - Added with issue #39: a writer token resolves to a
//!   `Caller` with its scopes and namespace, and a valid token without the
//!   route's scope is refused 403 before the body is read.
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Extension, FromRequest, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json as AxumJson, Router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{self, Caller};
use crate::config::Config;
use crate::embedding::{Embedder, NodeKey, embed_and_store};
use crate::error::{Code, Error};
use crate::otel::{self, Trace};
use crate::store::{Store, Writes};
use engram::Param;

/// The largest export accepted, so one request cannot grow the process
/// without bound. Eight MiB covers a batch of a few thousand spans.
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// How long a client may take to send its headers. Bounds an idle
/// keep-alive connection too.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a request may take to be answered.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long open connections get to finish after the stop signal. Docker
/// kills a container 10 s after asking it to stop.
pub const DRAIN: Duration = Duration::from_secs(8);
/// How long one database write may take before the request is refused.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one database read may take before the request is refused.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How many nearest runs the similar route answers with when `?limit=` is
/// absent. Matches the CLI's own default.
pub const DEFAULT_SIMILAR_LIMIT: usize = 10;
/// The most nearest runs one similar request may ask the graph to fuse. The
/// limit reaches the search as its candidate count for both sources, so an
/// unbounded one is a whole-graph scan bought with one query parameter.
pub const MAX_SIMILAR_LIMIT: usize = 100;
/// How many runs the list route answers with when `?limit=` is absent.
pub const DEFAULT_RUNS_LIMIT: usize = 50;
/// The most runs one list request may ask the graph to return, so one
/// request cannot stream the whole graph back.
pub const MAX_RUNS_LIMIT: usize = 500;

/// Everything a request needs, as handles, so no `Arc`.
#[derive(Clone)]
pub struct App {
    pub config: Config,
    pub store: Store,
    /// Cancelled when the server stops.
    pub stop: CancellationToken,
    writers: Arc<[WriterDigest]>,
    /// The reader credential, when one is configured. Seeded once, like the
    /// writer digests, so every read route compares against the same digest.
    reader: Option<ReaderDigest>,
    /// The embedding endpoint, when one is configured. Shared by every
    /// clone, so the breaker counts failures across requests.
    embedder: Option<Arc<Embedder>>,
}

impl App {
    /// Builds the app and precomputes one digest per configured writer token.
    // Governing: ADR-0004, REQ-001
    pub fn new(config: Config, store: Store) -> Result<Self, crate::embedding::EmbedError> {
        let writers = config
            .auth
            .writer_tokens
            .iter()
            .map(|token| WriterDigest {
                caller: Caller::from_token(token),
                digest: digest(&token.value),
            })
            .collect::<Vec<_>>()
            .into();
        let reader = config
            .auth
            .reader_token
            .as_deref()
            .map(|value| ReaderDigest {
                digest: digest(value),
            });
        let embedder = Embedder::from_config(&config.embedding)?.map(Arc::new);
        Ok(Self {
            config,
            store,
            stop: CancellationToken::new(),
            writers,
            reader,
            embedder,
        })
    }

    /// The embedding endpoint, when one is configured. The handle is shared,
    /// so a caller can move it to its own task and the breaker still counts
    /// every failure.
    pub fn embedder(&self) -> Option<&Arc<Embedder>> {
        self.embedder.as_ref()
    }
}

/// One configured token, reduced to the caller it resolves to and a
/// fixed-size digest.
struct WriterDigest {
    caller: Caller,
    digest: [u8; 32],
}

/// The reader credential, reduced to a fixed-size digest at startup, the same
/// way each writer token is. A reader carries no name: reading is not
/// attributed.
#[derive(Clone)]
struct ReaderDigest {
    digest: [u8; 32],
}

/// SHA-256 makes every comparison fixed-size, so a wrong token reveals no
/// information about the configured token's length.
fn digest(value: &str) -> [u8; 32] {
    let hash = Sha256::digest(value.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&hash);
    bytes
}

/// Returns the caller the matching writer token resolves to, comparing
/// fixed-size digests in constant time.
// Governing: ADR-0004, REQ-001; ADR-0007 ("Tokens get scopes")
fn writer_caller(writers: &[WriterDigest], header: Option<&HeaderValue>) -> Option<Caller> {
    let value = header?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    let presented = digest(token);
    let mut matched = None;
    for writer in writers {
        if bool::from(writer.digest.ct_eq(&presented)) {
            matched = Some(writer.caller.clone());
        }
    }
    matched
}

/// True when the presented header matches the reader credential, comparing
/// fixed-size digests in constant time.
// Governing: ADR-0004
fn reader_match(reader: &ReaderDigest, header: Option<&HeaderValue>) -> bool {
    let Some(value) = header.and_then(|header| header.to_str().ok()) else {
        return false;
    };
    let Some((scheme, token)) = value.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return false;
    }
    let presented = digest(token);
    bool::from(reader.digest.ct_eq(&presented))
}

/// Requires a bearer token before routing or reading a body. `/healthz` is
/// public for liveness probes. The read routes take the reader token; every
/// other route takes a writer token, which must carry the route's scope. A
/// missing or wrong token is 401; a valid one without the scope is 403.
// Governing: ADR-0004, REQ-001, REQ-003; ADR-0007 ("Tokens get scopes")
async fn authenticate(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let path = request.uri().path();
    if path == "/healthz" {
        return Ok(next.run(request).await);
    }
    if is_read_route(path) {
        let reader = app.reader.as_ref().ok_or(Error::Unauthorized)?;
        if !reader_match(reader, request.headers().get(AUTHORIZATION)) {
            return Err(Error::Unauthorized);
        }
        return Ok(next.run(request).await);
    }
    let caller = writer_caller(&app.writers, request.headers().get(AUTHORIZATION))
        .ok_or(Error::Unauthorized)?;
    if let Some(scope) = auth::route_scope(path) {
        caller.require(scope)?;
    }
    request.extensions_mut().insert(caller);
    Ok(next.run(request).await)
}

/// The read routes serve the graph back to a reader; they sit under
/// `/v1/runs`.
fn is_read_route(path: &str) -> bool {
    path == "/v1/runs" || path.starts_with("/v1/runs/")
}

/// axum's own `Json` answers a bad body with plain text and a status of
/// its choosing. Wrap it once, and import the wrapper everywhere.
#[derive(FromRequest)]
#[from_request(via(AxumJson), rejection(Error))]
pub struct Json<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        AxumJson(self.0).into_response()
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let code = self.code();
        if matches!(
            code,
            Code::Database | Code::DatabaseTimeout | Code::Panic | Code::Config
        ) {
            tracing::error!(error = %self, code = code.message(), "request failed");
        } else {
            tracing::info!(error = %self, code = code.message(), "request refused");
        }
        let body = serde_json::json!({
            "error": {"code": code.name(), "message": code.message(), "violations": []}
        });
        let mut response = (
            StatusCode::from_u16(code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            AxumJson(body),
        )
            .into_response();
        if code == Code::Unauthorized {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        // RFC 6750's answer for a valid token that may not do this.
        if code == Code::Forbidden {
            response.headers_mut().insert(
                WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer error=\"insufficient_scope\""),
            );
        }
        response
    }
}

/// The response body for an accepted export.
#[derive(Serialize)]
pub struct Accepted {
    pub traces: usize,
    pub written: u64,
    pub duplicates: u64,
    /// Runs that got a vector in this request.
    pub embedded: u64,
    /// Runs already carrying the vector for their current text.
    pub skipped: u64,
    /// Runs whose embedding failed and are kept without a vector.
    pub failed: u64,
    /// Runs the graph holds without a vector, after this request.
    pub vectorless: u64,
}

/// The router. Public, and takes everything it needs, so tests call it
/// without a socket.
pub fn router(app: App) -> Router {
    Router::new()
        .route("/v1/traces", post(traces))
        .route("/v1/runs", get(runs))
        .route("/v1/runs/{trace}", get(run))
        .route("/v1/runs/{trace}/similar", get(similar))
        .route("/v1/runs/{trace}/spans", get(spans))
        .route("/healthz", get(health))
        .fallback(|| async { Err::<(), _>(Error::NoRoute) })
        .layer(middleware::from_fn_with_state(app.clone(), authenticate))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::SERVICE_UNAVAILABLE,
            REQUEST_TIMEOUT,
        ))
        .layer(CatchPanicLayer::custom(panicked))
        .layer(TraceLayer::new_for_http())
        .with_state(app)
}

/// Answers a panic in the error envelope. The panic's own text is not sent:
/// the hook has already written it to stderr.
fn panicked(_: Box<dyn std::any::Any + Send>) -> Response {
    Error::Panic.into_response()
}

/// The health route: liveness plus the state of the embedding endpoint and
/// the runs waiting for a vector, so a bad key or a dead endpoint is visible
/// before the first export lands.
// Governing: ADR-0004, REQ-003
async fn health(State(app): State<App>) -> AxumJson<serde_json::Value> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let vectorless = count_vectorless(&app.store).unwrap_or_default();
    let embedding = app.embedder.as_ref().map(|embedder| {
        serde_json::json!({
            "configured": true,
            "failures": embedder.failures(),
            "open": !embedder.accepts_at(now),
        })
    });
    AxumJson(serde_json::json!({
        "status": "ok",
        "embedding": embedding,
        "vectorless_runs": vectorless,
    }))
}

/// Selects JSON or protobuf from the media type, ignoring parameters.
/// A missing header keeps the original JSON receiver's behavior.
// Governing: ADR-0001, REQ-004
fn encoding(headers: &HeaderMap) -> Result<otel::Encoding, Error> {
    let Some(value) = headers.get(CONTENT_TYPE) else {
        return Ok(otel::Encoding::Json);
    };
    let media_type = value
        .to_str()
        .ok()
        .and_then(|text| text.split(';').next())
        .map(str::trim);
    match media_type {
        Some(value) if value.eq_ignore_ascii_case("application/json") => Ok(otel::Encoding::Json),
        Some(value) if value.eq_ignore_ascii_case("application/x-protobuf") => {
            Ok(otel::Encoding::Protobuf)
        }
        _ => Err(Error::UnsupportedMediaType),
    }
}

/// Parses the body, calls one function, and returns.
// Governing: ADR-0001, REQ-004
async fn traces(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    body: Result<axum::body::Bytes, BytesRejection>,
) -> Result<Json<Accepted>, Error> {
    let encoding = encoding(&headers)?;
    let decoded = otel::decode_with_encoding(&body?, encoding, app.config.otel.message_content)?;
    let grouped = otel::group(&decoded, &app.config.eval);
    let (traces, writes, embedding) = project(
        app.store.clone(),
        grouped,
        &caller.name,
        app.embedder.as_deref(),
    )
    .await?;
    Ok(Json(Accepted {
        traces,
        written: writes.written,
        duplicates: writes.duplicates,
        embedded: embedding.embedded,
        skipped: embedding.skipped,
        failed: embedding.failed,
        vectorless: embedding.vectorless,
    }))
}

/// The columns the run read returns, in the order the query lists them.
const RUN_COLUMNS: [&str; 14] = [
    "trace_id",
    "run_id",
    "task_outcome",
    "model",
    "harness",
    "error_type",
    "writer_name",
    "span_count",
    "tokens_input",
    "tokens_output",
    "tokens_total",
    "duration_ns",
    "telemetry_error",
    "search_text",
];

/// The query that reads one run's attributes, keyed on its trace.
const RUN_QUERY: &str = "MATCH (r:Run {trace_id: $trace})
 RETURN r.trace_id, r.run_id, r.task_outcome, r.model, r.harness, r.error_type,
        r.writer_name, r.span_count, r.tokens_input, r.tokens_output,
        r.tokens_total, r.duration_ns, r.telemetry_error, r.search_text";

/// The optional `?limit=` on the list route. It arrives as text so an
/// unparseable value is refused through the error envelope, not by axum's
/// plain-text query rejection.
#[derive(Deserialize)]
struct RunsQuery {
    limit: Option<String>,
}

/// Resolves the `?limit=` on the list route: absent is the default, an
/// unparseable value is a bad request, and any value is clamped into the
/// accepted range so one request cannot ask for the whole graph.
// Governing: ADR-0004, REQ-003
fn runs_limit(requested: Option<&str>) -> Result<usize, Error> {
    let Some(text) = requested else {
        return Ok(DEFAULT_RUNS_LIMIT);
    };
    let value = text
        .parse::<usize>()
        .map_err(|_| Error::BadRequest(format!("limit: {text:?} is not a number")))?;
    Ok(value.clamp(1, MAX_RUNS_LIMIT))
}

/// The list query's columns: exactly the run read's columns, so the list and
/// the single-run read render through the same machinery and the shapes
/// cannot drift. The `LIMIT` is appended after, one clamped integer.
const RUNS_LIST_QUERY: &str = "MATCH (r:Run)
 RETURN r.trace_id, r.run_id, r.task_outcome, r.model, r.harness, r.error_type,
        r.writer_name, r.span_count, r.tokens_input, r.tokens_output,
        r.tokens_total, r.duration_ns, r.telemetry_error, r.search_text
 ORDER BY r.created_at DESC
 LIMIT";

/// Runs a parameterless read-only query on a blocking task, the same way the
/// traced read does: Engram's session hands work to its engine threads and
/// blocks the caller for the reply.
async fn read_list(store: Store, query: &str) -> Result<Vec<Vec<String>>, Error> {
    let query = query.to_string();
    tokio::time::timeout(
        READ_TIMEOUT,
        tokio::task::spawn_blocking(move || store.query(&query)),
    )
    .await
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(Error::Database)
}

/// Lists runs newest first, by the `created_at` the projection stamps on
/// every run it creates (nanosecond zoned datetimes, so runs written one
/// after another order deterministically). The rows are the run read's own
/// columns, so each element is a `GET /v1/runs/{trace}` body.
// Governing: ADR-0004, REQ-003
async fn runs(
    State(app): State<App>,
    Query(query): Query<RunsQuery>,
) -> Result<Json<serde_json::Value>, Error> {
    let limit = runs_limit(query.limit.as_deref())?;
    let rows = read_list(app.store.clone(), &format!("{RUNS_LIST_QUERY} {limit}")).await?;
    let run_list: Vec<serde_json::Value> = rows.iter().map(|row| run_object(row)).collect();
    let count = run_list.len();
    Ok(Json(
        serde_json::json!({ "runs": run_list, "count": count }),
    ))
}

/// The optional `?limit=` on the similar route.
#[derive(Deserialize)]
struct SimilarQuery {
    limit: Option<usize>,
}

/// The candidate count the similar route asks the graph for. Absent is the
/// default; zero would fuse nothing; anything above the cap is brought down
/// to it, so one request cannot ask for the whole graph.
// Governing: ADR-0004
fn similar_limit(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(DEFAULT_SIMILAR_LIMIT)
        .clamp(1, MAX_SIMILAR_LIMIT)
}

/// Runs a read-only query on a blocking task, because Engram's session hands
/// work to its engine threads and blocks the caller for the reply.
async fn read(store: Store, trace: &str, query: &str) -> Result<Vec<Vec<String>>, Error> {
    let trace = trace.to_string();
    let query = query.to_string();
    tokio::time::timeout(
        READ_TIMEOUT,
        tokio::task::spawn_blocking(move || store.run_for_trace(&trace, &query)),
    )
    .await
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(Error::Database)
}

/// Reads one run back: its attributes as a JSON object. An unknown trace is
/// a refusal, not an empty object: the run was asked for and the graph holds
/// none.
async fn run(
    State(app): State<App>,
    Path(trace): Path<String>,
) -> Result<Json<serde_json::Value>, Error> {
    let rows = read(app.store.clone(), &trace, RUN_QUERY).await?;
    let Some(row) = rows.first() else {
        return Err(Error::Search(format!("no run for trace {trace}")));
    };
    Ok(Json(run_object(row)))
}

/// The query that reads one run's spans through the `CONTAINS` edges.
const SPANS_QUERY: &str = "MATCH (r:Run {trace_id: $trace})-[:CONTAINS]->(s:Span)
 RETURN s.trace_id, s.span_id, s.name, s.start_ns, s.end_ns,
        s.telemetry_error, s.parent_span_id";

/// Reads one run's spans back, in start order. An unknown trace is a
/// refusal, like the run read; a known run with no spans yet is an empty
/// list, because a run can exist before its first span lands.
// Governing: ADR-0004, REQ-003
async fn spans(
    State(app): State<App>,
    Path(trace): Path<String>,
) -> Result<Json<serde_json::Value>, Error> {
    let exists = read(
        app.store.clone(),
        &trace,
        "MATCH (r:Run {trace_id: $trace}) RETURN count(r)",
    )
    .await?;
    let count = exists
        .first()
        .and_then(|row| row.first())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or_default();
    if count == 0 {
        return Err(Error::Search(format!("no run for trace {trace}")));
    }
    let mut rows = read(app.store.clone(), &trace, SPANS_QUERY).await?;
    // The timestamps are stored as decimal strings, so the graph's own
    // order is a string order; sort on the parsed number instead.
    rows.sort_by_key(|row| {
        row.get(3)
            .and_then(|cell| cell.parse::<i64>().ok())
            .unwrap_or(i64::MAX)
    });
    let spans: Vec<serde_json::Value> = rows.iter().map(|row| span_object(row)).collect();
    Ok(Json(
        serde_json::json!({ "trace_id": trace, "spans": spans }),
    ))
}

/// Finds the runs nearest one trace, by the graph's own hybrid search: the
/// run's vector through the vector index and its text through the fulltext
/// index, fused by ranked reciprocal fusion, nearest first. An unknown trace
/// and a run without a vector are refusals, not an empty list.
async fn similar(
    State(app): State<App>,
    Path(trace): Path<String>,
    Query(query): Query<SimilarQuery>,
) -> Result<Json<serde_json::Value>, Error> {
    let limit = similar_limit(query.limit);
    let store = app.store.clone();
    let counts = read(
        store.clone(),
        &trace,
        "MATCH (r:Run {trace_id: $trace}) RETURN count(r)",
    )
    .await?;
    let count = counts
        .first()
        .and_then(|row| row.first())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or_default();
    if count == 0 {
        return Err(Error::Search(format!("no run for trace {trace}")));
    }
    let vectorless = read(
        store.clone(),
        &trace,
        "MATCH (r:Run {trace_id: $trace}) WHERE r.embedding IS NULL RETURN count(r)",
    )
    .await?;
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
    let rows = read(
        store,
        &trace,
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
    .await?;
    let runs: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            serde_json::json!({
                "trace_id": row.first(),
                "score": row.get(1),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "runs": runs })))
}

/// Renders one run row as a JSON object, one key per column. An empty cell is
/// a null; the count, token and duration columns become numbers, and
/// `telemetry_error` a boolean, when the graph gives them.
fn run_object(row: &[String]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (index, column) in RUN_COLUMNS.iter().enumerate() {
        let cell = row.get(index).map(String::as_str).unwrap_or("");
        let value = if cell.is_empty() {
            serde_json::Value::Null
        } else {
            match *column {
                "span_count" | "tokens_input" | "tokens_output" | "tokens_total"
                | "duration_ns" => cell.parse::<i64>().map_or_else(
                    |_| serde_json::Value::String(cell.to_string()),
                    serde_json::Value::from,
                ),
                "telemetry_error" => match cell {
                    "true" | "1" => serde_json::Value::Bool(true),
                    "false" | "0" => serde_json::Value::Bool(false),
                    _ => serde_json::Value::String(cell.to_string()),
                },
                _ => serde_json::Value::String(cell.to_string()),
            }
        };
        map.insert((*column).to_string(), value);
    }
    serde_json::Value::Object(map)
}

/// Renders one span row as a JSON object, one key per column. The
/// timestamps stay the decimal strings the graph holds; parsing them is the
/// client's job. A missing telemetry flag is not an error.
fn span_object(row: &[String]) -> serde_json::Value {
    let cell = |index: usize| row.get(index).map(String::as_str).unwrap_or("");
    serde_json::json!({
        "trace_id": cell(0),
        "span_id": cell(1),
        "name": cell(2),
        "start_ns": cell(3),
        "end_ns": cell(4),
        "telemetry_error": matches!(cell(5), "true" | "1"),
        "parent_span_id": cell(6),
    })
}

/// What one embedding pass did, for the response and the log line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Embedding {
    /// Runs that got a vector in this pass.
    pub embedded: u64,
    /// Runs already carrying the vector for their current text.
    pub skipped: u64,
    /// Runs whose embedding failed and are kept without a vector.
    pub failed: u64,
    /// Runs the graph holds without a vector, after the pass.
    pub vectorless: u64,
}

/// Projects traces into the graph on a blocking task, because Engram's
/// session hands work to its engine threads and blocks the caller for the
/// reply. Every wait has a limit.
// Governing: ADR-0004, REQ-003
pub async fn project(
    store: Store,
    traces: Vec<Trace>,
    writer: &str,
    embedder: Option<&Embedder>,
) -> Result<(usize, Writes, Embedding), Error> {
    let n = traces.len();
    let writer_for_write = writer.to_string();
    let store_for_write = store.clone();
    let traces_for_write = traces.clone();
    let writes = tokio::time::timeout(
        WRITE_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let mut written = 0u64;
            let mut duplicates = 0u64;
            for trace in &traces_for_write {
                let result = store_for_write.write_trace(trace, Some(&writer_for_write))?;
                written = written.saturating_add(result.written);
                duplicates = duplicates.saturating_add(result.duplicates);
            }
            Ok::<_, engram::Error>(Writes {
                written,
                duplicates,
            })
        }),
    )
    .await
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(|_| Error::DatabaseTimeout)?
    .map_err(Error::Database)?;
    let embedding = if let Some(embedder) = embedder {
        embed_runs(&store, &traces, embedder).await?
    } else {
        Embedding::default()
    };
    tracing::info!(
        writer = writer,
        traces = n,
        written = writes.written,
        duplicates = writes.duplicates,
        embedded = embedding.embedded,
        skipped = embedding.skipped,
        failed = embedding.failed,
        vectorless = embedding.vectorless,
        "ingested"
    );
    Ok((n, writes, embedding))
}

/// Puts a vector on every run just written, from the run's own text: what
/// the fulltext index covers and the vector describes. A run whose text has
/// not changed since it was last embedded costs no call: the hash of the
/// text guards that. A failing endpoint keeps the run without its vector:
/// the breaker and the client timeout are why the request still answers, and
/// the startup sweep retries it. An empty text sends no input at all: there
/// is nothing to describe.
async fn embed_runs(
    store: &Store,
    traces: &[Trace],
    embedder: &Embedder,
) -> Result<Embedding, Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut session = store.session().map_err(Error::Database)?;
    let mut embedded = 0u64;
    let mut skipped = 0u64;
    let mut failed = 0u64;
    for trace in traces {
        let trace_hex = trace
            .id
            .bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let node = NodeKey {
            label: "Run",
            key: "trace_id",
            value: &trace_hex,
        };
        let state = run_state(&mut session, &trace_hex)?;
        let hash = text_hash(&state.text);
        if !state.vectorless && state.hash.as_deref() == Some(hash.as_str()) {
            // The vector already describes this exact text: no call needed.
            skipped = skipped.saturating_add(1);
            continue;
        }
        if state.text.trim().is_empty() {
            // An empty text describes nothing: the run waits for text
            // before a vector is worth a call.
            skipped = skipped.saturating_add(1);
            continue;
        }
        match embed_and_store(embedder, &mut session, &node, &state.text, now).await {
            Ok(()) => {
                set_embedding_hash(&mut session, &trace_hex, &hash)?;
                embedded = embedded.saturating_add(1);
            }
            Err(error) => {
                failed = failed.saturating_add(1);
                tracing::warn!(
                    error = %error,
                    trace = %trace_hex,
                    "the run is kept without a vector"
                );
            }
        }
    }
    let vectorless = count_vectorless(store)?;
    Ok(Embedding {
        embedded,
        skipped,
        failed,
        vectorless,
    })
}

/// What one run looks like to the embedding pass: its text as the graph
/// holds it, the hash of the text its vector was built from, and whether it
/// carries no vector at all.
struct RunState {
    text: String,
    hash: Option<String>,
    vectorless: bool,
}

/// Reads the run's state in one query: harness, model, span names and error
/// type are folded into `search_text` by `write_trace`; `embedding_hash`
/// records the text the vector was built from; `embedding IS NULL` says
/// whether a vector is there at all.
fn run_state(session: &mut engram::Session, trace_hex: &str) -> Result<RunState, Error> {
    let mut rows = session
        .run(
            "MATCH (r:Run {trace_id: $trace}) \
             RETURN r.search_text, r.embedding_hash, r.embedding IS NULL",
            [("trace", Param::from(trace_hex.to_string()))],
        )
        .map_err(Error::Database)?;
    let mut state = RunState {
        text: String::new(),
        hash: None,
        vectorless: true,
    };
    for row in rows.by_ref() {
        let row = row.map_err(Error::Database)?;
        if let Some(value) = row.str(0) {
            state.text = value.to_string();
        }
        state.hash = row.str(1).map(str::to_string);
        state.vectorless = row.bool(2).unwrap_or(true);
    }
    rows.summary();
    Ok(state)
}

/// The hash of the text a vector was built from: SHA-256, as hex, the same
/// shape the writer digests use. Two runs carry the same hash when their
/// text is identical, which is how a repeat export is recognised.
fn text_hash(text: &str) -> String {
    let hash = Sha256::digest(text.as_bytes());
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Records the hash of the text a run's vector was built from, so a later
/// export of an unchanged run can be recognised and skipped.
fn set_embedding_hash(
    session: &mut engram::Session,
    trace_hex: &str,
    hash: &str,
) -> Result<(), Error> {
    let mut rows = session
        .run(
            "MATCH (r:Run {trace_id: $trace}) SET r.embedding_hash = $hash RETURN count(r)",
            [
                ("trace", Param::from(trace_hex.to_string())),
                ("hash", Param::from(hash.to_string())),
            ],
        )
        .map_err(Error::Database)?;
    for row in rows.by_ref() {
        let _ = row.map_err(Error::Database)?;
    }
    rows.summary();
    Ok(())
}

/// How many runs the graph holds without a vector: the metric the health
/// route and `check-config` report.
pub fn count_vectorless(store: &Store) -> Result<u64, Error> {
    let rows = store
        .query("MATCH (r:Run) WHERE r.embedding IS NULL RETURN count(r)")
        .map_err(Error::Database)?;
    let count = rows
        .first()
        .and_then(|row| row.first())
        .and_then(|cell| cell.parse::<u64>().ok())
        .unwrap_or_default();
    Ok(count)
}

/// What one sweep did, for the log line and the `embed` command.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Sweep {
    /// Runs that got a vector in this sweep.
    pub embedded: u64,
    /// Runs already carrying the vector for their current text.
    pub skipped: u64,
    /// Runs whose embedding failed and are kept without a vector.
    pub failed: u64,
    /// Runs the graph holds without a vector, after the sweep.
    pub vectorless: u64,
}

/// Embeds every run the graph holds without a vector — the retry for a run
/// whose embedding failed while the endpoint was down — and, with `all`,
/// every run at all. Called once at startup and by `lattice embed`.
pub async fn sweep(store: &Store, embedder: &Embedder, all: bool) -> Result<Sweep, Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut session = store.session().map_err(Error::Database)?;
    let statement = if all {
        "MATCH (r:Run) RETURN r.trace_id, r.search_text, r.embedding_hash, r.embedding IS NULL \
         ORDER BY r.trace_id"
    } else {
        "MATCH (r:Run) WHERE r.embedding IS NULL \
         RETURN r.trace_id, r.search_text, r.embedding_hash, r.embedding IS NULL \
         ORDER BY r.trace_id"
    };
    let mut rows = session.run(statement, ()).map_err(Error::Database)?;
    let mut pending: Vec<(String, String, Option<String>, bool)> = Vec::new();
    for row in rows.by_ref() {
        let row = row.map_err(Error::Database)?;
        let trace = row.str(0).map(str::to_string).unwrap_or_default();
        let text = row.str(1).map(str::to_string).unwrap_or_default();
        let hash = row.str(2).map(str::to_string);
        let vectorless = row.bool(3).unwrap_or(true);
        pending.push((trace, text, hash, vectorless));
    }
    rows.summary();
    let mut embedded = 0u64;
    let mut skipped = 0u64;
    let mut failed = 0u64;
    for (trace_hex, text, stored, vectorless) in pending {
        let node = NodeKey {
            label: "Run",
            key: "trace_id",
            value: &trace_hex,
        };
        let hash = text_hash(&text);
        if !vectorless && stored.as_deref() == Some(hash.as_str()) {
            skipped = skipped.saturating_add(1);
            continue;
        }
        if text.trim().is_empty() {
            skipped = skipped.saturating_add(1);
            continue;
        }
        match embed_and_store(embedder, &mut session, &node, &text, now).await {
            Ok(()) => {
                set_embedding_hash(&mut session, &trace_hex, &hash)?;
                embedded = embedded.saturating_add(1);
            }
            Err(error) => {
                failed = failed.saturating_add(1);
                tracing::warn!(
                    error = %error,
                    trace = %trace_hex,
                    "the run is kept without a vector"
                );
            }
        }
    }
    let vectorless = count_vectorless(store)?;
    Ok(Sweep {
        embedded,
        skipped,
        failed,
        vectorless,
    })
}

/// Serves until `signal` resolves, then drains.
///
/// `axum::serve` sets no header timeout, so a client that sends half a
/// request keeps a task and a socket for good. Serve through hyper-util.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: App,
    signal: Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> std::io::Result<()> {
    let stop = app.stop.clone();
    let service = hyper_util::service::TowerToHyperService::new(router(app));
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    let open = hyper_util::server::graceful::GracefulShutdown::new();
    let mut signal = signal;
    loop {
        let stream = tokio::select! {
            () = &mut signal => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    // Usually out of file descriptors. Let some close.
                    tracing::warn!(%error, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let connection =
            http.serve_connection(hyper_util::rt::TokioIo::new(stream), service.clone());
        let connection = open.watch(connection);
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "connection ended");
            }
        });
    }
    drop(listener);
    stop.cancel();
    if tokio::time::timeout(DRAIN, open.shutdown()).await.is_err() {
        tracing::warn!("requests still open at the drain deadline");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_panic_answers_the_envelope() {
        async fn boom() -> &'static str {
            panic!("boom")
        }
        let app = Router::new()
            .route("/", axum::routing::get(boom))
            .layer(CatchPanicLayer::custom(panicked));
        let request = axum::http::Request::get("/")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "internal", "{body}");
    }

    #[test]
    fn the_similar_limit_stays_inside_its_bounds() {
        assert_eq!(similar_limit(None), DEFAULT_SIMILAR_LIMIT);
        assert_eq!(similar_limit(Some(7)), 7);
        // Zero would fuse nothing, and an enormous one is a whole-graph scan.
        assert_eq!(similar_limit(Some(0)), 1);
        assert_eq!(similar_limit(Some(usize::MAX)), MAX_SIMILAR_LIMIT);
    }
}
