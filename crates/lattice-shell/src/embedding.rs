//! The embedding provider: an HTTP client for an OpenAI-shaped
//! `/embeddings` route, the endpoint LiteLLM fronts every model with, and
//! the write that puts the vector on a node.
//!
//! The pinned `engram` (v0.3.1) lets no library install an embedder:
//! `Graph::set_embedder` sits on the private `engram_graph::Graph`, which
//! `Database` does not expose. So the call to the model is made here, and
//! the vector is written through the openCypher procedure
//! `db.create.setNodeVectorProperty`, which stores a `VECTOR<FLOAT32>` as an
//! ordinary property that a vector index can see. The engine stays
//! in-process; only the request to the embedding model leaves it.
//!
//! The text embedded is run metadata only (model, harness, span names, error
//! type), never content.
//!
//! @joestump 12/28/2026 - Added with issue #6: the provider behind LiteLLM,
//!   a timeout and a breaker, so an endpoint that is down never hangs ingest.
use std::sync::Mutex;
use std::time::Duration;

use engram::{Param, Session};
use serde::Deserialize;

use crate::config::Embedding;

/// Failures in a row that open the breaker.
pub const BREAKER_THRESHOLD: u32 = 3;
/// How long the breaker stays open before it lets one call through.
pub const BREAKER_WINDOW: Duration = Duration::from_secs(30);
/// The vector property `embed_and_store` writes.
pub const VECTOR_PROPERTY: &str = "embedding";

/// A call that failed. The API key is never part of it.
#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    /// The breaker is open: the endpoint failed `BREAKER_THRESHOLD` times
    /// in a row inside the last `BREAKER_WINDOW`.
    #[error("the embedding endpoint is not answering, the breaker is open")]
    BreakerOpen,
    /// The request could not be made or answered within the timeout.
    #[error("the embedding endpoint could not be reached: {0}")]
    Transport(String),
    /// The endpoint accepted the request and never answered.
    #[error("the embedding endpoint did not answer within the configured timeout")]
    Timeout,
    /// The endpoint answered with a status that is not success.
    #[error("the embedding endpoint answered {status}")]
    Status {
        /// The HTTP status code.
        status: u16,
    },
    /// The answer was not an OpenAI-shaped embedding response, or did not
    /// carry one vector per input.
    #[error("the embedding endpoint answered a body that is not usable: {0}")]
    Body(String),
    /// The label or property key naming the node is not an identifier, so
    /// it cannot go into a statement.
    #[error("`{0}` is not a plain identifier")]
    Identifier(String),
    /// No node matched.
    #[error("no node matched {0}")]
    NoNode(String),
    /// The embedding settings cannot be used: a zero timeout, or an HTTP
    /// client that could not be built.
    #[error("the embedding configuration is not usable: {0}")]
    Config(String),
    /// The graph refused the write.
    #[error("the graph refused the vector: {0}")]
    Graph(String),
    /// More than one node carries the key, so none of them was written to.
    #[error("{0} names more than one node, none was written")]
    AmbiguousNode(String),
}

impl From<reqwest::Error> for EmbedError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(error.without_url().to_string())
        }
    }
}

impl From<engram::Error> for EmbedError {
    fn from(error: engram::Error) -> Self {
        Self::Graph(error.to_string())
    }
}

/// Counts failures in a row and remembers when the breaker opened. Time is
/// passed in as a `Duration` from any fixed epoch, so a test moves the clock
/// instead of sleeping.
#[derive(Debug, Default)]
pub struct Breaker {
    failures: u32,
    opened_at: Option<Duration>,
}

impl Breaker {
    /// Whether a call may go out at `now`. A call that opens the breaker
    /// on its own failure has already gone out, so the check comes first.
    pub fn check(&self, now: Duration) -> Result<(), EmbedError> {
        match self.opened_at {
            Some(opened) if now.saturating_sub(opened) < BREAKER_WINDOW => {
                Err(EmbedError::BreakerOpen)
            }
            _ => Ok(()),
        }
    }

    /// A call answered.
    pub fn record_success(&mut self) {
        self.failures = 0;
        self.opened_at = None;
    }

    /// A call failed. The third in a row opens the breaker at `now`.
    pub fn record_failure(&mut self, now: Duration) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= BREAKER_THRESHOLD {
            self.opened_at = Some(now);
        }
    }

    /// The failures counted in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }
}

/// The client for one embedding endpoint.
pub struct Embedder {
    http: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
    breaker: Mutex<Breaker>,
}

/// The request body, as OpenAI spells it and LiteLLM passes it on.
#[derive(serde::Serialize)]
struct Request<'a> {
    model: &'a str,
    input: &'a [String],
}

/// The response, reduced to the two fields that are read.
#[derive(Deserialize)]
struct Response {
    data: Vec<Datum>,
}

#[derive(Deserialize)]
struct Datum {
    index: usize,
    embedding: Vec<f32>,
}

impl Embedder {
    /// The embedder the configuration asks for, or `None` when the feature
    /// is off: no endpoint is set, so nothing embeds and startup goes on.
    pub fn from_config(config: &Embedding) -> Result<Option<Self>, EmbedError> {
        let Some(endpoint) = config.endpoint.as_deref() else {
            return Ok(None);
        };
        let Some(model) = config.model.as_deref() else {
            tracing::warn!(
                endpoint = endpoint,
                "the embedding endpoint is set without a model, nothing embeds"
            );
            return Ok(None);
        };
        if config.timeout_seconds == 0 {
            return Err(EmbedError::Config(
                "timeout_seconds must be above zero".to_string(),
            ));
        }
        let endpoint = endpoint.trim_end_matches('/');
        let timeout = Duration::from_secs(config.timeout_seconds);
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|error| EmbedError::Config(error.without_url().to_string()))?;
        Ok(Some(Self {
            http,
            url: format!("{endpoint}/embeddings"),
            model: model.to_string(),
            api_key: config.api_key.clone(),
            breaker: Mutex::new(Breaker::default()),
        }))
    }

    /// Embeds `texts` in one request and returns one vector per text, in
    /// input order whatever order the endpoint lists them in.
    pub async fn embed(
        &self,
        texts: &[String],
        now: Duration,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .check(now)?;

        let mut request = self.http.post(&self.url).json(&Request {
            model: &self.model,
            input: texts,
        });
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let outcome = match request.send().await {
            Ok(answer) if answer.status().is_success() => match answer.json::<Response>().await {
                Ok(body) => order(body, texts.len()),
                Err(error) => Err(EmbedError::Body(error.without_url().to_string())),
            },
            Ok(answer) => Err(EmbedError::Status {
                status: answer.status().as_u16(),
            }),
            Err(error) => Err(error.into()),
        };
        let mut breaker = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &outcome {
            Ok(_) => breaker.record_success(),
            Err(_) => breaker.record_failure(now),
        }
        outcome
    }

    /// The failures the breaker has counted in a row.
    pub fn failures(&self) -> u32 {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failures()
    }

    /// Whether a call may go out at `now`.
    pub fn accepts_at(&self, now: Duration) -> bool {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .check(now)
            .is_ok()
    }
}

/// Puts the vectors in input order and refuses a count that does not match,
/// an empty or ragged vector, and a value that is not a finite number.
fn order(body: Response, inputs: usize) -> Result<Vec<Vec<f32>>, EmbedError> {
    if body.data.len() != inputs {
        return Err(EmbedError::Body(format!(
            "{} vectors for {} inputs",
            body.data.len(),
            inputs
        )));
    }
    let mut vectors: Vec<Option<Vec<f32>>> = (0..inputs).map(|_| None).collect();
    for datum in body.data {
        match vectors.get_mut(datum.index) {
            Some(slot @ None) => *slot = Some(datum.embedding),
            _ => {
                return Err(EmbedError::Body(format!(
                    "index {} named twice or past the end",
                    datum.index
                )));
            }
        }
    }
    let vectors = vectors
        .into_iter()
        .map(|slot| slot.ok_or_else(|| EmbedError::Body("a vector is missing".to_string())))
        .collect::<Result<Vec<Vec<f32>>, EmbedError>>()?;
    checked(vectors)
}

fn checked(vectors: Vec<Vec<f32>>) -> Result<Vec<Vec<f32>>, EmbedError> {
    let Some(first) = vectors.first() else {
        return Ok(vectors);
    };
    for (index, vector) in vectors.iter().enumerate() {
        if vector.is_empty() {
            return Err(EmbedError::Body(format!("vector {index} is empty")));
        }
        if vector.len() != first.len() {
            return Err(EmbedError::Body(format!(
                "vector {index} has {} values where the first has {}",
                vector.len(),
                first.len()
            )));
        }
        if !vector.iter().all(|value| value.is_finite()) {
            return Err(EmbedError::Body(format!(
                "vector {index} holds a value that is not a number"
            )));
        }
    }
    Ok(vectors)
}

/// Whether `part` can go into a Cypher statement unquoted.
fn is_identifier(part: &str) -> bool {
    let mut chars = part.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The node a vector is written to: the one with `label` whose property
/// `key` holds `value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeKey<'a> {
    /// The node label, as the schema spells it.
    pub label: &'a str,
    /// The property that identifies the node.
    pub key: &'a str,
    /// The node's value for that property.
    pub value: &'a str,
}

/// Embeds `text` and writes the vector as the property
/// `VECTOR_PROPERTY` on the one node `node` names. The label and the key
/// go into the statement, so each must be a plain identifier; the value and
/// the vector are parameters. A failure returns before anything is written:
/// the caller keeps the run without a vector.
pub async fn embed_and_store(
    embedder: &Embedder,
    session: &mut Session,
    node: &NodeKey<'_>,
    text: &str,
    now: Duration,
) -> Result<(), EmbedError> {
    for part in [node.label, node.key] {
        if !is_identifier(part) {
            return Err(EmbedError::Identifier(part.to_string()));
        }
    }
    let vectors = embedder.embed(&[text.to_string()], now).await?;
    let vector = vectors
        .into_iter()
        .next()
        .ok_or_else(|| EmbedError::Body("no vector came back".to_string()))?;
    let name = format!("{}.{} = {}", node.label, node.key, node.value);
    let lookup = format!(
        "MATCH (n:{label} {{{key}: $value}}) RETURN count(n)",
        label = node.label,
        key = node.key,
    );
    let mut rows = session.run(&lookup, [("value", Param::from(node.value.to_string()))])?;
    let mut matched: Vec<String> = Vec::new();
    for row in rows.by_ref() {
        if let Some(value) = row?.get(0) {
            matched.push(value.to_string());
        }
    }
    rows.summary();
    match matched.as_slice() {
        [count] if count == "1" => {}
        [count] if count == "0" => return Err(EmbedError::NoNode(name)),
        _ => return Err(EmbedError::AmbiguousNode(name)),
    }
    let statement = format!(
        "MATCH (n:{label} {{{key}: $value}}) WITH n \
         CALL db.create.setNodeVectorProperty(n, '{VECTOR_PROPERTY}', $vector) RETURN count(n)",
        label = node.label,
        key = node.key,
    );
    let mut rows = session.run(
        &statement,
        [
            ("value", Param::from(node.value.to_string())),
            ("vector", Param::Vector(vector)),
        ],
    )?;
    let mut written: Vec<String> = Vec::new();
    for row in rows.by_ref() {
        if let Some(value) = row?.get(0) {
            written.push(value.to_string());
        }
    }
    rows.summary();
    match written.as_slice() {
        [count] if count == "1" => Ok(()),
        _ => Err(EmbedError::Graph(format!("{name} was not written"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex as AsyncMutex;

    /// What one listener saw.
    #[derive(Debug, Clone)]
    struct Seen {
        path: String,
        authorization: Option<String>,
        body: serde_json::Value,
    }

    /// A local endpoint. Each input gets the vector `[its index, 0, 0]`,
    /// listed in the reverse of input order. `status` is what it answers.
    async fn listener(status: u16) -> (String, Arc<AsyncMutex<Vec<Seen>>>) {
        listener_with(Arc::new(AtomicU16::new(status))).await
    }

    /// Answers each request with the status the shared cell holds then.
    async fn listener_with(status: Arc<AtomicU16>) -> (String, Arc<AsyncMutex<Vec<Seen>>>) {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let seen = Arc::new(AsyncMutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                let log = Arc::clone(&log);
                let status = Arc::clone(&status);
                tokio::spawn(async move {
                    let mut bytes = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let (head_end, length) = loop {
                        if let Some(at) = find(&bytes, b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&bytes[..at]).to_string();
                            let length = head
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            break (at.saturating_add(4), length);
                        }
                        let read = match stream.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => read,
                        };
                        bytes.extend_from_slice(&buffer[..read]);
                    };
                    while bytes.len() < head_end.saturating_add(length) {
                        let read = match stream.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => read,
                        };
                        bytes.extend_from_slice(&buffer[..read]);
                    }
                    let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default();
                    let authorization = head.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_string())
                    });
                    let body: serde_json::Value = serde_json::from_slice(&bytes[head_end..])
                        .unwrap_or(serde_json::Value::Null);
                    let inputs = body["input"].as_array().map(|xs| xs.len()).unwrap_or(0);
                    log.lock().await.push(Seen {
                        path: path.to_string(),
                        authorization,
                        body,
                    });
                    let data: Vec<serde_json::Value> = (0..inputs)
                        .rev()
                        .map(|index| json!({"index": index, "embedding": [index as f32, 0.0, 0.0]}))
                        .collect();
                    let text = json!({"data": data}).to_string();
                    let status = status.load(Ordering::SeqCst);
                    let reason = if status == 200 { "OK" } else { "Down" };
                    let answer = format!(
                        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (url, seen)
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn config(endpoint: String, key: Option<&str>) -> Embedding {
        Embedding {
            endpoint: Some(endpoint),
            model: Some("embed-test".to_string()),
            api_key: key.map(str::to_string),
            timeout_seconds: 2,
        }
    }

    fn now() -> Duration {
        Duration::from_secs(1_000)
    }

    /// Binds and releases a port, so connections to it are refused.
    /// Accepts and holds the connection open without ever answering.
    async fn stalled_listener() -> String {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = server.accept().await {
                held.push(stream);
            }
        });
        url
    }

    /// The embedder for a complete configuration.
    fn an_embedder(config: &Embedding) -> Embedder {
        Embedder::from_config(config).unwrap().unwrap()
    }

    async fn dead_port() -> String {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/v1", server.local_addr().unwrap())
    }

    #[test]
    fn an_unset_endpoint_leaves_the_feature_off() {
        assert!(matches!(
            Embedder::from_config(&Embedding::default()),
            Ok(None)
        ));
        let config = Embedding {
            endpoint: Some("http://127.0.0.1:1/v1".to_string()),
            ..Embedding::default()
        };
        assert!(
            matches!(Embedder::from_config(&config), Ok(None)),
            "no model, off"
        );
    }

    #[test]
    fn a_zero_timeout_is_refused() {
        let config = Embedding {
            timeout_seconds: 0,
            ..config("http://127.0.0.1:1/v1".to_string(), None)
        };
        assert!(
            matches!(Embedder::from_config(&config), Err(EmbedError::Config(_))),
            "every call would time out at once"
        );
    }

    #[tokio::test]
    async fn the_request_is_openai_shaped_and_carries_the_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(url, Some("secret-token")));
        let texts = vec!["model a".to_string(), "harness b".to_string()];
        let vectors = embedder.embed(&texts, now()).await?;
        assert_eq!(vectors, vec![vec![0.0, 0.0, 0.0], vec![1.0, 0.0, 0.0]]);
        let seen = seen.lock().await;
        let request = seen.first().unwrap();
        assert_eq!(request.path, "/v1/embeddings");
        assert_eq!(request.body["model"], "embed-test");
        assert_eq!(request.body["input"], json!(["model a", "harness b"]));
        assert_eq!(
            request.authorization.as_deref(),
            Some("Bearer secret-token")
        );
        assert_eq!(embedder.failures(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn no_key_sends_no_authorization_header() -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(url, None));
        embedder.embed(&["model a".to_string()], now()).await?;
        assert_eq!(seen.lock().await.first().unwrap().authorization, None);
        Ok(())
    }

    #[tokio::test]
    async fn a_trailing_slash_in_the_endpoint_is_tolerated()
    -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(format!("{url}/"), None));
        embedder.embed(&["a".to_string()], now()).await?;
        assert_eq!(seen.lock().await.first().unwrap().path, "/v1/embeddings");
        Ok(())
    }

    #[tokio::test]
    async fn the_breaker_opens_after_three_failures_and_calls_no_endpoint()
    -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(500).await;
        let embedder = an_embedder(&config(url, None));
        let text = ["a".to_string()];
        for _ in 0..3 {
            let error = embedder.embed(&text, now()).await.unwrap_err();
            assert!(
                matches!(error, EmbedError::Status { status: 500 }),
                "{error:?}"
            );
        }
        assert_eq!(
            seen.lock().await.len(),
            3,
            "each failure reached the endpoint"
        );
        let error = embedder.embed(&text, now()).await.unwrap_err();
        assert!(matches!(error, EmbedError::BreakerOpen), "{error:?}");
        assert_eq!(seen.lock().await.len(), 3, "the open breaker made no call");
        Ok(())
    }

    #[tokio::test]
    async fn the_breaker_closes_after_its_window() -> Result<(), Box<dyn std::error::Error>> {
        let status = Arc::new(AtomicU16::new(500));
        let (url, seen) = listener_with(Arc::clone(&status)).await;
        let embedder = an_embedder(&config(url, None));
        let text = ["a".to_string()];
        for _ in 0..2 {
            let _ = embedder.embed(&text, now()).await;
        }
        status.store(200, Ordering::SeqCst);
        embedder.embed(&text, now()).await?;
        assert_eq!(embedder.failures(), 0, "a success reset the count");
        status.store(500, Ordering::SeqCst);
        for _ in 0..BREAKER_THRESHOLD {
            assert!(embedder.accepts_at(now()));
            let _ = embedder.embed(&text, now()).await;
        }
        assert_eq!(seen.lock().await.len(), 6, "each call reached the endpoint");
        assert!(
            !embedder.accepts_at(now()),
            "three failures in a row opened it"
        );
        assert!(
            embedder.accepts_at(now() + BREAKER_WINDOW),
            "it closed after the window"
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_is_a_transport_failure() {
        let url = dead_port().await;
        let embedder = an_embedder(&config(url, None));
        let error = embedder.embed(&["a".to_string()], now()).await.unwrap_err();
        assert!(matches!(error, EmbedError::Transport(_)), "{error:?}");
        assert_eq!(embedder.failures(), 1);
    }

    #[tokio::test]
    async fn the_vector_is_written_on_the_matching_node() -> Result<(), Box<dyn std::error::Error>>
    {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(url, None));
        let store = engram::Database::open(engram::Options::in_memory())?;
        let mut session = store.session()?;
        session
            .run(
                "UNWIND range(0, 2) AS i CREATE (:EmbedDoc {name: 'doc' + toString(i)})",
                (),
            )?
            .summary();
        embed_and_store(
            &embedder,
            &mut session,
            &NodeKey {
                label: "EmbedDoc",
                key: "name",
                value: "doc2",
            },
            "model a\nharness b",
            now(),
        )
        .await?;
        assert_eq!(
            seen.lock().await.first().unwrap().body["input"],
            json!(["model a\nharness b"])
        );

        let mut rows = session.run("MATCH (n:EmbedDoc {name: 'doc2'}) RETURN n.embedding", ())?;
        let mut found = 0;
        for row in rows.by_ref() {
            let row = row?;
            found += 1;
            match row.get(0) {
                Some(value) => {
                    let vector = match value {
                        engram::ValueRef::Vector(vector) => Some(vector.to_f64()),
                        _ => None,
                    };
                    assert_eq!(vector, Some(vec![0.0f64, 0.0, 0.0]));
                }
                None => panic!("no vector came back"),
            }
        }
        assert_eq!(found, 1);
        let mut others = session.run(
            "MATCH (n:EmbedDoc) WHERE n.name <> 'doc2' AND n.embedding IS NOT NULL RETURN count(n)",
            (),
        )?;
        let mut answered = 0;
        for row in others.by_ref() {
            let row = row?;
            assert_eq!(
                row.get(0).map(|value| value.to_string()).as_deref(),
                Some("0")
            );
            answered += 1;
        }
        assert_eq!(answered, 1);
        store.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn two_matching_nodes_leave_both_unwritten() -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(url, None));
        let store = engram::Database::open(engram::Options::in_memory())?;
        let mut session = store.session()?;
        session
            .run(
                "CREATE (:EmbedDoc {name: 'twin'}), (:EmbedDoc {name: 'twin'})",
                (),
            )?
            .summary();
        let error = embed_and_store(
            &embedder,
            &mut session,
            &NodeKey {
                label: "EmbedDoc",
                key: "name",
                value: "twin",
            },
            "a",
            now(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, EmbedError::AmbiguousNode(_)), "{error:?}");
        assert_eq!(seen.lock().await.len(), 1, "one embedding was requested");
        let mut rows = session.run(
            "MATCH (n:EmbedDoc {name: 'twin'}) WHERE n.embedding IS NOT NULL RETURN count(n)",
            (),
        )?;
        let mut answered = 0;
        for row in rows.by_ref() {
            let row = row?;
            assert_eq!(
                row.get(0).map(|value| value.to_string()).as_deref(),
                Some("0")
            );
            answered += 1;
        }
        assert_eq!(answered, 1);
        store.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_node_writes_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let (url, _seen) = listener(200).await;
        let embedder = an_embedder(&config(url, None));
        let store = engram::Database::open(engram::Options::in_memory())?;
        let mut session = store.session()?;
        let error = embed_and_store(
            &embedder,
            &mut session,
            &NodeKey {
                label: "EmbedDoc",
                key: "name",
                value: "nobody",
            },
            "a",
            now(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, EmbedError::NoNode(_)), "{error:?}");
        store.close()?;
        Ok(())
    }

    #[test]
    fn identifiers_start_with_a_letter_or_underscore_and_stay_plain() {
        for good in ["Run", "_run", "trace_id", "a1"] {
            assert!(is_identifier(good), "{good}");
        }
        for bad in ["", "1run", "`Run`", "rún", "run-name", "run name", "Run`"] {
            assert!(!is_identifier(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_bad_identifier_is_refused_before_any_call_goes_out()
    -> Result<(), Box<dyn std::error::Error>> {
        let (url, seen) = listener(200).await;
        let embedder = an_embedder(&config(url, None));
        let store = engram::Database::open(engram::Options::in_memory())?;
        let mut session = store.session()?;
        let error = embed_and_store(
            &embedder,
            &mut session,
            &NodeKey {
                label: "`Run`",
                key: "trace_id",
                value: "x",
            },
            "a",
            now(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, EmbedError::Identifier(_)), "{error:?}");
        assert!(seen.lock().await.is_empty(), "no request went out");
        store.close()?;
        Ok(())
    }

    #[test]
    fn a_response_with_the_wrong_count_is_refused() {
        let body = Response {
            data: vec![Datum {
                index: 0,
                embedding: vec![1.0],
            }],
        };
        assert!(matches!(order(body, 2), Err(EmbedError::Body(_))));
    }

    fn body(vectors: &[&[f32]]) -> Response {
        Response {
            data: vectors
                .iter()
                .enumerate()
                .map(|(index, embedding)| Datum {
                    index,
                    embedding: embedding.to_vec(),
                })
                .collect(),
        }
    }

    #[test]
    fn empty_ragged_and_non_finite_vectors_are_refused() {
        let one = [1.0f32, 0.0];
        for bad in [
            body(&[&one, &[]]),
            body(&[&one, &[1.0]]),
            body(&[&[f32::NAN, 0.0], &one]),
            body(&[&[f32::INFINITY, 0.0], &one]),
        ] {
            assert!(matches!(order(bad, 2), Err(EmbedError::Body(_))));
        }
        let good = order(body(&[&one, &[0.0, 1.0]]), 2).unwrap();
        assert_eq!(good, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    }

    #[tokio::test]
    async fn an_endpoint_that_never_answers_times_out() {
        let url = stalled_listener().await;
        let config = Embedding {
            timeout_seconds: 1,
            ..config(url, None)
        };
        let embedder = an_embedder(&config);
        let error = embedder.embed(&["a".to_string()], now()).await.unwrap_err();
        assert!(matches!(error, EmbedError::Timeout), "{error:?}");
        assert_eq!(embedder.failures(), 1);
    }
}
