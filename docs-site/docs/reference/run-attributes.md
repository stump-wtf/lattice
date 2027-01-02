---
title: Run attributes and storage
sidebar_position: 5
description: The lattice.eval.* marker attributes, the message-content policy, and the properties Lattice stores on Run and Span nodes.
---

# Run attributes and storage

This page covers what Lattice reads from the spans you send and what it
writes into its graph. Decoding and the content policy are in
[`otel.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/otel.rs).
The write path and schema are in
[`store.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/store.rs).

The graph is a projection of the traces, not the record of them
([ADR-0001](/decisions/ADR-0001-engram-is-the-record-not-the-evaluator)).
Raw exports are not stored. An attribute that is not projected onto one of
the properties below is dropped.

```mermaid
flowchart LR
  A[Agent] -- TRIGGERED --> R[Run]
  R -- CONTAINS --> S[Span]
  E[Evaluation] -- EVALUATES --> R
  E -- CITES --> S
```

## The run markers

Three attributes tell Lattice which run a trace belongs to, who produced it,
and how the runtime says the task ended. Their names are configurable under
[`eval`](./configuration.md#eval).

| Default attribute | Config key | Value type | Becomes |
|---|---|---|---|
| `lattice.eval.run_id` | `eval.run_attribute` | string or integer | `Run.run_id` |
| `lattice.eval.agent` | `eval.agent_attribute` | string or integer | An `Agent {agent_id}` node with a `TRIGGERED` edge to the run |
| `lattice.eval.task_outcome` | `eval.outcome_attribute` | string or integer | `Run.task_outcome` |

How markers are read:

- **Any span, then any resource.** A marker is taken from the first span in
  the trace that carries it. If no span carries it, it is taken from any of
  the spans' resource attributes. It does not have to be on the root span.
- **Only a string or an integer counts.** A boolean, a double or an array
  under a marker's name is ignored, so an array holding content is never
  read as an identifier.
- **Set, never cleared.** A trace can arrive over several exports, and the
  root span, which usually carries the markers, tends to end last. Each
  marker is therefore written whenever an export carries it, and an export
  without it leaves the stored value alone.

### Task outcome values

| Marker value | Stored `task_outcome` |
|---|---|
| `success` | `success` |
| `partial` | `partial` |
| `failure` | `failure` |
| anything else, or no marker | `unknown` |

The match is exact and case-sensitive. A word Lattice does not recognise is
`unknown`, never `failure`, because an unfamiliar word from a runtime is not
evidence that the task failed. A new run starts as `unknown`. A later export
that reads `unknown` does not overwrite an outcome already recorded.

### The task outcome and the telemetry error are independent

`task_outcome` comes **only** from the marker. `telemetry_error` is
separate: it is true when any span has status code `2` (error) or a
non-empty string `error.type`. A failed tool call that the agent recovered
from leaves `task_outcome = success` with `telemetry_error = true`. One field
never flips the other
([ADR-0002](/decisions/ADR-0002-three-fields-never-one),
[evaluation spec](/specs/evaluation/spec) REQ-001). Once set,
`telemetry_error` only goes up: a later export without an error does not
clear it.

### Other attributes Lattice reads

| Attribute | Where | Used for |
|---|---|---|
| `service.name` | resource | `Run.harness` |
| `gen_ai.request.model` | span | `Run.model` (string or integer) |
| `error.type` | span | `Run.error_type` (the first non-empty string) and `telemetry_error` |
| `gen_ai.usage.input_tokens` | span | `Span.tokens_input`, summed into `Run.tokens_input` |
| `gen_ai.usage.output_tokens` | span | `Span.tokens_output`, summed into `Run.tokens_output` |
| `gen_ai.usage.total_tokens` | span | `Span.tokens`. Without it, `Span.tokens` is input plus output |
| `session.id` | span | `Span.session_id`, which joins a runtime's spans to the hook's run (below) |
| `lattice.eval.ended_cleanly` | span, boolean | `Span.ended_cleanly`, which `lattice hook` writes |

A token count can be sent as an integer, a numeric string, or a double with
no fractional part (`1234.0`). A span that reports no tokens leaves its
token properties absent, not zero, and a run with no reported tokens has
absent totals.

### Joining a session

`lattice hook` posts its marker under a trace id derived from the Claude
Code session id, not under the runtime's own trace ids. To bring them
together, every write takes the trace's session: its run marker, or else
the `session.id` its spans carry. Any `Run` whose `run_id` equals that
session also gets a `CONTAINS` edge to every span with that `session_id`.
The runtime's own spans and the hook's marker then share one run. The run's
token totals sum every span it holds, the hook's marker included, which
carries the whole transcript's usage; see the caution in
[Connecting agents](../intro/connecting-agents.md#joining-claude-codes-own-spans).
Writers that send no `session.id` are not affected.

## Message-content policy

Before anything is written, `decode` applies two rules to every span
attribute **and** every resource attribute. A rule empties the value and
keeps the key, so a run still shows that content was there.

**Always emptied, whatever the policy.** These are credential-like keys:

| Match | Keys |
|---|---|
| exact | `headers`, `authorization`, `api_key` |
| prefix | `http.request.header.`, `http.request.headers.` |

**Governed by [`otel.message_content`](./configuration.md#otelmessage_content):**

| Keys |
|---|
| `gen_ai.input_messages`, `gen_ai.output_messages`, `gen_ai.prompt`, `gen_ai.completion`, `prompt`, `completion`, `messages`, `input`, `output` |

| Policy | Message-content keys |
|---|---|
| `keep` (default) | Kept, and serialised on their span as the JSON string `Span.message_content`: `{"span": {<key>: <value>}, "resource": {<key>: <value>}}`. Span and resource values are kept apart so that one cannot overwrite the other |
| `strip` | Emptied. No `message_content` property is created |

Keys match exactly: `gen_ai.prompt` is on the list, `gen_ai.prompt.0` is
not. Changing the policy affects later exports only. Content already stored
stays until you delete the data directory
([otel spec](/specs/otel/spec) REQ-003).

:::caution[Do not name a marker after a governed key]
Content rules run before markers are read. If you set an `eval.*` attribute
name to a key on either list, such as `input`, its value may be emptied
first and the marker will never be found.
:::

## What is stored

The schema is applied every time a data directory is opened, and every
statement in it is idempotent:

| Kind | Name | On |
|---|---|---|
| Unique constraint | `run_identity` | `Run.trace_id` |
| Unique constraint | `span_identity` | `(Span.trace_id, Span.span_id)` |
| Unique constraint | `evaluation_identity` | `Evaluation.evaluation_id` |
| Vector index | `run_embedding` | `Run.embedding` |
| Full-text index (BM25) | `run_text` | `Run.error_type`, `Run.search_text` |

### Run

A `Run` is keyed on its trace. Sending a trace again, or in parts, merges
into the same run.

| Property | Type | Set from | Update rule |
|---|---|---|---|
| `trace_id` | string, 32 hex | the trace | key |
| `created_at` | datetime | the first write | on creation only. Used to sort `GET /v1/runs` |
| `run_id` | string | run marker | set when an export carries it |
| `task_outcome` | string | outcome marker | starts `unknown`, then set when an export carries a known outcome |
| `telemetry_error` | boolean | span status and `error.type` | starts `false`, then only goes up |
| `writer_name` | string | the writer token's name | the most recent writer |
| `model` | string | `gen_ai.request.model` | set when an export carries it |
| `harness` | string | resource `service.name` | set when an export carries it |
| `error_type` | string | first non-empty `error.type` | set when an export carries it |
| `span_count` | integer | spans the run holds | recomputed on every write |
| `span_kinds` | JSON string | count of spans per kind, for example `{"internal":2,"client":1}` | recomputed on every write |
| `tokens_input` | integer | sum of spans' input tokens | recomputed. Absent if no span reported any |
| `tokens_output` | integer | sum of spans' output tokens | recomputed. Absent if no span reported any |
| `tokens_total` | integer | sum of spans' `tokens` | recomputed. Absent if no span reported any |
| `duration_ns` | integer | earliest span start to latest span end | recomputed |
| `search_text` | string | harness, model, span names (in order of arrival) and error type, joined by spaces | recomputed |
| `embedding` | vector | the embedding of `search_text` | when the embedding call succeeds |
| `embedding_hash` | string | SHA-256 of the text the vector was built from | with `embedding`. An unchanged run is not embedded again |

Because the "recomputed" properties are folded from every span the run
holds, a trace that arrives in several exports keeps one set of totals. A
repeated export recomputes the same values.

### Span

A `Span` is keyed on `(trace_id, span_id)`, with a `CONTAINS` edge from its
run. A span that is already stored counts as a duplicate, and its
first-write properties are not changed.

| Property | Type | Update rule |
|---|---|---|
| `trace_id`, `span_id` | string, hex | key |
| `name` | string | on creation |
| `parent_span_id` | string, hex, empty for a root | on creation |
| `kind` | string: `internal`, `server`, `client`, `producer`, `consumer` or `unspecified` | on creation. Read from the wire number or a `SPAN_KIND_*` name |
| `start_ns` | decimal string, Unix nanoseconds | on creation |
| `end_ns` | decimal string, Unix nanoseconds | updated when a later export carries one |
| `ordinal` | integer | on creation: the span's position in the order the run received its spans. Evaluations cite spans by it |
| `tokens`, `tokens_input`, `tokens_output` | integer | updated when a later export carries a value |
| `telemetry_error` | boolean | only goes up |
| `message_content` | JSON string | on creation, under `keep` only |
| `session_id` | string | updated when a later export carries one |
| `ended_cleanly` | boolean | updated when a later export carries one |

### Agent and Evaluation

- **`Agent`** has one property, `agent_id`, taken from the agent marker,
  and a `TRIGGERED` edge to each run it produced.
- **`Evaluation`** is defined in the schema with `evaluation_id`,
  `rubric_id`, `rubric_version`, `judge_model`, `score`, `rationale`,
  `source` and `created_at`, an `EVALUATES` edge to its run, and `CITES`
  edges to the spans it relies on. No command or route writes evaluations
  yet. Model judges are planned and have not been built.

Nothing else is stored. `DatasetItem`, `Skill` and `Experiment` nodes are
planned for skill extraction and experiments, and no code creates them
today.
