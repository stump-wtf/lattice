# syntax=docker/dockerfile:1
#
# One `lattice` binary on Alpine. Alpine rather than scratch because the
# HEALTHCHECK needs an HTTP client in the image, and the binary has none.
#
# The container listens on every interface, so a deployment must set
# LATTICE_AUTH__WRITER_TOKENS or mount a config with auth.writer_tokens; without
# one the server refuses to start on this non-loopback address. The receiver
# has no TLS of its own. Publish it on a private network or behind a TLS proxy.
#
# @joestump 12/26/2026 - Added, to deploy Lattice on StumpCloud.
# @joestump 12/29/2026 - Documented the writer-token requirement.
# @joestump-agent 01/01/2027 - The `kingfisher` scrubber (issue #40) links
#   Vectorscan, which has no prebuilt archive for x86_64 musl, so the build
#   stage compiles it from source: cmake, a C++ compiler, Boost headers and
#   Ragel.

FROM rust:1.96-alpine AS build
# mimalloc, Engram's allocator, is C. git fetches Engram and vstd. Vectorscan,
# Kingfisher's regex engine, is C++ built with cmake, Boost and Ragel.
RUN apk add --no-cache musl-dev make git cmake g++ boost-dev ragel python3 linux-headers pkgconf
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
