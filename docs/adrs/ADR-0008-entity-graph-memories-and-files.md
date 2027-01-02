---
status: accepted
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0007]
related: [ADR-0005, ADR-0006, ADR-0009]
---

# ADR-0008: Memories as an entity graph, extracted from runs and files

## Context and Problem Statement

ADR-0007 gives agents `memory_save` and `memory_search`. Stored as loose
text with a vector, a memory is a note: search finds it, but nothing says
that the utility named on a bill is the same one a later session asked
about, or that a newer fact replaced an older one. Lattice already keeps a
graph, and Engram can traverse it, so memories can be connected through the
people, organisations and accounts they mention.

Memories also need more sources than agents typing them. Files arrive from
everywhere: a bill, a contract, a statement. Something upstream (a webhook,
an agent working a Switchboard queue, a person) decides a file matters and
hands it over; Lattice should read it, index it beside memories, and extract
what it says about its owner ("I use this company for electricity"). Engram
stores and searches; it extracts nothing, so extraction is Lattice's job
(ADR-0001).

## Decision Drivers

* Related memories should be found through what they share, not only by text similarity.
* A fact that changes must not silently overwrite history.
* Every memory must say where it came from: a run, or a page of a file.
* Lattice must not grow an integration per document source.
* File bytes are bulky; ADR-0001 keeps bulky data out of graph properties.
* Extraction is inference, so it runs through a role (ADR-0006), and its output is untrusted until checked.

## Considered Options

* Flat memories: text, tags and a vector
* An entity graph, extracted by a model role, from runs and files
* An external knowledge-graph or memory service beside Lattice

## Decision Outcome

Chosen option: **an entity graph, extracted by a model role, from runs and
files.**

**The graph.** Within one namespace (ADR-0009):

| Node | Holds |
|---|---|
| `Memory` | one statement, its vector, `confidence`, `valid_from`, `valid_to` |
| `Entity` | a canonical name, a type (`Person`, `Organisation`, `Account`, `Place`, `Thing`), `aliases`, a vector |
| `File` | name, media type, SHA-256, size, the object-store key of its bytes |
| `Chunk` | a span of a file's text, its page or offset, its vector |

| Edge | Means |
|---|---|
| `(Memory)-[:MENTIONS]->(Entity)` | the statement is about this entity |
| `(Entity)-[:RELATES {predicate}]->(Entity)` | e.g. `uses`, `pays`, `works_at`, with the memory that asserted it |
| `(Memory)-[:DERIVED_FROM]->(Run\|Chunk)` | provenance, down to the page |
| `(Memory)-[:SUPERSEDES]->(Memory)` | a newer fact replaced an older one; the old one gets `valid_to` |
| `(Chunk)-[:PART_OF]->(File)` | a chunk's file |

**Extraction** is a new ADR-0006 role, `extract`, kind `generative` with a
fixed JSON schema: entities with aliases, relations, and memories citing the
entities and the chunk they came from. It runs on a successful run's content
and on every chunk of an ingested file, always after the secret scrub.

**Entity resolution** happens inside the namespace only. A new entity is
matched against existing ones by alias and by vector; a close match is
confirmed by the `extract` role before merging, and a person can merge or
split entities through MCP tools. Nothing merges across namespaces.

**Files** come in through one endpoint and one tool, and Lattice knows no
sources:

* `POST /v1/files` (multipart, OpenAI Files-shaped) and an MCP `file_ingest` tool, both needing a `files:write` scope.
* Bytes go to a pluggable blob store chosen by `[files.storage]` (ADR-0011), independent of `store.mode`: `s3` or `local` to start. The graph keeps only the key and digest. The same SHA-256 is never ingested twice in a namespace.
* Text comes from the file when it is text, or from a configured extraction sidecar (Apache Tika or Docling, over REST) for PDFs, images and office formats. Lattice does no OCR itself.
* Chunks are embedded by the same `embedding` role as memories, so one `memory_search` covers memories and file text together.

**Retrieval.** `memory_search` is hybrid search over `Memory` and `Chunk`
vectors and text, then a bounded walk (default 2 hops) through `Entity`
nodes to related memories. Superseded memories are returned only when asked
for (`include_history`). Every result carries its provenance.

### Consequences

* Good, because "what do I use for electricity" finds the bill, the company and every other memory about that company.
* Good, because a change of supplier is a new memory that supersedes the old, and the history stays.
* Good, because any file source works: whatever can call an HTTP endpoint or an MCP tool can feed it.
* Bad, because entity resolution is the hard part: a bad merge connects unrelated facts, and a missed one splits them.
* Bad, because extraction costs one model call per chunk, and a large file is many chunks.
* Bad, because the object store and the text sidecar are two more things to run for file support.

### Confirmation

* A fixture bill ingested twice yields one `File`, and its memories cite the right chunk and page.
* Two files naming the same company by different aliases yield one `Entity`.
* A superseding memory sets the old one's `valid_to`, and default search omits the old one.
* A test proves `memory_search` in one namespace never returns another's nodes.
* `extract` output that fails its schema is dropped and recorded, never partially written.

## Pros and Cons of the Options

### Flat memories

* Good, because it is what ADR-0007 already describes, and it is the least work.
* Bad, because related facts are found only if their wording is similar.
* Bad, because changes overwrite or pile up with no order.

### An entity graph in Lattice

* Good, because it uses the graph Lattice already has and Engram's traversal and hybrid search.
* Good, because provenance is an edge, so every memory can be traced to its run or page.
* Bad, because resolution and extraction quality now matter, and both need evaluation like any judge.

### An external memory service

* Good, because someone else maintains the extraction and resolution.
* Bad, because provenance to runs and skills crosses a service boundary.
* Bad, because files and personal facts would leave the fleet, or we run yet another service.

## Architecture Diagram

```mermaid
flowchart LR
  SRC[Any source<br/>webhook, agent, person] -->|POST /v1/files or file_ingest| F[File]
  F --> OS[(Object store<br/>dir or S3)]
  F --> TX[Text: as-is or Tika/Docling sidecar]
  TX --> CH[Chunks]
  R[Successful run] --> SC
  CH --> SC[Secret scrub<br/>ADR-0006]
  SC --> EM[embedding role]
  SC --> EX[extract role]
  EX --> M[Memory] -- MENTIONS --> E[Entity]
  E -- RELATES --> E2[Entity]
  M -- DERIVED_FROM --> CH
  M -- SUPERSEDES --> M0[older Memory]
```

## More Information

* Apache Tika: https://tika.apache.org/ and Docling: https://github.com/docling-project/docling are both candidates for the text sidecar; the choice is configuration.
* OpenAI Files API shape: https://platform.openai.com/docs/api-reference/files, so Switchman's `/v1/responses` file search could later read the same files.
