# otel: design

## Scope

The content policy applied while decoding OTLP/JSON, before any projection.
It separates credential-like secrets, which are always emptied, from message
content, which an operator may keep for later judges or strip.

## Boundaries

- `otel.message_content` is a shell configuration setting: `keep` (default) or
  `strip`. `LATTICE_OTEL__MESSAGE_CONTENT` overrides the file. An unknown value
  fails while resolving configuration, before the server starts.
- `decode_with_policy` empties secret keys and prefixes unconditionally. Under
  `strip` it also empties message-content keys. Under `keep` it leaves their
  values for the projection.
- The store serializes kept message attributes as JSON on `Span.message_content`,
  with `span` and `resource` objects so repeated keys cannot overwrite each
  other. A stripped export has no kept values and creates no content property.
- Raw exports are still not stored. The graph remains a projection; only the
  selected message attributes are read, and stored data remains until the
  operator deletes the data directory.

## Out of scope here

A reader API, judge scoring, retention timers, and retroactive scrubbing of data
already stored under `keep`.
