//! Integration tests, through the front door: the router, the socket, the
//! database on disk, and the built binary.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Routes now go through `router(app).oneshot`
//!   with one table per route, the server tests use a real listener on
//!   port 0 with a deadline, and the commands run the built binary with
//!   none of the developer's own settings.
//! @joestump 12/29/2026 - The test app carries a writer token, and helpers
//!   build apps with zero, one or many tokens.
//! @joestump 12/29/2026 - Added the protobuf surface: encoding parity,
//!   shared policy, projection and refusal cases.
//! @joestump 01/01/2027 - Added the scopes surface (issue #39): default
//!   scopes, 403 against 401, and the namespace rule through the binary.
// `clippy.toml` allows these inside a `#[test]`, which leaves out the helpers.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
mod cli;
mod gates;
mod hook;
mod http;
mod ingest;
mod parse;
mod protobuf;
mod scopes;

mod common {
    use std::time::Duration;

    use lattice_shell::config::{Config, WriterToken};
    use lattice_shell::http::App;
    use lattice_shell::store::Store;
    use tokio_util::sync::CancellationToken;

    /// The writer name and token the default test app accepts.
    pub const WRITER: &str = "test-writer";
    pub const TOKEN: &str = "test-writer-token";
    /// The reader token the read routes accept, distinct from `TOKEN`.
    pub const READER_TOKEN: &str = "test-reader-token";

    /// An `App` over an in-memory database and one writer token.
    pub fn app() -> App {
        app_with_tokens(&[(WRITER, TOKEN)])
    }

    /// An `App` with no writer token. Only loopback startup may use it, and
    /// every route except `/healthz` still refuses writes.
    pub fn app_without_tokens() -> App {
        app_with_tokens(&[])
    }

    /// An `App` with the given named writer tokens.
    pub fn app_with_tokens(tokens: &[(&str, &str)]) -> App {
        let mut config = Config::default();
        config.auth.writer_tokens = tokens
            .iter()
            .map(|(name, value)| WriterToken {
                name: (*name).to_string(),
                value: (*value).to_string(),
                scopes: None,
                namespace: None,
            })
            .collect();
        App::new(config, Store::open(None).unwrap()).unwrap()
    }

    /// An `App` with one writer token and the reader token, so the write and
    /// read paths can be exercised against the same app.
    pub fn app_with_reader() -> App {
        let mut config = Config::default();
        config.auth.writer_tokens = vec![WriterToken {
            name: WRITER.to_string(),
            value: TOKEN.to_string(),
            scopes: None,
            namespace: None,
        }];
        config.auth.reader_token = Some(READER_TOKEN.to_string());
        App::new(config, Store::open(None).unwrap()).unwrap()
    }

    /// An `App` with the given message-content policy.
    pub fn app_with_message_content(policy: lattice_shell::config::MessageContent) -> App {
        let mut app = app();
        app.config.otel.message_content = policy;
        app
    }

    /// An `App` whose embedding endpoint is `endpoint`, served by the model
    /// `embed-test`, with a two-second call timeout.
    pub fn app_with_embedding(endpoint: &str) -> App {
        let mut config = Config::default();
        config.auth.writer_tokens = vec![WriterToken {
            name: WRITER.to_string(),
            value: TOKEN.to_string(),
            scopes: None,
            namespace: None,
        }];
        config.embedding.endpoint = Some(endpoint.to_string());
        config.embedding.model = Some("embed-test".to_string());
        config.embedding.timeout_seconds = 2;
        App::new(config, Store::open(None).unwrap()).unwrap()
    }

    /// A two-span trace whose root carries the three run markers.
    pub fn export(outcome: &str) -> Vec<u8> {
        format!(
            r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
                {{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900","attributes":[{{"key":"lattice.eval.agent","value":{{"stringValue":"crush"}}}},{{"key":"lattice.eval.run_id","value":{{"stringValue":"run-1"}}}},{{"key":"lattice.eval.task_outcome","value":{{"stringValue":"{outcome}"}}}}]}},
                {{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{{"key":"error.type","value":{{"stringValue":"TimeoutError"}}}}]}}
            ]}}]}}]}}"#
        )
        .into_bytes()
    }

    /// A running server: its address, and a handle that stops it and
    /// joins it. Binds port 0 and runs the production `serve`.
    pub struct Server {
        pub addr: std::net::SocketAddr,
        stop: CancellationToken,
        handle: tokio::task::JoinHandle<()>,
    }

    pub async fn start() -> Server {
        start_with(app()).await
    }

    /// A running server over a given `App`. Binds port 0 and runs the
    /// production `serve`.
    pub async fn start_with(app: App) -> Server {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let signal_stop = stop.clone();
        let handle = tokio::spawn(async move {
            let signal = async move { signal_stop.cancelled().await };
            let _ = lattice_shell::http::serve(listener, app, Box::pin(signal)).await;
        });
        Server { addr, stop, handle }
    }

    impl Server {
        /// Stops the server and waits for `serve` to return within the
        /// drain deadline, so a connection that outlives the signal fails
        /// the test instead of leaking.
        pub async fn stop(self) {
            self.stop.cancel();
            tokio::time::timeout(Duration::from_secs(5), self.handle)
                .await
                .expect("serve returns after the signal")
                .unwrap();
        }
    }

    /// Reads with a deadline, so a bug fails the test instead of hanging.
    pub async fn with_deadline<T>(read: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("in time")
    }
}
