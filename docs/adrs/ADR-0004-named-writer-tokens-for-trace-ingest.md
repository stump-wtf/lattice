---
status: accepted
date: 2026-12-29
decision-makers: [joestump]
---

# ADR-0004: Named writer tokens for trace ingest

## Context and Problem Statement

Lattice receives OTLP/JSON at `POST /v1/traces` and writes runs into the
embedded Engram graph. The deployed receiver currently has no authentication,
so anyone who can reach the listen address on a LAN or VPN can write traces.
The receiver needs a small authentication mechanism that OpenTelemetry
exporters can use without a custom header scheme, and it needs to record which
writer sent an export.

## Decision Drivers

* OpenTelemetry exporters already send `Authorization: Bearer <token>` when
  given `OTEL_EXPORTER_OTLP_HEADERS`.
* A deployment may need several writers, and an accepted export should be
  attributable to a stable name rather than to a secret value.
* The service is single-tenant and pre-alpha. It does not need a role system,
  a reader API, TLS termination, or token rotation tooling yet.
* Secrets must not appear in `Debug`, `check-config`, logs, or error messages.
* A container binds a non-loopback address, so an unauthenticated deployment
  must fail closed at startup.

## Considered Options

* No authentication, relying on a private network
* One shared bearer token with no attribution
* Named bearer tokens with digest comparison and loopback-only fallback
* A custom header scheme for writer identity
* mTLS, OIDC, or a full role and permission system

## Decision Outcome

Chosen option: **named bearer tokens with digest comparison and a loopback-only
fallback.**

The configuration setting is `auth.writer_tokens`, a list of entries with
`name` and `value`. Zero, one, or many entries are valid configuration. The
environment variable `LATTICE_AUTH__WRITER_TOKENS` accepts a JSON array of the
same entries and overrides the file. Token values are secrets: `Debug`,
`check-config`, and configuration errors print a placeholder, never the value.

Every route except `/healthz` requires `Authorization: Bearer <token>` matching
one configured token. A missing or wrong token receives `401` with the usual
JSON error envelope before the body is read, and nothing is stored. The
receiver hashes the presented token and each configured token with SHA-256 and
compares the fixed-size digests with `subtle`'s constant-time equality, so the
comparison does not reveal a configured token's length.

With no token configured, the server refuses to serve on a non-loopback listen
address. This rule belongs to server startup, not to the configuration loader:
`check-config` still accepts the configuration. A loopback server with no token
still serves `/healthz`, but writes require a configured token and are refused.

Accepted exports are attributed by token name only. The `ingested` log line
carries `writer`, and the stored `Run` carries `writer_name`. A token value is
never logged or stored. One valid token means "may write traces"; there are no
roles or per-writer permissions.

### Consequences

* Good, because standard OTLP exporters can authenticate with an environment
  variable they already support.
* Good, because an operator can give each harness or deployment its own name
  and revoke one writer without changing the others.
* Good, because an unauthenticated container fails startup instead of silently
  accepting writes from the network.
* Bad, because bearer tokens are still shared secrets and must be delivered
  over a trusted network or a TLS-terminating proxy.
* Bad, because rotation is a configuration change and restart, not an online
  operation.

## Amendment: the reader role (issue #24)

Engram locks its data directory for the lifetime of `serve`, so the CLI's
`show` and `similar` cannot open it while the receiver runs. This amendment
adds a reader credential — a bearer token distinct from the writer tokens,
seeded at startup like them — and two read routes, `GET /v1/runs/{trace}` and
`GET /v1/runs/{trace}/similar`, that answer with the run's attributes. The read
routes accept the reader token and refuse a writer token, so the write and read
paths stay separable without a second process; `lattice show` and `similar`
take `--url` to call them. This revisits the earlier stance that a reader API
is deliberately not built: it is now built, as one decision, inside the same
receiver.

PR #35 adds a third read route, `GET /v1/runs?limit=N`, under the same reader
token: it lists runs newest first so a read-only UI can enumerate them without
already knowing a trace id, and each element is a `GET /v1/runs/{trace}` body.

## Pros and Cons of the Options

### No authentication on a private network

* Good, because it is the simplest deployment.
* Bad, because a LAN or VPN peer can write traces, and a container binds a
  non-loopback address by default.

### One shared bearer token

* Good, because it is easy to configure.
* Bad, because accepted exports cannot be attributed to a particular writer.

### Named bearer tokens (chosen)

* Good, because attribution is a name, not a secret, and several writers can
  coexist.
* Good, because digest comparison is small and does not leak token length.
* Bad, because the operator must manage the token list.

### A custom header scheme

* Good, because it could carry a writer name explicitly.
* Bad, because exporters would need custom configuration or a proxy, and the
  name would be unauthenticated unless paired with a secret anyway.

### mTLS, OIDC, or roles

* Good, because they provide stronger identity and authorization models.
* Bad, because they are more machinery than this receiver needs today. Roles,
  TLS, a reader API, and rotation tooling are deliberately not built here.

## More Information

Requirements: `docs/openspec/specs/receiver/spec.md`. The startup rule mirrors
Switchman's loopback-only fallback for an unauthenticated listener.