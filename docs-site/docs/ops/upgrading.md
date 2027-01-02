---
title: Upgrading
sidebar_position: 4
description: Tag your own Lattice images, check the configuration with the new binary before a restart, and keep a way back.
---

# Upgrading

Lattice is pre-alpha. There are no releases yet and no compatibility promise
between commits: the workspace version is `0.0.1`, and configuration keys and
the graph's shape can change on `main`. Upgrade deliberately, one commit at a
time, with a backup and the previous image kept.

## Tag images by commit

Since you build the image yourself, tag it with the commit it came from, so
you always know what is running and can go back:

```bash
cd lattice
git fetch origin
git checkout origin/main
TAG=$(git rev-parse --short HEAD)
docker build -t "lattice:$TAG" .
```

Keep the tag of the image you are replacing. `lattice --version` prints the
crate version, which is the same for every commit until a release is cut, so
the tag is the only reliable record of what you built.

## Read what changed

Before building a new commit, read what landed since the one you run:

```bash
git log --oneline <running-commit>..origin/main
git diff <running-commit>..origin/main -- crates/lattice-shell/src/config.rs Dockerfile
```

[`config.rs`](https://github.com/stump-wtf/lattice/blob/main/crates/lattice-shell/src/config.rs)
is the whole list of what the binary reads: every setting has one line in
`Config::resolve`. A change there is a change to your configuration. New
decisions land as ADRs in [design records](./design-records.md).

## Configuration compatibility

The configuration is strict on purpose:

- **Unknown keys in the file are refused.** A key that was renamed or removed
  in the new version stops startup with exit code 2 instead of being ignored.
  The error names the key and the line, never the value.
- **Unknown environment variables are not.** The binary reads only the
  `LATTICE_*` names it knows, so a renamed variable is silently ignored and its
  setting falls back to the file or the default. Compare the output of
  `check-config` with what you expect, not just its exit code.
- **Values are typed.** A string where a number belongs is refused, naming the
  expected type.
- **Secrets are checked.** Duplicate writer names or values, an empty reader
  token, or a reader token equal to a writer token all stop startup.
- **An empty environment variable is unset**, so a variable you blanked out
  falls back to the file or the default rather than to an empty string.

Every key the binary reads today has a default, so a configuration that was
valid stays valid across a commit that only adds keys. A commit that removes,
renames or retypes one breaks it, and `check-config` tells you before `serve`
does.

## Check the configuration before restarting

`lattice check-config` resolves the configuration exactly as `serve` would:
defaults, the file, the environment. It prints the result as TOML, with every
secret shown as `***`, and exits 0 when it is valid. With `--quiet` it prints
nothing and only sets the exit code.

Run it with the **new** image against the **running** configuration before you
replace the container:

```bash
# with an environment file
docker run --rm --env-file lattice.env "lattice:$TAG" check-config

# with a config file
docker run --rm \
  -v "$PWD/lattice.toml:/etc/lattice/lattice.toml:ro" \
  -e LATTICE_CONFIG=/etc/lattice/lattice.toml \
  "lattice:$TAG" check-config --quiet && echo valid
```

Arguments after the image name replace the default `serve` command, so the
container runs `lattice check-config` and exits.

`check-config` does not catch everything `serve` checks at startup:

| Problem | `check-config` | `serve` |
|---|---|---|
| Unknown key, wrong type, bad `message_content` value | refuses | refuses |
| Duplicate writer tokens, bad reader token | refuses | refuses |
| Non-loopback listen address with no writer token | **accepts** | refuses |
| `embedding.timeout_seconds = 0` | **accepts** | refuses |
| Listen address already in use | **accepts** | refuses |
| Data directory locked by another process | **accepts** | refuses |

So after `check-config` passes, watch the new container's first log lines for
`serving` and a clean start.

## The upgrade

1. Back up `/data` (see [Data and backups](./data-and-backups.md)).
2. Build and tag the new image.
3. Run `check-config` with the new image.
4. Replace the container. The old one must be fully stopped first: only one
   process can own the data directory.

   ```bash
   docker stop lattice && docker rm lattice
   docker run -d --name lattice \
     --restart unless-stopped \
     -p 127.0.0.1:4318:4318 \
     -v lattice-data:/data \
     --env-file lattice.env \
     "lattice:$TAG"
   ```

5. Confirm `serving` in `docker logs lattice`, a `200` from `/healthz`, and
   `ingested` lines once senders export again.

OTLP exporters usually retry a failed export, and the receiver is idempotent
on the trace and span ids, so a short gap during the swap costs retries rather
than data. A span that arrives twice is counted in `duplicates`; it does not
make a second span or a second run.

On start, `serve` applies the graph schema. Every statement is
`IF NOT EXISTS`, so starting a new binary on an existing data directory is
safe as far as the schema goes. It cannot undo changes a newer binary made to
the data, which is why the backup comes first.

## Rolling back

Stop the new container and start the previous tag on the same volume. If the
new version wrote data the old one cannot read, or you are not sure, restore
the backup you took in step 1 before starting the old image. The graph is a
projection of the traces, so a restore loses only what arrived after the
backup, and that can be replayed from its source.

## Changing the embedding model

Changing `embedding.model` does not re-embed the runs that already carry a
vector. See [re-embedding](./data-and-backups.md#re-embedding) for what
`lattice embed` does and does not redo.
