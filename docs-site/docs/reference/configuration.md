---
title: Configuration
sidebar_position: 2
description: Every Lattice configuration key, as TOML and as an environment variable, with its type, default, validation and effect.
---

# Configuration

Each setting `lattice` reads is defined in
[`crates/lattice-shell/src/config.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/config.rs).
`Config::resolve` has one line per setting, so the tables on this page list
every setting there is. No setting is shared with Switchman, though the
naming scheme is the same.

## How configuration is resolved

Each layer overrides the one before it:

1. **Built-in defaults**, listed in the tables below.
2. **One optional TOML file.** `--config <FILE>` names it. Without the flag,
   `LATTICE_CONFIG` names it. Without either, no file is read. A named file
   that does not exist is an error (exit 2), not an empty file.
3. **Environment variables.** The prefix is `LATTICE_`, and `__` separates
   nested keys, so `db.path` is `LATTICE_DB__PATH`.
4. **Flags.** `serve --listen`, and `--data-dir` on `serve`, `show`,
   `similar` and `embed`, replace the resolved value for that one command.

```bash
# The file sets listen; the environment overrides it; check-config shows the result.
printf 'listen = "127.0.0.1:9000"\n' > lattice.toml
LATTICE_LISTEN=127.0.0.1:9100 lattice --config lattice.toml check-config
# listen = "127.0.0.1:9100"
```

`--config` goes before the subcommand, because it is a global flag:
`lattice --config lattice.toml serve`.

### Rules that apply to every key

- **Unknown keys are refused.** Every section is parsed with
  `deny_unknown_fields`, so a typo fails at startup with exit 2 instead of
  being ignored. The error names the key, the line, and the keys that are
  allowed:

  ```text
  lattice: invalid configuration: could not parse lattice.toml: unknown field `listenn`, expected one of `listen`, `db`, `eval`, `hook`, `embedding`, `otel`, `auth` (line 1)
  ```

- **An empty variable is unset.** `LATTICE_LISTEN=` leaves `listen` at its
  file or default value. This is what `export LATTICE_LISTEN=$TYPO` produces,
  so Lattice treats it as unset rather than as an empty address.
- **A variable that does not parse is an error** that names the variable,
  for example
  `LATTICE_HOOK__TIMEOUT_SECONDS: invalid digit found in string` (exit 2).
- **Type errors never echo a value.** A TOML type error reports the kind of
  value and its line (`invalid type: string, expected u64 (line 2)`), never
  the value, because the value may be a key put under the wrong setting. The
  exception is an enumerated key given a word it does not know: see
  `otel.message_content` below.
- **Secrets print as `***`.** `embedding.api_key`, `hook.token`,
  `auth.reader_token` and every `auth.writer_tokens[].value` are replaced by
  `***` in `check-config` output. An unset secret is left out of the output.
  No log line prints the configuration.

### Reading the resolved configuration

`lattice check-config` resolves every layer, runs the validation below,
prints the result as TOML on stdout, and exits 0. Add `--quiet` to check the
configuration by exit code alone. A key whose value is unset, such as
`db.path` when nothing sets it, does not appear in the output.

```bash
LATTICE_DB__PATH=/data \
LATTICE_AUTH__WRITER_TOKENS='[{"name":"crush","value":"<writer-token>"}]' \
LATTICE_AUTH__READER_TOKEN='<reader-token>' \
lattice check-config
```

```toml
listen = "127.0.0.1:4318"

[db]
path = "/data"

[eval]
outcome_attribute = "lattice.eval.task_outcome"
run_attribute = "lattice.eval.run_id"
agent_attribute = "lattice.eval.agent"

[hook]
endpoint = "http://127.0.0.1:4318"
agent = "claude-code"
timeout_seconds = 10

[embedding]
timeout_seconds = 10

[otel]
message_content = "keep"

[auth]
reader_token = "***"

[[auth.writer_tokens]]
name = "crush"
value = "***"
```

`check-config` checks each key's type and the token rules. It does not
perform checks that happen only when a command runs: whether the listen
address binds, the non-loopback rule, or a zero timeout. Those are noted per
key below.

## All keys

| TOML key | Environment variable | Type | Default |
|---|---|---|---|
| `listen` | `LATTICE_LISTEN` | string (`host:port`) | `127.0.0.1:4318` |
| `db.path` | `LATTICE_DB__PATH` | path | unset (in-memory) |
| `eval.outcome_attribute` | `LATTICE_EVAL__OUTCOME_ATTRIBUTE` | string | `lattice.eval.task_outcome` |
| `eval.run_attribute` | `LATTICE_EVAL__RUN_ATTRIBUTE` | string | `lattice.eval.run_id` |
| `eval.agent_attribute` | `LATTICE_EVAL__AGENT_ATTRIBUTE` | string | `lattice.eval.agent` |
| `hook.endpoint` | `LATTICE_HOOK__ENDPOINT` | string (URL) | `http://127.0.0.1:4318` |
| `hook.token` | `LATTICE_HOOK__TOKEN` | string, secret | unset |
| `hook.agent` | `LATTICE_HOOK__AGENT` | string | `claude-code` |
| `hook.timeout_seconds` | `LATTICE_HOOK__TIMEOUT_SECONDS` | unsigned integer | `10` |
| `embedding.endpoint` | `LATTICE_EMBEDDING__ENDPOINT` | string (URL) | unset (embedding off) |
| `embedding.model` | `LATTICE_EMBEDDING__MODEL` | string | unset (embedding off) |
| `embedding.api_key` | `LATTICE_EMBEDDING__API_KEY` | string, secret | unset |
| `embedding.timeout_seconds` | `LATTICE_EMBEDDING__TIMEOUT_SECONDS` | unsigned integer | `10` |
| `otel.message_content` | `LATTICE_OTEL__MESSAGE_CONTENT` | `keep` or `strip` | `keep` |
| `auth.writer_tokens` | `LATTICE_AUTH__WRITER_TOKENS` | array of `{name, value}`; the variable holds JSON | empty |
| `auth.reader_token` | `LATTICE_AUTH__READER_TOKEN` | string, secret | unset |

One more variable is read but is not a setting: `LATTICE_CONFIG`, which names
the config file. Logging is controlled by the standard `RUST_LOG` filter,
which defaults to `info`. It is not part of `Config`.

## `listen`

The address the receiver binds, as `host:port`. Only `serve` uses it.
`serve --listen` overrides it.

- **Default:** `127.0.0.1:4318`, the OTLP/HTTP port, on loopback only.
- **Validation at startup:** an address that cannot be bound fails `serve`
  with `could not listen on <address>` and exit 2. If
  `auth.writer_tokens` is empty, `serve` also refuses an address that is not
  loopback, with
  `listen: a non-loopback address requires at least one writer token (auth.writer_tokens)`
  and exit 2. `check-config` accepts both configurations, because it does
  not bind.
- The container image sets `LATTICE_LISTEN=0.0.0.0:4318`, so a container
  needs at least one writer token before it will start.

## `db`

### `db.path`

The Engram data directory.

- **Default:** unset. `serve` then runs on an in-memory graph that is lost
  on exit, which is meant for tests.
- **Flag:** `--data-dir` on `serve`, `show`, `similar` and `embed` overrides
  it.
- **Effect per command:**
  - `show` and `similar` without `--url` need it, and fail with
    `no database: pass --data-dir or set LATTICE_DB__PATH` (exit 2) when it
    is unset.
  - `embed` with no path opens an empty in-memory graph, finds nothing and
    does nothing, so always pass a path.
- One process owns a data directory at a time. While `serve` runs, use
  `show --url` and `similar --url` to read through it instead of opening the
  directory.
- The container image sets `LATTICE_DB__PATH=/data` and declares `/data` as
  a volume.

## `eval`

These three keys are the attribute names Lattice reads its run markers
from. See [Run attributes](./run-attributes.md) for what each marker does.
Change them only if your runtime already emits the markers under other names.
`lattice hook` and `lattice outcome` write their spans under the configured
names, so both sides stay in step.

| Key | Default | Marks |
|---|---|---|
| `eval.outcome_attribute` | `lattice.eval.task_outcome` | The runtime's own task outcome: `success`, `partial`, `failure`; anything else reads `unknown` |
| `eval.run_attribute` | `lattice.eval.run_id` | The run identifier |
| `eval.agent_attribute` | `lattice.eval.agent` | The agent that produced the run |

No validation is applied beyond the string type. Do not use a name on the
message-content or secret lists, such as `input`: those values may be
emptied before markers are read (see
[the content policy](./run-attributes.md#message-content-policy)).

## `hook`

This section is for `lattice hook` and `lattice outcome`, the two commands
that post a terminal `agent.run` span to a receiver. `serve` ignores it.

### `hook.endpoint`

The receiver to post to, without the path. Lattice strips any trailing
slash and adds `/v1/traces`.

- **Default:** `http://127.0.0.1:4318`.
- A blank value in the file stays blank, and the post then fails.

### `hook.token`

The writer token sent as `Authorization: Bearer <token>`. It must match one
of the receiver's `auth.writer_tokens` values, or the receiver answers 401
and the command exits 1.

- **Default:** unset. No `Authorization` header is sent, and a receiver
  always refuses such a write.
- **Secret:** prints as `***`. A blank or whitespace-only value in the file
  counts as unset.

### `hook.agent`

The agent name written on every run the hook or `outcome` posts. It is
written under `eval.agent_attribute` and also as the resource's
`service.name`, which becomes the run's `harness`.

- **Default:** `claude-code`.

### `hook.timeout_seconds`

The limit on one post, in seconds. A `Stop` hook runs while the agent waits
for it, so an endpoint that never answers must not hold the session open.

- **Default:** `10`.
- **Validation:** `0` is refused when a post is attempted, with
  `hook.timeout_seconds: timeout_seconds must be above zero`. `outcome`
  exits 2. `hook` exits 1, because it never uses 2 (see
  [CLI exit codes](./cli.md#exit-codes)).

## `embedding`

This section configures the provider that gives each run a vector for
`similar` search. It is off unless both `endpoint` and `model` are set.
Lattice calls any OpenAI-shaped embeddings API (LiteLLM, for example) by
POSTing `{"model": ..., "input": [...]}` to `{endpoint}/embeddings`.

The text it embeds is run metadata only: the harness, the model, the span
names and the error type. Message content is never embedded.

### `embedding.endpoint`

The API's base URL, for example `https://litellm.example.com/v1`. Lattice
strips a trailing slash and adds `/embeddings`.

- **Default:** unset, so nothing is embedded, no error is raised, and
  `/healthz` reports `"embedding": null`.
- An empty variable, or a blank value in the file, counts as unset.

### `embedding.model`

The model name the endpoint serves.

- **Default:** unset. If `endpoint` is set and `model` is not, Lattice logs
  the warning `the embedding endpoint is set without a model, nothing embeds`
  and leaves embedding off.
- A blank value in the file counts as unset.

### `embedding.api_key`

The key sent as `Authorization: Bearer <key>`. The header is sent only when
a key is set.

- **Default:** unset.
- **Secret:** prints as `***`, and no error message includes it. A blank
  value in the file counts as unset.

### `embedding.timeout_seconds`

The limit on one embeddings request, in seconds.

- **Default:** `10`.
- **Validation:** when embedding is on, `0` is refused as `serve` or
  `embed` starts, with
  `embedding: the embedding configuration is not usable: timeout_seconds must be above zero`
  (exit 2).

:::note[A failing endpoint never blocks ingest]
A request that times out, fails to connect, or gets a 5xx or 429 counts
toward a circuit breaker. After 3 such failures in a row the breaker opens
for 30 seconds, then lets one trial call through. A 4xx other than 429,
such as a bad key or an unknown model, does not count toward the breaker.
Lattice keeps a run whose embedding failed without a vector, and the next
`serve` startup, or `lattice embed`, retries it.
:::

## `otel`

### `otel.message_content`

This policy controls the attributes that carry prompts and completions:
`gen_ai.input_messages`, `gen_ai.output_messages`, `gen_ai.prompt`,
`gen_ai.completion`, `prompt`, `completion`, `messages`, `input` and
`output`.

| Value | Effect |
|---|---|
| `keep` (default) | The values are stored as JSON on their span, in `message_content`, for future judges |
| `strip` | The values are emptied before anything is written, and no `message_content` property is created |

- **Validation:** the value must be exactly `keep` or `strip`, in lowercase.
  Anything else fails with exit 2. From the environment the error is
  `LATTICE_OTEL__MESSAGE_CONTENT: expected keep or strip`, without the
  value. From the TOML file it is serde's own wording, which quotes the
  refused word and its line:
  `unknown variant \`x\`, expected \`keep\` or \`strip\` (line 3)`.
- Credential-like attributes are emptied under **both** values. See
  [Run attributes](./run-attributes.md#message-content-policy) for the
  full list.
- Changing the policy affects only later exports. Lattice keeps content it
  has already stored until you delete the data directory (the
  [otel spec](/specs/otel/spec), REQ-003).

## `auth`

This section holds the credentials for the HTTP routes. Writers and the
reader are separate credentials: a writer token cannot read, and the reader
token cannot write. The design is in
[ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest).

### `auth.writer_tokens`

The named bearer tokens that `POST /v1/traces` accepts. The name is for
attribution, not a role. Any valid token may write, and the run records the
name of the writer that most recently sent data for it as `writer_name`.
The token value itself is never stored.

In TOML, one table per writer:

```toml
[[auth.writer_tokens]]
name = "crush"
value = "<writer-token>"

[[auth.writer_tokens]]
name = "claude-code"
value = "<another-writer-token>"
```

As an environment variable, a JSON array of objects with string `name` and
`value`:

```bash
LATTICE_AUTH__WRITER_TOKENS='[{"name":"crush","value":"<writer-token>"},{"name":"claude-code","value":"<another-writer-token>"}]'
```

- **Default:** empty.
- **Validation:** every entry needs a non-empty name and value (whitespace
  alone counts as empty), and names and values must be unique. A failure
  reports the position only, for example
  `auth.writer_tokens: writer 1 needs a non-empty name and value, and names and values must be unique`.
  JSON that does not parse in the variable fails with
  `LATTICE_AUTH__WRITER_TOKENS: expected a JSON array of objects with string name and value`.
  Neither message echoes a name or a value.
- **Effect of an empty list:** `serve` starts only on a loopback address,
  and **every** `POST /v1/traces` is answered 401, because there is no token
  a request could match. To ingest anything, configure at least one writer,
  even on loopback.
- **Secret:** each value prints as `***`. The names print as they are.

### `auth.reader_token`

The single bearer token the read routes (`GET /v1/runs` and everything under
it) accept. A reader has no name, because reads are not attributed.

- **Default:** unset. Every read route then answers 401.
- **Validation:** a value that is empty or only whitespace is refused with
  `auth.reader_token: the reader token needs a non-empty value`. Unlike the
  other secrets, a blank value in the file is an error, not unset. An empty
  *variable* is still unset. The reader token must also differ from every
  writer token value, and otherwise fails with
  `auth.reader_token: the reader token must differ from every writer token`.
  Reusing a writer token would silently let every writer read.
- **Secret:** prints as `***`.
- `show --url` and `similar --url` also use this key to find the token they
  send, unless `--token` is given.

## A complete example

```toml
# lattice.toml
listen = "0.0.0.0:4318"

[db]
path = "/data"

[otel]
message_content = "strip"

[embedding]
endpoint = "https://litellm.example.com/v1"
model = "bge-m3"
timeout_seconds = 30
# api_key is better supplied as LATTICE_EMBEDDING__API_KEY.

[[auth.writer_tokens]]
name = "crush"
value = "<writer-token>"

# reader_token is better supplied as LATTICE_AUTH__READER_TOKEN.
```

```bash
LATTICE_EMBEDDING__API_KEY='<embedding-key>' \
LATTICE_AUTH__READER_TOKEN='<reader-token>' \
lattice --config lattice.toml check-config --quiet && echo valid
```

Keep secrets in environment variables, or in a file only the service user
can read. `check-config` output never includes them, so it is safe to paste
into an issue.
