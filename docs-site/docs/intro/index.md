---
title: What is Lattice
sidebar_label: Overview
sidebar_position: 1
description: Lattice turns agent OpenTelemetry traces into judged runs, candidate skills and experiments.
---

# What is Lattice

Lattice reads the OpenTelemetry traces your agents already send and works out
which runs succeeded and what they cost. It is being built to go further:
judges will score those runs and cite the spans they relied on, and the
successes that hold up will become candidate skills and experiments for
[Switchman](https://github.com/stump-wtf/switchman) to promote or roll back.

It ships as one Rust binary, `lattice`, with an embedded graph database and
no admin console. Lattice is to agent telemetry what Switchboard, a durable
webhook-to-task queue, is to webhooks. It receives events that are already
being emitted, keeps a durable record of them, and leaves the decisions to
the process that owns them.

:::caution[Pre-alpha]
Lattice is pre-alpha. The trace receiver, run reconstruction, outcome
markers, the Claude Code run-outcome hook, embeddings and similar-run search
are built. Model judges, skill extraction and hill climbing are **planned,
not built**. Where this site describes them, it describes the design.
:::

## Why it exists

Agent runtimes already emit OTLP traces: model calls, tool calls, token
counts, durations, errors. Those traces answer *what happened*. They do not
answer *did the task succeed*, and a single "success" flag derived from them
is wrong in both directions:

- A run can finish with no infrastructure error and still give the wrong
  answer.
- A run can error on its first attempt, retry, and succeed.

Lattice keeps those facts apart. A run carries a **telemetry error** flag
derived from span status, a **task outcome** that comes only from an explicit
marker, and, once judges land, **judge scores** with the evidence they cite.
Nothing promotes on an outcome of `unknown`. The reasoning is in
[ADR-0002](/decisions/ADR-0002-three-fields-never-one).

## How it fits with Switchman

Switchman owns the review process: it decides whether a change to an agent,
such as a new skill or a prompt variant, ships or is rolled back. Lattice is
where the evidence for that decision comes from.

```mermaid
flowchart LR
  A[Agent runtime] -- OTLP traces --> L[Lattice]
  H[lattice hook / lattice outcome] -- outcome markers --> L
  L -- "candidate skills and experiments (planned)" --> S[Switchman review]
  S -- promote or roll back --> A
```

1. Agents export traces to Lattice over OTLP/HTTP.
2. Lattice rebuilds each run, records its outcome and measures, and stores
   them in an embedded [Engram](https://github.com/dsamford/engram) graph.
3. *Planned:* judges score runs, validated successful runs become candidate
   skills, and experiments compare a candidate against the incumbent on a
   fixed dataset.
4. *Planned:* Switchman's review promotes or rolls back what Lattice
   proposes. Lattice's promotion gate already exists as a proved function
   in the decision core. It refuses any candidate whose judge is
   uncalibrated or whose outcome is not a success. No route or command
   calls it yet.

## What is built today

| Capability | Where to read more |
|---|---|
| `POST /v1/traces` accepts OTLP/JSON and OTLP/protobuf, authenticated by named writer tokens | [Connecting agents](./connecting-agents.md) |
| Runs rebuilt by `trace_id`, with model, harness, tokens, duration and error type folded from their spans | [Concepts](./concepts.md) |
| Outcome markers, and `lattice hook` / `lattice outcome` to produce them for Claude Code sessions | [Connecting agents](./connecting-agents.md#the-claude-code-run-outcome-hook) |
| A message-content policy, `keep` or `strip`, with credential-like attributes always emptied | [Run attributes](/docs/reference/run-attributes#message-content-policy) |
| Read routes (`GET /v1/runs`, `GET /v1/runs/{trace}`, `.../similar`, `.../spans`) behind a separate reader token | [HTTP API](/docs/reference/http-api) |
| Optional embeddings through any OpenAI-shaped `/embeddings` endpoint, and hybrid similar-run search | [Configuration](/docs/reference/configuration#embedding) |
| A `no_std` decision core whose outcome, evaluation and promotion rules are proved with Verus | [ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus) |

## Where to go next

- [Getting started](./getting-started.md): build the binary, run it, send a
  trace and read it back.
- [Concepts](./concepts.md): runs, spans, writers, outcomes and the three
  fields.
- [Connecting agents](./connecting-agents.md): point an OpenTelemetry SDK or
  Claude Code at Lattice.
- [Reference](/docs/reference) and [Operations](/docs/ops) for every setting,
  route and deployment detail.

The source is at https://github.com/stump-wtf/lattice.
