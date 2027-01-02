---
title: Operations and architecture
sidebar_label: Overview
sidebar_position: 1
description: Running Lattice in production, and how it is built and proved.
---

# Operations and architecture

This section is for the person who runs Lattice and the person who changes it.
The first half covers running the `lattice` container: deploying it, watching
it, upgrading it, backing it up and fixing it when something goes wrong. The
second half covers how the code is built: the split between the decision core
and the shell, how the Verus proofs and mutants keep the core honest, and
where the design records are kept.

:::caution[Pre-alpha]
Lattice is pre-alpha. The receiver, the run projection, the run-outcome hook,
the read routes and the embedding pass are built. Model judges, skill
extraction and hill climbing are planned, not shipped. Expect configuration
and storage to change between commits until a release is cut.
:::

## Operations

| Page | What it covers |
|---|---|
| [Deployment](./deployment.md) | Building the image, the port, the `/data` volume, the non-root user, writer and reader tokens, TLS, the embedding provider |
| [Health and telemetry](./health-and-telemetry.md) | `/healthz` and the Docker `HEALTHCHECK`, the JSON log, the `ingested` line, the `vectorless_runs` gauge, what to alert on |
| [Upgrading](./upgrading.md) | Tagging your own images, configuration compatibility, `check-config` before a restart, rolling back |
| [Data and backups](./data-and-backups.md) | The Engram data directory, the one-owner rule, why loss costs a replay, backing up `/data`, re-embedding |
| [Troubleshooting](./troubleshooting.md) | By symptom: 401, 415, 400, 413, 503, refused startup, duplicate tokens, `similar` errors, the embedding breaker, a locked data directory, hook exit codes |

## Architecture

| Page | What it covers |
|---|---|
| [Architecture](./architecture.md) | The pure decision core against the I/O shell, the request path, `Governing:` comments |
| [Verification](./verification.md) | The Verus proofs, the floor, the mutants, the boundary check, and three lessons learned the hard way |
| [Design records](./design-records.md) | How ADRs and OpenSpec specs are organised and governed, with a link to each |

The design records are rendered on this site:
[architecture decisions](/decisions) and [specifications](/specs).

For every configuration key, command, flag and HTTP route, see the
[reference](/docs/reference). For a first run on your own machine, start with
the [introduction](/docs/intro).
