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
//! @joestump 12/29/2026 - Content-Type selects JSON or protobuf decoding;
//!   both share the policy and projection, and other media types get 415.
use std::time::Duration;

use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, State};
use axum::http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json as AxumJson, Router};
use serde::Serialize;
use std::pin::Pin;

use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::error::{Code, Error};
use crate::otel::{self, Trace};
use crate::store::{Store, Writes};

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
        (
            StatusCode::from_u16(code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            AxumJson(body),
        )
            .into_response()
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
    headers: HeaderMap,
    body: Result<axum::body::Bytes, BytesRejection>,
) -> Result<Json<Accepted>, Error> {
    let encoding = encoding(&headers)?;
    let decoded = otel::decode_with_encoding(&body?, encoding, app.config.otel.message_content)?;
    let grouped = otel::group(&decoded, &app.config.eval);
    let (traces, writes) = project(app.store.clone(), grouped).await?;
    Ok(Json(Accepted {
        traces,
        written: writes.written,
        duplicates: writes.duplicates,
    }))
}

/// Projects traces into the graph on a blocking task, because Engram's
/// session hands work to its engine threads and blocks the caller for the
/// reply. Every wait has a limit.
pub async fn project(store: Store, traces: Vec<Trace>) -> Result<(usize, Writes), Error> {
    let n = traces.len();
    let writes = tokio::time::timeout(
        WRITE_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let mut written = 0u64;
            let mut duplicates = 0u64;
            for trace in &traces {
                let result = store.write_trace(trace)?;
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
    tracing::info!(
        traces = n,
        written = writes.written,
        duplicates = writes.duplicates,
        "ingested"
    );
    Ok((n, writes))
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
