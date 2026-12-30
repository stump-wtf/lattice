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
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Extension, FromRequest, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json as AxumJson, Router};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::trace::TraceLayer;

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

/// Everything a request needs, as handles, so no `Arc`.
#[derive(Clone)]
pub struct App {
    pub config: Config,
    pub store: Store,
    /// Cancelled when the server stops.
    pub stop: CancellationToken,
    writers: Arc<[WriterDigest]>,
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
                name: token.name.clone(),
                digest: digest(&token.value),
            })
            .collect::<Vec<_>>()
            .into();
        let embedder = Embedder::from_config(&config.embedding)?.map(Arc::new);
        Ok(Self {
            config,
            store,
            stop: CancellationToken::new(),
            writers,
            embedder,
        })
    }
}

/// One configured token, reduced to its name and a fixed-size digest.
struct WriterDigest {
    name: String,
    digest: [u8; 32],
}

/// The authenticated writer's name, inserted by the middleware.
#[derive(Clone)]
struct WriterName(String);

/// SHA-256 makes every comparison fixed-size, so a wrong token reveals no
/// information about the configured token's length.
fn digest(value: &str) -> [u8; 32] {
    let hash = Sha256::digest(value.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&hash);
    bytes
}

/// Returns the matching writer's name, comparing fixed-size digests in
/// constant time.
// Governing: ADR-0004, REQ-001
fn writer_name(writers: &[WriterDigest], header: Option<&HeaderValue>) -> Option<String> {
    let value = header?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    let presented = digest(token);
    let mut matched = None;
    for writer in writers {
        if bool::from(writer.digest.ct_eq(&presented)) {
            matched = Some(writer.name.clone());
        }
    }
    matched
}

/// Requires a writer token before routing or reading a body. `/healthz` is
/// public for liveness probes.
// Governing: ADR-0004, REQ-001, REQ-003
async fn authenticate(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    if request.uri().path() == "/healthz" {
        return Ok(next.run(request).await);
    }
    let name = writer_name(&app.writers, request.headers().get(AUTHORIZATION))
        .ok_or(Error::Unauthorized)?;
    request.extensions_mut().insert(WriterName(name));
    Ok(next.run(request).await)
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
        response
    }
}

/// The response body for an accepted export.
#[derive(Serialize)]
pub struct Accepted {
    pub traces: usize,
    pub written: u64,
    pub duplicates: u64,
}

/// The router. Public, and takes everything it needs, so tests call it
/// without a socket.
pub fn router(app: App) -> Router {
    Router::new()
        .route("/v1/traces", post(traces))
        .route("/healthz", axum::routing::get(|| async { "ok" }))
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
    Extension(WriterName(writer)): Extension<WriterName>,
    headers: HeaderMap,
    body: Result<axum::body::Bytes, BytesRejection>,
) -> Result<Json<Accepted>, Error> {
    let encoding = encoding(&headers)?;
    let decoded = otel::decode_with_encoding(&body?, encoding, app.config.otel.message_content)?;
    let grouped = otel::group(&decoded, &app.config.eval);
    let (traces, writes) =
        project(app.store.clone(), grouped, &writer, app.embedder.as_deref()).await?;
    Ok(Json(Accepted {
        traces,
        written: writes.written,
        duplicates: writes.duplicates,
    }))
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
) -> Result<(usize, Writes), Error> {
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
    if let Some(embedder) = embedder {
        embed_runs(&store, &traces, embedder).await?;
    }
    tracing::info!(
        writer = writer,
        traces = n,
        written = writes.written,
        duplicates = writes.duplicates,
        "ingested"
    );
    Ok((n, writes))
}

/// Puts a vector on every run just written, from the run's own text: what
/// the fulltext index covers and the vector describes. A failing endpoint
/// keeps the run without its vector: the breaker and the client timeout are
/// why the request still answers, and a run without a vector is searchable
/// by text alone.
async fn embed_runs(store: &Store, traces: &[Trace], embedder: &Embedder) -> Result<(), Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut session = store.session().map_err(Error::Database)?;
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
        let text = run_text(&mut session, &trace_hex)?;
        match embed_and_store(embedder, &mut session, &node, &text, now).await {
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    trace = %trace_hex,
                    "the run is kept without a vector"
                );
            }
        }
    }
    Ok(())
}

/// The run's text as the graph holds it: harness, model, span names and
/// error type, folded by `write_trace`.
fn run_text(session: &mut engram::Session, trace_hex: &str) -> Result<String, Error> {
    let mut rows = session
        .run(
            "MATCH (r:Run {trace_id: $trace}) RETURN r.search_text",
            [("trace", Param::from(trace_hex.to_string()))],
        )
        .map_err(Error::Database)?;
    let mut text = String::new();
    for row in rows.by_ref() {
        let row = row.map_err(Error::Database)?;
        if let Some(value) = row.str(0) {
            text = value.to_string();
        }
    }
    rows.summary();
    Ok(text)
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
}
