---
status: accepted
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0006]
related: [ADR-0003, ADR-0008, ADR-0009]
---

# ADR-0010: Scrubbing is a pipeline of pluggable scrubbers

## Context and Problem Statement

ADR-0006 fixes the scrub order: Kingfisher and Presidio first, then one
`scrub` model role. That names two libraries and one model in the design.
But what needs scrubbing depends on the domain: a bill carries account
numbers, a medical letter carries health data, a trace carries tokens. The
best answer to "what should I scrub from this?" may come from a library,
from a general guard model, or from a model trained for one domain, and new
ones keep appearing. How does Lattice take any of them without a code
change for each?

## Decision Drivers

* Deterministic libraries and models must fit the same slot, in any mix.
* Adding a domain-specific scrubber should be configuration, not a release.
* A scrubber answers *what* to remove; if each one rewrote text itself, one bad plugin could drop or inject content.
* Scrubbing fails closed (ADR-0006): a required scrubber that did not answer means nothing is served.
* A scrubber that runs off the fleet must see only what the local ones already cleaned.

## Considered Options

* The fixed order in ADR-0006
* Compiled-in Rust plugins behind a trait
* A configured pipeline of built-in adapters plus a generic HTTP protocol
* WebAssembly plugins

## Decision Outcome

Chosen option: **a configured pipeline of built-in adapters plus a generic
HTTP protocol.**

**Scrubbers report findings; Lattice redacts.** Every scrubber gets the same
input, the text plus its context (namespace, source kind, and destination),
and returns findings: a byte range, a category, a confidence and its own
name. It may instead return `unavailable`. It never returns rewritten text.
Lattice takes the union of every finding and applies one redaction,
`[REDACTED:<category>]`. A scrubber can add a finding but cannot remove
another's.

**Adapters:**

| Kind | Runs | Answers |
|---|---|---|
| `kingfisher` | in process, `kingfisher-scanner` crate | secrets, by rule. Live validation is off and cannot be turned on |
| `presidio` | Presidio analyzer over REST | personal data. Analyzer only: Lattice does the redacting |
| `model` | any ADR-0006 model, kind `guard`, `generative` or `typed-decision` | a configured question, e.g. "What should I scrub from this?", plus a policy |
| `http` | any service speaking the scrubber protocol | whatever its domain is |

A `model` scrubber's findings are located, not trusted: a generative model
quotes the text to remove, and Lattice finds that exact text. A quote that
does not occur is dropped and counted, never guessed at. A `guard` answers
yes or no per chunk, so a "yes" redacts the whole chunk.

The `http` protocol is one call, `POST` with `{text, context}` returning
`{findings: [{start, end, category, confidence}]}` or `{unavailable: reason}`.
Any domain model can sit behind a small shim, and Lattice needs no change.

**The pipeline is configuration:**

```toml
[[scrub.pipeline]]
name = "secrets"
kind = "kingfisher"
applies_to = ["store", "serve", "egress"]

[[scrub.pipeline]]
name = "pii"
kind = "presidio"
endpoint = "http://presidio-analyzer:3000"
applies_to = ["egress"]            # ADR-0009: personal data leaves, it is not hidden at home

[[scrub.pipeline]]
name = "what-to-scrub"
kind = "model"
model = "scrub"                    # an ADR-0006 role
question = "What in this document should not be repeated to anyone but its owner?"
applies_to = ["serve", "egress"]

[[scrub.pipeline]]
name = "medical"
kind = "http"
endpoint = "https://phi-scrub.internal/v1/scrub"
egress = "hosted"
required = false
applies_to = ["egress"]
```

* `applies_to` picks the destinations a scrubber guards: `store` (before writing to the graph), `serve` (before a memory or search result goes back to a caller), and `egress` (before a hosted model sees it).
* `required` (default `true`) decides what `unavailable` means. If a required scrubber is unavailable, the content is not servable. If an optional one is unavailable, that is recorded and the pipeline goes on.
* Scrubbers run in order, and an `egress = "hosted"` scrubber only ever sees text that every local scrubber before it has already redacted.
* `check-config` refuses a pipeline that has no required scrubber for `serve`, and lists every hosted scrubber.

**The core decides** (ADR-0003). `lattice-decision-core`'s servable
predicate (ADR-0006) becomes: every required scrubber for the destination
answered, and the source qualifies. It gets a second proved property: the
redacted output contains no byte of any finding's range. The union of
findings is computed in the core, so it is impossible for one scrubber to
undo another's finding.

### Consequences

* Good, because a new domain model is one config block and maybe a small shim.
* Good, because libraries and models are interchangeable, and a deployment can run none of the models.
* Good, because only Lattice redacts, so no plugin can drop or rewrite content.
* Good, because findings name their scrubber, so each one can be measured and calibrated like a judge.
* Bad, because a long pipeline adds latency to every store and serve.
* Bad, because an `http` scrubber receives content, so its `egress` setting has to be true; a mislabelled local endpoint that is really hosted leaks.
* Bad, because locating a model's quotes misses text the model paraphrased, which then goes unredacted.

### Confirmation

* Verus lemmas: no required answer means not servable (safety); all required answers plus a qualifying source means servable (liveness); redacted output shares no byte with any finding (safety).
* A mutant that lets an optional scrubber's `unavailable` count as a required answer must fail `make mutants`.
* A fake `http` scrubber in tests proves findings union, `unavailable` handling and ordering.
* A fixture proves a hosted scrubber receives text with the local scrubbers' findings already redacted.
* A `model` finding that quotes text that is not present is dropped and counted.

## Pros and Cons of the Options

### The fixed order in ADR-0006

* Good, because it is the simplest thing to build and prove.
* Bad, because each new domain scrubber is a code change, and the order cannot vary by destination.

### Compiled-in Rust plugins

* Good, because they are fast and type-checked.
* Bad, because every domain model needs a Lattice release, and most of them are services anyway.

### Built-in adapters plus an HTTP protocol

* Good, because the common cases run in process and everything else is configuration.
* Neutral, because the protocol is Lattice's own, though it is one call.
* Bad, because the config surface grows, and `check-config` has to catch pipelines that make no sense.

### WebAssembly plugins

* Good, because they are sandboxed and run in process.
* Bad, because they cannot host a model, and models are the main reason to plug scrubbers in.

## Architecture Diagram

```mermaid
flowchart LR
  T[text + context<br/>namespace, source, destination] --> K[kingfisher<br/>in process]
  T --> P[presidio<br/>REST, egress only]
  T --> M[model<br/>'What should I scrub?']
  T --> H[http plugin<br/>domain model]
  K & P & M & H -- findings or unavailable --> C[[decision core<br/>union, servable?]]
  C --> R[Lattice redacts once]
  R --> D{destination}
  D --> S[(store)]
  D --> V[serve]
  D --> E[hosted egress]
```

## More Information

* Kingfisher: https://github.com/mongodb/kingfisher
* Presidio analyzer REST API: https://github.com/microsoft/presidio
* Shieldstral, a guard that fits the `model` kind: https://mistral.ai/news/shieldstral
