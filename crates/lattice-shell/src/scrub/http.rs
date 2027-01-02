//! The `http` adapter: the one-call scrubber protocol (ADR-0010). Any domain
//! model can sit behind a small shim that speaks it.
//!
//! `POST <endpoint>` with `{"text": ..., "context": {"namespace", "source",
//! "destination"}}`, answered by `{"findings": [{"start", "end", "category",
//! "confidence"}]}` with byte offsets into the text, or by
//! `{"unavailable": "<reason>"}`. A refusal, a timeout, an unreachable
//! service or an answer that does not parse is `unavailable` too: nothing is
//! ever served because a scrubber was down.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40.
use serde::{Deserialize, Serialize};

use super::{Answer, BoxFuture, Context, Finding, Scrubber};

/// A scrubber behind the one-call protocol.
// Governing: ADR-0010 (the `http` protocol is one call)
pub struct Http {
    client: reqwest::Client,
    endpoint: String,
}

impl Http {
    pub fn new(client: reqwest::Client, endpoint: String) -> Self {
        Self { client, endpoint }
    }
}

#[derive(Serialize)]
struct Request<'a> {
    text: &'a str,
    context: &'a Context,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    #[serde(default)]
    findings: Option<Vec<Found>>,
    #[serde(default)]
    unavailable: Option<String>,
}

#[derive(Deserialize)]
struct Found {
    start: usize,
    end: usize,
    category: String,
    #[serde(default)]
    confidence: f64,
}

impl Scrubber for Http {
    fn scrub<'a>(&'a self, text: &'a str, context: &'a Context) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let sent = self
                .client
                .post(&self.endpoint)
                .json(&Request { text, context })
                .send()
                .await;
            let response = match sent {
                Ok(response) => response,
                Err(error) if error.is_timeout() => {
                    return Answer::Unavailable("timed out".to_string());
                }
                Err(_) => return Answer::Unavailable("unreachable".to_string()),
            };
            if !response.status().is_success() {
                return Answer::Unavailable(format!("answered {}", response.status().as_u16()));
            }
            match response.json::<Response>().await {
                Ok(Response {
                    unavailable: Some(reason),
                    ..
                }) => Answer::Unavailable(reason),
                Ok(Response {
                    findings: Some(found),
                    unavailable: None,
                }) => Answer::Findings(
                    found
                        .into_iter()
                        .map(|found| Finding {
                            start: found.start,
                            end: found.end,
                            category: found.category,
                            confidence: found.confidence,
                            scrubber: String::new(),
                        })
                        .collect(),
                ),
                Ok(_) | Err(_) => Answer::Unavailable("the answer did not parse".to_string()),
            }
        })
    }
}
