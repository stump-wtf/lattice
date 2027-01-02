# receiver: design

## Scope

Authentication and attribution for the OTLP/JSON receiver. The receiver still
decodes, groups and projects traces as before; this change adds a writer check
before routing and records the writer's name on accepted exports.

## Boundaries

- `auth.writer_tokens` is a list of named secrets in the shell configuration.
  The environment override `LATTICE_AUTH__WRITER_TOKENS` is a JSON array of
  `{ "name": ..., "value": ... }` objects.
- The router installs one middleware before routing. `/healthz` is exempt;
  every other path, including the fallback, requires a bearer token.
- The middleware compares SHA-256 digests with constant-time equality and
  inserts the matched writer name into the request extensions. The handler
  reads the body only after that check succeeds.
- The store writes `Run.writer_name` from the authenticated name. The token
  value never reaches the store or a log line.
- Server startup checks the bound address: with no writer token, a
  non-loopback address is refused. `check-config` does not apply this rule.

## Out of scope here

Roles, per-writer permissions, TLS, a reader API, and token rotation tooling.
ADR-0004 records why they are not built.

Amended by ADR-0004 (issue #24): the reader API is now built — a reader token
distinct from the writer tokens opens `GET /v1/runs/{trace}` and
`GET /v1/runs/{trace}/similar`, and `lattice show|similar` take `--url`.
`GET /v1/runs?limit=N` (PR #35) lists runs newest first under that same token,
limited to 500 per request.

Amended by ADR-0007 and ADR-0009 (issue #39): per-writer permissions are now
built. A writer token lists `scopes` and, for anything but `traces:write`,
one `namespace`. The middleware resolves a matching token to a
`Caller { name, scopes, namespace }` extension; the scope a route needs lives
in `auth::route_scope`, and a handler that decides per call uses
`Caller::require`. A matching token without the scope is refused `403` before
the body is read, and a missing or wrong one stays `401`. An entry with no
`scopes` keeps `traces:write`, so tokens configured earlier work unchanged.
