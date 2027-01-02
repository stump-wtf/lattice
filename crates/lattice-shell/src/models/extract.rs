//! The `extract` role (ADR-0008): a `generative` model reads chunks of
//! content and states the entities, relations and memories in them, under
//! one fixed JSON schema.
//!
//! An answer is accepted whole or not at all. It must satisfy the schema,
//! and it must hold together: every relation's subject and object and every
//! memory's entities name an entity it extracted (by name or alias), and
//! every memory cites a chunk it was given. Anything else is a
//! [`NoAnswer::Schema`], never a partial [`Extraction`].
//!
//! @joestump 01/01/2027 - Added with issue #41.
use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::generative::Generative;
use super::schema::Schema;
use super::{ClientError, ModelRole, NoAnswer, Role};

/// The name, and version, the schema is sent under. Bump it when the schema
/// changes, so stored extractions say which one they answered.
pub const SCHEMA_NAME: &str = "lattice_extract_v1";

/// The entity types ADR-0008 names.
pub const ENTITY_TYPES: [&str; 5] = ["Person", "Organisation", "Account", "Place", "Thing"];

const SYSTEM: &str = "Extract what the content states. List each entity once, with its \
    type and any other names it goes by. List relations between those entities as \
    subject, predicate, object. List each fact as a memory naming the entities it is \
    about, the chunk it came from, and your confidence that the chunk states it. \
    Use only entity names you listed and chunk references you were given.";

/// The fixed schema of an extraction.
// Governing: ADR-0008 "extract, kind generative with a fixed JSON schema"
pub fn schema() -> Value {
    let name = json!({"type": "string", "minLength": 1});
    json!({
        "type": "object",
        "properties": {
            "entities": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": name,
                        "type": {"type": "string", "enum": ENTITY_TYPES},
                        "aliases": {"type": "array", "items": name}
                    },
                    "required": ["name", "type", "aliases"],
                    "additionalProperties": false
                }
            },
            "relations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "subject": name,
                        "predicate": name,
                        "object": name
                    },
                    "required": ["subject", "predicate", "object"],
                    "additionalProperties": false
                }
            },
            "memories": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": name,
                        "entities": {"type": "array", "items": name},
                        "confidence": {"type": "number", "minimum": 0, "maximum": 1},
                        "chunk_ref": name
                    },
                    "required": ["text", "entities", "confidence", "chunk_ref"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["entities", "relations", "memories"],
        "additionalProperties": false
    })
}

/// One entity the content names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    /// The canonical name.
    pub name: String,
    /// One of [`ENTITY_TYPES`].
    #[serde(rename = "type")]
    pub kind: String,
    /// Other names for the same entity.
    pub aliases: Vec<String>,
}

/// `subject` `predicate` `object`, e.g. `Joe` `works_at` `Acme`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    /// An extracted entity's name or alias.
    pub subject: String,
    /// The relation, e.g. `uses`, `pays`, `works_at`.
    pub predicate: String,
    /// An extracted entity's name or alias.
    pub object: String,
}

/// One statement, the entities it is about and the chunk it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    /// The statement.
    pub text: String,
    /// Extracted entities' names or aliases.
    pub entities: Vec<String>,
    /// The model's confidence that the chunk states it, in `0.0..=1.0`.
    pub confidence: f64,
    /// The reference of the chunk it came from, one of those given.
    pub chunk_ref: String,
}

/// A whole extraction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extraction {
    /// The entities.
    pub entities: Vec<Entity>,
    /// The relations between them.
    pub relations: Vec<Relation>,
    /// The memories.
    pub memories: Vec<Memory>,
}

/// One chunk of content and the reference memories cite it by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chunk<'a> {
    /// The reference, e.g. a run's trace identifier or a file chunk's key.
    pub reference: &'a str,
    /// The text, already through the deterministic scrub.
    pub text: &'a str,
}

/// The client for the `extract` role.
#[derive(Debug)]
pub struct Extractor {
    model: Generative,
    schema: Schema,
}

impl Extractor {
    /// The extractor for the `extract` role's section, which must be
    /// `generative`.
    pub fn new(section: &ModelRole) -> Result<Self, ClientError> {
        let model = Generative::new(Role::Extract, section)?;
        let schema = Schema::new(schema()).map_err(|error| ClientError::Config {
            role: Role::Extract.name(),
            message: error.to_string(),
        })?;
        Ok(Self { model, schema })
    }

    /// Extracts from `chunks` in one call.
    pub async fn extract(
        &self,
        chunks: &[Chunk<'_>],
        now: Duration,
    ) -> Result<Extraction, NoAnswer> {
        if chunks.is_empty() {
            return Err(NoAnswer::Request("no chunk was given".to_string()));
        }
        let user: Vec<String> = chunks
            .iter()
            .map(|chunk| format!("[chunk_ref: {}]\n{}", chunk.reference, chunk.text))
            .collect();
        let value = self
            .model
            .complete(SYSTEM, &user.join("\n\n"), SCHEMA_NAME, &self.schema, now)
            .await?;
        let extraction: Extraction = serde_json::from_value(value)
            .map_err(|_| NoAnswer::Schema("the extraction does not read as one".to_string()))?;
        coherent(&extraction, chunks)?;
        Ok(extraction)
    }

    /// The generative client underneath, for its breaker count.
    pub fn model(&self) -> &Generative {
        &self.model
    }
}

/// Refuses an extraction that cites an entity or chunk it does not have.
fn coherent(extraction: &Extraction, chunks: &[Chunk<'_>]) -> Result<(), NoAnswer> {
    let known: HashSet<&str> = extraction
        .entities
        .iter()
        .flat_map(|entity| {
            std::iter::once(entity.name.as_str()).chain(entity.aliases.iter().map(String::as_str))
        })
        .collect();
    let references: HashSet<&str> = chunks.iter().map(|chunk| chunk.reference).collect();
    for (index, relation) in extraction.relations.iter().enumerate() {
        if !known.contains(relation.subject.as_str()) || !known.contains(relation.object.as_str()) {
            return Err(NoAnswer::Schema(format!(
                "$.relations[{index}]: names an entity that was not extracted"
            )));
        }
    }
    for (index, memory) in extraction.memories.iter().enumerate() {
        if !memory
            .entities
            .iter()
            .all(|name| known.contains(name.as_str()))
        {
            return Err(NoAnswer::Schema(format!(
                "$.memories[{index}]: names an entity that was not extracted"
            )));
        }
        if !references.contains(memory.chunk_ref.as_str()) {
            return Err(NoAnswer::Schema(format!(
                "$.memories[{index}]: cites a chunk it was not given"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Kind;
    use super::super::fake::{Reply, now, server};
    use super::*;

    const CHUNKS: [Chunk<'static>; 2] = [
        Chunk {
            reference: "file-1#p1",
            text: "Joe works at Acme.",
        },
        Chunk {
            reference: "file-1#p2",
            text: "Acme pays for Garage.",
        },
    ];

    fn good() -> Value {
        json!({
            "entities": [
                {"name": "Joe Stump", "type": "Person", "aliases": ["Joe"]},
                {"name": "Acme", "type": "Organisation", "aliases": []},
                {"name": "Garage", "type": "Thing", "aliases": []}
            ],
            "relations": [
                {"subject": "Joe", "predicate": "works_at", "object": "Acme"},
                {"subject": "Acme", "predicate": "pays", "object": "Garage"}
            ],
            "memories": [
                {"text": "Joe works at Acme.", "entities": ["Joe Stump", "Acme"],
                 "confidence": 0.9, "chunk_ref": "file-1#p1"}
            ]
        })
    }

    async fn extractor_answering(value: &Value) -> (super::super::fake::Fake, Extractor) {
        let fake = server(Reply::Content(value.to_string(), None)).await;
        let extractor = Extractor::new(&fake.section(Kind::Generative)).unwrap();
        (fake, extractor)
    }

    #[tokio::test]
    async fn a_coherent_answer_is_returned_whole() {
        let (fake, extractor) = extractor_answering(&good()).await;
        let extraction = extractor.extract(&CHUNKS, now()).await.unwrap();
        assert_eq!(extraction.entities.len(), 3);
        assert_eq!(extraction.entities[0].kind, "Person");
        assert_eq!(extraction.relations[0].predicate, "works_at");
        assert_eq!(extraction.memories[0].chunk_ref, "file-1#p1");

        let seen = fake.seen().await;
        let body = &seen.first().unwrap().body;
        assert_eq!(body["response_format"]["json_schema"]["name"], SCHEMA_NAME);
        assert_eq!(body["response_format"]["json_schema"]["schema"], schema());
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("[chunk_ref: file-1#p2]"), "{user}");
    }

    #[tokio::test]
    async fn an_answer_that_fails_the_schema_is_an_error_never_a_partial_result() {
        let mut cases: Vec<(&str, Value)> = Vec::new();
        let mut v = good();
        v["entities"][0]["type"] = json!("Robot");
        cases.push(("an unknown entity type", v));
        let mut v = good();
        v["memories"][0]["confidence"] = json!(1.2);
        cases.push(("a confidence above one", v));
        let mut v = good();
        v["relations"][0]
            .as_object_mut()
            .unwrap()
            .remove("predicate");
        cases.push(("a relation without a predicate", v));
        let mut v = good();
        v.as_object_mut().unwrap().remove("memories");
        cases.push(("no memories list", v));
        let mut v = good();
        v["entities"][0]["aliases"] = json!("Joe");
        cases.push(("aliases as a string", v));
        let mut v = good();
        v["relations"][1]["object"] = json!("Nobody");
        cases.push(("a relation to an entity not extracted", v));
        let mut v = good();
        v["memories"][0]["entities"] = json!(["Stranger"]);
        cases.push(("a memory about an entity not extracted", v));
        let mut v = good();
        v["memories"][0]["chunk_ref"] = json!("file-9#p9");
        cases.push(("a memory citing a chunk not given", v));
        for (name, value) in cases {
            let (_fake, extractor) = extractor_answering(&value).await;
            let error = extractor.extract(&CHUNKS, now()).await.unwrap_err();
            assert!(matches!(error, NoAnswer::Schema(_)), "{name}: {error:?}");
        }
    }

    #[tokio::test]
    async fn the_breaker_and_a_timeout_are_no_answer() {
        let fake = server(Reply::Status(500)).await;
        let extractor = Extractor::new(&fake.section(Kind::Generative)).unwrap();
        for _ in 0..3 {
            extractor.extract(&CHUNKS, now()).await.unwrap_err();
        }
        let error = extractor.extract(&CHUNKS, now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::BreakerOpen);

        let fake = server(Reply::Stall).await;
        let extractor = Extractor::new(&fake.section(Kind::Generative)).unwrap();
        let error = extractor.extract(&CHUNKS, now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::Timeout);
    }

    #[test]
    fn the_fixed_schema_is_one_the_checker_enforces() {
        assert!(Schema::new(schema()).is_ok());
    }

    #[test]
    fn only_a_generative_section_can_extract() {
        let section = ModelRole {
            kind: Kind::Guard,
            endpoint: "http://127.0.0.1:1/v1".to_string(),
            model: "m".to_string(),
            egress: super::super::Egress::Local,
            api_key: None,
            timeout_seconds: 1,
        };
        assert!(matches!(
            Extractor::new(&section),
            Err(ClientError::WrongKind { .. })
        ));
    }
}
