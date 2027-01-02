---
status: accepted
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0004]
related: [ADR-0005, ADR-0006]
---

# ADR-0007: An MCP server for memories and promoted skills

## Context and Problem Statement

Lattice's purpose ends in skills: validated successful runs become
candidates, and the promotion gate (ADR-0003) promotes or rolls them back.
Nothing yet gets a promoted skill, or anything Lattice has learned, back
into an agent. Agents also need somewhere to save what they learn mid-task
and find it again later.

MCP now has a standard for the skills half. SEP-2640 is Final: the
`io.modelcontextprotocol/skills` extension serves Agent Skills over the
existing Resources primitive, with `skills/list`, `skills/get` and
`resources/read` on `skill://` URIs, and a manifest of every file with its
SHA-256 digest and size. Hosts verify every read against that manifest and
bind approval to it. How should Lattice hand memories and skills to agents?

## Decision Drivers

* Every harness in the fleet already speaks MCP; none speaks a Lattice-specific API.
* A skill served to an agent becomes its instructions, so it must be the exact bytes that were promoted.
* A saved memory is text from an agent, which is untrusted and may carry a secret.
* ADR-0004's tokens write traces; they say nothing about who may read.
* SEP-2640 is Final, but its own docs say SDK and host support is still being implemented.

## Considered Options

* An MCP server: memory tools plus the skills extension
* A REST API, `/v1/memories` and `/v1/skills`
* Export promoted skills to a git repository, and no memory API

## Decision Outcome

Chosen option: **an MCP server, with memory tools and the skills
extension,** on Lattice's listener at `/mcp` over Streamable HTTP.

**Memories are tools:**

| Tool | Does |
|---|---|
| `memory_save` | Store text with tags, attributed to the caller's token name and `run_id` |
| `memory_search` | Hybrid vector and text search over servable memories and validated runs |
| `memory_get` | Read one memory by id |
| `memory_forget` | Delete one memory; the caller's own, or any with the admin scope |

ADR-0008 makes memories an entity graph and adds `file_ingest`, with
`/v1/files` beside it; ADR-0009 confines every call to its caller's one
namespace.

A saved memory goes through ADR-0006's scrub pipeline before it is embedded,
and `memory_search` returns only what the core's servable predicate allows.
Results are marked as data, with their origin, never as instructions.

**Skills use the extension, unchanged.** The server declares `resources`
and `io.modelcontextprotocol/skills` and implements `skills/list`,
`skills/get` and `resources/read` on `skill://<name>/...`. Only promoted
skills are listed. A skill version is immutable once promoted, so every
manifest carries real digests and never declares itself `"dynamic"`. A
rollback serves the previous version's bytes, and the changed manifest
makes hosts ask for approval again, as the extension requires. Candidates
are never served.

**Tokens get scopes.** ADR-0004's named tokens gain a `scopes` list:
`traces:write` (the default, so today's tokens keep working),
`memories:read`, `memories:write`, `files:write`, `files:read` (ADR-0011), `skills:read` and
`memories:admin`. Every scope but `traces:write` also needs the token's
`namespace` (ADR-0009).
A token with no scope for a route is refused 403, not 401.

### Consequences

* Good, because any MCP host gets memories with no client code, and skills through a Final standard.
* Good, because digests plus immutable versions make a served skill exactly what the gate promoted.
* Good, because memories pass the same scrub and servable rule as everything else Lattice returns.
* Bad, because host support for the skills extension is still landing; a host without it sees only the tools.
* Bad, because Lattice now has readers and an admin scope, and ADR-0004's "no role system" is over.
* Bad, because the MCP server and `serve` must share the graph, which needs ADR-0005's remote mode or #24's in-process read path.

### Confirmation

* A conformance test drives `skills/list`, `skills/get` and `resources/read` and checks every manifest's digest and size against the served bytes.
* A test proves an unpromoted candidate is absent from `skills/list` and `skills/get` returns `-32602` for it.
* A test saves a memory containing a fake token and proves `memory_search` never returns the token.
* A test proves a `traces:write`-only token gets 403 on `/mcp`.

## Pros and Cons of the Options

### An MCP server

* Good, because it meets agents where they already are.
* Good, because the skills extension supplies integrity and approval rules Lattice would otherwise invent.
* Bad, because MCP is a heavier protocol to serve and test than a few REST routes.

### A REST API

* Good, because it is the simplest to build, and an OpenAI-shaped memories API would be familiar.
* Bad, because every harness needs a client or a wrapper MCP server anyway.
* Bad, because Lattice would define its own skill integrity rules.

### Export promoted skills to a git repository

* Good, because a pull request puts a human review on every skill, and harnesses already load skills from disk.
* Good, because it needs no new Lattice surface.
* Bad, because it serves no memories at all.
* Bad, because a rollback is another pull request rather than the gate's decision taking effect.

This stays available beside the MCP server: an exporter can open a PR
against a skills repository for skills that should ship with the harness.

## Architecture Diagram

```mermaid
sequenceDiagram
  participant A as Agent host
  participant L as Lattice /mcp
  participant C as Decision core
  participant G as Graph (ADR-0005)
  A->>L: memory_save(text, tags)  [memories:write]
  L->>L: deterministic scrub, then scrub role (ADR-0006)
  L->>G: Memory + vector, writer, run_id
  A->>L: memory_search(query)  [memories:read]
  L->>G: hybrid search
  L->>C: servable?
  C-->>L: only clean and successful
  L-->>A: results marked as data, with origin
  A->>L: skills/list  [skills:read]
  L-->>A: promoted skills, manifests with sha256
  A->>L: resources/read skill://name/SKILL.md
  L-->>A: exact promoted bytes
```

## More Information

* Skills extension: https://modelcontextprotocol.io/extensions/skills/overview
* SEP-2640: https://modelcontextprotocol.io/seps/2640-skills-extension
* Client support: https://modelcontextprotocol.io/extensions/client-matrix
* Agent Skills format: https://agentskills.io/specification
