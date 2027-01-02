---
title: HTTP API
sidebar_position: 4
description: Every Lattice HTTP route with its auth, request and response shapes, the error envelope, status codes and limits.
---

# HTTP API

`lattice serve` serves six routes on one listener (default
`127.0.0.1:4318`). The router, the auth middleware and the limits are in
[`crates/lattice-shell/src/http.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/http.rs).
The error codes are in
[`crates/lattice-shell/src/error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs).
The server speaks HTTP/1.1 only.

| Method and path | Auth | Purpose |
|---|---|---|
| [`POST /v1/traces`](#post-v1traces) | writer token | Receive an OTLP trace export |
| [`GET /v1/runs`](#get-v1runs) | reader token | List runs, newest first |
| [`GET /v1/runs/{trace}`](#get-v1runstrace) | reader token | Read one run |
| [`GET /v1/runs/{trace}/similar`](#get-v1runstracesimilar) | reader token | Find the runs nearest one run |
| [`GET /v1/runs/{trace}/spans`](#get-v1runstracespans) | reader token | Read one run's spans in start order |
| [`GET /healthz`](#get-healthz) | none | Liveness and embedding state |

## Authentication

Every route except `/healthz` requires `Authorization: Bearer <token>`.
The check runs **before routing and before the body is read**, so a
request without a valid token is answered 401 even on a path that does not
exist, and a refused write stores nothing.

| Path | Accepts | Configured by |
|---|---|---|
| `/healthz` | anything; no header needed | |
| `/v1/runs`, and every path under `/v1/runs/` | only the reader token | [`auth.reader_token`](./configuration.md#authreader_token) |
| every other path, including `/v1/traces` | any one of the writer tokens | [`auth.writer_tokens`](./configuration.md#authwriter_tokens) |

- The scheme `Bearer` is matched case-insensitively. An empty token is
  refused.
- Both sides are hashed with SHA-256 and the digests compared in constant
  time, so a wrong token reveals nothing about a configured token's length.
- The two credentials do not overlap. A writer token on a read route is 401,
  and so is the reader token on `/v1/traces`. With no reader token
  configured, every read route is 401. With no writer tokens configured,
  every write is 401, even on loopback.
- A 401 carries `WWW-Authenticate: Bearer` and the `unauthorized` envelope.
  The message reads `a valid writer token is required` on read routes too.
- An accepted write is attributed to the matching writer's name. The name
  is logged and stored on the run as `writer_name`.

The design is in
[ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest) and
the [receiver spec](/specs/receiver/spec).

## `POST /v1/traces`

This is the OTLP/HTTP trace receiver. Point an OpenTelemetry SDK's OTLP/HTTP
exporter at the server's base URL, and the SDK adds `/v1/traces` itself.

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer <writer-token>"
```

### Request

| Part | Value |
|---|---|
| `Authorization` | `Bearer <writer-token>` |
| `Content-Type` | `application/json` (OTLP/JSON) or `application/x-protobuf` (OTLP/protobuf). Parameters such as `; charset=utf-8` are ignored, and case does not matter. With no header at all, the body is decoded as JSON. Any other type is 415 |
| Body | An OTLP `ExportTraceServiceRequest`, at most 8 MiB |

Both encodings go through the same validation, content policy and
projection. Every trace id must be 32 hex characters and every span id 16,
or the **whole** export is refused with 400 `malformed_export`. An export
with no spans (`{}` in JSON) is legal and answers `traces: 0`. An empty body
is not valid JSON and is refused.

```bash
curl -sS http://127.0.0.1:4318/v1/traces \
  -H 'Authorization: Bearer <writer-token>' \
  -H 'Content-Type: application/json' \
  -d '{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"crush"}}]},"scopeSpans":[{"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"200","attributes":[{"key":"lattice.eval.run_id","value":{"stringValue":"run-1"}},{"key":"lattice.eval.agent","value":{"stringValue":"crush"}},{"key":"lattice.eval.task_outcome","value":{"stringValue":"success"}}]}]}]}]}'
```

### Response

`200 OK`, `application/json`:

```json
{"traces":1,"written":3,"duplicates":0,"embedded":0,"skipped":0,"failed":0,"vectorless":0}
```

| Field | Meaning |
|---|---|
| `traces` | Distinct traces in the export |
| `written` | Graph nodes created: runs, agents and spans |
| `duplicates` | Spans already stored, which a repeated export sent again |
| `embedded` | Runs that got a vector in this request |
| `skipped` | Runs whose vector already matches their text, or whose text is empty |
| `failed` | Runs whose embedding failed. They are kept without a vector and retried at the next startup or by `lattice embed` |
| `vectorless` | Runs in the whole graph without a vector, after this request |

The embedding fields are all `0` when embedding is not configured.

**Writes are idempotent on `(trace_id, span_id)`.** An OTLP acknowledgement
is not end-to-end delivery, so senders retry. Sending the same export again
answers `written: 0` and counts each span in `duplicates`. A trace split
over several exports merges into one run. What Lattice stores is described
in [Run attributes](./run-attributes.md).

## `GET /v1/runs`

Lists runs newest first, ordered by the time each run was first created.

| Query parameter | Default | Accepted |
|---|---|---|
| `limit` | `50` | An unsigned integer, clamped to 1 to 500. A value that does not parse is 400 `bad_request` in the envelope |

```bash
curl -sS 'http://127.0.0.1:4318/v1/runs?limit=2' \
  -H 'Authorization: Bearer <reader-token>'
```

```json
{
  "count": 1,
  "runs": [
    {
      "duration_ns": 100,
      "error_type": "null",
      "harness": "crush",
      "model": "null",
      "run_id": "run-1",
      "search_text": "crush agent.run",
      "span_count": 1,
      "task_outcome": "success",
      "telemetry_error": false,
      "tokens_input": "null",
      "tokens_output": "null",
      "tokens_total": "null",
      "trace_id": "0102030405060708090a0b0c0d0e0f10",
      "writer_name": "demo"
    }
  ]
}
```

A run object is built as a sorted map, so its keys arrive in alphabetical
order, the order used here; the example is only indented. Do not parse by
position.

`count` is the number of runs in this response, not in the graph. Each
element has exactly the shape of a
[`GET /v1/runs/{trace}`](#get-v1runstrace) body, because both routes render
through the same code.

## `GET /v1/runs/{trace}`

Reads one run. `{trace}` is the 32-character hex trace id.

```bash
curl -sS http://127.0.0.1:4318/v1/runs/0102030405060708090a0b0c0d0e0f10 \
  -H 'Authorization: Bearer <reader-token>'
```

The response is one JSON object with these 14 keys:

| Key | Type | Meaning |
|---|---|---|
| `trace_id` | string | The run's key |
| `run_id` | string | From the run marker |
| `task_outcome` | string | `success`, `partial`, `failure` or `unknown` |
| `model` | string | From `gen_ai.request.model` |
| `harness` | string | From the resource's `service.name` |
| `error_type` | string | The first non-empty `error.type` seen |
| `writer_name` | string | The writer that most recently sent data for this run |
| `span_count` | integer | Spans the run holds |
| `tokens_input` | integer | Sum of `gen_ai.usage.input_tokens` |
| `tokens_output` | integer | Sum of `gen_ai.usage.output_tokens` |
| `tokens_total` | integer | Sum of each span's total tokens |
| `duration_ns` | integer | Earliest span start to latest span end |
| `telemetry_error` | boolean | Whether any span recorded an error |
| `search_text` | string | The text the run is embedded and full-text indexed by |

[Run attributes](./run-attributes.md#run) defines each property.

:::caution[Absent values read as the string `"null"`]
A run property that was never set comes back as the **string** `"null"`,
not JSON `null`, as in the `GET /v1/runs` example above: the graph hands an
unset property back as its text form, and the read renders that text. This
is a known quirk that may be fixed to JSON `null`, so treat both `null` and
`"null"` as absent.
:::

An unknown trace is `404` with code `not_found`, not an empty object.

## `GET /v1/runs/{trace}/similar`

Finds the runs nearest one run by the graph's hybrid search. The run's
vector is matched through the `run_embedding` vector index and its
`search_text` through the `run_text` BM25 full-text index. The two rankings
are fused by reciprocal rank fusion, nearest first.

| Query parameter | Default | Accepted |
|---|---|---|
| `limit` | `10` | An unsigned integer, clamped to 1 to 100. It is the number of results and the number of candidates taken from each index |

```bash
curl -sS 'http://127.0.0.1:4318/v1/runs/0102030405060708090a0b0c0d0e0f10/similar?limit=5' \
  -H 'Authorization: Bearer <reader-token>'
```

```json
{"runs":[{"score":"0.0327","trace_id":"0102030405060708090a0b0c0d0e0f10"}]}
```

- `score` is a JSON **string**. Higher means nearer.
- An unknown trace, and a run that has no vector yet, are both `404
  not_found`. The search was asked for and cannot be served, so an empty
  list would be misleading. A run has no vector until embedding is
  configured and has succeeded for it.
- A `limit` that does not parse is a `400` answered as **plain text**, not
  in the JSON envelope. This is axum's own query rejection. `GET /v1/runs`
  does use the envelope for the same mistake.

## `GET /v1/runs/{trace}/spans`

Reads one run's spans back in start order, earliest first, so a client can
walk the trace the graph projected from the export. It takes no query
parameter. `{trace}` is the 32-character hex trace id.

```bash
curl -sS http://127.0.0.1:4318/v1/runs/0102030405060708090a0b0c0d0e0f10/spans \
  -H 'Authorization: Bearer <reader-token>'
```

The body is one object with `spans` and `trace_id`. The example is a
three-span trace with one span nested inside the next; the keys are in the
order they arrive:

```json
{
  "spans": [
    {
      "end_ns": "900",
      "name": "agent.run",
      "parent_span_id": "",
      "span_id": "0102030405060708",
      "start_ns": "100",
      "telemetry_error": false,
      "trace_id": "0102030405060708090a0b0c0d0e0f10"
    },
    {
      "end_ns": "150",
      "name": "tool.call",
      "parent_span_id": "0102030405060708",
      "span_id": "1112131415161718",
      "start_ns": "110",
      "telemetry_error": true,
      "trace_id": "0102030405060708090a0b0c0d0e0f10"
    },
    {
      "end_ns": "140",
      "name": "tool.inner",
      "parent_span_id": "1112131415161718",
      "span_id": "2122232425262728",
      "start_ns": "120",
      "telemetry_error": false,
      "trace_id": "0102030405060708090a0b0c0d0e0f10"
    }
  ],
  "trace_id": "0102030405060708090a0b0c0d0e0f10"
}
```

Each element of `spans` has seven keys:

| Key | Type | Meaning |
|---|---|---|
| `trace_id` | string | The run's key, the same on every span |
| `span_id` | string | The span's 16-character hex id |
| `parent_span_id` | string | The parent span's id, or `""` for the root span |
| `name` | string | The span name |
| `start_ns`, `end_ns` | string | Unix nanoseconds as **decimal strings**, exactly as the graph stores them. Parsing them is the client's job |
| `telemetry_error` | boolean | Whether the span recorded an error: an `Error` status or a non-empty `error.type`. Only ever goes up, like the run's own flag |

[Run attributes](./run-attributes.md#span) defines each property. The other
stored span properties, such as `ordinal` and the token counts, are not on
this route.

- An unknown trace is `404` with code `not_found`, like the run read.
- A run that exists but holds no span yet is `200` with an empty `spans`
  list: a run can exist before its first span lands, and the empty answer is
  the true one.

## `GET /healthz`

Liveness for probes. It needs no token and always answers `200` while the
process serves.

```bash
curl -sS http://127.0.0.1:4318/healthz
```

```json
{"embedding":null,"status":"ok","vectorless_runs":0}
```

| Field | Meaning |
|---|---|
| `status` | Always `"ok"` |
| `embedding` | `null` when embedding is not configured. Otherwise `{"configured": true, "failures": <n>, "open": <bool>}`, where `failures` is the breaker's count of consecutive failures and `open` is true while the breaker refuses calls |
| `vectorless_runs` | Runs without a vector. A number that keeps growing means embedding is failing |

The container image's `HEALTHCHECK` polls this route.

## Error envelope

Every refusal Lattice produces has one JSON shape:

```json
{"error":{"code":"unauthorized","message":"a valid writer token is required","violations":[]}}
```

- `code` is stable snake_case for clients to branch on.
- `message` is a fixed sentence for each code. The detailed cause is only
  logged on the server and never sent to the client.
- `violations` is always an empty array today.

### Error codes

| Code | HTTP status | Message | When |
|---|---|---|---|
| `unauthorized` | 401 | a valid writer token is required | Missing, malformed or wrong bearer token, on any route except `/healthz` |
| `malformed_export` | 400 | the export was not valid OTLP | Body is not OTLP/JSON or OTLP/protobuf, or a trace id or span id is the wrong length or not hex |
| `body_refused` | 400 | the request body was refused | The body could not be read |
| `bad_request` | 400 | the request parameter was invalid | `GET /v1/runs?limit=` that does not parse |
| `invalid_evaluation` | 400 | the evaluation was invalid | Reserved for evaluations, which no route accepts yet |
| `not_found` | 404 | no such route | An unknown path (with a valid writer token), an unknown trace on `GET /v1/runs/{trace}`, `similar` or `spans`, or a run without a vector on `similar` |
| `body_too_large` | 413 | the request body was too large | Body over 8 MiB |
| `unsupported_media_type` | 415 | the content type was not supported | `Content-Type` other than `application/json` or `application/x-protobuf` on `/v1/traces` |
| `config` | 500 | invalid configuration | A configuration failure surfaced in a request |
| `internal` | 500 | internal error | A handler panicked. The panic text is not sent |
| `upstream` | 502 | the run endpoint refused the export | Used by the CLI's `hook` and `outcome`, not by a route |
| `database` | 503 | database unavailable | The embedded graph refused or failed |
| `database_timeout` | 503 | database write timed out | A database read or write exceeded 10 seconds |

### Responses outside the envelope

A few responses come from the HTTP stack, not from Lattice's error type,
and have no JSON body:

| Status | When |
|---|---|
| `405 Method Not Allowed` | A known path with the wrong method, for example `GET /v1/traces` with a writer token. It carries an `Allow` header and an empty body |
| `400` (plain text) | A `similar?limit=` that does not parse |
| `503 Service Unavailable` (empty body) | The request took longer than the 30-second request timeout |

## Limits

| Limit | Value | What happens |
|---|---|---|
| Header read timeout | 10 s | A client that sends half a request is disconnected. This also bounds idle keep-alive connections |
| Request timeout | 30 s | 503 with an empty body |
| Request body | 8 MiB | 413 `body_too_large` |
| Database write | 10 s | 503 `database_timeout` |
| Database read | 10 s | 503 `database_timeout`, on each read route |
| `GET /v1/runs` limit | default 50, max 500 | Clamped, never refused |
| `similar` limit | default 10, max 100 | Clamped, never refused |
| Drain after SIGINT or SIGTERM | 8 s | Open connections are given this long to finish, then the server stops |
| Embedding request | `embedding.timeout_seconds`, default 10 s | The run is kept without a vector and the request still succeeds |
| Embedding breaker | opens after 3 consecutive failures, for 30 s | Calls are refused fast until one trial call succeeds |

## Logs

The server writes JSON log lines to stderr. An accepted export logs
`ingested` with `writer`, `traces`, `written`, `duplicates` and the four
embedding counts. A refused request logs `request refused` at `info` with
the internal cause. A database, timeout, panic or config failure logs
`request failed` at `error`. Token values are never logged.
