//! The `presidio` adapter: a Presidio analyzer over REST. Analyzer only:
//! Presidio says where personal data is, and Lattice does the redacting.
//!
//! `POST <endpoint>/analyze` with `{"text", "language"}` answers a list of
//! `{"entity_type", "start", "end", "score"}`. Presidio counts characters,
//! not bytes, so the offsets are converted before they become findings.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40.
//! @review-agent 01/02/2027 - Review of #52: `{endpoint}/analyze` was built
//!   as a string, so an endpoint with a query key, the one place a hosted
//!   scrubber's credential can sit, put `/analyze` inside the key and sent
//!   the request to the wrong path. `/analyze` is now appended to the URL's
//!   path, and the query stays a query.
use serde::{Deserialize, Serialize};

use super::{Answer, BoxFuture, Context, Finding, Scrubber};

/// The language Presidio's recognizers are asked to use.
const LANGUAGE: &str = "en";

/// A Presidio analyzer.
// Governing: ADR-0010 (`presidio`: analyzer only, Lattice does the redacting)
pub struct Presidio {
    client: reqwest::Client,
    endpoint: String,
}

impl Presidio {
    pub fn new(client: reqwest::Client, endpoint: String) -> Self {
        Self { client, endpoint }
    }
}

#[derive(Serialize)]
struct Request<'a> {
    text: &'a str,
    language: &'a str,
}

#[derive(Deserialize)]
struct Found {
    entity_type: String,
    start: usize,
    end: usize,
    #[serde(default)]
    score: f64,
}

impl Scrubber for Presidio {
    fn scrub<'a>(&'a self, text: &'a str, _context: &'a Context) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let Some(target) = analyze_url(&self.endpoint) else {
                return Answer::Unavailable("the endpoint is not a URL".to_string());
            };
            let sent = self
                .client
                .post(target)
                .json(&Request {
                    text,
                    language: LANGUAGE,
                })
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
            let Ok(found) = response.json::<Vec<Found>>().await else {
                return Answer::Unavailable("the answer did not parse".to_string());
            };
            let bytes = byte_offsets(text);
            let at = |char_index: usize| bytes.get(char_index).copied().unwrap_or(text.len());
            Answer::Findings(
                found
                    .into_iter()
                    .map(|found| Finding {
                        start: at(found.start),
                        end: at(found.end),
                        category: found.entity_type,
                        confidence: found.score,
                        scrubber: String::new(),
                    })
                    .collect(),
            )
        })
    }
}

/// `<endpoint>/analyze` as a URL: `/analyze` goes on the path, and the
/// endpoint's query stays a query, where a credential may sit. `None` for
/// text that is not a URL (`validate` refuses it anyway).
fn analyze_url(endpoint: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(endpoint.trim()).ok()?;
    let path = format!("{}/analyze", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Some(url)
}

/// The byte offset of every character, and of the end of the text.
fn byte_offsets(text: &str) -> Vec<usize> {
    text.char_indices()
        .map(|(offset, _)| offset)
        .chain(std::iter::once(text.len()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_offsets_become_byte_offsets() {
        assert_eq!(byte_offsets("aé b"), vec![0, 1, 3, 4, 5]);
        assert_eq!(byte_offsets(""), vec![0]);
    }

    #[test]
    fn analyze_is_appended_to_the_path_and_the_query_stays() {
        let url = analyze_url("https://p.example/v1?key=sk-live-9").unwrap();
        assert_eq!(url.path(), "/v1/analyze");
        assert_eq!(url.query(), Some("key=sk-live-9"));
        assert_eq!(
            analyze_url("http://127.0.0.1:9/").unwrap().path(),
            "/analyze"
        );
        assert_eq!(analyze_url("http://a/b/c/").unwrap().path(), "/b/c/analyze");
        // `validate` reads the endpoint trimmed, and an encoded path stays so.
        let url = analyze_url(" http://127.0.0.1:9/a%20b ").unwrap();
        assert_eq!(url.path(), "/a%20b/analyze");
        assert!(analyze_url("not a url").is_none());
    }
}
