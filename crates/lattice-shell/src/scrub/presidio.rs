//! The `presidio` adapter: a Presidio analyzer over REST. Analyzer only:
//! Presidio says where personal data is, and Lattice does the redacting.
//!
//! `POST <endpoint>/analyze` with `{"text", "language"}` answers a list of
//! `{"entity_type", "start", "end", "score"}`. Presidio counts characters,
//! not bytes, so the offsets are converted before they become findings.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40.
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
            let url = format!("{}/analyze", self.endpoint.trim_end_matches('/'));
            let sent = self
                .client
                .post(url)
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
}
