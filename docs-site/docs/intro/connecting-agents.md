---
title: Connecting agents
sidebar_position: 4
description: Point an OpenTelemetry OTLP/HTTP exporter at Lattice, mark runs, and wire the Claude Code run-outcome hook.
---

# Connecting agents

Lattice receives traces on one route, `POST /v1/traces`. This is the standard
OTLP/HTTP traces path, so any OpenTelemetry SDK or collector that exports
OTLP over HTTP can send to it without code changes. This page covers the
exporter settings, how to mark a run so it gets an outcome, and the Claude
Code hook that produces outcome markers for you.

## What the receiver accepts

| | Accepted | Refused |
|---|---|---|
| Transport | OTLP over HTTP/1.1 | OTLP/gRPC. The receiver serves HTTP/1.1 only |
| Route | `POST /v1/traces` | Any other path gets `404 not_found` |
| Encoding | `Content-Type: application/json` or `application/x-protobuf`. Parameters such as `; charset=utf-8` are ignored, and a missing header is read as JSON | Any other media type gets `415 unsupported_media_type` |
| Compression | Uncompressed bodies | The receiver does not decode `Content-Encoding`. A gzip body fails to decode and gets `400 malformed_export` |
| Body size | Up to 8 MiB | Larger bodies get `413 body_too_large` |
| Auth | `Authorization: Bearer <writer-token>` matching a configured writer | A missing or wrong token gets `401 unauthorized`, with `WWW-Authenticate: Bearer`, before the body is read |

A client must finish sending its headers within 10 seconds. If a database
write or read takes more than 10 seconds, Lattice answers
`503 database_timeout`. Any request still unanswered after 30 seconds gets a
bare `503`. The [HTTP API reference](/docs/reference/http-api#error-codes) lists every status code and
the error envelope.

An accepted export is answered with counts:

```json
{"traces":1,"written":4,"duplicates":0,"embedded":0,"skipped":0,"failed":0,"vectorless":0}
```

`written` is the number of graph nodes created (runs, agents and spans).
`duplicates` is the number of spans that were already stored. The last four
fields count embedding work: runs embedded, runs skipped, runs whose embedding
failed, and runs still without a vector. They are all zero unless an
embedding endpoint is configured.

## Exporter settings

These are the standard OpenTelemetry SDK environment variables. Lattice
accepts both HTTP encodings and applies the same content policy and run
reconstruction to each, so pick whichever your SDK defaults to.

### http/protobuf

```bash
export OTEL_TRACES_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer%20<writer-token>"
```

### http/json

```bash
export OTEL_TRACES_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_PROTOCOL=http/json
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer%20<writer-token>"
```

Things to get right:

- **The endpoint is the base URL.** With `OTEL_EXPORTER_OTLP_ENDPOINT`, the
  SDK appends `/v1/traces` itself. If you use the signal-specific
  `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` instead, OpenTelemetry uses it as-is,
  so give the full URL: `http://127.0.0.1:4318/v1/traces`.
- **The header value is URL-encoded.** The OpenTelemetry spec encodes
  `OTEL_EXPORTER_OTLP_HEADERS` values, so the space after `Bearer` is `%20`.
  Most SDKs also accept a literal space.
- **Leave compression off.** Don't set `OTEL_EXPORTER_OTLP_COMPRESSION=gzip`.
- **Don't use `grpc`.** The port is 4318, the OTLP/HTTP port. Nothing listens
  for gRPC.
- **Lattice has no TLS.** Behind a TLS-terminating proxy, the endpoint is the
  proxy's URL, for example `https://lattice.example.com`. See
  [TLS](/docs/ops/deployment#tls) in the deployment guide.

Each writer should get its own token, so runs are attributed by name. See
[Writers and readers](./concepts.md#writers-and-readers).

## Marking runs

Lattice rebuilds a run from any trace, but it can only give the run an agent,
a run identifier and a task outcome if the trace carries the
[marker attributes](./concepts.md#run-markers):

| Attribute (default name) | Value | Where to set it |
|---|---|---|
| `lattice.eval.agent` | The agent's name, a string | A resource attribute is enough. Lattice falls back to resource attributes when no span carries the marker |
| `lattice.eval.run_id` | Your identifier for the run, a string or an integer | Any span of the trace, usually the root |
| `lattice.eval.task_outcome` | `success`, `partial` or `failure` | The span that knows how the task ended, usually the root, set when the task finishes |

The agent marker can come straight from the environment, with no code change:

```bash
export OTEL_RESOURCE_ATTRIBUTES="lattice.eval.agent=my-agent"
```

The outcome has to come from code that knows whether the task succeeded. If
nothing sends it, the run stays `unknown`, and `unknown` never promotes.

Lattice also reads these standard attributes when a span carries them:

| Attribute | Becomes |
|---|---|
| `service.name` (resource) | The run's `harness` |
| `gen_ai.request.model` | The run's `model` |
| `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `gen_ai.usage.total_tokens` | Token counts. A span without a total uses input plus output |
| `error.type` (non-empty string), or status code `2` | `telemetry_error`, and the run's `error_type` |
| `session.id` | Joins the span to the run whose `run_id` is that session. See [Sessions](./concepts.md#sessions) |

Message-content attributes, such as `gen_ai.input_messages`, `prompt` and
`messages`, are kept by default so judges can read them later. Set
`otel.message_content = "strip"` to empty them before they are stored. Lattice
always empties credential-like attributes (`authorization`, `api_key`,
`headers` and every `http.request.header.*` key), whatever that setting
says. The full lists are in [Run attributes](/docs/reference/run-attributes#message-content-policy) and the
[otel spec](/specs/otel/spec).

## The Claude Code run-outcome hook

Claude Code's own telemetry doesn't say whether a session's task succeeded.
`lattice hook` fills that gap. Claude Code runs a hook command on two events:
`Stop` fires after each assistant turn and `SessionEnd` fires when the
session ends. Each time, the command receives a JSON event on stdin.
`lattice hook` reads the event and the session's transcript, then posts one
terminal `agent.run` span to Lattice's `/v1/traces`. Source:
[`hook.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/hook.rs).

### Wire it up

1. Build `lattice` (see [Getting started](./getting-started.md)) and put it
   on the `PATH` that Claude Code's hooks run with.
2. Add a writer token for the hook to the receiver, for example one named
   `claude-code`.
3. Give the hook the endpoint and that token. The hook reads the same layered
   configuration as every other command, so use environment variables
   visible to Claude Code:

   ```bash
   export LATTICE_HOOK__ENDPOINT=http://127.0.0.1:4318
   export LATTICE_HOOK__TOKEN='<writer-token>'
   ```

   Or use a TOML file passed with `--config`:

   ```toml
   [hook]
   endpoint = "http://127.0.0.1:4318"
   token = "<writer-token>"
   agent = "claude-code"
   timeout_seconds = 10
   ```

4. Register the hook for both events in Claude Code's settings:

   ```json
   {
     "hooks": {
       "Stop": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }],
       "SessionEnd": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }]
     }
   }
   ```

   With a config file, the command becomes
   `lattice --config /path/to/lattice.toml hook`.

| Key | Environment variable | Default | Meaning |
|---|---|---|---|
| `hook.endpoint` | `LATTICE_HOOK__ENDPOINT` | `http://127.0.0.1:4318` | Receiver base URL. The hook appends `/v1/traces` |
| `hook.token` | `LATTICE_HOOK__TOKEN` | unset | Writer token sent as `Authorization: Bearer`. It is never printed, and `check-config` shows it as `"***"` |
| `hook.agent` | `LATTICE_HOOK__AGENT` | `claude-code` | Agent name stamped on the run, and the span's `service.name` |
| `hook.timeout_seconds` | `LATTICE_HOOK__TIMEOUT_SECONDS` | `10` | Upper bound on one post. `0` is refused |

### What one firing posts

The event's `session_id` is the run. Every firing in one session lands in the
same run, and the span's ids are derived from the session alone:

- **Trace id**: the first 16 bytes of SHA-256 of `lattice:run:<session_id>`,
  as hex.
- **Span id**: the next 8 bytes of the same digest. Every firing in a session
  re-posts this one span, and each post updates it to the latest state of
  the transcript, so repeated firings never double the run's tokens.

To find a session's trace id without waiting for the hook's output, compute
it:

```bash
printf 'lattice:run:%s' "<session-id>" | shasum -a 256 | cut -c1-32
```

The span carries:

| Attribute | Value |
|---|---|
| `lattice.eval.agent` | `hook.agent` |
| `lattice.eval.run_id` and `session.id` | The session id |
| `lattice.eval.task_outcome` | Read off the transcript, as described below |
| `lattice.eval.ended_cleanly` | `true` when the last user or assistant entry was not an API error |
| `gen_ai.request.model` | The model of the last assistant message, skipping `<synthetic>` entries |
| `gen_ai.usage.input_tokens` | The sum of `input_tokens`, `cache_creation_input_tokens` and `cache_read_input_tokens` over every assistant message that reported usage |
| `gen_ai.usage.output_tokens` | The sum of `output_tokens` over the same messages |

The span starts at the transcript's first timestamp and ends at its last.
If the transcript has no timestamps, both default to the time of posting.

The attribute names follow your `eval.*_attribute` settings. `session.id` and
`lattice.eval.ended_cleanly` are fixed.

### How the outcome is decided

The last `user` or `assistant` entry in the transcript decides the outcome:

| The last entry | Outcome |
|---|---|
| Is an API error (`isApiErrorMessage: true`) | `failure`. The span's status is also Error, so the run records a telemetry error |
| Is clean | `unknown`, with `ended_cleanly = true` |
| Is missing, or the transcript can't be read | `unknown`, with `ended_cleanly = false` |

A clean end is recorded as `unknown`, not `success`, because a session that
simply stopped is no evidence that the task succeeded
([ADR-0002](/decisions/ADR-0002-three-fields-never-one)). `success` comes only
from outside evidence.

### Posting an outcome from evidence

When something outside the session shows how the task went, such as a
completed work item, a merged pull request or green CI on the head commit,
post the result with `lattice outcome`:

```bash
lattice outcome <session-id> success   # or: partial, failure
```

`<session-id>` is the run identifier the hook used. The command posts a
second `agent.run` marker span into the same run. It uses the same
`hook.endpoint`, `hook.token` and `hook.agent`, and carries no measures. Its
status is always OK, so reporting `failure` this way does not count as a
telemetry error. `unknown` is not accepted, because there would be nothing
to record.

### Output and exit codes

Both commands print one JSON line on success:

```json
{"trace_id":"<32 hex>","span_id":"<16 hex>","outcome":"unknown","status":200}
```

Use the `trace_id` with [`lattice show`](./getting-started.md#5-read-it-back)
to read the run back.

| Situation | `lattice hook` | `lattice outcome` |
|---|---|---|
| The receiver accepted the post | `0` | `0` |
| The receiver refused it (any non-2xx, including `401`), or was unreachable or timed out | `1` | `1` |
| The configuration is invalid, or `hook.timeout_seconds` is `0` | `1` | `2` |
| The stdin event can't be parsed, for example because `session_id` is missing | `1` | n/a |

:::note[Why the hook never exits 2]
Claude Code treats exit code 2 from a `Stop` hook as a blocking error. It
shows stderr to the agent and refuses the stop. A telemetry failure must not
wedge a session, so `lattice hook` turns every failure that would exit 2 into
exit 1. It still exits non-zero, so whoever wired it up can notice. Every
other command keeps the normal exit codes.
:::

### Joining Claude Code's own spans

If Claude Code is also exporting its own OpenTelemetry traces to Lattice,
those spans arrive under their own trace ids, and each carries `session.id`.
When Lattice ingests them, it attaches every span whose `session.id` matches
a run's `run_id` to that run. The join works whichever arrives first, the
runtime's spans or the hook's marker. The run the hook names therefore holds
both the runtime's spans and the marker, and its measures fold from all of
them. The run's totals are recalculated whenever its own trace is written,
which happens each time the hook fires.

:::caution[Token totals can count twice]
The run's token totals are the sum over every span it holds, and the hook's
span already carries the whole transcript's usage. If the runtime's own spans
also report `gen_ai.usage.*` attributes, the same tokens are counted once on
the hook span and again on the runtime's spans. Compare the run's totals with
one source before relying on them.
:::

Writers that send no `session.id` are not affected.
