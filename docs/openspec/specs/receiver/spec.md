# receiver

## ADDED REQUIREMENTS

### REQ-001: Trace writes require a named writer token

The system SHALL require `Authorization: Bearer <token>` on every route except
`/healthz`, matching one of the configured `auth.writer_tokens` values. Each
configured token SHALL have a non-empty name and value, and names and values
SHALL be unique; a duplicate SHALL be refused at configuration load without
echoing the value. A missing or wrong token SHALL receive `401` with the JSON
error envelope before the body is read, and nothing SHALL be stored. Token
comparison SHALL use fixed-size SHA-256 digests compared in constant time.

#### Scenario: a missing token

- **WHEN** a request to `POST /v1/traces` has no `Authorization` header
- **THEN** the response is `401` with code `unauthorized` and no run is stored

#### Scenario: a wrong token

- **WHEN** a request to `POST /v1/traces` presents a token that matches no
  configured writer
- **THEN** the response is `401` with code `unauthorized` and no run is stored

#### Scenario: a valid token

- **WHEN** a request to `POST /v1/traces` presents a configured writer token
- **THEN** the export is accepted and projected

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
