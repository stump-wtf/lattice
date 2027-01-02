---
title: Health and telemetry
sidebar_position: 3
description: The /healthz route, the container health check, Lattice's JSON log lines and what to alert on.
---

# Health and telemetry

Lattice has two things to watch: the `/healthz` route and its own log on
stderr. It has no `/metrics` endpoint and does not export its own traces. The
numbers worth graphing are on `/healthz`, in each `POST /v1/traces` response,
and on the `ingested` log line.

## `/healthz`

`GET /healthz` is public: it takes no token, so probes and load balancers can
call it. It answers `200` with a JSON body for as long as the server is
accepting connections:

```json
{
  "status": "ok",
  "embedding": {
    "configured": true,
    "failures": 0,
    "open": false
  },
  "vectorless_runs": 0
}
```

| Field | Type | Meaning |
|---|---|---|
| `status` | string | Always `"ok"`. If the route answers, the process is serving |
| `embedding` | object or `null` | `null` when no embedding provider is in use (no endpoint, or an endpoint without a model) |
| `embedding.configured` | boolean | `true` whenever the object is present |
| `embedding.failures` | integer | Embedding calls that failed in a row and count toward the breaker: timeouts, connection errors, 5xx and 429. Resets to 0 on a success |
| `embedding.open` | boolean | `true` while the breaker is open and the 30-second window since it opened has not passed. While open, new runs are stored without a vector |
| `vectorless_runs` | integer | Runs in the graph that carry no vector, counted on every call |

`vectorless_runs` falls back to `0` if the count query fails, so a `0` is not
proof that the database answered. Treat the `/healthz` answer as liveness, and
the fields as gauges.

The source is the `health` handler in
[`http.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/http.rs).

## The container health check

The image declares:

```text
HEALTHCHECK --interval=10s --timeout=3s --start-period=20s --retries=6 \
    CMD wget -qO- http://127.0.0.1:4318/healthz >/dev/null 2>&1 || exit 1
```

So a container turns `unhealthy` after six failed probes in a row, about a
minute, once its 20-second start period is over. `docker ps` shows the state,
and `docker inspect --format '{{json .State.Health}}' lattice` shows the last
probes.

The probe is hard-wired to `127.0.0.1:4318`. If you change `LATTICE_LISTEN`
to another port, override the check to match, for example in Compose:

```yaml
    healthcheck:
      test: ["CMD-SHELL", "wget -qO- http://127.0.0.1:9418/healthz >/dev/null 2>&1 || exit 1"]
```

Docker does not restart an unhealthy container by itself. Use an orchestrator
or a monitor that acts on the health state, or alert on it.

## The log

Every line Lattice logs is one JSON object on stderr, written by the
`tracing` crate. The level defaults to `info`. Set `RUST_LOG` to change it,
with the usual `tracing` filter syntax:

```bash
docker run ... -e RUST_LOG=debug lattice:dev
docker run ... -e RUST_LOG=info,tower_http=debug lattice:dev   # adds the middleware's started/finished lines
```

At `info` there is no access log: a request that succeeds logs only the
`ingested` line below, and a request that is refused or fails logs one line
saying so. A 5xx also logs `response failed` at ERROR. That line comes from
the `tower_http` trace layer around the router, not from Lattice, so a
server failure logs two lines.

A line looks like this (fields vary by event, and a line may also carry the
request's span):

```json
{"timestamp":"2027-01-01T12:00:00.000000Z","level":"INFO","fields":{"message":"ingested","writer":"crush","traces":1,"written":5,"duplicates":0,"embedded":1,"skipped":0,"failed":0,"vectorless":0},"target":"lattice_shell::http"}
```

### Messages worth knowing

| Level | Message | Fields | When |
|---|---|---|---|
| INFO | `serving` | `listen` | The listener is bound, the database is open, signal handlers are installed |
| INFO | `ingested` | `writer`, `traces`, `written`, `duplicates`, `embedded`, `skipped`, `failed`, `vectorless` | Every accepted `POST /v1/traces` |
| INFO | `request refused` | `error`, `code` | A client error: 401, 400, 404, 413, 415 |
| ERROR | `request failed` | `error`, `code` | A database error, a database timeout, a panic or a configuration error while answering |
| ERROR | `response failed` | `classification`, `latency` | Not Lattice's own: `tower_http` logs it (target `tower_http::trace::on_failure`) for every 5xx, including the empty 503 of the 30-second request timeout, which Lattice itself logs nothing about |
| INFO | `startup embedding sweep` | `embedded`, `skipped`, `failed`, `vectorless` | The background retry of vectorless runs finished after a start |
| WARN | `startup embedding sweep failed` | `error` | That sweep could not read the graph |
| WARN | `the run is kept without a vector` | `error`, `trace` | One run's embedding call failed; the run is stored anyway |
| WARN | `the embedding endpoint is set without a model, nothing embeds` | `endpoint` | At startup, when `embedding.endpoint` is set and `embedding.model` is not |
| WARN | `accept failed` | `error` | Accepting a connection failed, usually because the process is out of file descriptors |
| WARN | `requests still open at the drain deadline` | | Shutdown gave up on requests still running after 8 seconds |

Token values, the embedding API key and the offending line of a bad config
file are never logged.

### Writer attribution

The `writer` field on `ingested` is the **name** of the writer token that
sent the export, never its value. The same name is stored on the run as
`writer_name`, and a later export of the same trace from another writer
replaces it: `writer_name` is the most recent writer. Reads through the reader
token are not attributed.

To see who is sending what, group `ingested` lines by `writer`.

### The counts on `ingested`

The same counts come back in the `POST /v1/traces` response body.

| Field | Meaning |
|---|---|
| `traces` | Traces in the export |
| `written` | Nodes created: runs, spans and agents that were new |
| `duplicates` | Spans already present. A retried export shows up here, and changes nothing |
| `embedded` | Runs that got a vector in this request |
| `skipped` | Runs whose vector already matches their text, or whose text is empty |
| `failed` | Runs whose embedding call failed in this request; they are kept without a vector |
| `vectorless` | Runs in the whole graph without a vector, after this request |

## What to watch

| Signal | Source | Healthy | Act when |
|---|---|---|---|
| Container health | Docker health state | `healthy` | `unhealthy`: the process stopped answering `/healthz`. Check the log and restart |
| Exit code | Container exit | Running | Exit 2 at startup is configuration; exit 1 is usually the database. See [Troubleshooting](./troubleshooting.md) |
| Breaker | `/healthz` `embedding.open` | `false` | `true` for more than a few minutes: the provider is down or rate-limiting |
| Breaker failures | `/healthz` `embedding.failures` | `0` | Climbing toward 3 |
| Runs without a vector | `/healthz` `vectorless_runs` | Flat, near `0` | Rising: embeddings are failing. Also rises with a bad key or model, which never opens the breaker |
| Failed embeddings | `ingested` `failed` | `0` | Non-zero on many lines |
| Errors | `request failed` lines | None | Any: database errors and timeouts are 503s to senders |
| Refusals | `request refused` lines with code `unauthorized` | None after rollout | A sender has a wrong or revoked token |
| Duplicates | `ingested` `duplicates` | Occasional | A steady high share: a sender is re-exporting the same spans |

:::tip[A bad key hides from the breaker]
A wrong API key or an unknown model makes the provider answer 401, 403 or
404. Those count as request errors, not endpoint failures, so
`embedding.failures` stays `0` and the breaker never opens. The symptoms are
a rising `vectorless_runs` and `the run is kept without a vector` warnings
that say `rejected the request with 401`.
:::

## Lattice's own traces

Lattice receives OpenTelemetry but does not emit it: there is no OTLP
exporter for the server's own spans. Its telemetry is the log and
`/healthz`. Ship the JSON log with whatever collects container logs.
