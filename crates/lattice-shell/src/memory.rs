//! The memory store: an entity graph of statements, the people,
//! organisations and things they mention, and where each came from.
//! Memories are records, not a projection: nothing here is rebuilt from
//! traces, so a deleted memory is gone.
//!
//! **Namespaces are graphs.** Embedded Engram serves any number of graphs
//! `(realm, namespace)` from one data directory and creates one empty the
//! first time a session asks for it. Each Lattice namespace gets its own
//! graph, numbered through a `Namespace` registry in the trace graph, and
//! every statement this module runs goes through `MemoryStore::graph`, the
//! one place a namespace becomes a session. A session is bound to its graph,
//! so no read, search, write or merge can reach another namespace's nodes
//! whatever the statement says. Every node also carries its `namespace`
//! name, which says where it lives but is not what keeps it there.
//!
//! **The graph**, inside one namespace:
//!
//! | Node | Holds |
//! |---|---|
//! | `Memory` | `text`, the vector, `confidence`, `valid_from`, `valid_to`, `writer` |
//! | `Entity` | canonical `name`, `kind`, `aliases`, the vector |
//! | `Run` | a reference to a run of the trace graph, by `trace_id` |
//!
//! | Edge | Means |
//! |---|---|
//! | `(Memory)-[:MENTIONS]->(Entity)` | the statement is about this entity |
//! | `(Entity)-[:RELATES {predicate, memory_id}]->(Entity)` | a relation, citing the memory that asserted it |
//! | `(Memory)-[:DERIVED_FROM]->(Run)` | provenance; `Chunk` joins it with files |
//! | `(Memory)-[:SUPERSEDES]->(Memory)` | a newer fact replaced an older one |
//!
//! A run lives in the trace graph and an edge cannot leave its graph, so
//! `DERIVED_FROM` points at a `Run` reference node keyed by the same
//! `trace_id`, which resolves against the trace graph.
//!
//! **Search** is the graph's hybrid search (vector and BM25 text, fused by
//! reciprocal rank) over `Memory`, then a bounded walk through `Entity`
//! nodes to related memories: hop 1 reaches the memories that mention an
//! entity a hit mentions, and each further hop follows one `RELATES` edge.
//! A superseded memory is one with a `valid_to`, and is left out unless the
//! query asks for history.
//!
//! Vectors come from the embedding endpoint through the `Embed` trait, which
//! `Embedder` implements; tests give it a fake.
//!
//! Governing: ADR-0008 (entity-graph memories), ADR-0009 (one tenant per
//! namespace), ADR-0005 (the embedded store behind one handle).
//!
//! @joestump 01/01/2027 - Added with issue #42: schema, writes,
//!   supersession and search. No HTTP or MCP surface yet.
//! @joestump 01/01/2027 - Review of #49: namespace registration is one
//!   transaction with a unique graph number, so two stores over one database
//!   cannot hand two namespaces one graph; a registry entry on the trace
//!   graph is refused before the memory schema is applied there. A walk
//!   without history follows no relation a superseded memory asserted.
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use engram::{Param, Params, Row, Session, ValueRef};

use crate::embedding::{EmbedError, Embedder};
use crate::store::Store;

/// The schema of every namespace graph, applied the first time this process
/// opens one. Idempotent, like the trace graph's.
pub const SCHEMA: &str = "
CREATE CONSTRAINT memory_identity IF NOT EXISTS FOR (m:Memory) REQUIRE m.memory_id IS UNIQUE;
CREATE CONSTRAINT entity_identity IF NOT EXISTS FOR (e:Entity) REQUIRE e.entity_id IS UNIQUE;
CREATE CONSTRAINT run_reference IF NOT EXISTS FOR (r:Run) REQUIRE r.trace_id IS UNIQUE;
CREATE VECTOR INDEX memory_embedding IF NOT EXISTS FOR (m:Memory) ON m.embedding;
CREATE FULLTEXT INDEX memory_text IF NOT EXISTS FOR (m:Memory) ON EACH [m.text];
CREATE VECTOR INDEX entity_embedding IF NOT EXISTS FOR (e:Entity) ON e.embedding;
";

/// The registry's constraints, in the trace graph: one graph per name, and
/// one name per graph. The second is what stops two stores over one
/// database, each allocating the next number, from handing two namespaces
/// the same graph: the later commit is refused and retried.
const REGISTRY: [&str; 2] = [
    "CREATE CONSTRAINT namespace_identity IF NOT EXISTS FOR (n:Namespace) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT namespace_graph IF NOT EXISTS FOR (n:Namespace) REQUIRE n.graph IS UNIQUE",
];

/// How many times a registration refused by a concurrent one is retried.
const REGISTER_ATTEMPTS: usize = 16;

/// The trace graph's number. Namespace graphs are numbered after it.
const TRACE_GRAPH: u32 = 1;
/// The longest namespace name.
pub const MAX_NAMESPACE: usize = 64;
/// How many hops a walk takes when the query does not say.
pub const DEFAULT_HOPS: u32 = 2;
/// The most hops a walk may take.
pub const MAX_HOPS: u32 = 4;
/// How many results a search answers with when the query does not say.
pub const DEFAULT_LIMIT: usize = 10;
/// The most results one search may ask for.
pub const MAX_LIMIT: usize = 100;
/// The most related memories one walk answers with.
pub const MAX_WALKED: usize = 100;
/// The hybrid search is asked for this many times the limit, so superseded
/// memories dropped after fusion do not leave the page short.
const OVERFETCH: usize = 4;

/// What went wrong.
#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    /// The graph refused or failed.
    #[error("the graph failed: {0}")]
    Database(#[from] engram::Error),
    /// The embedding endpoint did not give a vector.
    #[error(transparent)]
    Embed(#[from] EmbedError),
    /// The input cannot be stored as given.
    #[error("{0}")]
    Invalid(String),
    /// No memory or entity has that id in the namespace.
    #[error("nothing in namespace {namespace} has the id {id}")]
    NotFound {
        /// The namespace asked.
        namespace: String,
        /// The id asked for.
        id: String,
    },
}

/// Something that turns text into vectors: the embedding endpoint, or a
/// fake in tests. `now` is the breaker's clock.
pub trait Embed {
    /// One vector per text, in input order.
    fn embed(
        &self,
        texts: &[String],
        now: Duration,
    ) -> impl Future<Output = Result<Vec<Vec<f32>>, EmbedError>> + Send;
}

impl Embed for Embedder {
    fn embed(
        &self,
        texts: &[String],
        now: Duration,
    ) -> impl Future<Output = Result<Vec<Vec<f32>>, EmbedError>> + Send {
        Embedder::embed(self, texts, now)
    }
}

/// A namespace name: 1 to 64 of lowercase ASCII letters, digits, `-` and
/// `_`, starting with a letter or digit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Namespace(String);

impl Namespace {
    /// Checks a name.
    pub fn new(name: &str) -> Result<Self, MemoryError> {
        let plain = name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        });
        let leads = name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
        if !plain || !leads || name.len() > MAX_NAMESPACE {
            return Err(MemoryError::Invalid(format!(
                "a namespace is 1 to {MAX_NAMESPACE} lowercase letters, digits, `-` or `_`, \
                 starting with a letter or digit"
            )));
        }
        Ok(Self(name.to_string()))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Namespace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What an entity is. ADR-0008's five types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    /// A person.
    Person,
    /// A company, club, agency or other organisation.
    Organisation,
    /// An account: a bank account, a utility account, a login.
    Account,
    /// A place.
    Place,
    /// Anything else.
    Thing,
}

impl EntityKind {
    /// The name stored on the node.
    pub fn name(self) -> &'static str {
        match self {
            Self::Person => "Person",
            Self::Organisation => "Organisation",
            Self::Account => "Account",
            Self::Place => "Place",
            Self::Thing => "Thing",
        }
    }

    /// The kind a stored name names; an unknown one reads as `Thing`.
    pub fn parse(name: &str) -> Self {
        match name {
            "Person" => Self::Person,
            "Organisation" => Self::Organisation,
            "Account" => Self::Account,
            "Place" => Self::Place,
            _ => Self::Thing,
        }
    }
}

/// An entity as a writer names it. It is matched against the namespace's
/// entities by canonical name and aliases, case-insensitively.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityInput {
    /// The canonical name, used when the entity is new.
    pub name: String,
    /// The type, used when the entity is new.
    pub kind: EntityKind,
    /// Other names it goes by.
    pub aliases: Vec<String>,
}

/// A relation a memory asserts between two of its entities, named by any of
/// their names or aliases.
#[derive(Debug, Clone, PartialEq)]
pub struct Relation {
    /// The entity the relation starts at.
    pub subject: String,
    /// What the relation is: `uses`, `pays`, `works_at`.
    pub predicate: String,
    /// The entity the relation ends at.
    pub object: String,
}

/// Where a memory came from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// A run of the trace graph, by its trace id.
    Run(String),
}

/// A memory to save.
#[derive(Debug, Clone, PartialEq)]
pub struct NewMemory {
    /// The statement.
    pub text: String,
    /// How sure the writer is, from 0 to 1.
    pub confidence: f64,
    /// When the fact became true, as an ISO 8601 date-time; now when absent.
    pub valid_from: Option<String>,
    /// The name of the credential that wrote it.
    pub writer: String,
    /// The entities it mentions.
    pub entities: Vec<EntityInput>,
    /// Relations it asserts between its entities.
    pub relations: Vec<Relation>,
    /// Where it came from.
    pub derived_from: Vec<Source>,
}

/// Where a stored memory came from and what it replaced.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Provenance {
    /// The credential that wrote it.
    pub writer: String,
    /// Its sources.
    pub derived_from: Vec<Source>,
    /// The memories it superseded.
    pub supersedes: Vec<String>,
    /// The memories that superseded it.
    pub superseded_by: Vec<String>,
}

/// A stored memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    /// Its id, unique in the namespace.
    pub id: String,
    /// The namespace it lives in.
    pub namespace: String,
    /// The statement.
    pub text: String,
    /// How sure its writer was.
    pub confidence: f64,
    /// When the fact became true.
    pub valid_from: Option<String>,
    /// When a newer fact replaced it; absent while it is current.
    pub valid_to: Option<String>,
    /// The canonical names of the entities it mentions, sorted.
    pub entities: Vec<String>,
    /// Where it came from.
    pub provenance: Provenance,
}

/// A stored entity.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    /// Its id, unique in the namespace.
    pub id: String,
    /// The namespace it lives in.
    pub namespace: String,
    /// The canonical name.
    pub name: String,
    /// The type.
    pub kind: EntityKind,
    /// Other names, sorted.
    pub aliases: Vec<String>,
}

/// A search.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The text searched for, embedded for the vector half.
    pub text: String,
    /// How many search matches at most. The walk adds up to `MAX_WALKED`
    /// related memories beside them.
    pub limit: usize,
    /// How far the walk goes through entities; 0 turns it off.
    pub hops: u32,
    /// Whether superseded memories are answered.
    pub include_history: bool,
}

impl Query {
    /// A query with the defaults: ten results, two hops, no history.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            limit: DEFAULT_LIMIT,
            hops: DEFAULT_HOPS,
            include_history: false,
        }
    }
}

/// How a result was found.
#[derive(Debug, Clone, PartialEq)]
pub enum Via {
    /// The hybrid search matched it.
    Search,
    /// The walk reached it from a search match.
    Walk {
        /// The match the walk started from.
        from: String,
        /// The entity it mentions that the walk reached.
        entity: String,
        /// Hops from the match: 1 shares an entity, each more is a `RELATES`.
        hops: u32,
    },
}

/// One search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// The memory, with its provenance.
    pub memory: Memory,
    /// The fused score of a match, 1 for the best; a walked memory carries
    /// the score of the match it came from divided by one more than its hops.
    pub score: f64,
    /// How it was found.
    pub via: Via,
}

/// The memory store over the same database handle the server holds, so a
/// reader in the serving process reads while `serve` writes. Clone-cheap.
#[derive(Clone)]
pub struct MemoryStore {
    store: Store,
    graphs: Arc<Mutex<BTreeMap<String, u32>>>,
    writer: Arc<Mutex<()>>,
}

/// A session bound to one namespace's graph. Only `MemoryStore::graph`
/// makes one.
struct Graph {
    namespace: Namespace,
    session: Session,
}

impl MemoryStore {
    /// The memory store over `store`. Applies the registry's constraint.
    pub fn new(store: Store) -> Result<Self, MemoryError> {
        let mut session = store.session()?;
        for constraint in REGISTRY {
            session.run(constraint, ())?.summary();
        }
        Ok(Self {
            store,
            graphs: Arc::default(),
            writer: Arc::default(),
        })
    }

    /// The session for `namespace`, the one place a namespace becomes a
    /// graph. Reads pass `create = false` and get `None` for a namespace
    /// nothing was ever written to, so a read never creates one. A graph is
    /// migrated the first time this process opens it.
    ///
    /// Governing: ADR-0009 ("no edge, search or entity merge crosses a
    /// namespace").
    fn graph(&self, namespace: &Namespace, create: bool) -> Result<Option<Graph>, MemoryError> {
        let mut graphs = self.graphs.lock().unwrap_or_else(PoisonError::into_inner);
        let number = match graphs.get(namespace.as_str()) {
            Some(number) => *number,
            None => {
                let Some(number) = self.register(namespace, create)? else {
                    return Ok(None);
                };
                trace_graph_refused(namespace, number)?;
                let mut session = self.store.session_on(number)?;
                for statement in SCHEMA.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    session.run(statement, ())?.summary();
                }
                graphs.insert(namespace.as_str().to_string(), number);
                number
            }
        };
        trace_graph_refused(namespace, number)?;
        Ok(Some(Graph {
            namespace: namespace.clone(),
            session: self.store.session_on(number)?,
        }))
    }

    /// The registry's graph number for `namespace`, allocating the next one
    /// when `create`. Called with this store's graph cache locked; another
    /// store over the same database has its own, so the allocation is one
    /// transaction, and a commit that loses to a concurrent one, or that the
    /// registry's constraints refuse because its number or name is taken,
    /// sends this round back to read again.
    fn register(&self, namespace: &Namespace, create: bool) -> Result<Option<u32>, MemoryError> {
        let mut session = self.store.session()?;
        let name = [("name", Param::from(namespace.as_str()))];
        let mut refused = None;
        for _ in 0..REGISTER_ATTEMPTS {
            if let Some(number) = first_int(
                &mut session,
                "MATCH (n:Namespace {name: $name}) RETURN n.graph",
                name.clone(),
            )? {
                return graph_number(number).map(Some);
            }
            if !create {
                return Ok(None);
            }
            match allocate(&mut session, namespace) {
                Ok(number) => return Ok(Some(number)),
                Err(MemoryError::Database(error)) => refused = Some(error),
                Err(other) => return Err(other),
            }
        }
        Err(refused.map_or_else(|| missing_graph(namespace), MemoryError::Database))
    }

    /// Holds off other writers: an entity is looked up and then created in
    /// two statements, so two saves naming one new entity must not
    /// interleave.
    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Saves a memory with its entities, relations and sources, in one
    /// transaction: a relation naming an entity the memory does not mention
    /// writes nothing. Returns the memory's id.
    ///
    /// Governing: ADR-0008 ("The graph").
    pub async fn save(
        &self,
        embedder: &impl Embed,
        namespace: &Namespace,
        memory: &NewMemory,
    ) -> Result<String, MemoryError> {
        check_memory(memory)?;
        let mut texts = vec![memory.text.clone()];
        texts.extend(memory.entities.iter().map(|entity| entity.name.clone()));
        let mut vectors = embed_all(embedder, &texts).await?.into_iter();
        let memory_vector = vectors.next().ok_or_else(missing_vector)?;
        let entity_vectors: Vec<Vec<f32>> = vectors.collect();

        let _writing = self.writing();
        let Some(mut graph) = self.graph(namespace, true)? else {
            return Err(missing_graph(namespace));
        };
        let namespace_name = graph.namespace.as_str().to_string();
        let mut tx = graph.session.begin()?;
        let id = single_string(tx.run(
            "CREATE (m:Memory {memory_id: randomUUID(), namespace: $namespace, text: $text,
                               confidence: $confidence, writer: $writer, created_at: datetime(),
                               valid_from: CASE WHEN $valid_from IS NULL THEN datetime()
                                                ELSE datetime($valid_from) END})
             WITH m CALL db.create.setNodeVectorProperty(m, 'embedding', $vector)
             RETURN m.memory_id",
            [
                ("namespace", Param::from(namespace_name.clone())),
                ("text", Param::from(memory.text.clone())),
                ("confidence", Param::from(memory.confidence)),
                ("writer", Param::from(memory.writer.clone())),
                ("valid_from", Param::from(memory.valid_from.clone())),
                ("vector", Param::Vector(memory_vector)),
            ],
        )?)?;
        // Every name and alias of every entity, lowercased, to the entity
        // it resolved to, so a relation may name either side any way.
        let mut resolved: BTreeMap<String, String> = BTreeMap::new();
        for (entity, vector) in memory.entities.iter().zip(entity_vectors) {
            let stored = upsert(&mut tx, &namespace_name, entity, vector)?;
            for key in keys_of(&stored.name, &stored.aliases) {
                resolved.insert(key, stored.id.clone());
            }
            tx.run(
                "MATCH (m:Memory {memory_id: $memory}), (e:Entity {entity_id: $entity})
                 MERGE (m)-[:MENTIONS]->(e)",
                [
                    ("memory", Param::from(id.clone())),
                    ("entity", Param::from(stored.id)),
                ],
            )?
            .summary();
        }
        for relation in &memory.relations {
            let lookup = |name: &str| {
                resolved.get(&key(name)).cloned().ok_or_else(|| {
                    MemoryError::Invalid(format!(
                        "the relation `{}` names `{name}`, which the memory does not mention",
                        relation.predicate
                    ))
                })
            };
            let subject = lookup(&relation.subject)?;
            let object = lookup(&relation.object)?;
            tx.run(
                "MATCH (s:Entity {entity_id: $subject}), (o:Entity {entity_id: $object})
                 CREATE (s)-[:RELATES {predicate: $predicate, memory_id: $memory}]->(o)",
                [
                    ("subject", Param::from(subject)),
                    ("object", Param::from(object)),
                    ("predicate", Param::from(relation.predicate.clone())),
                    ("memory", Param::from(id.clone())),
                ],
            )?
            .summary();
        }
        for source in &memory.derived_from {
            match source {
                Source::Run(trace) => tx
                    .run(
                        "MATCH (m:Memory {memory_id: $memory})
                         MERGE (r:Run {trace_id: $trace})
                         ON CREATE SET r.namespace = $namespace
                         MERGE (m)-[:DERIVED_FROM]->(r)",
                        [
                            ("memory", Param::from(id.clone())),
                            ("trace", Param::from(trace.clone())),
                            ("namespace", Param::from(namespace_name.clone())),
                        ],
                    )?
                    .summary(),
            };
        }
        tx.commit()?;
        Ok(id)
    }

    /// One memory with its provenance, or `None`.
    pub fn get(&self, namespace: &Namespace, id: &str) -> Result<Option<Memory>, MemoryError> {
        let Some(mut graph) = self.graph(namespace, false)? else {
            return Ok(None);
        };
        Ok(read_memories(&mut graph.session, &[id.to_string()])?.remove(id))
    }

    /// Deletes a memory, its edges and the relations it asserted. A memory
    /// it alone superseded is current again; a run reference nothing
    /// derives from any more goes with it. Entities stay.
    pub fn forget(&self, namespace: &Namespace, id: &str) -> Result<(), MemoryError> {
        let _writing = self.writing();
        let mut graph = self.existing(namespace, id)?;
        let mut tx = graph.session.begin()?;
        let memory = [("memory", Param::from(id))];
        for statement in [
            "MATCH (m:Memory {memory_id: $memory})-[:SUPERSEDES]->(old:Memory)
             OPTIONAL MATCH (other:Memory)-[:SUPERSEDES]->(old) WHERE other <> m
             WITH old, count(other) AS others WHERE others = 0
             SET old.valid_to = null",
            "MATCH ()-[r:RELATES {memory_id: $memory}]->() DELETE r",
            "MATCH (m:Memory {memory_id: $memory}) DETACH DELETE m",
        ] {
            tx.run(statement, memory.clone())?.summary();
        }
        tx.run(
            "MATCH (r:Run) WHERE NOT ()-[:DERIVED_FROM]->(r) DELETE r",
            (),
        )?
        .summary();
        tx.commit()?;
        Ok(())
    }

    /// Records that `newer` replaces `older`: an edge between them, and
    /// `older`'s `valid_to` set to `newer`'s `valid_from`. A memory cannot
    /// supersede itself, or one that already supersedes it.
    ///
    /// Governing: ADR-0008 ("a newer fact replaced an older one; the old
    /// one gets `valid_to`").
    pub fn supersede(
        &self,
        namespace: &Namespace,
        newer: &str,
        older: &str,
    ) -> Result<(), MemoryError> {
        if newer == older {
            return Err(MemoryError::Invalid(
                "a memory cannot supersede itself".to_string(),
            ));
        }
        let _writing = self.writing();
        self.existing(namespace, newer)?;
        let mut graph = self.existing(namespace, older)?;
        let pair = [("newer", Param::from(newer)), ("older", Param::from(older))];
        let cycle = first_int(
            &mut graph.session,
            "MATCH p = (o:Memory {memory_id: $older})-[:SUPERSEDES*]->(n:Memory {memory_id: $newer})
             RETURN count(p)",
            pair.clone(),
        )?;
        if cycle.unwrap_or_default() > 0 {
            return Err(MemoryError::Invalid(format!(
                "{older} already supersedes {newer}"
            )));
        }
        graph
            .session
            .run(
                "MATCH (n:Memory {memory_id: $newer}), (o:Memory {memory_id: $older})
                 MERGE (n)-[:SUPERSEDES]->(o)
                 SET o.valid_to = CASE WHEN o.valid_to IS NULL THEN n.valid_from ELSE o.valid_to END",
                pair,
            )?
            .summary();
        Ok(())
    }

    /// Finds the entity any of `entity`'s names resolve to in the namespace,
    /// adding the names it did not know as aliases, or creates it.
    pub async fn upsert_entity(
        &self,
        embedder: &impl Embed,
        namespace: &Namespace,
        entity: &EntityInput,
    ) -> Result<Entity, MemoryError> {
        check_entity(entity)?;
        let vector = embed_all(embedder, std::slice::from_ref(&entity.name))
            .await?
            .into_iter()
            .next()
            .ok_or_else(missing_vector)?;
        let _writing = self.writing();
        let Some(mut graph) = self.graph(namespace, true)? else {
            return Err(missing_graph(namespace));
        };
        let namespace_name = graph.namespace.as_str().to_string();
        let mut tx = graph.session.begin()?;
        let stored = upsert(&mut tx, &namespace_name, entity, vector)?;
        tx.commit()?;
        Ok(stored)
    }

    /// One entity, or `None`.
    pub fn entity(&self, namespace: &Namespace, id: &str) -> Result<Option<Entity>, MemoryError> {
        let Some(mut graph) = self.graph(namespace, false)? else {
            return Ok(None);
        };
        read_entity(&mut graph.session, id)
    }

    /// Folds `absorbed` into `kept`: its mentions and relations move over,
    /// its name and aliases become aliases of `kept`, and it is deleted. A
    /// relation between the two is dropped rather than turned on itself.
    /// Both must be in `namespace`, so no merge crosses one.
    pub fn merge_entities(
        &self,
        namespace: &Namespace,
        kept: &str,
        absorbed: &str,
    ) -> Result<Entity, MemoryError> {
        if kept == absorbed {
            return Err(MemoryError::Invalid(
                "an entity cannot be merged into itself".to_string(),
            ));
        }
        let _writing = self.writing();
        let not_found = |id: &str| MemoryError::NotFound {
            namespace: namespace.to_string(),
            id: id.to_string(),
        };
        let Some(mut graph) = self.graph(namespace, false)? else {
            return Err(not_found(kept));
        };
        let keep = read_entity(&mut graph.session, kept)?.ok_or_else(|| not_found(kept))?;
        let gone = read_entity(&mut graph.session, absorbed)?.ok_or_else(|| not_found(absorbed))?;
        let mut aliases: BTreeSet<String> = keep.aliases.iter().cloned().collect();
        aliases.insert(gone.name.clone());
        aliases.extend(gone.aliases.iter().cloned());
        aliases.retain(|alias| key(alias) != key(&keep.name));
        let aliases: Vec<String> = aliases.into_iter().collect();
        let pair = [
            ("kept", Param::from(kept)),
            ("absorbed", Param::from(absorbed)),
        ];
        let mut tx = graph.session.begin()?;
        for statement in [
            "MATCH (k:Entity {entity_id: $kept}), (a:Entity {entity_id: $absorbed}),
                   (m:Memory)-[:MENTIONS]->(a)
             MERGE (m)-[:MENTIONS]->(k)",
            "MATCH (k:Entity {entity_id: $kept}), (a:Entity {entity_id: $absorbed}),
                   (a)-[r:RELATES]->(o:Entity)
             WHERE o <> a AND o <> k
             CREATE (k)-[:RELATES {predicate: r.predicate, memory_id: r.memory_id}]->(o)",
            "MATCH (k:Entity {entity_id: $kept}), (a:Entity {entity_id: $absorbed}),
                   (o:Entity)-[r:RELATES]->(a)
             WHERE o <> a AND o <> k
             CREATE (o)-[:RELATES {predicate: r.predicate, memory_id: r.memory_id}]->(k)",
            "MATCH (a:Entity {entity_id: $absorbed}) DETACH DELETE a",
        ] {
            tx.run(statement, pair.clone())?.summary();
        }
        tx.run(
            "MATCH (k:Entity {entity_id: $kept}) SET k.aliases = $aliases, k.keys = $keys",
            [
                ("kept", Param::from(kept)),
                ("aliases", Param::from(aliases.clone())),
                ("keys", Param::from(keys_of(&keep.name, &aliases))),
            ],
        )?
        .summary();
        tx.commit()?;
        Ok(Entity { aliases, ..keep })
    }

    /// Hybrid search over the namespace's memories, then the walk through
    /// entities. Matches come first, best first, at most `limit` of them;
    /// then up to `MAX_WALKED` memories the walk reached, nearest first.
    ///
    /// Governing: ADR-0008 ("Retrieval").
    pub async fn search(
        &self,
        embedder: &impl Embed,
        namespace: &Namespace,
        query: &Query,
    ) -> Result<Vec<Hit>, MemoryError> {
        if query.text.trim().is_empty() {
            return Err(MemoryError::Invalid("a search needs some text".to_string()));
        }
        let limit = query.limit.clamp(1, MAX_LIMIT);
        let hops = query.hops.min(MAX_HOPS);
        let vector = embed_all(embedder, std::slice::from_ref(&query.text))
            .await?
            .into_iter()
            .next()
            .ok_or_else(missing_vector)?;
        let Some(mut graph) = self.graph(namespace, false)? else {
            return Ok(Vec::new());
        };
        let candidates = limit.saturating_mul(OVERFETCH);
        // Only the clamped integer is spliced; the vector, the text and the
        // history switch are parameters.
        let statement = format!(
            "CALL engram.search.hybrid({{sources: [
                 {{name: 'dense', vector: {{index: 'memory_embedding', query: $vector, k: {candidates}}}}},
                 {{name: 'lexical', fulltext: {{index: 'memory_text', query: $text, k: {candidates}}}}}
             ], limit: {candidates}}})
             YIELD node, score
             WHERE $history OR node.valid_to IS NULL
             RETURN node.memory_id, score"
        );
        let mut matches: Vec<(String, f64)> = Vec::new();
        for row in graph.session.run(
            &statement,
            [
                ("vector", Param::Vector(vector)),
                ("text", Param::from(query.text.clone())),
                ("history", Param::from(query.include_history)),
            ],
        )? {
            let row = row?;
            if let (Some(id), Some(score)) = (row.str(0), row.float(1))
                && matches.len() < limit
            {
                matches.push((id.to_string(), score));
            }
        }
        let walked = if hops == 0 || matches.is_empty() {
            Vec::new()
        } else {
            walk(&mut graph.session, &matches, hops, query.include_history)?
        };
        let mut ids: Vec<String> = matches.iter().map(|(id, _)| id.clone()).collect();
        ids.extend(walked.iter().map(|(id, _, _)| id.clone()));
        let mut memories = read_memories(&mut graph.session, &ids)?;
        let mut hits = Vec::new();
        for (id, score) in matches {
            if let Some(memory) = memories.remove(&id) {
                hits.push(Hit {
                    memory,
                    score,
                    via: Via::Search,
                });
            }
        }
        for (id, score, via) in walked {
            if let Some(memory) = memories.remove(&id) {
                hits.push(Hit { memory, score, via });
            }
        }
        Ok(hits)
    }

    /// The graph for `namespace` when it holds memory `id`, else not found.
    fn existing(&self, namespace: &Namespace, id: &str) -> Result<Graph, MemoryError> {
        let not_found = || MemoryError::NotFound {
            namespace: namespace.to_string(),
            id: id.to_string(),
        };
        let mut graph = self.graph(namespace, false)?.ok_or_else(not_found)?;
        let count = first_int(
            &mut graph.session,
            "MATCH (m:Memory {memory_id: $memory}) RETURN count(m)",
            [("memory", Param::from(id))],
        )?;
        if count.unwrap_or_default() == 0 {
            return Err(not_found());
        }
        Ok(graph)
    }
}

/// The walk: from each match through the entities it mentions, out along
/// `RELATES` edges up to `hops - 1` of them, to the memories mentioning what
/// it reached. Without history a `RELATES` edge is followed only while the
/// memory that asserted it is current: a superseded fact joins nothing. Each related memory is kept once, at its fewest hops from the
/// best match reaching it, and answered nearest first.
fn walk(
    session: &mut Session,
    matches: &[(String, f64)],
    hops: u32,
    history: bool,
) -> Result<Vec<(String, f64, Via)>, MemoryError> {
    let ids: Vec<String> = matches.iter().map(|(id, _)| id.clone()).collect();
    let relates = hops.saturating_sub(1);
    let statement = format!(
        "UNWIND $ids AS start
         MATCH (m:Memory {{memory_id: start}})-[:MENTIONS]->(e:Entity)
         MATCH p = (e)-[:RELATES*0..{relates}]-(f:Entity)
         WHERE $history OR all(rel IN relationships(p) WHERE EXISTS {{
             MATCH (asserted:Memory {{memory_id: rel.memory_id}}) WHERE asserted.valid_to IS NULL
         }})
         MATCH (f)<-[:MENTIONS]-(r:Memory)
         WHERE NOT r.memory_id IN $ids AND ($history OR r.valid_to IS NULL)
         RETURN start, r.memory_id, f.name, min(length(p)) AS steps"
    );
    let rank: BTreeMap<&str, (usize, f64)> = matches
        .iter()
        .enumerate()
        .map(|(index, (id, score))| (id.as_str(), (index, *score)))
        .collect();
    let mut best: BTreeMap<String, Reach> = BTreeMap::new();
    for row in session.run(
        &statement,
        [
            ("ids", Param::from(ids.clone())),
            ("history", Param::from(history)),
        ],
    )? {
        let row = row?;
        let (Some(start), Some(related), Some(entity), Some(steps)) =
            (row.str(0), row.str(1), row.str(2), row.int(3))
        else {
            continue;
        };
        let Some((index, score)) = rank.get(start).copied() else {
            continue;
        };
        let hop = u32::try_from(steps).unwrap_or(u32::MAX).saturating_add(1);
        let better = best
            .get(related)
            .is_none_or(|old| (hop, index, entity) < (old.hops, old.rank, old.entity.as_str()));
        if better {
            best.insert(
                related.to_string(),
                Reach {
                    hops: hop,
                    rank: index,
                    score,
                    from: start.to_string(),
                    entity: entity.to_string(),
                },
            );
        }
    }
    let mut walked: Vec<(String, Reach)> = best.into_iter().collect();
    walked.sort_by(|(left_id, left), (right_id, right)| {
        (left.hops, left.rank, left_id).cmp(&(right.hops, right.rank, right_id))
    });
    Ok(walked
        .into_iter()
        .take(MAX_WALKED)
        .map(|(id, reach)| {
            let score = reach.score / f64::from(reach.hops.saturating_add(1));
            let via = Via::Walk {
                from: reach.from,
                entity: reach.entity,
                hops: reach.hops,
            };
            (id, score, via)
        })
        .collect())
}

/// How the walk first reached a related memory.
struct Reach {
    /// Hops from the match.
    hops: u32,
    /// The match's place in the search results.
    rank: usize,
    /// The match's score.
    score: f64,
    /// The match's id.
    from: String,
    /// The entity reached.
    entity: String,
}

/// Finds an entity by any of its names, or creates it, inside a write.
fn upsert(
    tx: &mut engram::Transaction<'_>,
    namespace: &str,
    entity: &EntityInput,
    vector: Vec<f32>,
) -> Result<Entity, MemoryError> {
    let wanted = keys_of(&entity.name, &entity.aliases);
    let mut found: Option<Entity> = None;
    for row in tx.run(
        "MATCH (e:Entity) WHERE any(k IN $keys WHERE k IN e.keys)
         RETURN e.entity_id, e.namespace, e.name, e.kind, e.aliases
         ORDER BY e.created_at, e.entity_id LIMIT 1",
        [("keys", Param::from(wanted.clone()))],
    )? {
        found = entity_from(&row?);
    }
    if let Some(existing) = found {
        let mut aliases: BTreeSet<String> = existing.aliases.iter().cloned().collect();
        let known: BTreeSet<String> = keys_of(&existing.name, &existing.aliases)
            .into_iter()
            .collect();
        for name in std::iter::once(&entity.name).chain(&entity.aliases) {
            if !known.contains(&key(name)) && !name.trim().is_empty() {
                aliases.insert(name.trim().to_string());
            }
        }
        let aliases: Vec<String> = aliases.into_iter().collect();
        tx.run(
            "MATCH (e:Entity {entity_id: $id}) SET e.aliases = $aliases, e.keys = $keys",
            [
                ("id", Param::from(existing.id.clone())),
                ("aliases", Param::from(aliases.clone())),
                ("keys", Param::from(keys_of(&existing.name, &aliases))),
            ],
        )?
        .summary();
        return Ok(Entity {
            aliases,
            ..existing
        });
    }
    let name = entity.name.trim().to_string();
    let mut aliases: Vec<String> = entity
        .aliases
        .iter()
        .map(|alias| alias.trim().to_string())
        .filter(|alias| !alias.is_empty() && key(alias) != key(&name))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    aliases.dedup_by_key(|alias| key(alias));
    let mut created = None;
    for row in tx.run(
        "CREATE (e:Entity {entity_id: randomUUID(), namespace: $namespace, name: $name,
                           kind: $kind, aliases: $aliases, keys: $keys, created_at: datetime()})
         WITH e CALL db.create.setNodeVectorProperty(e, 'embedding', $vector)
         RETURN e.entity_id, e.namespace, e.name, e.kind, e.aliases",
        [
            ("namespace", Param::from(namespace)),
            ("name", Param::from(name.clone())),
            ("kind", Param::from(entity.kind.name())),
            ("aliases", Param::from(aliases.clone())),
            ("keys", Param::from(keys_of(&name, &aliases))),
            ("vector", Param::Vector(vector)),
        ],
    )? {
        created = entity_from(&row?);
    }
    created.ok_or_else(|| MemoryError::Invalid(format!("the entity `{name}` was not written")))
}

fn read_entity(session: &mut Session, id: &str) -> Result<Option<Entity>, MemoryError> {
    let mut found = None;
    for row in session.run(
        "MATCH (e:Entity {entity_id: $id})
         RETURN e.entity_id, e.namespace, e.name, e.kind, e.aliases",
        [("id", Param::from(id))],
    )? {
        found = entity_from(&row?);
    }
    Ok(found)
}

fn entity_from(row: &Row) -> Option<Entity> {
    let mut aliases = strings(row.get(4));
    aliases.sort();
    Some(Entity {
        id: row.str(0)?.to_string(),
        namespace: row.str(1)?.to_string(),
        name: row.str(2)?.to_string(),
        kind: EntityKind::parse(row.str(3).unwrap_or_default()),
        aliases,
    })
}

/// The memories with these ids, with their entities and provenance, keyed
/// by id. An id the graph does not hold is left out.
fn read_memories(
    session: &mut Session,
    ids: &[String],
) -> Result<BTreeMap<String, Memory>, MemoryError> {
    let mut memories = BTreeMap::new();
    if ids.is_empty() {
        return Ok(memories);
    }
    for row in session.run(
        "UNWIND $ids AS id
         MATCH (m:Memory {memory_id: id})
         OPTIONAL MATCH (m)-[:MENTIONS]->(e:Entity)
         WITH m, collect(DISTINCT e.name) AS entities
         OPTIONAL MATCH (m)-[:DERIVED_FROM]->(r:Run)
         WITH m, entities, collect(DISTINCT r.trace_id) AS runs
         OPTIONAL MATCH (m)-[:SUPERSEDES]->(o:Memory)
         WITH m, entities, runs, collect(DISTINCT o.memory_id) AS supersedes
         OPTIONAL MATCH (n:Memory)-[:SUPERSEDES]->(m)
         RETURN m.memory_id, m.namespace, m.text, m.confidence,
                toString(m.valid_from), toString(m.valid_to), m.writer,
                entities, runs, supersedes, collect(DISTINCT n.memory_id)",
        [("ids", Param::from(ids.to_vec()))],
    )? {
        let row = row?;
        let Some(id) = row.str(0) else { continue };
        let sorted = |index| {
            let mut values = strings(row.get(index));
            values.sort();
            values
        };
        let memory = Memory {
            id: id.to_string(),
            namespace: row.str(1).unwrap_or_default().to_string(),
            text: row.str(2).unwrap_or_default().to_string(),
            confidence: row.float(3).unwrap_or_default(),
            valid_from: row.str(4).map(str::to_string),
            valid_to: row.str(5).map(str::to_string),
            entities: sorted(7),
            provenance: Provenance {
                writer: row.str(6).unwrap_or_default().to_string(),
                derived_from: sorted(8).into_iter().map(Source::Run).collect(),
                supersedes: sorted(9),
                superseded_by: sorted(10),
            },
        };
        memories.insert(id.to_string(), memory);
    }
    Ok(memories)
}

/// Embeds `texts` with the wall clock as the breaker's.
async fn embed_all(embedder: &impl Embed, texts: &[String]) -> Result<Vec<Vec<f32>>, MemoryError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let vectors = embedder.embed(texts, now).await?;
    if vectors.len() != texts.len() {
        return Err(missing_vector());
    }
    Ok(vectors)
}

fn check_memory(memory: &NewMemory) -> Result<(), MemoryError> {
    if memory.text.trim().is_empty() {
        return Err(MemoryError::Invalid("a memory needs some text".to_string()));
    }
    if !(0.0..=1.0).contains(&memory.confidence) {
        return Err(MemoryError::Invalid(
            "confidence is a number from 0 to 1".to_string(),
        ));
    }
    if memory.writer.trim().is_empty() {
        return Err(MemoryError::Invalid(
            "a memory needs its writer's name".to_string(),
        ));
    }
    for relation in &memory.relations {
        if relation.predicate.trim().is_empty() {
            return Err(MemoryError::Invalid(
                "a relation needs a predicate".to_string(),
            ));
        }
    }
    memory.entities.iter().try_for_each(check_entity)
}

fn check_entity(entity: &EntityInput) -> Result<(), MemoryError> {
    if entity.name.trim().is_empty() {
        return Err(MemoryError::Invalid("an entity needs a name".to_string()));
    }
    Ok(())
}

/// The form names are matched in: trimmed and lowercased.
fn key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The match keys of a name and its aliases, deduplicated.
fn keys_of(name: &str, aliases: &[String]) -> Vec<String> {
    std::iter::once(name)
        .chain(aliases.iter().map(String::as_str))
        .map(key)
        .filter(|key| !key.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn strings(value: Option<ValueRef<'_>>) -> Vec<String> {
    value
        .and_then(|value| value.as_list())
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn first_int(
    session: &mut Session,
    text: &str,
    params: impl Into<Params>,
) -> Result<Option<i64>, MemoryError> {
    let mut value = None;
    for row in session.run(text, params)? {
        value = value.or(row?.int(0));
    }
    Ok(value)
}

fn single_string(rows: engram::Rows<'_>) -> Result<String, MemoryError> {
    let mut value = None;
    for row in rows {
        value = value.or(row?.str(0).map(str::to_string));
    }
    value.ok_or_else(|| MemoryError::Invalid("the graph returned no id".to_string()))
}

fn graph_number(number: i64) -> Result<u32, MemoryError> {
    u32::try_from(number)
        .map_err(|_| MemoryError::Invalid(format!("graph number {number} is out of range")))
}

fn missing_vector() -> MemoryError {
    MemoryError::Embed(EmbedError::Body("a vector is missing".to_string()))
}

fn missing_graph(namespace: &Namespace) -> MemoryError {
    MemoryError::Invalid(format!("namespace {namespace} could not be opened"))
}

/// Registers `namespace` on the next free graph, in one transaction.
fn allocate(session: &mut Session, namespace: &Namespace) -> Result<u32, MemoryError> {
    let mut tx = session.begin()?;
    let mut highest = None;
    for row in tx.run("MATCH (n:Namespace) RETURN max(n.graph)", ())? {
        highest = highest.or(row?.int(0));
    }
    let highest = highest.unwrap_or(i64::from(TRACE_GRAPH));
    let next = graph_number(highest.max(i64::from(TRACE_GRAPH)).saturating_add(1))?;
    tx.run(
        "CREATE (:Namespace {name: $name, graph: $graph, created_at: datetime()})",
        [
            ("name", Param::from(namespace.as_str())),
            ("graph", Param::from(next)),
        ],
    )?
    .summary();
    tx.commit()?;
    Ok(next)
}

/// Refuses a registry entry pointing at the trace graph or below it, before
/// anything is migrated or run there.
fn trace_graph_refused(namespace: &Namespace, number: u32) -> Result<(), MemoryError> {
    if number <= TRACE_GRAPH {
        return Err(MemoryError::Invalid(format!(
            "namespace {namespace} is registered on the trace graph"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_names_are_plain() {
        for good in ["joe", "agents", "a-b_c", "0"] {
            assert!(Namespace::new(good).is_ok(), "{good}");
        }
        let long = "a".repeat(MAX_NAMESPACE + 1);
        for bad in ["", "Joe", "-joe", "_joe", "jo e", "joe/1", long.as_str()] {
            assert!(Namespace::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_are_trimmed_lowercased_and_unique() {
        assert_eq!(
            keys_of(
                " Acme ",
                &[
                    "ACME".to_string(),
                    "Acme Energy".to_string(),
                    " ".to_string()
                ]
            ),
            vec!["acme".to_string(), "acme energy".to_string()]
        );
    }

    #[test]
    fn entity_kinds_round_trip() {
        for kind in [
            EntityKind::Person,
            EntityKind::Organisation,
            EntityKind::Account,
            EntityKind::Place,
            EntityKind::Thing,
        ] {
            assert_eq!(EntityKind::parse(kind.name()), kind);
        }
        assert_eq!(EntityKind::parse("Spaceship"), EntityKind::Thing);
    }
}
