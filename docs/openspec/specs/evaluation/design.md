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
- A duplicate export leaves an existing span's identity untouched and does
  not erase an earlier outcome marker or telemetry error. The hook's
  firings re-export one span per session, so a re-export refreshes the
  span's token measures, clean-end fact and end to the last view; a field
  the new export does not carry keeps its old value.

## Measures

Error rate, latency and tokens are read from `Span` nodes, never from a
stored aggregate. Cost stays separate from tokens and is `null` unless a
provider reported a billing amount: token counts do not establish cost.

## Producers

The first producer of the outcome marker is the run-outcome hook (REQ-004):
Claude Code's `Stop` and `SessionEnd` events, folded into one session-wide
`agent.run` span that every firing re-posts and that refreshes to the latest
transcript view. Switchman leaves the
marker to whoever can, and the runtimes carry only vendor attributes, so the
hook is where the agent's own evidence — the transcript — becomes the
marker.

The transcript decides how the session ended, not whether the task
succeeded: the last assistant or user entry, an API error entry being
`failure` and a normal end `unknown` plus the `ended_cleanly` fact (ADR-0002:
absence of an error is not evidence of success). `success` comes from
external evidence — a Switchboard `complete`, a merged PR, CI green — which
posts a terminal `agent.run` marker into the same run via the outcome
command.

The hook derives the run's trace from the session, while Claude Code's own
exporter sends spans under its own trace ids. The join is the session id:
spans carry it, the store projects it, and every write attaches the session's
spans to the runs already carrying it as their run id, so the runtime's
spans and the hook's marker share one run and the measures fold from all of
them. Switchman and crush send no session id today; their runs ingest
unchanged until a follow-up stamps the pinned session onto switchman's
exported spans.

## Out of scope here

Protobuf decoding, TLS, external model judges, the calibration record,
skill extraction and the experiment runner. Each is a separate change with
its own proof or test.
