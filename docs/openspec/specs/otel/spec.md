# otel

## ADDED REQUIREMENTS

### REQ-001: Credential-like attributes are always emptied

The system SHALL empty the values of `authorization`, `api_key`, `headers`,
and every key under `http.request.header.` or `http.request.headers.` on spans
and resources before projection. No setting SHALL disable this rule.

#### Scenario: secrets under keep

- **WHEN** an export carries credential-like attributes and
  `otel.message_content` is `keep`
- **THEN** those attribute values are emptied and no secret reaches the graph

#### Scenario: secrets under strip

- **WHEN** an export carries credential-like attributes and
  `otel.message_content` is `strip`
- **THEN** those attribute values are emptied and no secret reaches the graph

### REQ-002: Message content is governed by one policy

The system SHALL govern `gen_ai.input_messages`, `gen_ai.output_messages`,
`gen_ai.prompt`, `gen_ai.completion`, `prompt`, `completion`, `messages`,
`input`, and `output` with `otel.message_content`, whose values are `keep` and
`strip`. The default SHALL be `keep`. An unknown value SHALL fail at startup.
Under `keep`, the system SHALL serialize kept message attributes from the span
and its resource as JSON on `Span.message_content`. Under `strip`, it SHALL
empty those values before projection and create no content property.

#### Scenario: keep

- **WHEN** an export carries message-content attributes and the policy is
  `keep`
- **THEN** the values are stored as JSON on their span for later judges

#### Scenario: strip

- **WHEN** an export carries message-content attributes and the policy is
  `strip`
- **THEN** the values are emptied before projection and the span has no
  `message_content` property

#### Scenario: an unknown policy

- **WHEN** `otel.message_content` is neither `keep` nor `strip`
- **THEN** startup fails with a configuration error

### REQ-003: Stored content is retained until the operator deletes it

The system SHALL retain anything stored under `keep` until the operator deletes
the data directory. Changing the policy to `strip` SHALL affect later exports,
not scrub data already stored.

#### Scenario: a policy change after storage

- **WHEN** content was stored under `keep` and the operator later selects
  `strip`
- **THEN** the previously stored content remains until the data directory is
  deleted
