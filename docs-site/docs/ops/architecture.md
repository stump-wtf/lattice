---
title: Architecture
sidebar_position: 7
description: The pure, Verus-proved decision core against the I/O shell, how a trace flows through them, and the Governing comments that tie code to decisions.
---

# Architecture

Lattice is a Cargo workspace of two crates with a hard line between them. One
crate decides; the other does everything else.

| Crate | Role | Rules |
|---|---|---|
| [`crates/lattice-decision-core`](https://github.com/stump-wtf/lattice/tree/main/crates/lattice-decision-core) | **Decides.** Outcome derivation, evaluation construction, the promotion gate | `no_std`, depends only on `vstd`, no I/O, every public function total, proved with Verus |
| [`crates/lattice-shell`](https://github.com/stump-wtf/lattice/tree/main/crates/lattice-shell) | **Does.** The `lattice` binary, the OTLP receiver, the Engram adapter, the embedding client, the run-outcome hook, configuration and logging | Async (tokio, axum), tested, not verified. Makes no decision of its own |

The reasons are recorded in
[ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus): a decision
that promotes a skill or rolls one back should be proved, and proof is only
practical on code that is pure and synchronous.

## The decision core

[`lib.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-decision-core/src/lib.rs)
is one file inside a `verus! { ... }` block. An ordinary `cargo build`
compiles its executable functions and erases the specifications and proofs;
`make verify` runs the Verus verifier over the same source. It has three
modules:

| Module | Decides | Key functions |
|---|---|---|
| `outcome` | A run's task outcome and telemetry error flag, kept apart ([ADR-0002](/decisions/ADR-0002-three-fields-never-one)) | `derive`, `error_rate` |
| `evaluation` | Whether a judge's verdict may enter the graph: every citation must name a span of the run, and a score must be in `[0, 1]` | `new`, `cites_in_bounds`, `Score::new` |
| `promotion` | Whether a candidate beats the incumbent, with the gates that failed | `compare`, `within`, `ratio_over` |

What the core does not have is as important as what it has:

- **No I/O.** `#![no_std]`: no clock, socket, file, thread or `tokio`.
  Anything that depends on the world, such as the time or a span list, is
  passed in by value. It allocates (a `Vec` of citations, a rationale
  `String`), because data is not I/O.
- **One dependency.** `vstd`, the Verus standard library, pinned to the same
  Verus release the verifier runs.
- **Total public functions.** No public function has a `requires`
  precondition. The shell that calls the core is not verified, so a
  precondition would be unchecked at every call site. Instead each function
  returns a value for the bad case: `derive` handles an empty span list,
  `error_rate` returns `0.0` rather than NaN for zero operations,
  `evaluation::new` returns `None` for a foreign citation, and `compare`
  returns `Hold` with the names of the gates that failed.
- **No panics.** Verus proves the arithmetic cannot overflow and the
  indexing cannot go out of bounds.

Each rule is enforced by a build gate, not by review; see
[Verification](./verification.md).

:::note[Planned, not shipped]
The core already holds the promotion gate, but nothing in the shell runs
experiments yet. Model judges, skill extraction and hill climbing are planned.
Only a deterministic judge exists, and until model judges and a calibration
record land, no evaluation can promote: `compare` refuses an uncalibrated
judge.
:::

## The shell

The shell is a thin adapter: it reads bytes, calls the core and writes bytes.

| Module | Does |
|---|---|
| [`main.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/main.rs) | The CLI: parse, call one function, return an exit code |
| [`config.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/config.rs) | Layered configuration: defaults, file, environment, flags |
| [`http.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/http.rs) | The routes, authentication, limits, timeouts, graceful shutdown |
| [`otel.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/otel.rs) | OTLP/JSON and OTLP/protobuf decoding into one span shape, the content policy, grouping spans into runs |
| [`store.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/store.rs) | The Engram adapter: schema, the projection write, evaluation writes, reads |
| [`engram.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/engram.rs) | Re-exports of the Engram crate's types, so the binary names one module for them and a version bump touches one place |
| [`embedding.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/embedding.rs) | The embedding client and its circuit breaker |
| [`hook.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/hook.rs) | `lattice hook` and `lattice outcome`: build and post the run-outcome span |
| [`eval.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/eval.rs) | Reads what the core needs from the graph, calls it, persists the result |
| [`error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs) | One error enum mapped to an HTTP status and an exit code, each in an exhaustive `match` |

The graph is [Engram](https://github.com/dsamford/engram), embedded in the
process and pinned by tag. It is the system of record, not the evaluator
([ADR-0001](/decisions/ADR-0001-engram-is-the-record-not-the-evaluator)):
inference and every control loop live in Lattice, every decision lives in the
core, and the graph stores the lineage.

## A trace's path

```mermaid
flowchart LR
    sender["Agent runtime<br/>OTLP/HTTP exporter"]
    hook["lattice hook<br/>lattice outcome"]

    subgraph shell["lattice-shell (I/O, tested)"]
        auth["authenticate<br/>writer token"]
        decode["otel: decode<br/>JSON or protobuf"]
        policy["otel: content policy<br/>strip secrets, keep or strip messages"]
        group["otel: group spans<br/>into runs"]
        write["store: write_trace<br/>projection"]
        embed["embedding: vector<br/>for the run's text"]
    end

    subgraph core["lattice-decision-core (pure, proved)"]
        derive["outcome::derive"]
    end

    db[("Engram graph<br/>/data")]
    provider["Embedding provider<br/>OpenAI-shaped API"]

    sender -- "POST /v1/traces" --> auth
    hook -- "POST /v1/traces" --> auth
    auth --> decode --> policy --> group --> write
    write -- "observations,<br/>reported outcome" --> derive
    derive -- "Outcome" --> write
    write --> db
    write --> embed
    embed <--> provider
    embed --> db
```

1. **Authenticate.** Middleware compares a SHA-256 digest of the bearer token
   against each writer token's digest in constant time, before the body is
   read. The writer's name travels with the request.
2. **Decode.** `Content-Type` picks the decoder. Both produce the same span
   shape, so everything after this is encoding-blind.
3. **Apply the content policy.** Credential-like attributes are emptied
   always; message content is kept or emptied by `otel.message_content`.
4. **Group.** Spans are grouped into runs by trace id, and the run id, agent
   and task outcome are read from the marker attributes (`lattice.eval.*` by
   default). Spans whose root never arrived are kept.
5. **Derive and write.** The store asks the core to derive the run's outcome
   from the observed spans and the reported marker, then merges the run, its
   spans and its agent into the graph. The write is idempotent on
   `(trace_id, span_id)`, so a repeated export makes no second span and no
   second run. A trace split over several exports merges into one run.
6. **Embed.** When a provider is configured, the run's text gets a vector. A
   failure keeps the run without one.

The read routes and `lattice show`/`similar` query the graph directly; they
decide nothing.

## Governing comments

Every piece of code that implements a decision or a requirement names it in a
`Governing:` comment, so a reader can go from code to the reason for it, and a
reviewer can see which records a change touches:

```rust
// Governing: ADR-0004, REQ-001, REQ-002
pub struct Auth { ... }
```

```rust
/// Derives a run's outcome from the observations of its spans.
///
/// Governing: ADR-0002, REQ-001.
pub fn derive(observed: &Vec<Observation>, reported: TaskResult) -> (r: Outcome)
```

The ADR number names the decision; the `REQ-` number names a requirement in
the matching OpenSpec spec. The rule for contributors, from
[AGENTS.md](https://github.com/stump-wtf/lattice/blob/main/AGENTS.md): read
the governing ADR before changing the behaviour it governs, and do not
relitigate a decision in code. To change one, propose a new ADR that
supersedes it. See [Design records](./design-records.md).

To find everything a record governs:

```bash
grep -rn "Governing:.*ADR-0004" crates/
```
