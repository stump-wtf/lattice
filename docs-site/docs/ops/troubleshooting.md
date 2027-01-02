---
title: Troubleshooting
sidebar_position: 6
description: Lattice problems by symptom, from HTTP status codes to refused startups, the embedding breaker, a locked data directory and hook exit codes.
---

# Troubleshooting

Find the symptom, then the cause. Every refusal over HTTP uses one JSON
envelope, with a stable `code` to branch on and a fixed `message`:

```json
{"error": {"code": "unauthorized", "message": "a valid writer token is required", "violations": []}}
```

The client only ever sees the fixed message. The reason is in the server's
log, on a `request refused` or `request failed` line (see
[Health and telemetry](./health-and-telemetry.md#the-log)). So when a sender
reports an error, read the server log next.

## HTTP status codes

| Status | `code` | Fixed message | Section |
|---|---|---|---|
| 400 | `malformed_export` | the export was not valid OTLP | [400](#400-bad-request) |
| 400 | `body_refused` | the request body was refused | [400](#400-bad-request) |
| 400 | `bad_request` | the request parameter was invalid | [400](#400-bad-request) |
| 400 | `invalid_evaluation` | the evaluation was invalid | Not reachable over HTTP today |
| 401 | `unauthorized` | a valid writer token is required | [401](#401-unauthorized) |
| 404 | `not_found` | no such route | [404](#404-not-found) |
| 413 | `body_too_large` | the request body was too large | [413](#413-payload-too-large) |
| 415 | `unsupported_media_type` | the content type was not supported | [415](#415-unsupported-media-type) |
| 500 | `internal` | internal error | A handler panicked; the panic is on stderr |
| 500 | `config` | invalid configuration | Not expected while serving; configuration is checked at startup |
| 502 | `upstream` | the run endpoint refused the export | Only printed by `lattice hook` and `outcome`, never served |
| 503 | `database` | database unavailable | [503](#503-service-unavailable) |
| 503 | `database_timeout` | database write timed out | [503](#503-service-unavailable) |

The source is
[`error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs).

### 401 Unauthorized

The response also carries `WWW-Authenticate: Bearer`. The check runs before
routing and before the body is read, so a 401 says nothing about the body.

**On `POST /v1/traces`:**

- No `Authorization` header. Check the sender actually sets
  `OTEL_EXPORTER_OTLP_HEADERS` (or `OTEL_EXPORTER_OTLP_TRACES_HEADERS`).
- The header is not `Bearer <token>`: the scheme is case-insensitive, but it
  must be followed by exactly one space and a non-empty token. Some SDKs
  expect the space in `OTEL_EXPORTER_OTLP_HEADERS` percent-encoded:
  `Authorization=Bearer%20<writer-token>`.
- The token matches no configured writer token. Values are compared exactly,
  so a trailing newline from a secrets file is a different token.
- The server was restarted with a different token list. Tokens are read once
  at startup; changing them means a restart.

**On `GET /v1/runs`, `GET /v1/runs/{trace}`, `/similar` and `/spans`:**

- No `auth.reader_token` is configured. The read routes are then closed to
  everyone.
- A writer token was presented. The read routes accept the reader token
  only. The message still says "writer token"; it is the same fixed message
  for every 401.

**On any other path:** every path except `/healthz` and the read routes needs
a writer token before it is routed, so a mistyped path without a writer token
answers 401, not 404.

### 415 Unsupported Media Type

`POST /v1/traces` decodes by `Content-Type`:

| `Content-Type` | Decoded as |
|---|---|
| `application/json` | OTLP/JSON |
| `application/x-protobuf` | OTLP/protobuf |
| absent | OTLP/JSON |
| anything else | 415 |

Parameters such as `; charset=utf-8` are ignored, and the match is
case-insensitive. The usual cause is a sender on gRPC: Lattice speaks
OTLP over HTTP only. Set `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf` (or
`http/json`) and point it at port 4318, not 4317.

### 400 Bad Request

| `code` | Cause |
|---|---|
| `malformed_export` | The body does not decode in the encoding its `Content-Type` named: a protobuf body labelled `application/json` or the reverse, a compressed body, or a span whose trace id is not 32 hex characters or whose span id is not 16. The log line says which |
| `body_refused` | The body could not be read |
| `bad_request` | `GET /v1/runs?limit=` with a value that is not a non-negative integer |

:::tip[Compression]
The receiver does not decompress. A sender that gzips its exports, as some
collectors' OTLP/HTTP exporters do by default, gets `malformed_export`.
Turn compression off for the Lattice exporter, for example
`OTEL_EXPORTER_OTLP_COMPRESSION=none` in an SDK, or `compression: none` on a
Collector `otlphttp` exporter.
:::

A non-numeric `limit` on `GET /v1/runs/{trace}/similar` is also refused with
400, but with a plain-text body rather than the envelope. An out-of-range
`limit` is not an error on either route: it is clamped, to 1..500 on the list
and 1..100 on `similar`.

### 404 Not Found

- The path does not exist, and the request carried a valid writer token.
- `GET /v1/runs/{trace}`, `/similar` or `/spans` for a trace the graph holds
  no run for. The id is the trace id as 32 lowercase hex characters.
- `/similar` for a run that has no vector yet. See
  [similar errors](#similar-errors).

### 413 Payload Too Large

The body is over 8 MiB. Lower the sender's batch size (for an SDK,
`OTEL_BSP_MAX_EXPORT_BATCH_SIZE`). If a proxy sits in front, a lower limit at
the proxy fails first with the proxy's own error.

### 503 Service Unavailable

| Cause | Body | Log |
|---|---|---|
| A database write took over 10 seconds | `database_timeout` envelope | `request failed` at ERROR |
| A database read took over 10 seconds | `database_timeout` envelope | `request failed` at ERROR |
| The database refused an operation | `database` envelope | `request failed` at ERROR, with Engram's reason |
| The whole request took over 30 seconds | empty body | `response failed` at ERROR from `tower_http` (not Lattice), and nothing from Lattice |

Occasional timeouts under a burst are retried by senders and are safe,
because writes are idempotent. Persistent ones point at the host: disk
latency on the volume, CPU starvation, or an embedding provider slow enough to
hold requests near the 30-second limit (lower `embedding.timeout_seconds`).

## Startup refused

`serve` checks its configuration and environment before it answers anything.
Each refusal is one line on stderr starting `lattice:`, and an exit code.

### Non-loopback address without a writer token

```text
lattice: invalid configuration: listen: a non-loopback address requires at least one writer token (auth.writer_tokens)
```

Exit code 2. The listen address is not `127.0.0.1`, `::1` or another loopback
address, and no writer token is configured. This is always the case in the
container image, which listens on `0.0.0.0`. Add a writer token (see
[Deployment](./deployment.md#tokens-are-required)). Binding to loopback
without tokens is allowed for local development only.

`check-config` accepts this configuration; only `serve` refuses it.

### Duplicate or empty writer token

```text
lattice: invalid configuration: auth.writer_tokens: writer 1 needs a non-empty name and value, and names and values must be unique
```

Exit code 2. The number is the zero-based position of the first bad entry.
Two entries share a name, two share a value, or one has an empty or
whitespace-only name or value. The message never repeats a name or value.

Related refusals, also exit code 2:

| Message | Cause |
|---|---|
| `auth.reader_token: the reader token needs a non-empty value` | `reader_token` is set to blank |
| `auth.reader_token: the reader token must differ from every writer token` | The reader token reuses a writer token's value |
| `LATTICE_AUTH__WRITER_TOKENS: expected a JSON array of objects with string name and value` | The variable is not that JSON. A common cause is shell or env-file quoting that left quotes or backslashes in the value |
| `LATTICE_OTEL__MESSAGE_CONTENT: expected keep or strip` | Any other value |
| `could not parse <file>: unknown field ... (line N)` | A misspelled or removed key in the config file |
| `could not parse <file>: invalid type: string, expected u64 (line N)` | A value of the wrong type. The value itself is never printed |
| `could not read <file>: ...` | The config file named by `--config` or `LATTICE_CONFIG` is missing or unreadable |

### Other startup failures

| Message | Exit | Cause |
|---|---|---|
| `lattice: could not listen on <address>` | 2 | The address is malformed, or the port is in use |
| `lattice: invalid configuration: embedding: the embedding configuration is not usable: timeout_seconds must be above zero` | 2 | `embedding.timeout_seconds = 0`. This one is logged after `serving`, then the process exits |
| `lattice: database: ...` | 1 | Engram could not open the data directory. See below |

## Data directory locked

```text
lattice: database: the data directory is in use: the data directory is locked by another process (pid 7).
```

Exit code 1. The wording after `database:` is Engram's, and it continues over
a few more lines with the path of the `LOCK` file. Another process has the
data directory open. Usually it is one of:

- The old container is still draining while its replacement starts. Wait for
  it to exit, then start the new one.
- `lattice show`, `similar` or `embed` run against the data directory while
  `serve` is up. Use `--url` for `show` and `similar`; stop `serve` for
  `embed`. See [Data and backups](./data-and-backups.md#one-process-owns-it).
- Two containers mounting the same volume.

A process that has ended releases the lock by itself, so a leftover `LOCK`
file after a crash is taken over on the next start. Only on a filesystem with
no file locks is a leftover refused; there, once you are sure no Lattice
process is running, remove the `LOCK` file the message names.

If the message instead says the lock file `is not a regular file`, something
replaced `LOCK` or `LOCK.held` with a link or a directory. Remove it and start
again.

## `similar` errors

`lattice similar <trace-id>` and `GET /v1/runs/{trace}/similar` refuse rather
than return an empty list:

| Reading from | Message | Cause |
|---|---|---|
| Data directory | `lattice: search: no run for trace <id>` | No run under that trace id |
| Data directory | `lattice: search: the run carries no vector: nothing has embedded it yet` | The run has no vector |
| `--url` | `lattice: search: no such route` | Either of the above: the server answers 404 with its fixed message |
| `--url` | `lattice: search: a valid writer token is required` | The reader token is missing or wrong |
| Either | `lattice: no database: pass --data-dir or set LATTICE_DB__PATH` | Neither `--url` nor a data directory was given |

All `search:` failures exit with code 5. The `no database` failure exits
with 2.

A run has no vector when no embedding provider is configured, when the
provider failed while the run was written, or when the run's text is empty.
Check `/healthz` (`embedding` should not be `null`), then run
`lattice embed` or restart `serve` to retry the vectorless runs.

## Embedding breaker open

`/healthz` shows `"open": true`, new runs are kept without a vector, and the
log has `the run is kept without a vector` with
`the embedding endpoint is not answering, the breaker is open`.

The breaker opened because three embedding calls in a row timed out, could not
connect, or got a 5xx or 429. While it is open, no call goes out. After 30
seconds one trial call is allowed; if it succeeds the breaker closes, and if
it fails the 30 seconds start again.

1. Look at the warnings just before the breaker opened. They carry the real
   error: `could not be reached`, `did not answer within the configured
   timeout`, or `answered 503`.
2. Check the provider from the Lattice host: the endpoint must accept
   `POST <endpoint>/embeddings`.
3. Once it is back, nothing else is needed: the next trial closes the
   breaker. Runs written in the meantime have no vector; restart `serve` or
   run `lattice embed` to fill them in.

If `vectorless_runs` rises but the breaker stays closed and `failures` stays at
`0`, the provider is answering with a 4xx: a wrong key, an unknown model, or a
bad endpoint path. The warnings say
`the embedding endpoint rejected the request with <status>`. Fix the setting
and restart.

If `embedding` is `null` although you set an endpoint, the model is missing:
the startup log says `the embedding endpoint is set without a model, nothing
embeds`.

## Hook exit codes

`lattice hook` runs inside a Claude Code `Stop` or `SessionEnd` hook and posts
one outcome span per firing. Claude Code treats exit code 2 from a `Stop` hook
as an order to block the stop and show stderr to the agent, so the hook never
exits 2: a telemetry failure must not wedge a session.

| Exit | Meaning | stdout |
|---|---|---|
| 0 | The receiver accepted the span | One JSON line: `trace_id`, `span_id`, `outcome`, `status` |
| 1 | Anything failed | Nothing; the reason is on stderr |

Reasons for exit 1, as printed on stderr:

| stderr | Cause |
|---|---|
| `lattice: the run endpoint: http://127.0.0.1:4318/v1/traces: ...` | The receiver could not be reached or did not answer within `hook.timeout_seconds` (default 10) |
| `lattice: the run endpoint: answered 401: ...` | `hook.token` (`LATTICE_HOOK__TOKEN`) is missing or is not a writer token |
| `lattice: the run endpoint: answered 415: ...` or another status | The receiver refused the export; the body follows |
| `lattice: body refused: hook event: ...` | stdin was not a hook event with a `session_id` |
| `lattice: invalid configuration: ...` | The config file or environment is invalid. Elsewhere this is exit 2; the hook maps it to 1 |
| `lattice: invalid configuration: hook.timeout_seconds: timeout_seconds must be above zero` | `hook.timeout_seconds = 0` |

An unreadable transcript is not a failure: the hook still posts the span,
with an `unknown` outcome and no facts, and logs a warning.

`lattice outcome <run-id> <success|partial|failure>` posts through the same
path but is not a hook, so it uses the normal exit codes below: 2 for invalid
configuration, 1 when the receiver refuses or cannot be reached.

## CLI exit codes

| Exit | Cause |
|---|---|
| 0 | Success, including a closed stdout pipe (`lattice check-config \| head`) |
| 1 | Database error or timeout, upstream refusal, panic, or an unrenderable result |
| 2 | Invalid configuration, no data directory, cannot listen, or a usage error such as a missing argument |
| 3 | Unauthorized. Reserved: no command returns it today, because a 401 from `--url` is reported as a `search:` failure with exit 5 |
| 5 | Not found, including every `search:` failure of `show` and `similar` |

The [command-line reference](/docs/reference/cli#exit-codes) has the full table per command.
