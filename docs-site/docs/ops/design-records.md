---
title: Design records
sidebar_position: 9
description: How Lattice's architecture decisions (MADR) and OpenSpec specifications are organised and governed, with a link to each.
---

# Design records

Lattice writes its design down before it builds it, in two kinds of record:

- **Architecture decision records (ADRs)** say what was decided and why, with
  the options that lost.
- **Specifications** say what the system SHALL do, as numbered requirements
  with scenarios, plus a design note on how.

Both live in the repository beside the code, and both are rendered on this
site from the same files:
[all decisions](/decisions) and [all specifications](/specs). The pages are
generated at build time and never edited here; to change one, change the file
in the repository.

## Architecture decisions

ADRs are in
[`docs/adrs/`](https://github.com/stump-wtf/lattice/tree/main/docs/adrs), one
file per decision, named `ADR-NNNN-short-title.md` and numbered in order.
They use the [MADR](https://adr.github.io/madr/) format:

| Part | Holds |
|---|---|
| Front matter | `status` (for example `accepted`), `date`, `decision-makers`, and optional links to related ADRs |
| Context and Problem Statement | What forced a decision |
| Decision Drivers | What a good answer has to satisfy |
| Considered Options | Every option weighed, including the ones not chosen |
| Decision Outcome | The chosen option and why, with its consequences, good and bad |
| Pros and Cons of the Options | Each option's trade-offs, in most records |
| More Information | Follow-up work, links and related records |

Some records add an Architecture Diagram section, and
[ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest) has an
Amendment section.

### The rules

- **An accepted ADR is not relitigated in code.** If the code needs to work
  differently from what an ADR decided, the change starts with a new ADR that
  supersedes it, not with a commit that quietly disagrees.
- **Read the governing ADR before changing the behaviour it governs.** The
  code says which ADR governs it in a `Governing:` comment (see
  [Architecture](./architecture.md#governing-comments)).
- **A decision can be amended in place.** ADR-0004's amendment added the
  reader token and the read routes, and says which earlier stance it
  revisits.

### The decisions

An ADR records a decision, not a delivery. The first four are built; the rest
are designs for work that has not landed yet, and ADR-0011 is still a
proposal rather than an accepted decision.

| ADR | Decision | Built |
|---|---|---|
| [ADR-0001](/decisions/ADR-0001-engram-is-the-record-not-the-evaluator) | Engram is the system of record, never the evaluator. The graph is a projection, rebuilt by replay | Yes |
| [ADR-0002](/decisions/ADR-0002-three-fields-never-one) | A telemetry error, a task outcome and a judge score are three fields, never one | Yes |
| [ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus) | A pure decision core, proved with Verus | Yes |
| [ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest) | Named writer tokens for trace ingest, amended with a separate reader token | Yes |
| [ADR-0005](/decisions/ADR-0005-engram-embedded-or-remote) | Engram embedded or remote, chosen by configuration | Not yet: only the embedded store exists, and there is no `store.mode` setting |
| [ADR-0006](/decisions/ADR-0006-role-bound-models) | A model per role, with scrubbing and security as roles | Not yet: the only model setting is the embedding provider |
| [ADR-0007](/decisions/ADR-0007-mcp-memories-and-skills) | An MCP server for memories and promoted skills | Not yet: there is no `/mcp` route |
| [ADR-0008](/decisions/ADR-0008-entity-graph-memories-and-files) | Memories as an entity graph, extracted from runs and files | Not yet |
| [ADR-0009](/decisions/ADR-0009-one-tenant-per-namespace) | One tenant per namespace, and nothing shared | Not yet |
| [ADR-0010](/decisions/ADR-0010-pluggable-scrubbers) | Scrubbing is a pipeline of pluggable scrubbers | Not yet: the content policy is the fixed `keep`/`strip` rule |
| [ADR-0011](/decisions/ADR-0011-pluggable-blob-storage) | File bytes go to a pluggable blob store (`object_store` behind a thin trait); Lattice keeps only the index. Extends ADR-0008 | Not yet: there is no `file_ingest` and no `[files.storage]` setting |

The "Built" column reflects the code on `main` when this page was written.
When a decision lands, its `Governing:` comments appear in the code.

## Specifications

Specifications follow the [OpenSpec](https://github.com/Fission-AI/OpenSpec)
layout, one directory per capability under
[`docs/openspec/specs/`](https://github.com/stump-wtf/lattice/tree/main/docs/openspec/specs):

```text
docs/openspec/specs/<capability>/
  spec.md     requirements: what the system SHALL do
  design.md   how: scope, boundaries, the approach taken
```

A requirement has a stable number, a statement in
[RFC 2119](https://www.rfc-editor.org/rfc/rfc2119) language (SHALL, MUST,
SHOULD), and scenarios written as WHEN and THEN:

```text
### REQ-004: The receiver accepts OTLP/JSON and OTLP/protobuf

The system SHALL select the trace decoder from the request's `Content-Type`:
`application/json` or `application/x-protobuf`, ignoring media-type parameters
and matching case-insensitively. A missing header SHALL retain JSON behavior. ...

#### Scenario: equivalent JSON and protobuf exports

- **WHEN** the same export arrives as OTLP/JSON and OTLP/protobuf
- **THEN** both produce identical normalized spans and reconstructed runs,
  including integer markers and nested array attributes
```

The number is what a `Governing:` comment cites, as `ADR-0001, REQ-004`.

:::note[A spec can trail its ADR]
The receiver spec's REQ-001 still says every route except `/healthz` takes a
writer token. ADR-0004's amendment, and the code, give the read routes under
`/v1/runs` their own reader token. Where the two disagree, the amended ADR and
the code are current; see the [HTTP API](/docs/reference/http-api#authentication).
:::

### The capabilities

| Capability | Requirements | Design | Covers |
|---|---|---|---|
| `otel` | [spec](/specs/otel/spec) | [design](/specs/otel/design) | Decoding OTLP/JSON and OTLP/protobuf; credentials always emptied; the message-content policy; stored content kept until the operator deletes it |
| `receiver` | [spec](/specs/receiver/spec) | [design](/specs/receiver/design) | Named writer tokens; an unauthenticated receiver is loopback-only; exports attributed by writer name |
| `evaluation` | [spec](/specs/evaluation/spec) | [design](/specs/evaluation/design) | Telemetry error and task outcome kept independent; evaluations cite only their own run; promotion requires calibration and a success; the run-outcome hook |

### Requirements at a glance

| Spec | Requirement |
|---|---|
| otel | REQ-001 Credential-like attributes are always emptied |
| otel | REQ-002 Message content is governed by one policy |
| otel | REQ-003 Stored content is retained until the operator deletes it |
| otel | REQ-004 The receiver accepts OTLP/JSON and OTLP/protobuf |
| receiver | REQ-001 Trace writes require a named writer token |
| receiver | REQ-002 An unauthenticated receiver is loopback-only |
| receiver | REQ-003 Accepted exports are attributed by writer name |
| evaluation | REQ-001 Telemetry error and task outcome are independent |
| evaluation | REQ-002 An evaluation cites only its own run |
| evaluation | REQ-003 Promotion requires calibration and a success |
| evaluation | REQ-004 The run-outcome hook is the first producer |

## How a change moves through them

1. **Decide.** A change that alters architecture starts as an ADR, or as a
   new ADR superseding an old one.
2. **Specify.** The decision becomes requirements in the capability's
   `spec.md`, with the approach in `design.md`.
3. **Build.** Code that implements a requirement carries a `Governing:`
   comment naming the ADR and the `REQ-` number. Decisions that belong in the
   core are proved there (see [Verification](./verification.md)).
4. **Test.** The behaviour a scenario describes is covered by the test
   suite, and a change to the core also passes the proofs and mutants.

## Reading the records on this site

The rendered pages add a small table under each ADR's title with its status,
date, decision makers, related records and a link to the source file. They
link every `ADR-NNNN` mention to the record it names, and replace hostnames in
examples with `example.com` ones. Otherwise the text
is the repository's text.
