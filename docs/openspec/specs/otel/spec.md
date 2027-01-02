# otel

## ADDED REQUIREMENTS

### REQ-001: Credential-like attributes are always emptied

The system SHALL empty the values of `authorization`, `api_key`, `api-key`,
`x-api-key`, `headers`, and `db.statement`, and every key under
`http.request.header.`, `http.request.headers.`, `http.response.header.` or
`http.response.headers.` on spans and resources before projection. No setting SHALL disable this rule.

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
`gen_ai.prompt`, `gen_ai.completion`, `gen_ai.system_instructions`, `prompt`,
`completion`, `messages`, `input`, `output`, `tool.input`, `tool_input`,
`input.value`, `tool.output`, `user_prompt`, `new_context`,
`response.model_output`, `system_prompt_preview`, `user_system_prompt`,
`system_reminders`, `llm_request.context`, and `error`, and every key under
`gen_ai.prompt.` or `gen_ai.completion.`, with `otel.message_content`, whose
values are `keep` and `strip`. The default SHALL be `keep`. An unknown value
SHALL fail at startup. Under `keep`, the system SHALL serialize kept message
attributes from the span and its resource as JSON on `Span.message_content`.
Under `strip`, it SHALL empty those values before projection and create no
content property. Facts carried beside content, such as `gen_ai.request.model`,
token counts and `error.type`, SHALL survive either policy.

#### Scenario: keep

- **WHEN** an export carries message-content attributes and the policy is
  `keep`
- **THEN** the values are stored as JSON on their span for later judges

#### Scenario: strip

- **WHEN** an export carries message-content attributes and the policy is
  `strip`
- **THEN** the values are emptied before projection and the span has no
  `message_content` property

#### Scenario: indexed conversation entries under strip

- **WHEN** an export carries `gen_ai.prompt.0.content` or
  `gen_ai.completion.0.text` and the policy is `strip`
- **THEN** the value is emptied, since the entry is governed by its prefix

#### Scenario: facts beside stripped content

- **WHEN** an export carries `gen_ai.request.model`, token counts and
  `error.type` beside message content and the policy is `strip`
- **THEN** those facts are kept and the run describes itself with them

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

### REQ-004: The receiver accepts OTLP/JSON and OTLP/protobuf

The system SHALL select the trace decoder from the request's `Content-Type`:
`application/json` or `application/x-protobuf`, ignoring media-type parameters
and matching case-insensitively. A missing header SHALL retain JSON behavior.
Both encodings SHALL normalize resources, scopes, spans and supported attribute
values into the same shape before validation, content policy, run reconstruction
and projection. An unsupported media type SHALL receive HTTP 415 with error code
`unsupported_media_type`. A malformed body in either encoding SHALL receive
HTTP 400 with error code `malformed_export`.

#### Scenario: equivalent JSON and protobuf exports

- **WHEN** the same export arrives as OTLP/JSON and OTLP/protobuf
- **THEN** both produce identical normalized spans and reconstructed runs,
  including integer markers and nested array attributes

#### Scenario: protobuf credentials under either policy

- **WHEN** a protobuf export carries credential-like attributes under `keep`
  or `strip`
- **THEN** their values are emptied before projection, while message-content
  attributes follow the configured policy

#### Scenario: an unsupported media type

- **WHEN** `POST /v1/traces` names a media type other than the two accepted
  encodings
- **THEN** the receiver answers HTTP 415 with `unsupported_media_type`

#### Scenario: malformed protobuf

- **WHEN** an `application/x-protobuf` body cannot be decoded as an OTLP trace
  request
- **THEN** the receiver answers HTTP 400 with `malformed_export`
