---
status: accepted
date: 2026-12-26
decision-makers: [joestump]
---

# ADR-0002: A telemetry error, a task outcome and a judge score are three fields

## Context and Problem Statement

A span can complete without any infrastructure error while its answer is
wrong, and a run can succeed on a retry after its first attempt errored.
One "success" flag would conflate these. Anything that promotes on it
would promote runs that failed quietly, or roll back runs that recovered.

## Decision Drivers

* OpenTelemetry records span status and `error.type`, not whether the task was achieved.
* OTLP carries no application-level run boundary or outcome marker.
* An LLM judge is not ground truth until calibrated against human labels.

## Considered Options

* One derived success flag
* Three independent fields, derived by separate rules
* Three fields, with the judge score overriding the others

## Decision Outcome

Chosen option: **three independent fields.** A `Run` carries
`telemetry_error` (derived from span status), `task_outcome` (`success`,
`partial`, `failure` or `unknown`, from an explicit runtime marker, never
inferred) and its evaluations' scores. The core derives the first, maps the
second, and the promotion gate reads all three. `unknown` is the honest
default and never counts as a success.

### Consequences

* Good, because a recovered retry is a success with an error recorded, which is what happened.
* Good, because an unmarked run is visibly unevaluated rather than silently passing.
* Bad, because runtimes must emit an outcome marker before any run can promote; until then every experiment holds.

## More Information

`lattice_decision_core::outcome`. The marker attribute is configurable
(`lattice.eval.task_outcome` by default).
