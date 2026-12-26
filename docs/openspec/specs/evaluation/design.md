# evaluation: design

## Scope

The first milestone is a durable, single-tenant OTLP-to-Engram prototype
with run, outcome, error and token measures and one deterministic judge.
Skill extraction and hill climbing follow once evaluation lineage, evidence
citation and the promotion gate are reliable.

## Boundaries

- `lattice-decision-core` decides. It is `no_std`, synchronous and proved.
  Inputs are values; there is no clock, socket or trait object.
- `lattice-shell` does. It decodes OTLP/JSON at `POST /v1/traces`, groups
  spans by trace, projects into Engram embedded in-process, and calls the
  core for every decision.
- The receiver is axum behind a hyper-util accept loop: a 10 s header
  timeout, an 8 MiB body limit, a 30 s request timeout, `CatchPanicLayer`,
  the cairn error envelope, and a shutdown that is a signal, a cancelled
  token and an 8 s drain. Engram's blocking session calls run on a
  `spawn_blocking` task with a 10 s limit.
- A span whose trace or span id is not well-formed hex refuses the whole
  export (400). Silently dropping it would acknowledge data that never
  landed.

## Schema

The scaffold lands `Agent`, `Run`, `Span` and `Evaluation`. `DatasetItem`,
`Skill` and `Experiment` are added by the changes that first write them, so
no label exists before it is used.

- `Run` is unique on `trace_id`, so a re-exported trace merges into one run.
- `Span` is unique on `(trace_id, span_id)`, which is the deduplication key:
  OTLP acknowledgement is not end-to-end delivery.
- A duplicate export leaves an existing span untouched and does not erase
  an earlier outcome marker.

## Measures

Error rate, latency and tokens are read from `Span` nodes, never from a
stored aggregate. Cost stays separate from tokens and is `null` unless a
provider reported a billing amount: token counts do not establish cost.

## Out of scope here

Protobuf decoding, TLS, external model judges, the calibration record,
skill extraction and the experiment runner. Each is a separate change with
its own proof or test.
