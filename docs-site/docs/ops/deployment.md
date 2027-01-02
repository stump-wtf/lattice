---
title: Deployment
sidebar_position: 2
description: Build the Lattice container image and run it with a volume, tokens, a TLS proxy and an optional embedding provider.
---

# Deployment

Lattice ships as one binary, `lattice`, in a small Alpine image. The image
runs `lattice serve`: the OTLP receiver on port 4318, writing into an embedded
Engram graph under `/data`. There is no admin console and no second process.

## Build the image

No public image is published. Build it yourself from a clone of the public
repository:

```bash
git clone https://github.com/stump-wtf/lattice.git
cd lattice
make image                 # tags lattice:dev
# or, with a tag of your choosing:
docker build -t lattice .
```

`make image` runs `docker build -t lattice:dev .` and builds for your host's
architecture. The build runs two stages
([Dockerfile](https://github.com/stump-wtf/lattice/blob/main/Dockerfile)):

1. `rust:1.96-alpine` compiles `lattice` with `cargo build --release --locked`.
   The build fetches Engram and `vstd` from GitHub, so it needs network access.
2. `alpine:3.24` receives the binary, `ca-certificates` and `wget`. `wget` is
   there because the `HEALTHCHECK` needs an HTTP client and the binary has none.

To build for another architecture, use Buildx, for example
`docker buildx build --platform linux/amd64 -t lattice .`.

## What the image sets

| Setting | Value | Notes |
|---|---|---|
| Entrypoint | `/usr/local/bin/lattice` | Arguments after the image name replace the default command |
| Default command | `serve` | |
| User | `lattice`, uid 10001, gid 10001 | The process never runs as root |
| `LATTICE_LISTEN` | `0.0.0.0:4318` | Every interface in the container, so a writer token is mandatory (below) |
| `LATTICE_DB__PATH` | `/data` | The Engram data directory |
| Volume | `/data` | Owned by 10001:10001 in the image |
| Exposed port | 4318 | The standard OTLP/HTTP port |
| Health check | `wget -qO- http://127.0.0.1:4318/healthz` every 10 s, 3 s timeout, 20 s start period, 6 retries | See [Health and telemetry](./health-and-telemetry.md) |

The binary's own default listen address is `127.0.0.1:4318`. The image
overrides it, because a loopback address inside a container is unreachable
from outside it.

## Tokens are required

`serve` refuses to start on a non-loopback address when no writer token is
configured. Since the image listens on `0.0.0.0`, a container with no writer
token exits at startup with exit code 2 and this on stderr:

```text
lattice: invalid configuration: listen: a non-loopback address requires at least one writer token (auth.writer_tokens)
```

Give it at least one named writer token, and a reader token if you want to
read runs back over HTTP:

| Credential | Setting | Environment variable | Opens |
|---|---|---|---|
| Writer tokens | `auth.writer_tokens`, a list of `{name, value}` | `LATTICE_AUTH__WRITER_TOKENS`, a JSON array | `POST /v1/traces` |
| Reader token | `auth.reader_token` | `LATTICE_AUTH__READER_TOKEN` | `GET /v1/runs`, `GET /v1/runs/{trace}`, `GET /v1/runs/{trace}/similar`, `GET /v1/runs/{trace}/spans` |

Rules that are checked at startup:

- Each writer token needs a non-empty name and value.
- Writer names must be unique, and writer values must be unique.
- The reader token, when set, must be non-empty and must differ from every
  writer token. A writer token is refused on the read routes.
- With no reader token, the read routes answer 401 to everyone.

The name of a writer token is attribution, not a role: any valid writer token
may write any trace. The name is logged on every accepted export and stored on
the run as `writer_name`. Generate values with something like
`openssl rand -hex 32`. Token values never appear in `check-config` output,
logs or error messages; they print as `***`.

`/healthz` never needs a token.

## Run it with Docker

Put the secrets in an environment file. Docker's `--env-file` takes every value
literally, so write the JSON without surrounding quotes:

```bash
cat > lattice.env <<'EOF'
LATTICE_AUTH__WRITER_TOKENS=[{"name":"crush","value":"<writer-token>"},{"name":"ci","value":"<another-writer-token>"}]
LATTICE_AUTH__READER_TOKEN=<reader-token>
EOF
chmod 600 lattice.env

docker volume create lattice-data
docker run -d --name lattice \
  --restart unless-stopped \
  -p 127.0.0.1:4318:4318 \
  -v lattice-data:/data \
  --env-file lattice.env \
  lattice:dev
```

`-p 127.0.0.1:4318:4318` publishes the port on the host's loopback only. Put a
TLS proxy in front of it (below) rather than publishing 4318 on a public
interface.

Check it answered:

```bash
curl -s http://127.0.0.1:4318/healthz
# a body like: {"status":"ok","embedding":null,"vectorless_runs":0}
```

### Volume ownership

The process runs as uid 10001 and must be able to write `/data`.

- A **named volume** (`-v lattice-data:/data`) is created from the image's
  `/data`, so it is already owned by 10001.
- A **bind mount** keeps the host directory's ownership. Give it to 10001
  first: `sudo install -d -o 10001 -g 10001 /srv/lattice/data`, then mount
  `-v /srv/lattice/data:/data`.

### Configuration from a file

Every setting can come from a TOML file instead of the environment. Mount it
read-only and point `LATTICE_CONFIG` at it. The file holds secrets, so make it
readable by uid 10001 only:

```toml
# lattice.toml
[auth]
reader_token = "<reader-token>"

[[auth.writer_tokens]]
name = "crush"
value = "<writer-token>"

[[auth.writer_tokens]]
name = "ci"
value = "<another-writer-token>"

[otel]
message_content = "keep"   # or "strip"
```

:::note[TOML tables]
Each key belongs to the table header above it. Put `reader_token` under
`[auth]` before the first `[[auth.writer_tokens]]` entry; written after one,
it becomes a field of that writer token and the file is refused as an unknown
key.
:::

```bash
sudo chown 10001:10001 lattice.toml && sudo chmod 600 lattice.toml
docker run -d --name lattice \
  -p 127.0.0.1:4318:4318 \
  -v lattice-data:/data \
  -v "$PWD/lattice.toml:/etc/lattice/lattice.toml:ro" \
  -e LATTICE_CONFIG=/etc/lattice/lattice.toml \
  lattice:dev
```

The layers apply in this order, each overriding the one before: built-in
defaults, the file, `LATTICE_*` environment variables, then command-line flags.
An empty environment variable counts as unset. An unknown key in the file is
refused at startup. [Configuration](/docs/reference/configuration) lists every key.

### Docker Compose

```yaml
services:
  lattice:
    image: lattice:dev          # built locally with `make image`
    restart: unless-stopped
    env_file: lattice.env
    ports:
      - "127.0.0.1:4318:4318"
    volumes:
      - lattice-data:/data
    stop_grace_period: 10s

volumes:
  lattice-data:
```

## Shutdown

`serve` stops on `SIGTERM` or `SIGINT`, whichever comes first. It stops
accepting connections, gives open requests 8 seconds to finish, then closes the
database. `docker stop` sends `SIGTERM` and waits 10 seconds before `SIGKILL`,
so the default is enough. Do not shorten the stop timeout below about
9 seconds: a killed process skips the clean close.

## TLS

The receiver speaks plain HTTP. It has no TLS settings. Writer and reader
tokens travel as bearer tokens, so anything beyond loopback or a private
container network needs a TLS-terminating proxy in front. A Caddy example, for
a proxy on the same Docker network as a container named `lattice`:

```text
lattice.example.com {
	reverse_proxy lattice:4318
}
```

Any reverse proxy works. Two things to keep in mind:

- Keep the proxy's body limit at or above 8 MiB, the receiver's own limit, or
  large exports fail at the proxy instead of with Lattice's 413 envelope.
- Pass the `Authorization` header through unchanged.

Then point senders at the proxy:

```bash
OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
OTEL_EXPORTER_OTLP_ENDPOINT=https://lattice.example.com
OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer <writer-token>"
```

Both `application/x-protobuf` and `application/json` are accepted at
`POST /v1/traces`.

## Message content

`otel.message_content` (`LATTICE_OTEL__MESSAGE_CONTENT`) decides whether
prompt and completion text is stored. It is `keep` by default, which stores
message-content attributes as JSON on their span; `strip` empties them before
anything is written. Credential-like attributes and HTTP request headers are
emptied under both values. Decide this before the first export: content
already stored stays in the data directory until you delete it (see
[Data and backups](./data-and-backups.md)). Any other value stops startup:
from the environment with `expected keep or strip`, from the TOML file with
serde's `unknown variant` wording, which quotes the refused word.

## Embedding provider

Lattice can put a vector on every run it writes, so `lattice similar` and
`GET /v1/runs/{trace}/similar` can find runs that look alike. It is off until
an endpoint is set. The provider is any OpenAI-shaped embeddings API, such as
LiteLLM.

| Key | Environment variable | Default | Effect |
|---|---|---|---|
| `embedding.endpoint` | `LATTICE_EMBEDDING__ENDPOINT` | unset (off) | Base URL; Lattice posts to `<endpoint>/embeddings` |
| `embedding.model` | `LATTICE_EMBEDDING__MODEL` | unset | Model name sent in the request. Required: with an endpoint but no model, a warning is logged and nothing embeds |
| `embedding.api_key` | `LATTICE_EMBEDDING__API_KEY` | unset | Sent as `Authorization: Bearer`. Never printed |
| `embedding.timeout_seconds` | `LATTICE_EMBEDDING__TIMEOUT_SECONDS` | `10` | Bound on one request. Zero stops `serve` at startup |

```bash
LATTICE_EMBEDDING__ENDPOINT=https://litellm.example.com/v1
LATTICE_EMBEDDING__MODEL=<embedding-model>
LATTICE_EMBEDDING__API_KEY=<litellm-key>
```

What gets embedded is the run's metadata, not its content: the harness, the
model, the span names in arrival order, and the error type. Prompts and
completions are never sent to the embedding provider.

A failing provider never fails ingest. The run is written, the request still
answers 200, and the run is kept without a vector. A circuit breaker opens
after 3 failures in a row (timeouts, connection errors, 5xx and 429) and lets
one trial call through every 30 seconds until one succeeds. A 4xx other than
429, such as a bad key or an unknown model, does not count toward the breaker.
Every `serve` start retries the runs without a vector in the background, and
`lattice embed` does the same on demand. See
[Health and telemetry](./health-and-telemetry.md) for how to watch it.

## Checklist

- [ ] Image built from a clone of https://github.com/stump-wtf/lattice
- [ ] `/data` on a named volume, or a bind mount owned by 10001
- [ ] At least one writer token; a distinct reader token if you read over HTTP
- [ ] Port 4318 published on loopback or a private network only
- [ ] A TLS proxy in front for anything else, with a body limit of 8 MiB or more
- [ ] `otel.message_content` chosen deliberately
- [ ] Embedding endpoint, model and key set, or left off on purpose
- [ ] `lattice check-config` run against the final configuration (see [Upgrading](./upgrading.md))
