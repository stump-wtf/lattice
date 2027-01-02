//! The `generative` kind: a chat completion constrained by a JSON schema,
//! JSON back. The schema goes out as an OpenAI `response_format` of type
//! `json_schema` and the answer is checked against it again here, because a
//! model or a proxy that ignores `response_format` is common. An answer that
//! is not JSON or fails the schema is a [`NoAnswer`]; nothing of it is
//! returned.
//!
//! @joestump 01/01/2027 - Added with issue #41.
use std::time::Duration;

use serde_json::{Value, json};

use super::schema::Schema;
use super::{Client, ClientError, Kind, ModelRole, NoAnswer, Role, parse_json};

/// A client for a role configured with `kind = "generative"`.
#[derive(Debug)]
pub struct Generative {
    client: Client,
}

impl Generative {
    /// The client for `role`'s section, refusing any other kind.
    pub fn new(role: Role, section: &ModelRole) -> Result<Self, ClientError> {
        Client::new(role, section, Kind::Generative).map(|client| Self { client })
    }

    /// Sends `system` and `user` and returns the answer once it parses as
    /// JSON and satisfies `schema`. `name` labels the schema in the request,
    /// as OpenAI requires, and should carry its version.
    // Governing: ADR-0006 "generative | chat completion with a rubric, JSON back"
    pub async fn complete(
        &self,
        system: &str,
        user: &str,
        name: &str,
        schema: &Schema,
        now: Duration,
    ) -> Result<Value, NoAnswer> {
        let body = json!({
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "temperature": 0,
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": name, "strict": true, "schema": schema.as_value()},
            },
        });
        let completion = self.client.complete(body, now).await?;
        let value = parse_json(&completion.content)?;
        schema.check(&value).map_err(NoAnswer::Schema)?;
        Ok(value)
    }

    /// The transport, for its breaker count.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Reply, now, server};
    use super::*;

    fn verdict() -> Schema {
        Schema::new(json!({
            "type": "object",
            "properties": {
                "passed": {"type": "boolean"},
                "score": {"type": "number", "minimum": 0, "maximum": 1}
            },
            "required": ["passed", "score"],
            "additionalProperties": false
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_conforming_answer_is_returned_and_the_schema_is_sent() {
        let fake = server(Reply::Content(
            r#"{"passed": true, "score": 0.75}"#.to_string(),
            None,
        ))
        .await;
        let model = Generative::new(Role::Judge, &fake.section(Kind::Generative)).unwrap();
        let value = model
            .complete("rubric", "the run", "judge-v1", &verdict(), now())
            .await
            .unwrap();
        assert_eq!(value, json!({"passed": true, "score": 0.75}));
        let seen = fake.seen().await;
        let format = &seen.first().unwrap().body["response_format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["json_schema"]["name"], "judge-v1");
        assert_eq!(format["json_schema"]["schema"], *verdict().as_value());
    }

    #[tokio::test]
    async fn an_answer_that_fails_the_schema_is_an_error_not_a_partial_value() {
        for content in [
            r#"{"passed": true}"#,
            r#"{"passed": true, "score": 2}"#,
            r#"{"passed": "yes", "score": 0.5}"#,
            r#"{"passed": true, "score": 0.5, "note": "x"}"#,
        ] {
            let fake = server(Reply::Content(content.to_string(), None)).await;
            let model = Generative::new(Role::Judge, &fake.section(Kind::Generative)).unwrap();
            let error = model
                .complete("r", "u", "judge-v1", &verdict(), now())
                .await
                .unwrap_err();
            assert!(matches!(error, NoAnswer::Schema(_)), "{content}: {error:?}");
        }
    }

    #[tokio::test]
    async fn an_answer_that_is_not_json_does_not_parse() {
        let fake = server(Reply::Content("Sure! Here it is: {".to_string(), None)).await;
        let model = Generative::new(Role::Judge, &fake.section(Kind::Generative)).unwrap();
        let error = model
            .complete("r", "u", "judge-v1", &verdict(), now())
            .await
            .unwrap_err();
        assert!(matches!(error, NoAnswer::Unparseable(_)), "{error:?}");
        assert!(!error.to_string().contains("Sure!"), "{error}");
    }

    #[tokio::test]
    async fn a_down_model_opens_its_breaker() {
        let fake = server(Reply::Status(502)).await;
        let model = Generative::new(Role::Judge, &fake.section(Kind::Generative)).unwrap();
        for _ in 0..3 {
            model
                .complete("r", "u", "judge-v1", &verdict(), now())
                .await
                .unwrap_err();
        }
        let error = model
            .complete("r", "u", "judge-v1", &verdict(), now())
            .await
            .unwrap_err();
        assert_eq!(error, NoAnswer::BreakerOpen);
        assert_eq!(model.client().failures(), 3);
    }
}
