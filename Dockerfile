# syntax=docker/dockerfile:1
#
# One `lattice` binary on Alpine. Alpine rather than scratch because the
# HEALTHCHECK needs an HTTP client in the image, and the binary has none.
#
# The container listens on every interface and keeps its graph in /data, so
# mount a volume there. Without LATTICE_DB__PATH the graph lives in memory and
# is lost on every restart, which is why the image sets it.
#
# The receiver has no authentication and no TLS. Publish it on a private
# network only.
#
# @joestump 12/26/2026 - Added, to deploy Lattice on StumpCloud.

FROM rust:1.96-alpine AS build
# mimalloc, Engram's allocator, is C. git fetches Engram and vstd.
RUN apk add --no-cache musl-dev make git
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p lattice-shell --bin lattice

# CI rebuilds this stage every time (`no-cache-filters: runtime`), so the scan
# and the push see today's packages, not the ones a cached layer froze.
FROM alpine:3.24 AS runtime
RUN addgroup -S -g 10001 lattice && adduser -S -u 10001 -G lattice lattice \
    && apk upgrade --no-cache && apk add --no-cache ca-certificates wget \
    && install -d -o lattice -g lattice /data
COPY --from=build /src/target/release/lattice /usr/local/bin/lattice
USER lattice
ENV LATTICE_LISTEN=0.0.0.0:4318 LATTICE_DB__PATH=/data
VOLUME /data
EXPOSE 4318
HEALTHCHECK --interval=10s --timeout=3s --start-period=20s --retries=6 \
    CMD wget -qO- http://127.0.0.1:4318/healthz >/dev/null 2>&1 || exit 1
ENTRYPOINT ["/usr/local/bin/lattice"]
CMD ["serve"]
