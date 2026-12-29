---
status: accepted
date: 2026-12-26
decision-makers: [joestump]
---

# ADR-0001: Engram is the system of record, never the evaluator

## Context and Problem Statement

Lattice normalizes agent OTLP traces, derives outcome and efficiency
measures, runs judges, extracts candidate skills and hill-climbs experiments.
It needs a store that can answer queries across concerns ("which judge
approved a skill extracted from runs that called tool X"), which is a graph
with a vector index rather than four tables. Engram (https://github.com/dsamford/engram)
is a Rust property-graph database speaking openCypher, embeddable in-process.
It also offers provider-backed embeddings and hybrid search. The question is
where the evaluation logic lives: in the database, or beside it.

## Decision Drivers

* A judge must be replaceable, versioned and calibrated; a stored procedure is none of those.
* Engram documents no OTLP adapter, judge, skill extractor or optimizer, and its own guidance is about using the database.
* Engram properties cannot hold maps or lists of lists, and a result is built whole in memory, so bulky raw telemetry does not belong in it.
* Engram is pre-release, single-process, with no clustering or failover.

## Considered Options

* Engram as the system of record, with evaluation in application services
* Engram as the system of record and the evaluation engine, via procedures
* A relational store plus a separate vector store

## Decision Outcome

Chosen option: **Engram as the system of record, with every inference and
control loop in application services.** Engram holds the graph of `Agent`,
`Run`, `Span`, `DatasetItem`, `Evaluation`, `Skill` and `Experiment` nodes,
their embeddings and their lineage. The binary holds OTLP ingestion, metric
derivation, judge routing, skill extraction, hill climbing and the promotion
gate, and every decision among those is made in `lattice-decision-core`.

The graph is a **projection**. Raw exports are not stored; a span's
attributes the projection did not read are lost, and the runtime that
emitted the trace stays the source of truth for what happened. Rebuilding
from a re-export is the recovery path. Message attributes selected by
`otel.message_content = keep` are read by the projection and serialized as
JSON on their span; `strip` empties them before projection, and credential-like
attributes are always emptied. Anything stored is retained until the operator
deletes the data directory.

### Consequences

* Good, because a judge is an ordinary Rust function with a version, and can be calibrated against human labels.
* Good, because the query language is openCypher, which agents already know.
* Good, because a dead Engram costs a replay, never data.
* Bad, because Engram is a git dependency that this repo pins and owns the bug fixes for.
* Bad, because nested telemetry is flattened to properties or serialized as JSON text, which loses structure the projection did not anticipate.

## Pros and Cons of the Options

### Engram as the record, evaluation in services (chosen)

* Good, because inference stays where it can be tested, versioned and refused.
* Bad, because the projection schema must be designed up front and changed deliberately.

### Engram as the record and the evaluator

* Good, because one process answers everything.
* Bad, because nothing in the database calibrates a judge or gates a promotion, and a stored procedure cannot be proved.

### Relational plus vector store

* Good, because both are boring and durable.
* Bad, because lineage queries become joins across two stores in two query languages.

## More Information

Proposal: https://cairn.stump.wtf/a5H5YnR5. The seven node types are the
proposal's; `store::SCHEMA` lands the four the first milestone needs.
