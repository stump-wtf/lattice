# Lattice

The companion to [Switchman](https://github.com/stump-wtf/switchman): it
takes the OpenTelemetry traces an agent runtime already emits, works out
which runs succeeded and what they cost, lets judges score them with the
evidence they cite, and turns validated successes into candidate skills and
experiments that Switchman's review process promotes or rolls back.

What Switchboard is to webhooks, this is to agent telemetry: one binary, an
embedded graph, no admin console.

**Status: pre-alpha.** The repository holds the scaffold: a Cargo workspace
with a Verus-proved decision core, an OTLP/JSON and OTLP/protobuf receiver,
an embedded Engram projection, layered configuration, CI and the verification
gates.
Model judges, skill extraction and hill climbing land in later changes.

## What it will do

- **Ingest** OTLP traces at `POST /v1/traces`, reconstruct runs by
  `trace_id`, keep orphans and links, and treat every export as a repeat:
  acknowledgement is not end-to-end delivery.
- **Measure** error rate, latency and tokens from spans, never from a
  stored aggregate, and keep telemetry error, task outcome and judge score
  as three independent fields.
- **Judge** with deterministic checks first, then external GenAI and
  decision models, recording judge identity, rubric version, confidence,
  rationale and the spans cited.
- **Extract** candidate skills only from validated successful subgraphs,
  each with its input/output contract and source traces, for human review.
- **Climb** propose a variant, evaluate it on a fixed versioned dataset,
  compare quality, errors, latency, tokens and cost, canary, and promote or
  roll back with every version and score kept.

## Why Engram, and why not inside it

Engram (https://github.com/dsamford/engram) is the system of record: a Rust
property-graph database, queried in openCypher and embedded in-process,
with provider-backed embeddings and hybrid search. It stores the lineage.
It does not judge: inference and every control loop live in this binary, and
every decision lives in a pure core that Verus proves. The graph is a
projection, so losing it costs a replay, never data. See
`docs/adrs/ADR-0001-engram-is-the-record-not-the-evaluator.md`.

## Layout

```
crates/lattice-decision-core/   decides. no_std, proved with Verus
crates/lattice-shell/            does. OTLP receiver, Engram adapter, config
verification/                 the gates: floor, mutants, boundary
docs/adrs/                    decisions
docs/openspec/specs/          requirements and design
```

## Build and run

Needs Rust 1.96.

```sh
make check      # fmt, clippy, tests, core boundary. No Verus needed
make proofs     # verify + mutants, after a change to the core
make build
./target/debug/lattice serve --data-dir ./data
./target/debug/lattice show --data-dir ./data 0102030405060708090a0b0c0d0e0f10
./target/debug/lattice similar --data-dir ./data 0102030405060708090a0b0c0d0e0f10
./target/debug/lattice show --url http://127.0.0.1:4318 0102030405060708090a0b0c0d0e0f10
```

One process owns the data directory at a time, so stop `serve` before `show`,
or read through the running server with `--url` instead.

The receiver listens on `127.0.0.1:4318`. `POST /v1/traces` requires
`Authorization: Bearer <token>` matching one of the configured writer tokens.
The read routes, `GET /v1/runs`, `GET /v1/runs/{trace}` and
`GET /v1/runs/{trace}/similar`, require the separate `auth.reader_token` and
refuse a writer token; a writer who needs to read runs back needs the reader
credential too. `/healthz` stays
public for liveness probes. A missing or wrong token is refused with `401`
before the body is read. With no writer token configured, `serve` refuses a
non-loopback listen address at startup; `check-config` still accepts that
configuration. Every wait is bounded:

| Limit | Value | Why |
|---|---|---|
| Header read timeout | 10 s | a client that sends half a request keeps nothing |
| Request timeout | 30 s | answers 503, and does not cut a streaming body |
| Body | 8 MiB | one request cannot grow the process without bound |
| Database write | 10 s | Engram's session blocks; it runs on a blocking task |
| Database read | 10 s | the same, for the three read routes |
| Runs list limit | 500 | one query parameter cannot stream the graph back |
| Similar limit | 100 | one query parameter cannot ask the graph to fuse everything |
| Drain after SIGTERM | 8 s | Docker kills a container 10 s after asking |

Read a run back with `lattice show --data-dir <dir> <trace-id>`, or `--json`.
Find the runs nearest one with `lattice similar --data-dir <dir> <trace-id>`,
nearest first by the graph's hybrid search over the run's vector and text;
`--limit` (default 10) bounds the result, `--json` prints it as for `show`.
An unknown trace and a run with no vector are errors, not an empty list.

Either command reads from a running server instead of the data directory by
taking `--url <URL>` and `--token <TOKEN>`, or the token from
`LATTICE_AUTH__READER_TOKEN`. The TSV stays the same either way; over HTTP
`show --json` answers with one object holding every attribute the run carries,
where the data-directory path answers with an array of the three TSV columns.

List runs without a trace id with `GET /v1/runs?limit=N`: newest first by
`created_at`, `limit` defaulting to 50 and clamped to 1..=500, and `count`
the number of runs the response holds. Each element is a
`GET /v1/runs/{trace}` body, so the list and the single read cannot drift. An
unparseable `limit` is a `400` with code `bad_request`.

Point an OpenTelemetry SDK's OTLP/HTTP exporter at it. Both encodings are
accepted at `POST /v1/traces`: `application/json` and `application/x-protobuf`.
Senders may keep `http/protobuf`; no sender change is needed.

```
OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer <writer-token>
```

`http/json` also works. The receiver applies the same content policy and run
reconstruction to either encoding. Another media type receives HTTP 415; a
body that does not decode in the selected encoding receives HTTP 400.

Configure writer tokens with `auth.writer_tokens` in the TOML file, or with
`LATTICE_AUTH__WRITER_TOKENS` as a JSON array:

```toml
[[auth.writer_tokens]]
name = "crush"
value = "replace-with-a-secret"

[[auth.writer_tokens]]
name = "ci"
value = "replace-with-another-secret"
```

```sh
LATTICE_AUTH__WRITER_TOKENS='[{"name":"crush","value":"replace-with-a-secret"}]'
```

Zero, one, or many tokens are valid configuration. Each token needs a
non-empty name and value, and names and values must be unique; a duplicate is
refused at startup without echoing the value. The name is attribution, not a
role: any valid token may write traces. Accepted exports log the writer name
and store it as `Run.writer_name`. Token values are never logged or printed.

The read routes take one reader credential instead of a named list:

```toml
[auth]
reader_token = "replace-with-another-secret"
```

```sh
LATTICE_AUTH__READER_TOKEN='replace-with-another-secret'
```

Unset means the read routes refuse everything. The reader token needs a
non-empty value and must differ from every writer token, or startup fails
without echoing either; that is what keeps a writer from reading runs back with
the credential it already has. A reader carries no name, because reading is not
attributed.

A run is marked with three attributes, all configurable: the agent
(`lattice.eval.agent`), the run (`lattice.eval.run_id`) and the task
outcome (`lattice.eval.task_outcome`, one of `success`, `partial`,
`failure`). A run with no outcome marker is `unknown`, and `unknown` never
promotes.

### The run-outcome hook

The first producer of the outcome marker is `lattice hook`, wired to Claude
Code's `Stop` and `SessionEnd` hooks. Each firing reads the event JSON from
stdin, folds the session's transcript into facts, and posts one terminal
`agent.run` span to `hook.endpoint`: the agent (`hook.agent`, default
`claude-code`), the run — the session, so `Stop` and `SessionEnd` land in one
run — and the outcome read off the transcript.

A normal end records `unknown` plus the fact `ended_cleanly`, because a
session that simply stopped is not evidence that the task succeeded
(ADR-0002). An API error entry that ends the session records `failure`.
`success` comes only from external evidence — a Switchboard `complete`, a
merged PR, CI green on the head — which posts a marker span into the same
run:

```sh
lattice outcome <run-id> success   # or partial, or failure
```

`<run-id>` is the session the hook named the run by. The transcript's
timestamps, model and token usage become the span's start and end,
`gen_ai.request.model` and its token counts, so a run the hook posts carries
real measures, not only a marker. The hook's firings share one `agent.run`
span: every firing re-posts it, and the receiver refreshes its counts, clean
fact and end to the latest transcript view, so repeated firings never double
the run's tokens. `lattice outcome` posts its own marker span into the same
run, carrying no measures.

Claude Code's own exporter sends spans under its own trace ids, each carrying
`session.id`. At ingest, spans whose `session.id` matches a run's run id are
attached to that run, so the runtime's spans and the hook's marker share one
run, and the measures fold from all of them. Writers that send no session id
— switchman and crush today — ingest unchanged.

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }],
    "SessionEnd": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }]
  }
}
```

The hook posts with the writer token from `hook.token`, so the receiver must
accept it. It prints one JSON line — the trace, the span, the outcome and the
receiver's answer — and exits non-zero when the endpoint refuses.

@review-agent 01/01/2027 - Added while reviewing #28. Claude Code takes exit
code 2 from a `Stop` hook as orders to block the stop and show stderr to the
agent, which would wedge a session on a telemetry failure. So `lattice hook`
never leaves 2: a failure the exit table maps to 2 (a config file this build
cannot read, an event shape it cannot parse) leaves as 1 instead. Every other
command keeps the table's codes. The post is bounded by
`hook.timeout_seconds`, because the agent waits on the hook.

| Key | Default | Meaning |
|---|---|---|
| `hook.endpoint` | `http://127.0.0.1:4318` | OTLP endpoint to post to, without the path |
| `hook.token` | unset | Bearer token the endpoint's writer accepts; never printed |
| `hook.agent` | `claude-code` | Agent name stamped on every run the hook posts |
| `hook.timeout_seconds` | `10` | Bound on one post; zero is refused |

### Message content policy

`otel.message_content` controls message-content attributes. The default is
`keep`, so `/v1/chat` traces retain the prompts and completions judges need to
score runs later. `strip` empties those values before projection.

| Value | Message-content keys | Credential-like keys |
|---|---|---|
| `keep` (default) | Kept and serialized as JSON on `Span.message_content`, with separate `span` and `resource` objects | Always emptied |
| `strip` | Emptied before projection; no `message_content` property is created | Always emptied |

Message-content keys are `gen_ai.input_messages`, `gen_ai.output_messages`,
`gen_ai.prompt`, `gen_ai.completion`, `prompt`, `completion`, `messages`,
`input`, and `output`. Credential-like keys are `authorization`, `api_key`,
`headers`, and every `http.request.header.*` or `http.request.headers.*` key;
no setting turns that rule off. An unknown policy value fails at startup.

```toml
[otel]
message_content = "keep"
```

```sh
LATTICE_OTEL__MESSAGE_CONTENT=strip
```

Raw exports are still not stored. Anything stored under `keep` is retained
until the operator deletes the data directory; changing the policy to `strip`
affects later exports and does not scrub data already stored.

## Container image

CI publishes `gitea.stump.rocks/stump.wtf/lattice` for `linux/amd64` from
every commit on `main`, tagged `latest` and `sha-<commit>`. `make image`
builds one locally. It listens on port 4318 and keeps the graph in `/data`:

```sh
make image
docker run -d --name lattice -p 127.0.0.1:4318:4318 \
  -e LATTICE_AUTH__WRITER_TOKENS='[{"name":"crush","value":"replace-with-a-secret"}]' \
  -v lattice:/data lattice:dev
docker stop lattice && docker run --rm -v lattice:/data lattice:dev show <trace-id>
```

The container binds `0.0.0.0:4318`, so a deployment must configure at least
one writer token or startup fails. The receiver has no TLS of its own; publish
it on a private network or behind a TLS-terminating proxy.

## Configuration

Layered, each layer overriding the one before:

1. Built-in defaults.
2. An optional TOML file, given with `--config` or `LATTICE_CONFIG`.
   A file you name explicitly must exist.
3. Environment variables: `LATTICE_LISTEN`,
   `LATTICE_DB__PATH`, `LATTICE_EVAL__OUTCOME_ATTRIBUTE`,
   `LATTICE_EVAL__RUN_ATTRIBUTE`, `LATTICE_EVAL__AGENT_ATTRIBUTE`,
   `LATTICE_EMBEDDING__ENDPOINT`, `LATTICE_EMBEDDING__MODEL`,
   `LATTICE_EMBEDDING__API_KEY`, `LATTICE_EMBEDDING__TIMEOUT_SECONDS`,
   `LATTICE_AUTH__WRITER_TOKENS`, `LATTICE_AUTH__READER_TOKEN`,
   `LATTICE_OTEL__MESSAGE_CONTENT`,
   `LATTICE_HOOK__ENDPOINT`, `LATTICE_HOOK__TOKEN`, `LATTICE_HOOK__AGENT`,
   `LATTICE_HOOK__TIMEOUT_SECONDS`, `LATTICE_SCRUB__PIPELINE`.
4. Flags.

Unknown settings are rejected. An empty variable is unset. Print the
resolved configuration with `lattice check-config`; it prints the
embedding key, every writer token value, the reader token value and the hook
token as `"***"`, never as itself.
`LATTICE_AUTH__WRITER_TOKENS` is a JSON array of `{"name":...,"value":...}`
objects and overrides the file's `auth.writer_tokens` list.

### Embeddings

@joestump 12/28/2026 - Added with issue #6.

Vectors come from any OpenAI-shaped `/embeddings` route. LiteLLM is the
one to point at, because it already fronts the model providers.

| Key | Default | Meaning |
|---|---|---|
| `embedding.endpoint` | unset | Base URL, e.g. `http://litellm:4000/v1`. Unset means off |
| `embedding.model` | unset | Model name the endpoint serves; unset means off |
| `embedding.api_key` | unset | Sent as `Authorization: Bearer <key>`; sent only when set |
| `embedding.timeout_seconds` | `10` | Bound on one request |

With no endpoint or no model nothing embeds and startup is unchanged
(an endpoint without a model logs a warning). With both set, ingest
embeds every run of each export (#7): the run's `search_text`, which
is its harness, model, span names and error type joined, never its message
content, becomes a vector on the `Run` node, and `similar` searches it
(#20, #21). A run whose embedding fails is kept without a vector and is
not retried until the same trace is exported again. The provider itself is
built so that a model that is down cannot hang its caller: when the
endpoint fails three times in a row the breaker opens for 30 seconds and
calls fail fast without reaching it.

Deployed on StumpCloud's apps01 (`stumpcloud/ansible`
`playbooks/services/lattice.yaml`), the embedding route is the fleet's
LiteLLM gateway and the model the local bge-m3:

```
LATTICE_EMBEDDING__ENDPOINT=https://litellm.stump.rocks/v1
LATTICE_EMBEDDING__MODEL=bge-m3
LATTICE_EMBEDDING__API_KEY=<from OpenBao>
LATTICE_EMBEDDING__TIMEOUT_SECONDS=30
```

The endpoint carries `/v1` because the binary posts to
`{endpoint}/embeddings` and LiteLLM serves `/v1/embeddings`.

@joestump-agent 01/01/2027 - Corrected: the paragraph said nothing called
  the provider, which stopped being true in #7. Added the apps01 values.
@review-agent 01/01/2027 - Said both endpoint and model must be set; an
  endpoint without a model logs a warning and stays off.

```toml
[embedding]
endpoint = "http://litellm:4000/v1"
model = "text-embedding-3-small"
```

### Scrubbers

@joestump-agent 01/01/2027 - Added with issue #40 (ADR-0010).

Scrubbers say what to remove; Lattice removes it. Each one answers a text
and its context (namespace, source kind, destination) with findings, byte
ranges with a category, a confidence and the scrubber's name, or with
`unavailable`. None returns text. Lattice takes the union of every finding
and replaces each run of it once, as `[REDACTED:<category>]`. The union,
the redaction and the servable rule are decided in the proved core: content
goes to a destination only when every required scrubber for it answered, at
least one did, and its source qualifies (a run that succeeded, or a file
memory whose confidence meets the threshold or whose owner confirmed it).

| Key | Default | Meaning |
|---|---|---|
| `name` | required | Unique; stamped on every finding it reports |
| `kind` | required | `kingfisher`, `presidio` or `http` |
| `applies_to` | required | Any of `store`, `serve`, `egress` |
| `required` | `true` | Whether its `unavailable` withholds the content |
| `egress` | `local` | `hosted` when it sends content off the fleet |
| `endpoint` | unset | The service URL, for `presidio` and `http` |

- `kingfisher` runs Kingfisher's built-in secret rules in process. Live
  validation is off and no setting turns it on.
- `presidio` calls a Presidio analyzer's `POST {endpoint}/analyze` only.
- `http` is one call: `POST {endpoint}` with `{text, context}`, answered by
  `{"findings": [{"start", "end", "category", "confidence"}]}` or
  `{"unavailable": "<reason>"}`. A refusal, a timeout or an unparseable
  answer counts as `unavailable`.

Scrubbers run in order. Before a `hosted` one runs, the text is redacted
with every finding so far, so it only sees what the scrubbers before it
already cleaned; a `hosted` one after a scrubber that did not answer is not
called and counts as `unavailable`. `check-config` refuses a pipeline with
no required scrubber for `serve`, a scrubber whose name is blank, duplicated
or holds a control character, and an endpoint that is not an http or https
URL; it lists the hosted scrubbers in a comment above the TOML, and prints
an endpoint's user, password and query as `***`.
`LATTICE_SCRUB__PIPELINE` is a JSON array of the same objects.

@review-agent 01/02/2027 - Review of #52: `check-config` used to accept an
  endpoint reqwest cannot call, which left the scrubber `unavailable` on
  every call, and a name with a control character, which broke the comment
  `check-config` writes above the TOML.

```toml
[[scrub.pipeline]]
name = "secrets"
kind = "kingfisher"
applies_to = ["store", "serve", "egress"]

[[scrub.pipeline]]
name = "medical"
kind = "http"
endpoint = "https://phi-scrub.internal/v1/scrub"
egress = "hosted"
required = false
applies_to = ["egress"]
```

## Verification

The core is proved, not just tested. Three gates make green mean proved:

- `make verify` fails below the floor in `verification/floor.txt` and on
  any trusted code.
- `make mutants` fails when a patch in `verification/mutants/` that injects
  a bug still verifies.
- `make boundary` fails when the core grows a dependency, loses `no_std`,
  or gains a public `requires`.

`make verify` needs Verus release `0.2026.12.20.7c69201` on `PATH`; the
`Makefile` says how to install it.

## Naming

The product is **Lattice** and the binary is `lattice`. The crates are
`lattice-shell` and `lattice-decision-core`: `lattice` and `lattice-core`
are both taken on crates.io by unrelated crates, and a published name is
permanent. Nothing publishes, so the names are for this workspace only.

## License

MIT. Engram is MIT; the `engram` crate is not on crates.io, so it is a git
dependency pinned by tag.
