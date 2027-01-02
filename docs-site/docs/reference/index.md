---
title: Reference
sidebar_label: Overview
sidebar_position: 1
description: Every configuration key, command and HTTP route Lattice exposes.
---

# Reference

This section lists every setting, command and HTTP route in the `lattice`
binary. Each page is taken from the code rather than the README: where the
two disagree, these pages follow the code and cite it.

| Page | What it covers | Derived from |
|---|---|---|
| [Configuration](./configuration.md) | Every key as TOML and as a `LATTICE_` variable, with its type, default, validation and effect. Also the layering order and secret redaction | [`config.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/config.rs) |
| [Command line](./cli.md) | Every subcommand and flag, the output formats and the exit codes | [`main.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/main.rs), [`error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs) |
| [HTTP API](./http-api.md) | Every route, with its auth, request and response shapes, the error envelope, status codes and limits | [`http.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/http.rs), [`error.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/error.rs) |
| [Run attributes and storage](./run-attributes.md) | The `lattice.eval.*` markers, the message-content policy, and the properties stored on runs and spans | [`otel.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/otel.rs), [`store.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/store.rs) |

## At a glance

| Thing | Value |
|---|---|
| Binary | `lattice` |
| Default listen address | `127.0.0.1:4318` (the OTLP/HTTP port) |
| Environment prefix | `LATTICE_`, with nested keys joined by `__` (`LATTICE_DB__PATH`) |
| Config file | `--config <FILE>` or `LATTICE_CONFIG` |
| Write route | `POST /v1/traces`, which takes a writer token |
| Read routes | `GET /v1/runs`, `GET /v1/runs/{trace}`, `GET /v1/runs/{trace}/similar` and `GET /v1/runs/{trace}/spans`, which take the reader token |
| Public route | `GET /healthz` |
| Error shape | `{"error": {"code", "message", "violations"}}` |
| Logs | JSON lines on stderr, filtered by `RUST_LOG` (default `info`) |

:::note[Pre-alpha]
Lattice is pre-alpha. It receives traces, rebuilds runs, reads them back and
embeds them. Model judges, skill extraction and hill climbing are planned and
have not been built. Nothing in this section configures them, because the
code has no settings for them yet.
:::

For deployment, health checks and troubleshooting, see
[Operations](/docs/ops). For the decisions behind the receiver's
behaviour, see [ADR-0004](/decisions/ADR-0004-named-writer-tokens-for-trace-ingest)
and the [receiver spec](/specs/receiver/spec).
