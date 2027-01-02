//! The memory store: saves, entities, supersession, forgetting, merging,
//! search with its walk, and the namespace boundary, over an in-memory
//! database, one on disk, and the store a running server holds.
//!
//! @joestump 01/01/2027 - Added with issue #42.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lattice_shell::embedding::EmbedError;
use lattice_shell::memory::{
    Embed, EntityInput, EntityKind, MemoryError, MemoryStore, Namespace, NewMemory, Query,
    Relation, Source, Via,
};
use lattice_shell::store::Store;

use super::common;

/// Bag-of-words vectors: each word lands in one of 31 buckets, and a last
/// constant bucket keeps every vector off zero, which a cosine index
/// refuses. Texts sharing words are near; texts sharing none are not.
#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
}

impl Embed for Fake {
    async fn embed(&self, texts: &[String], _now: Duration) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|text| bag(text)).collect())
    }
}

fn bag(text: &str) -> Vec<f32> {
    let mut vector = vec![0.0f32; 32];
    for word in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let bucket = word.bytes().fold(7u32, |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u32::from(byte))
        }) % 31;
        vector[bucket as usize] += 1.0;
    }
    vector[31] = 0.1;
    vector
}

/// An endpoint that is down.
struct Down;

impl Embed for Down {
    async fn embed(&self, _: &[String], _: Duration) -> Result<Vec<Vec<f32>>, EmbedError> {
        Err(EmbedError::Timeout)
    }
}

fn ns(name: &str) -> Namespace {
    Namespace::new(name).unwrap()
}

fn entity(name: &str, kind: EntityKind, aliases: &[&str]) -> EntityInput {
    EntityInput {
        name: name.to_string(),
        kind,
        aliases: aliases.iter().map(|a| (*a).to_string()).collect(),
    }
}

fn memory(text: &str, entities: Vec<EntityInput>) -> NewMemory {
    NewMemory {
        text: text.to_string(),
        confidence: 0.9,
        valid_from: None,
        writer: "joe-laptop".to_string(),
        entities,
        relations: Vec::new(),
        derived_from: Vec::new(),
    }
}

fn memories() -> MemoryStore {
    MemoryStore::new(Store::open(None).unwrap()).unwrap()
}

fn ids(hits: &[lattice_shell::memory::Hit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.memory.id.as_str()).collect()
}

#[tokio::test]
async fn a_saved_memory_reads_back_with_its_entities_and_provenance() {
    let store = memories();
    let joe = ns("joe");
    let mut new = memory(
        "I pay Acme Energy for electricity",
        vec![
            entity("Acme Energy", EntityKind::Organisation, &["Acme"]),
            entity("Joe", EntityKind::Person, &[]),
        ],
    );
    new.valid_from = Some("2026-03-01T00:00:00Z".to_string());
    new.relations = vec![Relation {
        subject: "joe".to_string(),
        predicate: "pays".to_string(),
        object: "acme".to_string(),
    }];
    new.derived_from = vec![Source::Run("0102030405060708090a0b0c0d0e0f10".to_string())];
    let id = store.save(&Fake::default(), &joe, &new).await.unwrap();

    let got = store.get(&joe, &id).unwrap().expect("the memory");
    assert_eq!(got.id, id);
    assert_eq!(got.namespace, "joe");
    assert_eq!(got.text, "I pay Acme Energy for electricity");
    assert!((got.confidence - 0.9).abs() < 1e-9);
    assert_eq!(got.valid_from.as_deref(), Some("2026-03-01T00:00:00Z"));
    assert_eq!(got.valid_to, None);
    assert_eq!(got.entities, vec!["Acme Energy", "Joe"]);
    assert_eq!(got.provenance.writer, "joe-laptop");
    assert_eq!(
        got.provenance.derived_from,
        vec![Source::Run("0102030405060708090a0b0c0d0e0f10".to_string())]
    );
    assert!(store.get(&joe, "no-such-id").unwrap().is_none());
}

#[tokio::test]
async fn a_memory_without_valid_from_is_valid_from_now() {
    let store = memories();
    let id = store
        .save(
            &Fake::default(),
            &ns("joe"),
            &memory("water from Thames Water", vec![]),
        )
        .await
        .unwrap();
    let got = store.get(&ns("joe"), &id).unwrap().unwrap();
    assert!(got.valid_from.is_some_and(|at| at.starts_with("20")));
}

#[tokio::test]
async fn an_entity_named_by_an_alias_resolves_to_the_one_entity() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let first = store
        .upsert_entity(
            &fake,
            &joe,
            &entity("Acme Energy", EntityKind::Organisation, &["Acme"]),
        )
        .await
        .unwrap();
    let second = store
        .upsert_entity(
            &fake,
            &joe,
            &entity("ACME", EntityKind::Thing, &["Acme Power"]),
        )
        .await
        .unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.name, "Acme Energy");
    assert_eq!(
        second.kind,
        EntityKind::Organisation,
        "the first kind stays"
    );
    assert_eq!(second.aliases, vec!["Acme", "Acme Power"]);
    let by_new_alias = store
        .upsert_entity(&fake, &joe, &entity("acme power", EntityKind::Thing, &[]))
        .await
        .unwrap();
    assert_eq!(by_new_alias.id, first.id);
    assert_eq!(
        store.entity(&joe, &first.id).unwrap().unwrap().aliases,
        vec!["Acme", "Acme Power"]
    );

    // Two memories naming it differently mention the one entity.
    let one = store
        .save(
            &fake,
            &joe,
            &memory(
                "Acme bills monthly",
                vec![entity("Acme", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let two = store
        .save(
            &fake,
            &joe,
            &memory(
                "Acme Power raised prices",
                vec![entity("Acme Power", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        store.get(&joe, &one).unwrap().unwrap().entities,
        vec!["Acme Energy"]
    );
    assert_eq!(
        store.get(&joe, &two).unwrap().unwrap().entities,
        vec!["Acme Energy"]
    );
}

#[tokio::test]
async fn a_relation_naming_an_unmentioned_entity_writes_nothing() {
    let store = memories();
    let joe = ns("joe");
    let mut new = memory(
        "Joe pays Acme",
        vec![entity("Joe", EntityKind::Person, &[])],
    );
    new.relations = vec![Relation {
        subject: "Joe".to_string(),
        predicate: "pays".to_string(),
        object: "Acme".to_string(),
    }];
    let refused = store.save(&Fake::default(), &joe, &new).await;
    assert!(
        matches!(refused, Err(MemoryError::Invalid(_))),
        "{refused:?}"
    );
    let found = store
        .search(&Fake::default(), &joe, &Query::new("Joe pays Acme"))
        .await
        .unwrap();
    assert!(
        found.is_empty(),
        "the transaction was rolled back: {found:?}"
    );
}

#[tokio::test]
async fn bad_input_is_refused_before_anything_is_embedded() {
    let store = memories();
    let fake = Fake::default();
    for bad in [
        memory("  ", vec![]),
        NewMemory {
            confidence: 1.5,
            ..memory("x", vec![])
        },
        NewMemory {
            confidence: f64::NAN,
            ..memory("x", vec![])
        },
        NewMemory {
            writer: String::new(),
            ..memory("x", vec![])
        },
        memory("x", vec![entity(" ", EntityKind::Thing, &[])]),
    ] {
        let refused = store.save(&fake, &ns("joe"), &bad).await;
        assert!(
            matches!(refused, Err(MemoryError::Invalid(_))),
            "{refused:?}"
        );
    }
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    assert!(Namespace::new("Not A Namespace").is_err());
}

#[tokio::test]
async fn an_embedding_failure_writes_nothing() {
    let backing = Store::open(None).unwrap();
    let store = MemoryStore::new(backing.clone()).unwrap();
    let refused = store
        .save(&Down, &ns("joe"), &memory("I use Acme", vec![]))
        .await;
    assert!(
        matches!(refused, Err(MemoryError::Embed(EmbedError::Timeout))),
        "{refused:?}"
    );
    let registered = backing
        .query("MATCH (n:Namespace) RETURN count(n)")
        .unwrap();
    assert_eq!(registered[0][0], "0", "no namespace was created");
}

#[tokio::test]
async fn a_superseded_memory_is_history_and_default_search_omits_it() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let acme = || vec![entity("Acme Energy", EntityKind::Organisation, &[])];
    let mut old = memory("my electricity supplier is Acme Energy", acme());
    old.valid_from = Some("2025-01-01T00:00:00Z".to_string());
    let old = store.save(&fake, &joe, &old).await.unwrap();
    let mut new = memory("my electricity supplier is Bolt Power now", vec![]);
    new.valid_from = Some("2026-06-01T00:00:00Z".to_string());
    let new = store.save(&fake, &joe, &new).await.unwrap();

    store.supersede(&joe, &new, &old).unwrap();

    let old_memory = store.get(&joe, &old).unwrap().unwrap();
    assert_eq!(old_memory.valid_to.as_deref(), Some("2026-06-01T00:00:00Z"));
    assert_eq!(old_memory.provenance.superseded_by, vec![new.clone()]);
    let new_memory = store.get(&joe, &new).unwrap().unwrap();
    assert_eq!(new_memory.provenance.supersedes, vec![old.clone()]);
    assert_eq!(new_memory.valid_to, None);

    let current = store
        .search(&fake, &joe, &Query::new("electricity supplier"))
        .await
        .unwrap();
    assert_eq!(ids(&current), vec![new.as_str()]);
    let history = store
        .search(
            &fake,
            &joe,
            &Query {
                include_history: true,
                ..Query::new("electricity supplier")
            },
        )
        .await
        .unwrap();
    let found = ids(&history);
    assert!(
        found.contains(&old.as_str()) && found.contains(&new.as_str()),
        "{found:?}"
    );

    // Self and cycles are refused; a missing id is not found.
    assert!(matches!(
        store.supersede(&joe, &new, &new),
        Err(MemoryError::Invalid(_))
    ));
    assert!(matches!(
        store.supersede(&joe, &old, &new),
        Err(MemoryError::Invalid(_))
    ));
    assert!(matches!(
        store.supersede(&joe, &new, "missing"),
        Err(MemoryError::NotFound { .. })
    ));
}

#[tokio::test]
async fn forgetting_deletes_the_memory_and_its_relations_and_restores_what_it_superseded() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let old = store
        .save(
            &fake,
            &joe,
            &memory(
                "Joe banks with Harbour Bank",
                vec![entity("Harbour Bank", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let mut wrong = memory(
        "Joe banks with Lantern Bank",
        vec![
            entity("Joe", EntityKind::Person, &[]),
            entity("Lantern Bank", EntityKind::Organisation, &[]),
        ],
    );
    wrong.relations = vec![Relation {
        subject: "Joe".to_string(),
        predicate: "banks_with".to_string(),
        object: "Lantern Bank".to_string(),
    }];
    wrong.derived_from = vec![Source::Run("aa".repeat(16))];
    let wrong = store.save(&fake, &joe, &wrong).await.unwrap();
    store.supersede(&joe, &wrong, &old).unwrap();
    assert!(store.get(&joe, &old).unwrap().unwrap().valid_to.is_some());

    store.forget(&joe, &wrong).unwrap();

    assert!(store.get(&joe, &wrong).unwrap().is_none());
    let restored = store.get(&joe, &old).unwrap().unwrap();
    assert_eq!(restored.valid_to, None, "nothing supersedes it any more");
    assert!(restored.provenance.superseded_by.is_empty());
    // The entities stay; the relation the memory asserted goes with it, so
    // a walk from a memory about Joe no longer reaches Lantern Bank.
    let joe_entity = store
        .upsert_entity(&fake, &joe, &entity("Joe", EntityKind::Person, &[]))
        .await
        .unwrap();
    assert_eq!(joe_entity.name, "Joe");
    let about_joe = store
        .save(
            &fake,
            &joe,
            &memory(
                "Joe lives in Dublin",
                vec![entity("Joe", EntityKind::Person, &[])],
            ),
        )
        .await
        .unwrap();
    let lantern = store
        .save(
            &fake,
            &joe,
            &memory(
                "Lantern Bank closes at five",
                vec![entity("Lantern Bank", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let found = store
        .search(
            &fake,
            &joe,
            &Query {
                limit: 1,
                ..Query::new("Joe lives in Dublin")
            },
        )
        .await
        .unwrap();
    assert_eq!(found[0].memory.id, about_joe);
    assert!(!ids(&found).contains(&lantern.as_str()), "{found:?}");
    assert!(matches!(
        store.forget(&joe, &wrong),
        Err(MemoryError::NotFound { .. })
    ));
}

/// Three memories in a chain: A mentions Acme, B mentions Acme and Dublin
/// and says Acme is located in Dublin, C mentions only Dublin.
async fn chain(store: &MemoryStore, namespace: &Namespace) -> (String, String, String) {
    let fake = Fake::default();
    let a = store
        .save(
            &fake,
            namespace,
            &memory(
                "I pay my electricity bill to Acme",
                vec![entity("Acme", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let mut b = memory(
        "the Acme office sits on the quay",
        vec![
            entity("Acme", EntityKind::Organisation, &[]),
            entity("Dublin", EntityKind::Place, &[]),
        ],
    );
    b.relations = vec![Relation {
        subject: "Acme".to_string(),
        predicate: "located_in".to_string(),
        object: "Dublin".to_string(),
    }];
    let b = store.save(&fake, namespace, &b).await.unwrap();
    let c = store
        .save(
            &fake,
            namespace,
            &memory(
                "rain is forecast all week",
                vec![entity("Dublin", EntityKind::Place, &[])],
            ),
        )
        .await
        .unwrap();
    (a, b, c)
}

#[tokio::test]
async fn search_walks_through_entities_to_related_memories_within_its_hops() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let (a, b, c) = chain(&store, &joe).await;
    let query = || Query {
        limit: 1,
        ..Query::new("electricity bill")
    };

    let found = store.search(&fake, &joe, &query()).await.unwrap();
    assert_eq!(ids(&found), vec![a.as_str(), b.as_str(), c.as_str()]);
    assert_eq!(found[0].via, Via::Search);
    assert!(
        (found[0].score - 1.0).abs() < 1e-9,
        "the best match scores 1"
    );
    assert_eq!(
        found[1].via,
        Via::Walk {
            from: a.clone(),
            entity: "Acme".to_string(),
            hops: 1
        }
    );
    assert_eq!(
        found[2].via,
        Via::Walk {
            from: a.clone(),
            entity: "Dublin".to_string(),
            hops: 2
        }
    );
    assert!(found[1].score > found[2].score);
    // Every result carries its provenance.
    assert!(
        found
            .iter()
            .all(|hit| hit.memory.provenance.writer == "joe-laptop")
    );

    let one_hop = store
        .search(&fake, &joe, &Query { hops: 1, ..query() })
        .await
        .unwrap();
    assert_eq!(ids(&one_hop), vec![a.as_str(), b.as_str()]);
    let no_walk = store
        .search(&fake, &joe, &Query { hops: 0, ..query() })
        .await
        .unwrap();
    assert_eq!(ids(&no_walk), vec![a.as_str()]);
}

#[tokio::test]
async fn the_walk_skips_superseded_memories_unless_history_is_asked_for() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let (a, b, _) = chain(&store, &joe).await;
    let newer = store
        .save(&fake, &joe, &memory("the office moved inland", vec![]))
        .await
        .unwrap();
    store.supersede(&joe, &newer, &b).unwrap();
    let query = Query {
        limit: 1,
        hops: 1,
        ..Query::new("electricity bill")
    };
    let found = store.search(&fake, &joe, &query).await.unwrap();
    assert_eq!(ids(&found), vec![a.as_str()]);
    let history = store
        .search(
            &fake,
            &joe,
            &Query {
                include_history: true,
                ..query
            },
        )
        .await
        .unwrap();
    assert_eq!(ids(&history), vec![a.as_str(), b.as_str()]);
}

/// "Joe uses Acme" was superseded, so the relation it asserted is history
/// too: a default walk from a memory about Joe must not reach Acme through
/// it, while a walk with history does.
#[tokio::test]
async fn the_walk_follows_no_relation_a_superseded_memory_asserted() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let mut old = memory(
        "Joe uses Acme for electricity",
        vec![
            entity("Joe", EntityKind::Person, &[]),
            entity("Acme", EntityKind::Organisation, &[]),
        ],
    );
    old.relations = vec![Relation {
        subject: "Joe".to_string(),
        predicate: "uses".to_string(),
        object: "Acme".to_string(),
    }];
    let old = store.save(&fake, &joe, &old).await.unwrap();
    let newer = store
        .save(&fake, &joe, &memory("switched supplier in June", vec![]))
        .await
        .unwrap();
    store.supersede(&joe, &newer, &old).unwrap();
    let dublin = store
        .save(
            &fake,
            &joe,
            &memory(
                "Joe lives in Dublin",
                vec![entity("Joe", EntityKind::Person, &[])],
            ),
        )
        .await
        .unwrap();
    let acme = store
        .save(
            &fake,
            &joe,
            &memory(
                "the depot closes at five",
                vec![entity("Acme", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let query = Query {
        limit: 1,
        ..Query::new("Joe lives in Dublin")
    };

    let current = store.search(&fake, &joe, &query).await.unwrap();
    assert_eq!(ids(&current), vec![dublin.as_str()]);
    let history = store
        .search(
            &fake,
            &joe,
            &Query {
                include_history: true,
                ..query
            },
        )
        .await
        .unwrap();
    assert!(ids(&history).contains(&acme.as_str()), "{history:?}");
}

#[tokio::test]
async fn merging_two_entities_moves_their_mentions_relations_and_names() {
    let store = memories();
    let joe = ns("joe");
    let fake = Fake::default();
    let acme = store
        .upsert_entity(
            &fake,
            &joe,
            &entity("Acme Energy", EntityKind::Organisation, &[]),
        )
        .await
        .unwrap();
    let power = store
        .upsert_entity(
            &fake,
            &joe,
            &entity("Acme Power", EntityKind::Organisation, &["AP"]),
        )
        .await
        .unwrap();
    assert_ne!(acme.id, power.id);
    let first = store
        .save(
            &fake,
            &joe,
            &memory(
                "electricity from Acme Energy",
                vec![entity("Acme Energy", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let mut second = memory(
        "the AP depot is in Cork",
        vec![
            entity("Acme Power", EntityKind::Organisation, &[]),
            entity("Cork", EntityKind::Place, &[]),
        ],
    );
    second.relations = vec![Relation {
        subject: "AP".to_string(),
        predicate: "located_in".to_string(),
        object: "Cork".to_string(),
    }];
    let second = store.save(&fake, &joe, &second).await.unwrap();
    let cork = store
        .save(
            &fake,
            &joe,
            &memory(
                "Cork had sun today",
                vec![entity("Cork", EntityKind::Place, &[])],
            ),
        )
        .await
        .unwrap();
    let query = Query {
        limit: 1,
        ..Query::new("electricity")
    };
    let before = store.search(&fake, &joe, &query).await.unwrap();
    assert_eq!(ids(&before), vec![first.as_str()], "two entities, no path");

    let merged = store.merge_entities(&joe, &acme.id, &power.id).unwrap();

    assert_eq!(merged.id, acme.id);
    assert_eq!(merged.aliases, vec!["AP", "Acme Power"]);
    assert!(store.entity(&joe, &power.id).unwrap().is_none());
    assert_eq!(
        store.get(&joe, &second).unwrap().unwrap().entities,
        vec!["Acme Energy", "Cork"]
    );
    let after = store.search(&fake, &joe, &query).await.unwrap();
    assert_eq!(
        ids(&after),
        vec![first.as_str(), second.as_str(), cork.as_str()]
    );
    // The absorbed names now resolve to the kept entity.
    let again = store
        .upsert_entity(&fake, &joe, &entity("ap", EntityKind::Thing, &[]))
        .await
        .unwrap();
    assert_eq!(again.id, acme.id);
    assert!(matches!(
        store.merge_entities(&joe, &acme.id, &acme.id),
        Err(MemoryError::Invalid(_))
    ));
    assert!(matches!(
        store.merge_entities(&joe, &acme.id, &power.id),
        Err(MemoryError::NotFound { .. })
    ));
}

#[tokio::test]
async fn no_read_search_write_or_merge_crosses_a_namespace() {
    let backing = Store::open(None).unwrap();
    let store = MemoryStore::new(backing.clone()).unwrap();
    let fake = Fake::default();
    let joe = ns("joe");
    let agents = ns("agents");
    let never = ns("never-written");
    let (a, b, _) = chain(&store, &joe).await;
    let joe_acme = store
        .upsert_entity(&fake, &joe, &entity("Acme", EntityKind::Organisation, &[]))
        .await
        .unwrap();

    // Reads: nothing of joe's is visible from agents, or from a namespace
    // nothing was written to, and a read creates no namespace.
    for other in [&agents, &never] {
        assert!(store.get(other, &a).unwrap().is_none());
        assert!(store.entity(other, &joe_acme.id).unwrap().is_none());
        let found = store
            .search(
                &fake,
                other,
                &Query {
                    include_history: true,
                    ..Query::new("electricity bill Acme")
                },
            )
            .await
            .unwrap();
        assert!(found.is_empty(), "{found:?}");
    }
    let registered = backing
        .query("MATCH (n:Namespace) RETURN n.name ORDER BY n.name")
        .unwrap();
    assert_eq!(registered, vec![vec!["joe".to_string()]]);

    // Writes: agents resolves the same name to its own entity, and its
    // memories never join joe's walk.
    let agents_acme = store
        .upsert_entity(
            &fake,
            &agents,
            &entity("Acme", EntityKind::Organisation, &[]),
        )
        .await
        .unwrap();
    assert_ne!(agents_acme.id, joe_acme.id);
    assert_eq!(agents_acme.namespace, "agents");
    let theirs = store
        .save(
            &fake,
            &agents,
            &memory(
                "Acme electricity bill is overdue",
                vec![entity("Acme", EntityKind::Organisation, &[])],
            ),
        )
        .await
        .unwrap();
    let joe_found = store
        .search(
            &fake,
            &joe,
            &Query {
                include_history: true,
                ..Query::new("Acme electricity bill is overdue")
            },
        )
        .await
        .unwrap();
    assert!(!ids(&joe_found).contains(&theirs.as_str()));
    assert!(joe_found.iter().all(|hit| hit.memory.namespace == "joe"));
    let agents_found = store
        .search(&fake, &agents, &Query::new("electricity bill"))
        .await
        .unwrap();
    assert_eq!(ids(&agents_found), vec![theirs.as_str()]);

    // Changes: forgetting, superseding and merging by another namespace's
    // ids find nothing, and leave joe's nodes alone.
    assert!(matches!(
        store.forget(&agents, &a),
        Err(MemoryError::NotFound { .. })
    ));
    assert!(matches!(
        store.supersede(&agents, &theirs, &a),
        Err(MemoryError::NotFound { .. })
    ));
    assert!(matches!(
        store.merge_entities(&agents, &agents_acme.id, &joe_acme.id),
        Err(MemoryError::NotFound { .. })
    ));
    assert!(matches!(
        store.forget(&never, &a),
        Err(MemoryError::NotFound { .. })
    ));
    assert!(store.get(&joe, &a).unwrap().is_some());
    assert!(store.get(&joe, &b).unwrap().unwrap().valid_to.is_none());
    assert!(store.entity(&joe, &joe_acme.id).unwrap().is_some());

    // The trace graph holds no memory or entity of any namespace.
    let leaked = backing
        .query("MATCH (n) WHERE n:Memory OR n:Entity RETURN count(n)")
        .unwrap();
    assert_eq!(leaked[0][0], "0");
}

/// Two stores over one database (the HTTP and MCP surfaces will each hold
/// one) keep separate graph caches, so only the registry stands between two
/// new namespaces and the same graph number. Before the registry refused a
/// taken number, eight threads registering at once put eight namespaces on
/// graph 2, where each read the others' memories.
#[test]
fn stores_registering_at_once_never_share_a_graph() {
    let backing = Store::open(None).unwrap();
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let backing = backing.clone();
            std::thread::spawn(move || {
                let store = MemoryStore::new(backing).unwrap();
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let mut saved = Vec::new();
                    for index in 0..4 {
                        let namespace = ns(&format!("t{thread}-{index}"));
                        let id = store
                            .save(&Fake::default(), &namespace, &memory("hello", vec![]))
                            .await
                            .unwrap();
                        saved.push((namespace, id));
                    }
                    saved
                })
            })
        })
        .collect();
    let saved: Vec<(Namespace, String)> = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect();

    let shared = backing
        .query("MATCH (n:Namespace) WITH n.graph AS graph, count(n) AS names WHERE names > 1 RETURN graph")
        .unwrap();
    assert!(
        shared.is_empty(),
        "graphs holding two namespaces: {shared:?}"
    );
    let store = MemoryStore::new(backing).unwrap();
    for (namespace, id) in &saved {
        let found = store
            .search(&Fake::default(), namespace, &Query::new("hello"))
            .await_blocking();
        assert_eq!(ids(&found), vec![id.as_str()], "{namespace}");
    }
}

/// `search` from a plain test: a current-thread runtime for one call.
trait Blocking {
    type Output;
    fn await_blocking(self) -> Self::Output;
}

impl<F: std::future::Future<Output = Result<Vec<lattice_shell::memory::Hit>, MemoryError>>> Blocking
    for F
{
    type Output = Vec<lattice_shell::memory::Hit>;
    fn await_blocking(self) -> Self::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(self)
            .unwrap()
    }
}

#[tokio::test]
async fn a_namespace_registered_on_the_trace_graph_is_refused_before_it_is_touched() {
    let backing = Store::open(None).unwrap();
    let store = MemoryStore::new(backing.clone()).unwrap();
    backing
        .query("CREATE (:Namespace {name: 'bent', graph: 1})")
        .unwrap();
    let refused = store
        .save(&Fake::default(), &ns("bent"), &memory("hello", vec![]))
        .await;
    assert!(
        matches!(refused, Err(MemoryError::Invalid(_))),
        "{refused:?}"
    );
    assert!(matches!(
        store.get(&ns("bent"), "any"),
        Err(MemoryError::Invalid(_))
    ));
    let memories = backing.query("MATCH (m:Memory) RETURN count(m)").unwrap();
    assert_eq!(
        memories[0][0], "0",
        "nothing was written to the trace graph"
    );
    // The memory schema was not applied to the trace graph either: its
    // uniqueness constraint would refuse the second of these.
    backing
        .query("CREATE (:Memory {memory_id: 'twin'}), (:Memory {memory_id: 'twin'})")
        .expect("the trace graph has no memory schema");
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lattice-memory-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[tokio::test]
async fn namespaces_and_their_memories_survive_a_restart_on_disk() {
    let dir = temp_dir("restart");
    let fake = Fake::default();
    let (joe_id, agents_id) = {
        let backing = Store::open(Some(&dir)).unwrap();
        let store = MemoryStore::new(backing.clone()).unwrap();
        let joe_id = store
            .save(
                &fake,
                &ns("joe"),
                &memory("I use Acme for electricity", vec![]),
            )
            .await
            .unwrap();
        let agents_id = store
            .save(
                &fake,
                &ns("agents"),
                &memory("retry flaky builds once", vec![]),
            )
            .await
            .unwrap();
        backing.close().unwrap();
        (joe_id, agents_id)
    };
    let backing = Store::open(Some(&dir)).unwrap();
    let store = MemoryStore::new(backing.clone()).unwrap();
    // A namespace first written after the restart gets a graph of its own,
    // not one an earlier namespace holds.
    let later = store
        .save(&fake, &ns("later"), &memory("a later namespace", vec![]))
        .await
        .unwrap();
    assert!(store.get(&ns("joe"), &joe_id).unwrap().is_some());
    assert!(store.get(&ns("agents"), &agents_id).unwrap().is_some());
    assert!(store.get(&ns("joe"), &agents_id).unwrap().is_none());
    assert!(store.get(&ns("later"), &joe_id).unwrap().is_none());
    assert!(store.get(&ns("later"), &later).unwrap().is_some());
    let found = store
        .search(&fake, &ns("joe"), &Query::new("electricity"))
        .await
        .unwrap();
    assert_eq!(ids(&found), vec![joe_id.as_str()]);
    backing.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn memories_are_read_and_written_while_serve_holds_the_store() {
    let app = common::app_with_reader();
    let store = MemoryStore::new(app.store.clone()).unwrap();
    let server = common::start_with(app).await;
    let fake = Fake::default();
    let client = reqwest::Client::new();
    let export = common::with_deadline(
        client
            .post(format!("http://{}/v1/traces", server.addr))
            .bearer_auth(common::TOKEN)
            .header("content-type", "application/json")
            .body(common::export("success"))
            .send(),
    )
    .await
    .unwrap();
    assert!(export.status().is_success());

    let trace = "0102030405060708090a0b0c0d0e0f10";
    let mut new = memory("the nightly build timed out on a tool call", vec![]);
    new.derived_from = vec![Source::Run(trace.to_string())];
    let id = store.save(&fake, &ns("agents"), &new).await.unwrap();
    let found = store
        .search(&fake, &ns("agents"), &Query::new("build timed out"))
        .await
        .unwrap();
    assert_eq!(ids(&found), vec![id.as_str()]);
    assert_eq!(
        found[0].memory.provenance.derived_from,
        vec![Source::Run(trace.to_string())]
    );

    // The run the memory cites still reads back through the server.
    let run = common::with_deadline(
        client
            .get(format!("http://{}/v1/runs/{trace}", server.addr))
            .bearer_auth(common::READER_TOKEN)
            .send(),
    )
    .await
    .unwrap();
    assert!(run.status().is_success());
    server.stop().await;
}
