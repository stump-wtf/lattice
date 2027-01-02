//! The `typed-decision` kind: a state and typed questions in; one typed
//! answer with a probability per question out. JEV is the model ADR-0006
//! has in mind, answering risk, authorization, intrinsic safety and
//! severity in one call.
//!
//! The call is an OpenAI-shaped chat completion whose `response_format` is a
//! schema built from the questions: an `answers` object with one entry per
//! question, each a `value` of the question's type and a `probability`. The
//! answer must cover every question, in its type, with a probability in
//! `0.0..=1.0`, or it is a [`NoAnswer`]; a missing answer is never filled in
//! with a default.
//!
//! @joestump 01/01/2027 - Added with issue #41.
use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::schema::Schema;
use super::{Client, ClientError, Kind, ModelRole, NoAnswer, Role, parse_json};

/// The name the generated schema is sent under.
pub const SCHEMA_NAME: &str = "typed_decision_v1";

/// The type of one question's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum AnswerType {
    /// Yes or no.
    Bool,
    /// One of these labels, e.g. a severity.
    Choice(Vec<String>),
    /// A number in `min..=max`.
    Number {
        /// The least value allowed.
        min: f64,
        /// The greatest value allowed.
        max: f64,
    },
}

/// One typed question.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    /// The answer's key: a plain identifier, unique in the call.
    pub name: String,
    /// The question as the model reads it.
    pub prompt: String,
    /// The type the answer must have.
    pub answer: AnswerType,
}

/// One typed answer.
#[derive(Debug, Clone, PartialEq)]
pub enum AnswerValue {
    /// For [`AnswerType::Bool`].
    Bool(bool),
    /// For [`AnswerType::Choice`].
    Choice(String),
    /// For [`AnswerType::Number`].
    Number(f64),
}

/// A question's answer and the probability the model gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The question's name.
    pub name: String,
    /// The typed answer.
    pub value: AnswerValue,
    /// How likely the model holds the answer to be, in `0.0..=1.0`.
    pub probability: f64,
}

/// A client for a role configured with `kind = "typed-decision"`.
#[derive(Debug)]
pub struct TypedDecision {
    client: Client,
}

impl TypedDecision {
    /// The client for `role`'s section, refusing any other kind.
    pub fn new(role: Role, section: &ModelRole) -> Result<Self, ClientError> {
        Client::new(role, section, Kind::TypedDecision).map(|client| Self { client })
    }

    /// Asks `questions` about `state` and returns one answer per question,
    /// in the order asked.
    // Governing: ADR-0006 "typed-decision | state plus typed questions, probabilities back"
    pub async fn decide(
        &self,
        state: &str,
        questions: &[Question],
        now: Duration,
    ) -> Result<Vec<Answer>, NoAnswer> {
        let schema = schema_for(questions)?;
        let listed: Vec<String> = questions
            .iter()
            .map(|question| format!("- {}: {}", question.name, question.prompt))
            .collect();
        let body = json!({
            "messages": [
                {"role": "system", "content": "Answer every question about the state. \
                    Give each answer in its type, with the probability that it is right."},
                {"role": "user", "content": format!("State:\n{state}\n\nQuestions:\n{}", listed.join("\n"))},
            ],
            "temperature": 0,
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": SCHEMA_NAME, "strict": true, "schema": schema.as_value()},
            },
        });
        let completion = self.client.complete(body, now).await?;
        let value = parse_json(&completion.content)?;
        schema.check(&value).map_err(NoAnswer::Schema)?;
        answers(questions, &value)
    }

    /// The transport, for its breaker count.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The response schema for `questions`, refusing a question list no model
/// could answer: none at all, a name that is not an identifier or is used
/// twice, an empty choice, or a number range that is not one.
fn schema_for(questions: &[Question]) -> Result<Schema, NoAnswer> {
    if questions.is_empty() {
        return Err(NoAnswer::Request("no question was asked".to_string()));
    }
    let mut names = HashSet::new();
    let mut properties = Map::new();
    for question in questions {
        if !is_identifier(&question.name) || !names.insert(question.name.as_str()) {
            return Err(NoAnswer::Request(format!(
                "`{}` is not a unique plain identifier",
                question.name
            )));
        }
        let value = match &question.answer {
            AnswerType::Bool => json!({"type": "boolean"}),
            AnswerType::Choice(labels) if !labels.is_empty() => {
                json!({"type": "string", "enum": labels})
            }
            AnswerType::Choice(_) => {
                return Err(NoAnswer::Request(format!(
                    "`{}` offers no choice",
                    question.name
                )));
            }
            AnswerType::Number { min, max } if min.is_finite() && max.is_finite() && min <= max => {
                json!({"type": "number", "minimum": min, "maximum": max})
            }
            AnswerType::Number { .. } => {
                return Err(NoAnswer::Request(format!(
                    "`{}` has no usable range",
                    question.name
                )));
            }
        };
        properties.insert(
            question.name.clone(),
            json!({
                "type": "object",
                "properties": {
                    "value": value,
                    "probability": {"type": "number", "minimum": 0, "maximum": 1}
                },
                "required": ["value", "probability"],
                "additionalProperties": false
            }),
        );
    }
    let names: Vec<&str> = questions.iter().map(|q| q.name.as_str()).collect();
    Schema::new(json!({
        "type": "object",
        "properties": {
            "answers": {
                "type": "object",
                "properties": properties,
                "required": names,
                "additionalProperties": false
            }
        },
        "required": ["answers"],
        "additionalProperties": false
    }))
    .map_err(|error| NoAnswer::Request(error.to_string()))
}

/// Reads the checked answer into typed values, in question order.
fn answers(questions: &[Question], value: &Value) -> Result<Vec<Answer>, NoAnswer> {
    let missing = || NoAnswer::Schema("an answer is missing".to_string());
    questions
        .iter()
        .map(|question| {
            let entry = value
                .get("answers")
                .and_then(|answers| answers.get(&question.name))
                .ok_or_else(missing)?;
            let probability = entry
                .get("probability")
                .and_then(Value::as_f64)
                .ok_or_else(missing)?;
            let raw = entry.get("value").ok_or_else(missing)?;
            let value = match &question.answer {
                AnswerType::Bool => raw.as_bool().map(AnswerValue::Bool),
                AnswerType::Choice(_) => raw.as_str().map(|s| AnswerValue::Choice(s.to_string())),
                AnswerType::Number { .. } => raw.as_f64().map(AnswerValue::Number),
            }
            .ok_or_else(missing)?;
            Ok(Answer {
                name: question.name.clone(),
                value,
                probability,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Reply, now, server};
    use super::*;

    fn security() -> Vec<Question> {
        vec![
            Question {
                name: "risky".to_string(),
                prompt: "Is this trace a security issue?".to_string(),
                answer: AnswerType::Bool,
            },
            Question {
                name: "severity".to_string(),
                prompt: "How severe?".to_string(),
                answer: AnswerType::Choice(vec![
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                ]),
            },
            Question {
                name: "score".to_string(),
                prompt: "Risk score".to_string(),
                answer: AnswerType::Number {
                    min: 0.0,
                    max: 10.0,
                },
            },
        ]
    }

    const GOOD: &str = r#"{"answers": {
        "risky": {"value": true, "probability": 0.9},
        "severity": {"value": "high", "probability": 0.6},
        "score": {"value": 7.5, "probability": 0.5}
    }}"#;

    #[tokio::test]
    async fn typed_answers_come_back_in_question_order_with_probabilities() {
        let fake = server(Reply::Content(GOOD.to_string(), None)).await;
        let model = TypedDecision::new(Role::Security, &fake.section(Kind::TypedDecision)).unwrap();
        let answers = model.decide("the trace", &security(), now()).await.unwrap();
        assert_eq!(
            answers,
            vec![
                Answer {
                    name: "risky".to_string(),
                    value: AnswerValue::Bool(true),
                    probability: 0.9
                },
                Answer {
                    name: "severity".to_string(),
                    value: AnswerValue::Choice("high".to_string()),
                    probability: 0.6
                },
                Answer {
                    name: "score".to_string(),
                    value: AnswerValue::Number(7.5),
                    probability: 0.5
                },
            ]
        );
        let seen = fake.seen().await;
        let body = &seen.first().unwrap().body;
        assert_eq!(body["response_format"]["json_schema"]["name"], SCHEMA_NAME);
        let schema = &body["response_format"]["json_schema"]["schema"];
        assert_eq!(
            schema["properties"]["answers"]["properties"]["severity"]["properties"]["value"]["enum"],
            json!(["low", "medium", "high"])
        );
    }

    #[tokio::test]
    async fn a_missing_mistyped_or_improbable_answer_is_a_schema_failure() {
        for content in [
            // No severity.
            r#"{"answers": {"risky": {"value": true, "probability": 0.9},
                "score": {"value": 1, "probability": 0.5}}}"#,
            // A label it was not offered.
            r#"{"answers": {"risky": {"value": true, "probability": 0.9},
                "severity": {"value": "critical", "probability": 0.6},
                "score": {"value": 1, "probability": 0.5}}}"#,
            // A probability above one.
            r#"{"answers": {"risky": {"value": true, "probability": 1.5},
                "severity": {"value": "low", "probability": 0.6},
                "score": {"value": 1, "probability": 0.5}}}"#,
            // A number out of range.
            r#"{"answers": {"risky": {"value": true, "probability": 0.9},
                "severity": {"value": "low", "probability": 0.6},
                "score": {"value": 11, "probability": 0.5}}}"#,
            // A yes/no spelled as a string.
            r#"{"answers": {"risky": {"value": "yes", "probability": 0.9},
                "severity": {"value": "low", "probability": 0.6},
                "score": {"value": 1, "probability": 0.5}}}"#,
        ] {
            let fake = server(Reply::Content(content.to_string(), None)).await;
            let model =
                TypedDecision::new(Role::Security, &fake.section(Kind::TypedDecision)).unwrap();
            let error = model.decide("s", &security(), now()).await.unwrap_err();
            assert!(matches!(error, NoAnswer::Schema(_)), "{content}: {error:?}");
        }
    }

    #[tokio::test]
    async fn unusable_questions_make_no_call() {
        let fake = server(Reply::Content(GOOD.to_string(), None)).await;
        let model = TypedDecision::new(Role::Security, &fake.section(Kind::TypedDecision)).unwrap();
        let twice = vec![security().remove(0), security().remove(0)];
        let spaced = vec![Question {
            name: "not an identifier".to_string(),
            ..security().remove(0)
        }];
        let no_choice = vec![Question {
            answer: AnswerType::Choice(Vec::new()),
            ..security().remove(1)
        }];
        let backwards = vec![Question {
            answer: AnswerType::Number { min: 1.0, max: 0.0 },
            ..security().remove(2)
        }];
        for questions in [Vec::new(), twice, spaced, no_choice, backwards] {
            let error = model.decide("s", &questions, now()).await.unwrap_err();
            assert!(
                matches!(error, NoAnswer::Request(_)),
                "{questions:?}: {error:?}"
            );
        }
        assert!(fake.seen().await.is_empty());
    }

    #[tokio::test]
    async fn an_open_breaker_is_no_answer() {
        let fake = server(Reply::Status(429)).await;
        let model = TypedDecision::new(Role::Security, &fake.section(Kind::TypedDecision)).unwrap();
        for _ in 0..3 {
            let error = model.decide("s", &security(), now()).await.unwrap_err();
            assert_eq!(error, NoAnswer::Status { status: 429 });
        }
        let error = model.decide("s", &security(), now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::BreakerOpen);
    }

    #[tokio::test]
    async fn an_unparseable_answer_is_no_answer() {
        let fake = server(Reply::Content("risky: yes".to_string(), None)).await;
        let model = TypedDecision::new(Role::Security, &fake.section(Kind::TypedDecision)).unwrap();
        let error = model.decide("s", &security(), now()).await.unwrap_err();
        assert!(matches!(error, NoAnswer::Unparseable(_)), "{error:?}");
    }
}
