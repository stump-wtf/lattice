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
