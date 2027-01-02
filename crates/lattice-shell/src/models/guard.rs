//! The `guard` kind: an instruction, one yes/no query and a document in; a
//! yes or a no with a confidence out. Shieldstral is the model ADR-0006 has
//! in mind; any OpenAI-shaped chat model that answers one word works.
//!
//! The call is a chat completion: the instruction is the system message,
//! the query and the document are the user message, and `logprobs` is
//! asked for so the first token's probability becomes the confidence. An
//! answer that is not yes or no is a [`NoAnswer`], never a default: a guard
//! that said "maybe" has not said "clean".
//!
//! @joestump 01/01/2027 - Added with issue #41.
use std::time::Duration;

use serde_json::json;

use super::{Client, ClientError, Kind, ModelRole, NoAnswer, Role};

/// What a guard answered.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Verdict {
    /// Yes (`true`) or no (`false`) to the query.
    pub answer: bool,
    /// The probability of the answer's first token, in `0.0..=1.0`, when the
    /// endpoint returned log probabilities.
    pub confidence: Option<f64>,
}

/// A client for a role configured with `kind = "guard"`.
#[derive(Debug)]
pub struct Guard {
    client: Client,
}

impl Guard {
    /// The guard for `role`'s section, refusing any other kind.
    pub fn new(role: Role, section: &ModelRole) -> Result<Self, ClientError> {
        Client::new(role, section, Kind::Guard).map(|client| Self { client })
    }

    /// Asks `query` of `document` under `instruction`.
    // Governing: ADR-0006 "guard | instruction, one yes/no query, document"
    pub async fn ask(
        &self,
        instruction: &str,
        query: &str,
        document: &str,
        now: Duration,
    ) -> Result<Verdict, NoAnswer> {
        let body = json!({
            "messages": [
                {"role": "system", "content": instruction},
                {"role": "user", "content": format!("Question: {query}\n\nDocument:\n{document}")},
            ],
            "temperature": 0,
            "max_tokens": 4,
            "logprobs": true,
        });
        let completion = self.client.complete(body, now).await?;
        let answer = yes_or_no(&completion.content)?;
        let confidence = match completion.first_logprob {
            Some(logprob) if logprob.is_finite() && logprob <= 0.0 => Some(logprob.exp()),
            Some(_) => {
                return Err(NoAnswer::Unparseable(
                    "the log probability is not one".to_string(),
                ));
            }
            None => None,
        };
        Ok(Verdict { answer, confidence })
    }

    /// The transport, for its breaker count.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

/// Reads one word of yes or no, ignoring case, surrounding space and a
/// trailing full stop. Anything else does not parse.
fn yes_or_no(content: &str) -> Result<bool, NoAnswer> {
    let word = content
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_ascii_lowercase();
    match word.as_str() {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err(NoAnswer::Unparseable(
            "the guard did not answer yes or no".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Reply, now, server};
    use super::*;
    use crate::embedding::BREAKER_THRESHOLD;

    #[tokio::test]
    async fn a_yes_with_a_logprob_is_true_with_its_probability() {
        let fake = server(Reply::Content("Yes".to_string(), Some(-0.1))).await;
        let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
        let verdict = guard
            .ask(
                "Policy: secrets.",
                "Does it hold a secret?",
                "token=abc",
                now(),
            )
            .await
            .unwrap();
        assert!(verdict.answer);
        let confidence = verdict.confidence.unwrap();
        assert!((confidence - (-0.1f64).exp()).abs() < 1e-9, "{confidence}");

        let seen = fake.seen().await;
        let body = &seen.first().unwrap().body;
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "Policy: secrets.");
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("Does it hold a secret?"), "{user}");
        assert!(user.contains("token=abc"), "{user}");
        assert_eq!(body["logprobs"], true);
    }

    #[tokio::test]
    async fn a_no_without_logprobs_is_false_with_no_confidence() {
        let fake = server(Reply::Content(" no.\n".to_string(), None)).await;
        let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
        let verdict = guard.ask("i", "q", "d", now()).await.unwrap();
        assert_eq!(
            verdict,
            Verdict {
                answer: false,
                confidence: None
            }
        );
    }

    #[tokio::test]
    async fn an_answer_that_is_not_yes_or_no_is_no_answer_not_a_verdict() {
        for content in ["maybe", "", "yes, but", "{\"answer\": true}"] {
            let fake = server(Reply::Content(content.to_string(), None)).await;
            let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
            let error = guard.ask("i", "q", "d", now()).await.unwrap_err();
            assert!(
                matches!(error, NoAnswer::Unparseable(_)),
                "{content}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_positive_log_probability_does_not_parse() {
        let fake = server(Reply::Content("yes".to_string(), Some(0.5))).await;
        let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
        let error = guard.ask("i", "q", "d", now()).await.unwrap_err();
        assert!(matches!(error, NoAnswer::Unparseable(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_down_guard_opens_its_breaker_and_answers_nothing() {
        let fake = server(Reply::Status(500)).await;
        let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
        for _ in 0..BREAKER_THRESHOLD {
            let error = guard.ask("i", "q", "d", now()).await.unwrap_err();
            assert_eq!(error, NoAnswer::Status { status: 500 });
        }
        let error = guard.ask("i", "q", "d", now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::BreakerOpen);
        assert_eq!(fake.seen().await.len(), 3);
    }

    #[tokio::test]
    async fn a_stalled_guard_times_out_into_no_answer() {
        let fake = server(Reply::Stall).await;
        let guard = Guard::new(Role::Scrub, &fake.section(Kind::Guard)).unwrap();
        let error = guard.ask("i", "q", "d", now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::Timeout);
    }

    #[test]
    fn a_generative_section_is_refused() {
        let section = ModelRole {
            kind: Kind::Generative,
            ..server_free_section()
        };
        assert!(matches!(
            Guard::new(Role::Scrub, &section),
            Err(ClientError::WrongKind { .. })
        ));
    }

    fn server_free_section() -> ModelRole {
        ModelRole {
            kind: Kind::Guard,
            endpoint: "http://127.0.0.1:1/v1".to_string(),
            model: "m".to_string(),
            egress: super::super::Egress::Local,
            api_key: None,
            timeout_seconds: 1,
        }
    }
}
