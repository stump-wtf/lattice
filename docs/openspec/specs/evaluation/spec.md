# evaluation

## ADDED REQUIREMENTS

### REQ-001: Telemetry error and task outcome are independent

The system SHALL derive `telemetry_error` from span status and `error.type`,
and `task_outcome` from an explicit runtime marker, and SHALL NOT infer
either from the other.

#### Scenario: a recovered retry

- **WHEN** a run's first span records an error and its last span completes cleanly
- **THEN** the run has `telemetry_error = true` and `task_outcome = success`

#### Scenario: an unmarked run

- **WHEN** no span carries the outcome marker
- **THEN** the run has `task_outcome = unknown`

### REQ-002: An evaluation cites only its own run

The system SHALL refuse an evaluation that cites a span outside the run it
evaluates.

#### Scenario: a foreign citation

- **WHEN** an evaluation of a run of 3 spans cites span 3
- **THEN** no evaluation is built

### REQ-003: Promotion requires calibration and a success

The system SHALL promote a candidate only when the judge was calibrated and
the candidate's task outcome is `success`, and SHALL NOT promote on an
unknown outcome or with no runs. It SHALL NOT promote a candidate that misses
any threshold in the policy, and a measure that is not a number misses it.

#### Scenario: an uncalibrated judge

- **WHEN** the baseline's judge was not calibrated
- **THEN** the decision is `Hold`, naming the gate

#### Scenario: an unknown outcome

- **WHEN** the candidate's task outcome is `unknown`
- **THEN** the decision is `Hold`, naming the gate

#### Scenario: too few successes

- **WHEN** the candidate's success rate is below the policy's minimum
- **THEN** the decision is `Hold`, naming the gate

### REQ-004: The run-outcome hook is the first producer

The system SHALL ship a run-outcome hook that turns one Claude Code `Stop` or
`SessionEnd` event into one terminal `agent.run` span, and SHALL post it to
the trace receiver. The run identifier SHALL be the session, so every event
of one session lands in one run. A normal end SHALL record `unknown` plus the
fact `ended_cleanly`; an API error entry that ends the session SHALL record
`failure`. `success` SHALL come only from external evidence — a Switchboard
`complete`, a merged PR, CI green — posted through the same terminal span by
an outcome command that takes the run identifier and the result. Spans whose
session id matches a run's run identifier SHALL be attached to that run, so
the runtime's own spans and the hook's marker share one run; a writer that
sends no session id SHALL ingest unchanged.

#### Scenario: a session that ends cleanly

- **WHEN** a `SessionEnd` event arrives for a session whose transcript's last
  conversation entry is a clean assistant reply
- **THEN** the run lands with `task_outcome = unknown`, the `ended_cleanly`
  fact, an agent node, and the session as its run identifier

#### Scenario: a session that ends on an API error

- **WHEN** a session's transcript ends on an API error entry
- **THEN** the run lands with `task_outcome = failure`

#### Scenario: one session, several events

- **WHEN** `Stop` fires several times in one session and `SessionEnd` fires
  once
- **THEN** every event lands in the same run, keyed on the session

#### Scenario: external evidence sets the outcome

- **WHEN** a merged PR makes CI green on the head of a run whose transcript
  ended cleanly
- **THEN** posting the outcome `success` for the run's identifier leaves the
  run with `task_outcome = success`

#### Scenario: the runtime's spans join the session

- **WHEN** Claude Code's own spans, each carrying the session id, are
  ingested and the hook fires for the same session
- **THEN** one run holds both the runtime's spans and the hook's marker, and
  the measures fold from all of them
