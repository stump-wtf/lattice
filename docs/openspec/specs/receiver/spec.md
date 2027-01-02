# receiver

## ADDED REQUIREMENTS

### REQ-001: Trace writes require a named writer token

The system SHALL require `Authorization: Bearer <token>` on every route except
`/healthz`, matching one of the configured `auth.writer_tokens` values. Each
configured token SHALL have a non-empty name and value, and names and values
SHALL be unique; a duplicate SHALL be refused at configuration load without
echoing the value. A missing or wrong token SHALL receive `401` with the JSON
error envelope before the body is read, and nothing SHALL be stored. A token
that matches but lacks the route's scope (REQ-004) SHALL receive `403` with
code `forbidden` and `WWW-Authenticate: Bearer error="insufficient_scope"`,
also before the body is read, and nothing SHALL be stored. Token comparison
SHALL use fixed-size SHA-256 digests compared in constant time.

#### Scenario: a missing token

- **WHEN** a request to `POST /v1/traces` has no `Authorization` header
- **THEN** the response is `401` with code `unauthorized` and no run is stored

#### Scenario: a wrong token

- **WHEN** a request to `POST /v1/traces` presents a token that matches no
  configured writer
- **THEN** the response is `401` with code `unauthorized` and no run is stored

#### Scenario: a valid token

- **WHEN** a request to `POST /v1/traces` presents a configured writer token
  carrying `traces:write`
- **THEN** the export is accepted and projected

#### Scenario: a valid token without the scope

- **WHEN** a request to `POST /v1/traces` presents a configured writer token
  whose scopes omit `traces:write`
- **THEN** the response is `403` with code `forbidden` and no run is stored

### REQ-002: An unauthenticated receiver is loopback-only

The system SHALL refuse to serve on a non-loopback listen address when no
writer token is configured. This rule SHALL be enforced at server startup, not
by the configuration loader, so `check-config` still accepts that configuration.

#### Scenario: a non-loopback bind without a token

- **WHEN** `serve` binds a non-loopback address and `auth.writer_tokens` is empty
- **THEN** startup fails with a configuration error

#### Scenario: check-config without a token

- **WHEN** `check-config` resolves a non-loopback listen address and no writer
  token
- **THEN** it exits successfully and prints the resolved configuration

### REQ-003: Accepted exports are attributed by writer name

The system SHALL record the configured token name, never the token value, on
the `ingested` log line and as `writer_name` on the stored run. A token value
SHALL NOT appear in logs, configuration output, or error messages.

#### Scenario: two writers

- **WHEN** exports are accepted with tokens named `alpha` and `beta`
- **THEN** each accepted export is attributed to its own writer name

#### Scenario: configuration output

- **WHEN** `check-config` prints configured writer tokens
- **THEN** every token value is a placeholder and no raw token value appears

### REQ-004: Writer tokens carry scopes and one namespace

An `auth.writer_tokens` entry MAY list `scopes` and a `namespace`. An entry
with no `scopes` SHALL mean `["traces:write"]`, so a token configured before
scopes existed keeps working. The scopes SHALL be `traces:write`,
`memories:read`, `memories:write`, `files:write`, `files:read`,
`skills:read` and `memories:admin`, the list ADR-0007 names as ADR-0011
extends it; every scope but `traces:write` SHALL require the entry's
`namespace`. Configuration load SHALL refuse an unknown scope, an empty
`scopes` list, a blank `namespace`, and a scope that needs a namespace on an
entry without one, naming the token and never its value or the unknown
scope's text. Whenever a token names a namespace, `check-config` SHALL note
on stderr that the embedded graph enforces namespace isolation in Lattice
alone; under `--quiet` it SHALL print nothing.

#### Scenario: a token with no scopes

- **WHEN** an entry has a name and a value and no `scopes`
- **THEN** `check-config` succeeds and the token may write traces

#### Scenario: a scope that needs a namespace

- **WHEN** an entry lists `memories:write` and no `namespace`
- **THEN** configuration load fails with a message that names the token and
  not its value

#### Scenario: an unknown scope

- **WHEN** an entry lists a scope that is not one of the seven
- **THEN** configuration load fails with a message that names the token and
  neither its value nor the unknown text

#### Scenario: embedded mode

- **WHEN** `check-config` resolves a token that names a `namespace`, without
  `--quiet`
- **THEN** stderr notes that namespace isolation is enforced by Lattice alone
