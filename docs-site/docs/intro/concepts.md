---
title: Concepts
sidebar_position: 3
description: Runs, spans, writers, task outcomes, the three independent fields, judges, skills and experiments.
---

# Concepts

This page covers the vocabulary the rest of the site uses. Each term says
whether it is **built** or **planned**. Lattice is pre-alpha, and judges,
skill extraction and hill climbing do not exist yet.

## The model at a glance

```mermaid
flowchart LR
  subgraph built [Built]
    Agent -- TRIGGERED --> Run
    Run -- CONTAINS --> Span
    Evaluation -- EVALUATES --> Run
    Evaluation -- CITES --> Span
  end
  subgraph planned [Planned]
    DatasetItem
    Skill
    Experiment
  end
  Run -. validated successes .-> Skill
  Skill -. variant under test .-> Experiment
  DatasetItem -. fixed, versioned inputs .-> Experiment
  Experiment -. promote or roll back .-> Switchman[(Switchman review)]
```

The solid part is the graph schema the binary creates today: `Agent`, `Run`,
`Span` and `Evaluation` nodes. No route or command writes an `Evaluation`
yet. The dashed part is the design in
[ADR-0001](/decisions/ADR-0001-engram-is-the-record-not-the-evaluator). It
adds `DatasetItem`, `Skill` and `Experiment` nodes, and the store creates
none of them until a change writes them.

## Span

A **span** is one OTLP span as the runtime sent it. It is identified by
`(trace_id, span_id)`. The trace id must be 32 hex characters and the span id
16. If any span in an export has an id that does not decode, Lattice refuses
the whole export with `400 malformed_export`.

Lattice stores a **projection** of each span, not the raw export. It keeps
the name, start and end times, the parent span id, the kind, token counts,
the session id, whether the span recorded an error, and, under the default
content policy, the message content. Any attribute Lattice does not project
is discarded.

A span counts as a **telemetry error** when its status code is `2` (Error),
or when it carries `error.type` as a non-empty string.

## Run

A **run** is every span that shares a `trace_id`. Each trace becomes one
`Run` node, keyed on its trace id.

- **A run can arrive over several exports.** Each export merges into the
  same run. A span Lattice has already seen is counted as a duplicate and
  updated in place, not stored twice. OTLP acknowledgement is not end-to-end
  delivery, so every export may be a repeat.
- **Orphans are kept.** A trace whose root span never arrived is still
  evidence.
- **The run describes itself.** Lattice reads the model from
  `gen_ai.request.model` and the harness from the resource's `service.name`.
  It takes the error type from the first non-empty `error.type`. It folds
  token counts, the span count and the duration from every span the run
  holds. A measure no span reported stays absent, not zero.

Over HTTP, a run reads back with these fields: `trace_id`, `run_id`,
`task_outcome`, `model`, `harness`, `error_type`, `writer_name`,
`span_count`, `tokens_input`, `tokens_output`, `tokens_total`,
`duration_ns`, `telemetry_error` and `search_text`. The
[HTTP API reference](/docs/reference/http-api#get-v1runstrace) documents each one.

## Run markers

OTLP has no notion of a task boundary or of a task's result. Lattice reads
both from three **marker attributes**, whose names you can configure:

| Marker | Default attribute | Config key |
|---|---|---|
| Agent | `lattice.eval.agent` | `eval.agent_attribute` |
| Run identifier | `lattice.eval.run_id` | `eval.run_attribute` |
| Task outcome | `lattice.eval.task_outcome` | `eval.outcome_attribute` |

Lattice reads a marker from the first span in the export that carries it. If
no span does, it falls back to the spans' resource attributes. Only a string
or an integer counts as a marker value. The agent marker creates an `Agent`
node with a `TRIGGERED` edge to the run. The run marker becomes the run's
`run_id`.

## Task outcome

The **task outcome** says whether the task succeeded, and it is never inferred.
It takes one of four values:

| Value | Meaning |
|---|---|
| `success` | The outcome marker said so |
| `partial` | The outcome marker said so |
| `failure` | The outcome marker said so |
| `unknown` | No marker arrived, or it held a word Lattice does not recognise |

A new run starts as `unknown`. A later export sets the outcome only when it
carries `success`, `partial` or `failure`, so a later `unknown` never clears
an outcome already recorded. An unrecognised word means `unknown`, never
`failure`, because a word Lattice doesn't recognise is not evidence that the
task failed.

**`unknown` never promotes.** The promotion gate in the decision core refuses
any candidate whose outcome is not `success`.

## The three independent fields

Every run keeps three fields apart, and none of them is derived from another
([ADR-0002](/decisions/ADR-0002-three-fields-never-one),
[evaluation spec](/specs/evaluation/spec)):

| Field | Where it comes from | Status |
|---|---|---|
| `telemetry_error` | Set when any span in the run has status Error or a non-empty `error.type` | Built |
| `task_outcome` | The explicit outcome marker, and only that | Built |
| Judge score | An `Evaluation` of the run: a score in `[0, 1]`, or none when the judge abstains | Schema and core built; no judge runs yet |

This separation lets Lattice record two runs that a single success flag would
get wrong:

- **A recovered retry.** The first span errors, the retry succeeds, and the
  runtime marks the task `success`. The run ends with `telemetry_error = true`
  and `task_outcome = success`.
- **A quiet failure.** Every span completes cleanly, but the answer is wrong.
  If the runtime marks it `failure`, or marks nothing, it never counts as a
  success.

## Writers and readers

A **writer** is a named bearer token that may send traces to
`POST /v1/traces` ([ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest)).
The name is for attribution, not a role: any valid writer token may write any
trace. Lattice logs the name of the writer behind each accepted export, and
the run stores the most recent one as `writer_name`. Token values are never
logged or printed.

A **reader** is the one separate bearer token that opens the read routes
under `/v1/runs`. It must differ from every writer token. A writer token is
refused on a read route, and while no reader token is set, the read routes
refuse every request. Reads are not attributed.

`/healthz` needs no token.

## Sessions

Claude Code tags every span with `session.id`, but it sends them under many
different trace ids. The [run-outcome hook](./connecting-agents.md#the-claude-code-run-outcome-hook)
posts a marker span whose run identifier is that session id. At ingest,
Lattice attaches every span whose `session.id` matches a run's `run_id` to
that run. The runtime's spans and the hook's marker then share one run, and
that run's measures fold from all of them. Spans that carry no `session.id`
are ingested unchanged.

## Judges (planned)

A **judge** scores a run and cites the spans its verdict rests on. The
decision core defines two kinds:

- **Deterministic judges**: a schema match, an exact answer, a linter. One
  exists in the code. It scores `1.0` for a success with no telemetry error,
  `0.5` for a success with an error or for a partial, and `0.0` for a failure.
  It abstains on `unknown`. No route or command runs it yet.
- **Model judges**: an external model, recorded by rubric, version and
  model. These are not built.

The core refuses to build an evaluation that cites a span outside the run
it scores, or that holds a score outside `[0, 1]`. A judge's rationale is
stored as text and never parsed for truth. No candidate is promoted on a
judge that has not been calibrated against human labels.

## Candidate skills (planned)

A **candidate skill** will be extracted only from validated successful runs.
Each will carry its input/output contract and the source traces it came
from, and each goes to human review. None of this is built.

## Experiments and hill climbing (planned)

An **experiment** will compare a candidate, such as a skill or a prompt
variant, against the incumbent on a fixed, versioned dataset. **Hill
climbing** is the loop around it: propose a variant, evaluate it, compare,
canary, and then promote or roll back, keeping every version and score.

The comparator that makes the final call is already in the decision core
and proved. A candidate is promoted only when every gate holds:

| Gate | Fails when |
|---|---|
| Judge calibrated | The baseline's judge was not calibrated against human labels |
| Task outcome | The candidate's outcome is anything but `success` |
| Evidence | The candidate has no runs, or fewer runs than the baseline |
| Success rate | Below the policy's minimum |
| Quality | Mean judge score dropped more than the policy allows, or either side has no score |
| Latency | p50 latency rose more than the policy allows |
| Tokens | Tokens rose more than the policy allows, or either side reported none |

A result that does not promote names every gate that failed. Switchman's
review process acts on that decision.

## Engram is the record, not the evaluator

Lattice stores its graph in [Engram](https://github.com/dsamford/engram), an
openCypher property-graph database embedded in the process, with a vector
index and hybrid search. Engram holds the lineage. It does no judging.
Ingestion, measurement, judging and every control loop live in the
`lattice` binary. Every decision among them lives in a pure, `no_std` core
that Verus proves
([ADR-0001](/decisions/ADR-0001-engram-is-the-record-not-the-evaluator),
[ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus)).

The graph is a projection, and raw exports are not stored. The runtime that
emitted a trace remains the source of truth for what happened, so a lost
graph is rebuilt by exporting the traces again.

## Embeddings and similar runs

This part is built but optional. When an embedding endpoint and model are
configured, each run gets a vector built from its `search_text`: the harness,
the model, the span names and the error type, joined. It never includes
message content. `lattice similar` and `GET /v1/runs/{trace}/similar` then
find the runs nearest a given one. They use a hybrid search that fuses the
vector index with a BM25 full-text index. With neither configured, nothing is
embedded and everything else works the same.
