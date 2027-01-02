# AGENTS.md

Lattice is the companion to Switchman: it receives the OpenTelemetry
traces an agent runtime emits, reconstructs runs, judges them, and feeds the
results into skills and experiments that Switchman's review process promotes.
One binary, an embedded Engram graph, no admin console.

## Crate map

- `crates/lattice-decision-core`: the decision core. Outcome derivation,
  evaluation lineage, the promotion gate.
- `crates/lattice-shell`: the shell. The binary, the OTLP/JSON and
  OTLP/protobuf receiver, the Engram adapter, the run-outcome hook,
  configuration, logging.
  Protobuf uses the published `opentelemetry-proto` prost messages and
  `prost`, with no local protoc build step.

## OTLP receiver

`POST /v1/traces` selects its decoder from `Content-Type`:
`application/json` or `application/x-protobuf`. Both normalize to the same
span shape before the content policy, run reconstruction and store. An
unsupported media type receives 415 through the shell's error enum.
`GET /healthz` is the health route.

## The core boundary (ADR-0003)

All decisions live in `lattice-decision-core`. It is pure, synchronous,
`no_std` and does no I/O: no `tokio`, no network, no clock, no filesystem.
Anything world-dependent is passed in by value. Every public function is
total: no `requires`, no panic, a value for the bad case. The shell is a
thin adapter that reads bytes, calls the core and writes bytes.

## Build and check

- `make build`: build the workspace, locked.
- `make lint`: `cargo fmt --check` and `clippy` with warnings denied.
- `make test`: `cargo test`, locked.
- `make boundary`: the core is `no_std`, depends only on `vstd`, has no
  public `requires`, and is marked for verification.
- `make mutants`: every patch in `verification/mutants/` fails verification.
- `make check`: fmt, clippy, tests, boundary. Run it before committing. It
  needs no Verus.
- `make proofs`: `verify` then `mutants`. Needs the pinned Verus release.
- `make verify`: the Verus proofs. It needs the pinned Verus release named
  in the `Makefile` and is not part of `check`. Run it after any change to
  the core, and raise `verification/floor.txt` to the new count.

A proof is only as strong as its postcondition. When you change a lemma,
break the transition it protects and confirm that `make verify` fails, then
keep that break as a mutant in `verification/mutants/`.

Three Verus facts that cost time here:

- **Verus ships no float axioms on purpose.** An exec-mode `0.0 <= v` cannot
  be tied to the same expression in a spec, and `assume` is forbidden. Range
  is a `Score` newtype (ADR-0003); do not try to prove it.
- **A lemma with a vacuous hypothesis is false.** "All spans errored ==> flag
  set" holds for no run and fails for an empty one. Read the failing
  obligation before adding an assert; the fix was a `requires len > 0`.
- **Safety alone is satisfied by doing nothing.** A `compare` that always
  answered `Hold` passed every safety property. Every gate needs a liveness
  clause too ("all gates clear ==> `Promote`") and a mutant that breaks it
  (`005-compare-never-promotes.patch`, which patches the code *and* the
  spec, the shape every mutant should have).

## Configuration

Prefix `LATTICE_`, nesting with `__`, the same shape as Switchman but
sharing no setting with it. Layered: defaults, then an optional TOML file
(`--config` or `LATTICE_CONFIG`), then the environment, then flags.
An empty variable is unset. Unknown keys are refused.

`otel.message_content` (`LATTICE_OTEL__MESSAGE_CONTENT`) is `keep` by default
or `strip`; an unknown value fails at startup. Credential-like keys and HTTP
request header prefixes are always emptied. Under `keep`, message-content
attributes are serialized as JSON on `Span.message_content`; under `strip`
their values are emptied before projection. Stored content remains until the
operator deletes the data directory.

`auth.writer_tokens` is a list of named bearer tokens for the trace receiver;
`LATTICE_AUTH__WRITER_TOKENS` overrides it with a JSON array of
`{"name":...,"value":...}` objects. Each token needs a non-empty name and
value, and names and values must be unique; a duplicate is refused at startup
without echoing the value. `auth.reader_token`
(`LATTICE_AUTH__READER_TOKEN`) is the one credential the read routes take; it
needs a non-empty value distinct from every writer token, and unset closes the
read routes. Token values are secrets and print as `"***"`. With
no token configured, `serve` refuses a non-loopback listen address at startup;
`check-config` still accepts that configuration.

`POST /v1/traces` requires `Authorization: Bearer <token>` matching a
configured writer token, and `GET /v1/runs` with its `{trace}` and `/similar`
forms require the reader token and refuse a writer one. `/healthz` is public. A
missing or wrong token is refused with
`401` before the body is read. Accepted exports are attributed by token name
on the `ingested` log line and as `Run.writer_name`. `lattice show` and
`similar` take `--url` and `--token` to read through a running server, which
is how a run is read back while `serve` holds the data directory.

`scrub.pipeline` (`LATTICE_SCRUB__PIPELINE`, a JSON array) lists the
scrubbers in order (ADR-0010). A scrubber returns findings or `unavailable`,
never text; the core takes the union, plans the one redaction and decides
servable. A pipeline with no required scrubber for `serve` is refused;
`check-config` lists `egress = "hosted"` scrubbers in a TOML comment. The
`kingfisher` adapter links Vectorscan, a native C++ library: its build
script downloads a checksum-pinned prebuilt with curl (the image installs
curl and g++), and its rule set takes seconds to compile on first use. A
hosted scrubber after one that did not answer is not called.

## Tests

- `tests/it/main.rs` is one binary with a module per surface: `http`
  (router via `oneshot`, one table per route, writer-token checks), `ingest`
  (database on disk, real socket, header timeout, shutdown, refused request
  answered before the body is sent, both content policies and the store
  property allowlist), `protobuf` (JSON/protobuf parity, policy and refusals),
  `scrub` (fake `http` and Presidio scrubbers on real listeners, and
  Kingfisher in process),
  `cli` (the built binary: exit codes, streams,
  `--help` snapshots, loopback startup rule, captured-output secret checks,
  unknown policy startup failure), `parse` (proptest: no input panics).
- A name is a sentence true when it passes. Got comes first.
- A parser gets proptest. A command runs the built binary. A route is
  called on the router. A stream or a shutdown uses a real listener on
  port 0 and a deadline.
- Prove a test: break the code, watch it fail, put it back.

## Governing comments

Every piece of code that implements a decision or requirement carries a
`Governing:` comment naming the ADR and the requirement:

```rust
// Governing: ADR-0002, REQ-001
```

## Decisions and specs

- `docs/adrs/ADR-XXXX-title.md` (MADR format).
- `docs/openspec/specs/<capability>/spec.md` and `design.md`.
- Read the relevant ADR before changing behaviour it governs. Do not
  relitigate a decision in code; propose a new ADR that supersedes it.
