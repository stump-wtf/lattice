---
title: Command line
sidebar_position: 3
description: Every lattice subcommand and flag, with environment fallbacks, defaults, output formats and exit codes.
---

# Command line

`lattice` is a single binary built with clap. The subcommands, flags and
help text come from
[`crates/lattice-shell/src/main.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/main.rs).
The exit codes come from
[`crates/lattice-shell/src/error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs).

```text
Lattice: judge agent runs from their traces, extract skills, and hill-climb on a verified core

Usage: lattice [OPTIONS] <COMMAND>

Commands:
  serve         Run the OTLP receiver
  check-config  Resolve the configuration, print it as TOML and exit
  show          Read one run back from the graph
  similar       Find the runs nearest one trace, by its vector and text
  embed         Embed runs that carry no vector, or every run with --all
  hook          Post one run-outcome marker for a Claude Code Stop or SessionEnd hook event read from stdin
  outcome       Post the task outcome external evidence gives a run
  help          Print this message or the help of the given subcommand(s)

Options:
  -c, --config <FILE>  Path to a TOML config file. Without it, configuration comes from `LATTICE_CONFIG`, the environment and defaults alone
  -h, --help           Print help
  -V, --version        Print version
```

## Conventions

- **Global flag.** `-c, --config <FILE>` comes before the subcommand. See
  [Configuration](./configuration.md#how-configuration-is-resolved) for
  how the file, the environment and flags are layered.
- **Configuration first.** Every subcommand resolves the configuration
  before it does anything else. A config error therefore fails any
  subcommand with exit 2, except `hook`, which exits 1.
- **Streams.** Results go to stdout. Logs are JSON lines on stderr,
  filtered by `RUST_LOG` (default `info`). Errors are one line on stderr
  starting with `lattice: `. The embedded graph engine may also print
  `[engram-server]` status lines to stderr when it opens a data directory.
- **Closed pipes.** If stdout closes early, as with
  `lattice check-config | head -1`, Lattice exits 0 rather than failing.
  `embed` is the exception: it prints its one line without that handling, so
  a closed stdout makes it panic and exit 101.
- **Trace identifiers** are 32 lowercase hex characters, the OTLP/JSON form
  of a 16-byte trace id.

## `serve`

Runs the OTLP receiver and the read API. See the [HTTP API](./http-api.md).

```bash
lattice serve --data-dir ./data
```

| Flag | Environment / key | Default | Meaning |
|---|---|---|---|
| `--listen <LISTEN>` | `LATTICE_LISTEN` / `listen` | `127.0.0.1:4318` | Address to bind |
| `--data-dir <DATA_DIR>` | `LATTICE_DB__PATH` / `db.path` | unset: in-memory | Engram data directory |

What it does, in order:

1. Binds the address. If that fails: `could not listen on <address>`,
   exit 2.
2. Refuses an address that is not loopback when `auth.writer_tokens` is
   empty (exit 2).
3. Opens the data directory, creating it and applying the schema if needed.
4. Logs `serving` with the bound address.
5. If embedding is configured, builds the embedder. A zero
   `embedding.timeout_seconds` fails here, after the `serving` line, with
   exit 2; `check-config` does not catch it (see
   [Configuration](./configuration.md#embeddingtimeout_seconds)). It then
   starts a background sweep that embeds every run without a vector. This
   retries runs whose embedding failed earlier, and it runs beside the
   listener so that a slow endpoint does not delay serving. The sweep logs
   `startup embedding sweep` with `embedded`, `skipped`, `failed` and
   `vectorless` counts.
6. Serves until it receives **SIGINT or SIGTERM**, whichever comes first.
   Open connections then have 8 seconds to finish before the database is
   closed and the process exits 0.

A container's `docker stop` sends SIGTERM and kills the process 10 seconds
later, so the 8-second drain finishes inside Docker's grace period.

## `check-config`

Resolves the configuration, validates it, prints it as TOML on stdout and
exits.

```bash
lattice check-config
lattice --config lattice.toml check-config --quiet && echo valid
```

| Flag | Default | Meaning |
|---|---|---|
| `--quiet` | off | Print nothing. Report validity by exit code only |

- Secrets print as `***`, and unset values are left out. See
  [Configuration](./configuration.md#reading-the-resolved-configuration)
  for an example.
- Exit 0 when the configuration is valid, 2 when it is not.
- It does not bind or open anything, so it accepts a non-loopback `listen`
  with no writer tokens. `serve` refuses that configuration. It also accepts
  a zero `embedding.timeout_seconds` when an endpoint and model are set:
  that check lives in the embedder, which only `serve` and `embed` build.

## `show`

Reads one run back. It either opens the data directory, or, with `--url`,
asks a running server.

```bash
# From a stopped server's data directory
lattice show --data-dir ./data 0102030405060708090a0b0c0d0e0f10

# From a running server
LATTICE_AUTH__READER_TOKEN='<reader-token>' \
  lattice show --url http://127.0.0.1:4318 0102030405060708090a0b0c0d0e0f10
```

| Argument / flag | Environment / key | Default | Meaning |
|---|---|---|---|
| `<TRACE>` | | required | The trace id, 32 hex characters |
| `--data-dir <DATA_DIR>` | `LATTICE_DB__PATH` / `db.path` | unset | Data directory to open. Ignored with `--url` |
| `--url <URL>` | | unset | Base URL of a running server. Reads `GET {url}/v1/runs/{trace}` instead of opening the directory |
| `--token <TOKEN>` | `LATTICE_AUTH__READER_TOKEN` / `auth.reader_token` | unset | Reader token to send with `--url` |
| `--json` | | off | Print JSON instead of TSV |

**TSV output** is the same either way: one line of `trace_id`, `run_id` and
`task_outcome`, separated by tabs.

```text
0102030405060708090a0b0c0d0e0f10	run-1	success
```

**JSON output depends on the source:**

- From the data directory: a JSON array of objects with those three keys.

  ```json
  [
    {
      "trace_id": "0102030405060708090a0b0c0d0e0f10",
      "run_id": "run-1",
      "task_outcome": "success"
    }
  ]
  ```

- With `--url`: the server's response, pretty-printed. This is one object
  holding every run column (see
  [`GET /v1/runs/{trace}`](./http-api.md#get-v1runstrace)).

**An unknown trace behaves differently too.** From the data directory it
prints nothing (or `[]` with `--json`) and exits 0. With `--url` the server
answers 404, and `show` exits 5.

Without `--url` and without a data directory, `show` fails with
`no database: pass --data-dir or set LATTICE_DB__PATH` and exit 2. While
`serve` runs, it holds the data directory, so read through `--url` instead.

## `similar`

Finds the runs nearest one trace. It uses the graph's hybrid search: the
run's vector through the vector index and its text through the BM25
full-text index, fused by reciprocal rank fusion, nearest first. The query
run itself is usually the first result.

```bash
lattice similar --data-dir ./data --limit 5 0102030405060708090a0b0c0d0e0f10
```

| Argument / flag | Environment / key | Default | Meaning |
|---|---|---|---|
| `<TRACE>` | | required | The trace id to search from, 32 hex characters |
| `--data-dir <DATA_DIR>` | `LATTICE_DB__PATH` / `db.path` | unset | Data directory to open. Ignored with `--url` |
| `--url <URL>` | | unset | Base URL of a running server. Reads `GET {url}/v1/runs/{trace}/similar?limit=N` |
| `--token <TOKEN>` | `LATTICE_AUTH__READER_TOKEN` / `auth.reader_token` | unset | Reader token to send with `--url` |
| `--json` | | off | Print JSON instead of TSV |
| `--limit <LIMIT>` | | `10` | How many runs to return |

- **TSV:** one line per run, `trace_id` then `score`, separated by a tab.
- **JSON:** an array of `{"trace_id": ..., "score": ...}`. The score is a
  JSON **string**, not a number.
- **Errors:** an unknown trace (`search: no run for trace <id>`) and a run
  that has no vector yet
  (`search: the run carries no vector: nothing has embedded it yet`) are
  errors, not empty lists, and exit 5.
- **The limit:** over `--url`, the server clamps it to 1 to 100. From the
  data directory it is passed to the search unclamped.

## `embed`

Embeds the runs that have no vector, or every run when `--all` is given.
This is the same sweep `serve` runs at startup, available on demand, for
example after fixing an embedding key.

```bash
LATTICE_EMBEDDING__ENDPOINT=https://litellm.example.com/v1 \
LATTICE_EMBEDDING__MODEL=bge-m3 \
LATTICE_EMBEDDING__API_KEY='<embedding-key>' \
  lattice embed --data-dir ./data
```

| Flag | Environment / key | Default | Meaning |
|---|---|---|---|
| `--data-dir <DATA_DIR>` | `LATTICE_DB__PATH` / `db.path` | unset | Data directory to open |
| `--all` | | off | Re-embed every run, not only those without a vector |

- **Output:** one line on stdout:
  `embedded <n> skipped <n> failed <n> vectorless <n>`. `skipped` counts
  runs whose vector already matches their current text (recognised by a
  SHA-256 hash of that text), plus runs whose text is empty. `vectorless` is
  the number of runs still without a vector after the sweep.
- **Not configured:** with no `embedding.endpoint`, or an endpoint without a
  model, it prints `lattice: no embedding endpoint is configured` to stderr
  and exits 0 without opening the database.
- **No data directory:** `embed` opens an empty in-memory graph and reports
  zeros, so always give it `--data-dir` or `LATTICE_DB__PATH`.
- A run whose embedding fails is counted in `failed` and kept. `embed` still
  exits 0.
- Like `show`, it needs the data directory to itself, so stop `serve` first.

## `hook`

Posts one run-outcome marker for a Claude Code `Stop` or `SessionEnd` hook
event read from stdin. It takes no flags. Everything comes from the
[`hook` section](./configuration.md#hook) of the configuration.

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }],
    "SessionEnd": [{ "hooks": [{ "type": "command", "command": "lattice hook" }] }]
  }
}
```

**Input:** the hook event JSON. It reads `session_id` (required),
`transcript_path` and `hook_event_name`, and ignores any other fields.

**What it posts:** one OTLP/JSON export with a single `agent.run` span to
`{hook.endpoint}/v1/traces`, with `hook.token` as the bearer token.

- The trace id and span id are derived from the session id alone. Every
  firing in a session re-exports the same span, and the latest transcript
  view replaces the earlier one.
- The span carries the agent (`hook.agent`), the run id and `session.id`
  (both the session id), the outcome, and `lattice.eval.ended_cleanly`.
  When the transcript reports them, it also carries `gen_ai.request.model`,
  `gen_ai.usage.input_tokens` (input plus cache writes and reads) and
  `gen_ai.usage.output_tokens`.
- **Outcome:** `failure` when the transcript's last assistant or user entry
  is an API error. Otherwise `unknown`, with `ended_cleanly` true when the
  transcript has such an entry and false when it has none. A session that
  simply stopped is not evidence of success
  ([ADR-0002](/decisions/ADR-0002-three-fields-never-one)). An unreadable
  or absent transcript leaves the outcome `unknown` and the facts empty, and
  does not fail the hook.

**Output:** one JSON line on stdout.

```json
{"trace_id":"…","span_id":"…","outcome":"unknown","status":200}
```

**Exit codes:** never 2. Claude Code treats exit code 2 from a `Stop` hook
as an order to block the stop and show stderr to the agent, which would
stick the session on a telemetry failure. So every failure that would
normally exit 2 (a bad config file, an event that does not parse, a zero
`hook.timeout_seconds`) exits 1 instead. A receiver that refuses the post or
cannot be reached also exits 1.

## `outcome`

Posts the outcome that external evidence gives a run, for example a
completed task, a merged pull request or green CI on the head commit. The
run is the one the hook named by its session.

```bash
LATTICE_HOOK__ENDPOINT=http://127.0.0.1:4318 \
LATTICE_HOOK__TOKEN='<writer-token>' \
  lattice outcome <session-id> success
```

| Argument | Values | Meaning |
|---|---|---|
| `<RUN_ID>` | any string | The run's identifier: the session id the hook used |
| `<RESULT>` | `success`, `partial`, `failure` | The outcome the evidence supports. `unknown` is not accepted (clap exits 2), because it is the default and there is nothing to post |

It posts one `agent.run` span under the trace the hook derives from the same
session id. The span carries the agent, the run id, `session.id` and the
outcome. This is a new span with a fresh id on every call, and its status is
always OK: a `failure` outcome says how the task ended, not that telemetry
broke, so it does not set `telemetry_error`. It uses the same `hook.*`
settings as `hook` and prints the same one-line JSON summary.

Exit codes follow the normal table: 1 when the receiver refuses or cannot be
reached, 2 for a configuration error such as a zero timeout.

## Exit codes

Each error maps to a code, and each code to one exit status, in an
exhaustive `match` in `error.rs`. The same code also decides the
[HTTP status](./http-api.md#error-codes).

| Exit | Meaning | Raised by |
|---|---|---|
| `0` | Success, including `--help` and `--version`, and a closed stdout pipe (`embed` excepted) | all |
| `1` | Database failure or timeout, the run endpoint refused or was unreachable (`upstream`), an internal error. Also every `hook` failure | `serve`, `show`, `similar`, `embed`, `hook`, `outcome` |
| `2` | Invalid configuration: unreadable or unparseable file, bad variable, invalid tokens, no data directory for `show`/`similar`, an address that cannot be bound or is not allowed, a zero timeout. Also clap usage errors: an unknown flag, no subcommand, a bad `<RESULT>` | all except `hook` |
| `3` | `unauthorized` | reserved in the table. The CLI reaches a server only through `--url`, whose failures exit 5 |
| `5` | `not_found`: a search that could not be served. An unknown trace, a run without a vector, or **any** failed `--url` read | `show`, `similar` |

:::caution[Reads over `--url` always fail with 5]
`show --url` and `similar --url` report every failure as a search error,
exit 5. That includes a 401 from a wrong reader token, a server that cannot
be reached, and a non-JSON answer. The message after `lattice: search: `
tells them apart, for example `lattice: search: a valid writer token is required`.
:::
