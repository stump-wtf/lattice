---
status: accepted
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0002, ADR-0003]
enables: [ADR-0007]
---

# ADR-0006: A model per role, with scrubbing and security as roles

## Context and Problem Statement

Lattice already calls one model: `bge-m3` for embeddings. The roadmap adds
judges, and ADR-0007 adds memories, which send stored content back into
future prompts. That creates two questions no embedding model answers:
*what in this content must be removed before anyone sees it again*, and
*is this trace a security issue*. Lattice blanks credential-like attribute
keys, but it does not read text, so a token printed by a tool lands in
`Span.message_content` intact.

Specialised models now answer these questions better than a general model.
Shieldstral 1.0 is a 3B Apache-2.0 guard model: it takes an instruction, one
yes/no query and a document, and runs on one 16 GB GPU. JEV is a typed
decision model: it returns typed answers and probabilities rather than
prose, and on agent-trace security it answers risk, authorization,
intrinsic safety and severity in one call. Should Lattice hard-wire a
model, use one model for everything, or let each job name its own?

## Decision Drivers

* A judge must be replaceable and versioned (ADR-0001); so must a scrubber.
* A guard answering one question beats a general model prompted to do everything, and costs less.
* Scrubbing must fail closed: a missed secret served as a memory is a leak.
* A model verdict is evidence, not ground truth (ADR-0002); promotion decisions stay in the proved core (ADR-0003).
* A hosted model sends trace content off the fleet; a local one does not.

## Considered Options

* One general model for every job
* A model per role, configured by role and kind
* Shieldstral and JEV hard-wired

## Decision Outcome

Chosen option: **a model per role, configured by role and kind.** A role is
a job; a kind is the shape of the answer, which tells the shell how to call
and parse it:

| Role | Question | Kind |
|---|---|---|
| `embedding` | vector for search (exists today) | `embedding` |
| `scrub` | what in this content must be removed | `guard` or `generative` |
| `security` | is this trace a security issue | `typed-decision` or `guard` |
| `judge` | did this run do its task well | `generative` or `typed-decision` |
| `extract` | which entities, relations and memories does this content state (ADR-0008) | `generative` |

| Kind | Call shape | Example |
|---|---|---|
| `embedding` | OpenAI embeddings | `bge-m3` via LiteLLM |
| `guard` | instruction, one yes/no query, document | Shieldstral |
| `typed-decision` | state plus typed questions, probabilities back | JEV |
| `generative` | chat completion with a rubric, JSON back | any OpenAI-shaped model |

```toml
[models.scrub]
kind = "guard"
endpoint = "https://litellm.stump.rocks/v1"
model = "shieldstral-1.0-3b"
egress = "local"        # local | hosted

[models.security]
kind = "typed-decision"
endpoint = "https://api.typesafe.example/v1"
model = "jev"
egress = "hosted"
```

Every role keeps the embedding role's timeout and breaker. Every verdict is
stored as an `Evaluation` with the model, kind and rubric version, as
ADR-0002 requires for judges.

Scrubbing runs in the order below, and the core decides. ADR-0010 turns
steps 1 and 2 into a configured pipeline of pluggable scrubbers; what
follows is its default pipeline.

1. **Deterministic first, from libraries, not our own patterns.** Secrets go
   through Kingfisher's `kingfisher-scanner` crate (Apache-2.0, in process,
   600-odd rules, Betterleaks TOML accepted for extras) with live validation
   **off**: a telemetry sink never sends a found credential to its provider
   to check it. Personal data (names, emails, phone numbers) goes through a
   Presidio analyzer and anonymizer sidecar over REST when one is configured,
   but only where content leaves its namespace (ADR-0009): inside one
   owner's namespace it is the point. Lattice maintains no secret patterns
   of its own.
2. **Then the `scrub` role**, over what is left: the context-dependent leaks
   no pattern matches, such as a password written out in prose.
3. **The core rules.** `lattice-decision-core` gets a servable predicate,
   proved like the promotion gate: content is servable only when the
   deterministic pass ran, the scrub role answered clean, and its source
   qualifies. A run qualifies when its outcome is `success`; a file
   (ADR-0008) has no outcome, so a memory extracted from one qualifies when
   its extraction confidence meets the configured threshold or its owner
   confirmed it. A timeout, an open breaker or an unparseable answer is "not
   clean". Nothing is ever served because a model was down.

A role with `egress = "hosted"` receives content only after step 1, and
`check-config` prints which roles send content off the fleet.

A `security` verdict never promotes anything. It flags a run, and a flagged
run's content is withheld from memories until a human clears it.

### Consequences

* Good, because each job uses the smallest model that answers it, and swapping one is a config change.
* Good, because a down or confused model withholds content instead of leaking it.
* Good, because "is this trace a security issue" becomes a stored, queryable verdict per run.
* Bad, because a missed secret in step 1 reaches a hosted model; `egress = "local"` is the only way to rule that out.
* Bad, because every kind needs its own client and parser, and a guard answers only the question asked.
* Bad, because fail-closed scrubbing means memories go dark while the scrub model is down.

### Confirmation

* Verus lemmas for the servable predicate: safety (no scrub verdict means not servable) and liveness (clean, deterministic pass and success means servable).
* A mutant that lets a timeout count as clean must fail `make mutants`.
* A fixture trace containing a fake token proves step 1 removes it before any model call.
* `check-config` lists every role with `egress = "hosted"`.

## Pros and Cons of the Options

### One general model for every job

* Good, because there is one endpoint and one client.
* Bad, because one prompt doing scrubbing, security and judging is slow, costly and hard to calibrate.
* Bad, because swapping it changes every verdict at once.

### A model per role, configured by role and kind

* Good, because it fits guard, typed-decision and generative models without special cases.
* Neutral, because most deployments will set two or three roles, not all four.
* Bad, because the config surface grows with every role.

### Shieldstral and JEV hard-wired

* Good, because it is the least code today.
* Bad, because JEV is a hosted service; hard-wiring it sends every trace off the fleet.
* Bad, because the next better guard model means a code change.

## Architecture Diagram

```mermaid
flowchart LR
  T[Span content] --> D[Deterministic scrub<br/>Kingfisher secrets, Presidio PII]
  D --> S{scrub role<br/>e.g. Shieldstral}
  D --> SEC{security role<br/>e.g. JEV}
  S -- clean / dirty / no answer --> C[[decision core<br/>servable?]]
  O[task_outcome] --> C
  SEC -- flag --> H[Withheld until a human clears it]
  C -- yes --> M[(Memory, embedded and searchable)]
  C -- no --> W[Stored, never served]
```

## More Information

* Kingfisher: https://github.com/mongodb/kingfisher (Rust crate `kingfisher-scanner`, descended from Nosey Parker)
* Presidio: https://github.com/microsoft/presidio (PII analyzer and anonymizer, REST containers)
* Shieldstral 1.0: https://mistral.ai/news/shieldstral (Apache 2.0, 3B, policy as a plain-language query)
* JEV as a judge for agent-trace security: https://arxiv.org/abs/2609.34862
* The `judge` role is the seam the evaluation spec's judges plug into; calibration (evaluation REQ-003) is unchanged.
