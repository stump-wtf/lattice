---
title: Data and backups
sidebar_position: 5
description: The Engram data directory, the one-owner rule, why losing the graph costs a replay, backing up /data and re-embedding runs.
---

# Data and backups

Everything Lattice keeps lives in one directory: an embedded
[Engram](https://github.com/dsamford/engram) graph database. There is no
other state, no external database and no cache to rebuild.

## The data directory

| Where it is set | Form |
|---|---|
| Config file | `[db]` `path = "/data"` |
| Environment | `LATTICE_DB__PATH=/data` (the image sets this) |
| Flag | `lattice serve --data-dir /data`, and the same flag on `show`, `similar` and `embed` |

:::warning[No path means no data]
When no path is set, `serve` runs on an **in-memory** database and everything
it receives is gone when it stops. That mode exists for tests. The container
image always sets `/data`; a binary you run yourself needs `--data-dir` or
`LATTICE_DB__PATH`. `show` and `similar` refuse to run without a path
(`no database: pass --data-dir or set LATTICE_DB__PATH`), but `embed` does
not: without a path it opens an empty in-memory graph and embeds nothing.
:::

On every open, the schema is applied: uniqueness constraints on spans, runs
and evaluations, a vector index `run_embedding` over the run's vector, and a
BM25 fulltext index `run_text` over its error type and text. Each statement is
`IF NOT EXISTS`, so opening an existing directory changes nothing.

### What is in it

| Node | Keyed by | Holds |
|---|---|---|
| `Run` | `trace_id` | The run id, task outcome, telemetry error flag, model, harness, error type, writer name, span count and kinds, token totals, duration, the text that is searched and embedded, and the vector |
| `Span` | `trace_id`, `span_id` | Name, times, parent, kind, tokens, telemetry error, session id, clean-end flag, arrival order, and message content when the policy keeps it |
| `Agent` | `agent_id` | The agent name, linked to its runs |
| `Evaluation` | `evaluation_id` | A judge's verdict, linked to its run and the spans it cites |

The raw OTLP export is **not** stored. Span attributes that are not projected
onto a node are dropped when the export is written.

### Content stays until you delete it

With `otel.message_content = "keep"` (the default), prompts and completions
are stored on their spans. Switching to `strip` stops new content being
written; it does not remove content already stored. Lattice has no command to
delete runs or content. Content already written stays until you delete the
data directory.

## One process owns it

Engram locks the data directory for as long as a process has it open. The
lock is a kernel file lock on `LOCK.held` inside the directory, with a `LOCK`
file naming the holder's pid. A second process that tries to open the same
directory is refused, and the lock is released when the holder exits, however
it exits.

In practice:

- **While `serve` runs**, read runs through it, not from the directory.
  `lattice show` and `lattice similar` take `--url` and a reader token:

  ```bash
  lattice show --url http://127.0.0.1:4318 --token <reader-token> <trace-id>
  ```

  The token can also come from `LATTICE_AUTH__READER_TOKEN`.
- **`lattice embed` has no `--url`.** Stop `serve` before running it.
- **Never run two containers on one volume.** A replacement container starts
  only after the old one has stopped. With `--restart` policies and Compose
  this is the default; with an orchestrator, use a recreate strategy, not a
  rolling one.
- **Do not share the directory over NFS.** A filesystem whose locks do not
  reach every machine cannot prove the holder is alive.

For what the refusal looks like, see
[Troubleshooting](./troubleshooting.md#data-directory-locked).

## The graph is a projection

The graph is built from traces, and traces come from the agent runtimes that
emitted them. Losing the graph costs a replay, not data: re-export the same
traces and the same runs are rebuilt. Exports are idempotent on trace and span
ids, so replaying a trace that is already there only adds what was missing.

What a replay needs is the traces. Lattice does not keep the raw exports, so
the copy has to exist upstream. If the graph matters to you, keep one, for
example by running an OpenTelemetry Collector in front of Lattice with a file
exporter beside the OTLP exporter. Without an upstream copy, the backup below
is the only copy.

Outcome markers posted by `lattice hook` and `lattice outcome` are ordinary
exports too: they are rebuilt only if they are replayed with the rest.

## Backing up `/data`

Lattice has no online backup. Copy the directory only while no process has it
open: stop the container, copy, start it again. Exporters retry across the
gap, so a stop of a few seconds costs nothing.

With a named volume and a throwaway Alpine container:

```bash
docker stop lattice
docker run --rm \
  -v lattice-data:/data:ro \
  -v "$PWD:/backup" \
  alpine tar -C /data -czf "/backup/lattice-$(date +%Y%m%d-%H%M%S).tar.gz" .
docker start lattice
```

With a bind mount, stop the container and copy the host directory with
`tar` or any file-level backup tool, then start it again. A filesystem or
volume snapshot taken while the container is stopped works too.

### Restoring

```bash
docker stop lattice
docker run --rm \
  -v lattice-data:/data \
  -v "$PWD:/backup:ro" \
  alpine sh -c 'rm -rf /data/* /data/.[!.]* 2>/dev/null; tar -C /data -xzpf /backup/lattice-<timestamp>.tar.gz && chown -R 10001:10001 /data'
docker start lattice
```

The `chown` matters: the process runs as uid 10001 and must own what it
writes to. A `LOCK` file restored from the backup is harmless on a local
filesystem: no process holds the kernel lock, so the next start takes it over.

After a restore, replay whatever arrived after the backup was taken, if you
have it upstream.

## Re-embedding

When an embedding provider is configured, every run gets a vector as it is
written. A run whose embedding failed is kept without one. Two things retry
those runs:

1. **Every `serve` start** runs a sweep in the background over the runs that
   have no vector, and logs `startup embedding sweep` with its counts when it
   finishes. Serving does not wait for it.
2. **`lattice embed`** runs the same sweep on demand and prints
   `embedded N skipped N failed N vectorless N`. It opens the data directory,
   so stop `serve` first:

   ```bash
   docker stop lattice
   docker run --rm -v lattice-data:/data --env-file lattice.env lattice:dev embed
   docker start lattice
   ```

   The environment file must carry the embedding settings. With no endpoint,
   or an endpoint without a model, `embed` prints
   `lattice: no embedding endpoint is configured` and exits 0.

`lattice embed --all` sweeps every run instead of only the vectorless ones.
Each run records a hash of the text its vector was built from, and a run whose
text has not changed since is skipped, with or without `--all`. So `--all`
re-embeds the runs whose text changed, and runs whose vector predates the
hash, but not runs that are already up to date.

:::note[Switching embedding models]
Because of that hash, neither the startup sweep nor `embed --all` re-embeds
runs under a new model. Vectors from the old model stay on existing runs while
new runs get the new model's, and similarity between the two sets means
nothing. To move every run to a new model, start a fresh
data directory with the new settings and replay the traces into it.
:::

The text embedded is the run's metadata only: harness, model, span names and
error type. Message content is never sent to the embedding provider.
