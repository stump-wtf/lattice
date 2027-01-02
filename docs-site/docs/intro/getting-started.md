---
title: Getting started
sidebar_position: 2
description: Build lattice, run the receiver, post a first OTLP trace and read the run back.
---

# Getting started

This walkthrough builds the `lattice` binary from source, runs the receiver
on your machine, posts a two-span OTLP/JSON trace, and reads the
reconstructed run back. It takes about fifteen minutes, most of it the first
compile.

## Prerequisites

- **Rust through [rustup](https://rustup.rs).** The repository's
  `rust-toolchain.toml` pins Rust 1.96.0, and rustup installs it on first use.
- **git.** Engram, the embedded graph database, is a git dependency fetched
  from https://github.com/dsamford/engram at build time.
- **A C compiler.** Engram's allocator is C. Xcode's command-line tools on
  macOS, or `build-essential` (or your distribution's equivalent) on Linux,
  is enough.
- **`curl` and `openssl`.** The walkthrough uses them to send requests and
  generate tokens.

## 1. Build

```bash
git clone https://github.com/stump-wtf/lattice.git
cd lattice
make build
```

`make build` runs `cargo build --workspace --locked` and produces a debug
binary at `./target/debug/lattice`. The first build compiles Engram and takes
several minutes. Later builds are incremental.

```bash
./target/debug/lattice --help
```

You should see the subcommands `serve`, `check-config`, `show`, `similar`,
`embed`, `hook` and `outcome`.

:::tip[Container instead]
To run Lattice in a container, build the image yourself from the same clone
with `make image`, or `docker build -t lattice .`. No image is published to
a public registry. [Operations](/docs/ops) covers running it.
:::

## 2. Configure a writer and a reader

Every request to `POST /v1/traces` must present a **writer token**. The read
routes under `/v1/runs` take a separate **reader token**, which must differ
from every writer token. Generate one of each and pass them to Lattice
through the environment:

```bash
WRITER=$(openssl rand -hex 16)
READER=$(openssl rand -hex 16)
export LATTICE_AUTH__WRITER_TOKENS="[{\"name\":\"quickstart\",\"value\":\"$WRITER\"}]"
export LATTICE_AUTH__READER_TOKEN="$READER"
```

`LATTICE_AUTH__WRITER_TOKENS` is a JSON array, because you can configure many
named writers. The `name` is what Lattice logs and stores on each run it
writes. To check what Lattice resolved, run:

```bash
./target/debug/lattice check-config
```

Token values print as `"***"`:

```toml
[auth]
reader_token = "***"

[[auth.writer_tokens]]
name = "quickstart"
value = "***"
```

Everything else shows its default. [Configuration](/docs/reference/configuration)
covers the TOML file (`--config <file>` or `LATTICE_CONFIG`) and every other
setting.

:::note[Loopback without tokens]
With no writer token configured, `serve` still starts on a loopback address
such as the default `127.0.0.1:4318`. It refuses to start on any other address.
Every write still needs a valid writer token, so with none configured every
`POST /v1/traces` is refused with `401`.
:::

## 3. Run the receiver

In the same shell, so the exports from step 2 apply:

```bash
./target/debug/lattice serve --data-dir ./data
```

`serve` listens on `127.0.0.1:4318` by default. Change it with `--listen`.
The graph is kept in `./data`. Without `--data-dir`, the database lives in
memory and is lost on exit. Logs go to stderr as JSON lines, and the line
`"message":"serving"` means the receiver is ready. Stop it with Ctrl-C or
SIGTERM.

In a second terminal, check that it is up. `/healthz` needs no token:

```bash
curl -s http://127.0.0.1:4318/healthz
```

```json
{"embedding":null,"status":"ok","vectorless_runs":0}
```

`embedding` is `null` because no embedding endpoint is configured. That is
optional, and everything below works without it.

## 4. Post a first trace

Carry the tokens over to the second terminal. Copy the two values from the
first shell with `echo "$WRITER $READER"`, then set them:

```bash
WRITER=<writer-token>
READER=<reader-token>
```

Save this OTLP/JSON export as `trace.json`. It holds one trace with two
spans: an `agent.run` root that carries the run markers, and a `chat` child
that reports the model and token usage.

```json
{
  "resourceSpans": [{
    "resource": {"attributes": [
      {"key": "service.name", "value": {"stringValue": "quickstart-agent"}},
      {"key": "lattice.eval.agent", "value": {"stringValue": "quickstart-agent"}}
    ]},
    "scopeSpans": [{
      "spans": [
        {
          "traceId": "5b8efff798038103d269b633813fc60c",
          "spanId": "eee19b7ec3c1b174",
          "name": "agent.run",
          "kind": 1,
          "startTimeUnixNano": "1767225600000000000",
          "endTimeUnixNano": "1767225602500000000",
          "status": {"code": 1},
          "attributes": [
            {"key": "lattice.eval.run_id", "value": {"stringValue": "quickstart-1"}},
            {"key": "lattice.eval.task_outcome", "value": {"stringValue": "success"}}
          ]
        },
        {
          "traceId": "5b8efff798038103d269b633813fc60c",
          "spanId": "eee19b7ec3c1b175",
          "parentSpanId": "eee19b7ec3c1b174",
          "name": "chat",
          "kind": 3,
          "startTimeUnixNano": "1767225600100000000",
          "endTimeUnixNano": "1767225602400000000",
          "attributes": [
            {"key": "gen_ai.request.model", "value": {"stringValue": "example-model"}},
            {"key": "gen_ai.usage.input_tokens", "value": {"intValue": "1200"}},
            {"key": "gen_ai.usage.output_tokens", "value": {"intValue": "340"}}
          ]
        }
      ]
    }]
  }]
}
```

Post it with the writer token:

```bash
curl -s -X POST http://127.0.0.1:4318/v1/traces \
  -H "Authorization: Bearer $WRITER" \
  -H 'Content-Type: application/json' \
  --data-binary @trace.json
```

```json
{"traces":1,"written":4,"duplicates":0,"embedded":0,"skipped":0,"failed":0,"vectorless":0}
```

That export created four nodes: the run, the `quickstart-agent` agent and the
two spans. Post the same file again and nothing new is written:

```json
{"traces":1,"written":0,"duplicates":2,"embedded":0,"skipped":0,"failed":0,"vectorless":0}
```

Lattice treats every export as a possible repeat, because OTLP
acknowledgement is not end-to-end delivery. Spans are keyed on
`(trace_id, span_id)`, so a retry never double-counts.

A wrong token is refused before the body is read, with the error envelope
every refusal uses:

```bash
curl -s -X POST http://127.0.0.1:4318/v1/traces \
  -H 'Authorization: Bearer wrong' \
  -H 'Content-Type: application/json' \
  --data-binary @trace.json
```

```json
{"error":{"code":"unauthorized","message":"a valid writer token is required","violations":[]}}
```

## 5. Read it back

While `serve` is running, it holds the data directory, so read the run
through the server with `--url` and the reader token:

```bash
./target/debug/lattice show --url http://127.0.0.1:4318 --token "$READER" \
  5b8efff798038103d269b633813fc60c
```

The default output is one tab-separated line: the trace id, the run id and
the task outcome.

```text
5b8efff798038103d269b633813fc60c	quickstart-1	success
```

Add `--json` to get every field the run carries:

```json
{
  "duration_ns": 2500000000,
  "error_type": "null",
  "harness": "quickstart-agent",
  "model": "example-model",
  "run_id": "quickstart-1",
  "search_text": "quickstart-agent example-model agent.run chat",
  "span_count": 2,
  "task_outcome": "success",
  "telemetry_error": false,
  "tokens_input": 1200,
  "tokens_output": 340,
  "tokens_total": 1540,
  "trace_id": "5b8efff798038103d269b633813fc60c",
  "writer_name": "quickstart"
}
```

Lattice folded these fields from the spans. The harness comes from
`service.name`, and the model from `gen_ai.request.model`. The token counts
are summed over the spans. The duration runs from the earliest span start to
the latest span end. `writer_name` is the writer that sent the export.
`error_type` reads as the string `"null"` because no span reported one: an
unset property comes back that way today (see
[Absent values](/docs/reference/http-api#get-v1runstrace)).

`show` reads `LATTICE_AUTH__READER_TOKEN` when `--token` is not given, so in
the first shell the flag is optional. The same read is a plain HTTP `GET`:

```bash
curl -s http://127.0.0.1:4318/v1/runs/5b8efff798038103d269b633813fc60c \
  -H "Authorization: Bearer $READER"
```

`GET /v1/runs` lists runs newest first. It returns 50 by default, and
`?limit=` accepts up to 500.

### Reading the data directory directly

When `serve` is stopped, `show` can open the data directory itself:

```bash
./target/debug/lattice show --data-dir ./data 5b8efff798038103d269b633813fc60c
```

The TSV line is the same. Here `--json` prints an array of objects with only
`trace_id`, `run_id` and `task_outcome`. Only one process can hold a data
directory at a time. If `serve` is still running, `show --data-dir` fails
with `lattice: database: the data directory is in use: ...` and exit code `1`.

### When a read fails

| What you see | Why | Exit code |
|---|---|---|
| `lattice: search: no such route` | No run exists under that trace id, over `--url`. From a data directory an unknown trace prints nothing and exits 0 | `5` |
| `lattice: search: a valid writer token is required` | The reader token was missing or wrong. The message says "writer" on read routes too | `5` |
| `lattice: no database: pass --data-dir or set LATTICE_DB__PATH` | Neither `--url` nor a data directory was given | `2` |

## Next steps

- [Concepts](./concepts.md) explains what the run you just read is made of,
  and why `task_outcome` is kept apart from `telemetry_error`.
- [Connecting agents](./connecting-agents.md) points a real OpenTelemetry
  exporter at the receiver, and wires the Claude Code hook that records how
  each session ended.
- [Reference](/docs/reference) covers every setting, command and route.
- [Operations](/docs/ops) covers deployment behind TLS, health checks and
  backups.
