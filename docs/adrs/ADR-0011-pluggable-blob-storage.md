---
status: proposed
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0008]
related: [ADR-0005, ADR-0009]
---

# ADR-0011: File bytes go to a pluggable blob store; Lattice keeps the index

## Context and Problem Statement

ADR-0008 adds `POST /v1/files` and `file_ingest`. It says the bytes go to "a
local directory when embedded, S3-compatible when remote", which ties where
files live to how Engram runs, and leaves Lattice to write and maintain
storage code. Lattice's job is the index: text, chunks, vectors, memories
and provenance in the graph. Keeping, replicating and backing up the raw
bytes is a solved problem that belongs to a storage system. How should
Lattice hand file bytes off, and which storage should it support first?

## Decision Drivers

* Lattice must not own durability, replication or backup of raw files.
* Supporting a new store should be configuration, not new Lattice code.
* S3 (Garage on the fleet, or AWS) and a local path are needed first; others will follow.
* Namespace isolation (ADR-0009) must hold in storage too, not only in the graph.
* A file may be far larger than the 8 MiB trace body limit, and must not be buffered whole in memory.
* The graph and the blob store cannot share a transaction, so partial failure needs a defined outcome.

## Considered Options

* Our own `BlobStore` trait with hand-written S3 and local drivers
* The `object_store` crate behind a thin `BlobStore` trait
* Apache OpenDAL behind the same trait
* Store file bytes in Engram

## Decision Outcome

Chosen option: **the `object_store` crate behind a thin `BlobStore` trait.**
`object_store` is a maintained Rust library from the Apache Arrow project. It
provides S3 (with a custom endpoint, so Garage works), the local filesystem
and an in-memory store, with streaming multipart upload. Lattice writes no
driver code. The trait is Lattice's own (`put_stream`, `get_stream`, `head`,
`delete`), so swapping the library later touches one module.

**Storage is independent of the graph.** `store.mode` (ADR-0005) and the
blob driver are chosen separately: embedded Engram with S3 blobs is valid,
and so is remote Engram with a local path.

```toml
[files.storage]
driver = "s3"                        # "s3" | "local"
bucket = "lattice-files"
endpoint = "https://s3.example.internal"   # omit for AWS
region = "garage"
prefix = "lattice/"
# credentials from LATTICE_FILES__STORAGE__ACCESS_KEY_ID / _SECRET_ACCESS_KEY,
# or the standard AWS environment and instance credentials

# [files.storage]
# driver = "local"
# path = "/data/files"

[files]
max_size = "100MiB"                  # its own limit; the 8 MiB trace limit is unchanged
```

**Keys are content addressed and namespaced:**
`<prefix><namespace>/<sha256>`. Lattice computes the SHA-256 while the upload
streams through, so a file is never held whole in memory. The same bytes in
one namespace are stored once (ADR-0008's de-duplication), and a key can
never name another namespace's object. Original filename and media type
live on the `File` node, never in the key.

**What the graph keeps:** the `File` node stores `driver`, `key`, `sha256`,
`size` and `media_type`, never bytes. Chunks, vectors, memories and
provenance are Lattice's, as ADR-0008 says.

**Ordering under failure:**

* **Ingest:** stream to a temporary key, verify the digest, move it to the content key, then write the `File` node. If the graph write fails, the blob is an orphan. A sweeper deletes blobs under the prefix that have no `File` node and are older than a configurable grace period (default 24 h).
* **Delete:** remove the `File` node and its chunks first, then the blob. A failed blob delete leaves an orphan for the sweeper, never a `File` node pointing at nothing.
* **Read:** `GET /v1/files/{id}/content` streams through Lattice under a new `files:read` scope, confined to the caller's namespace. No presigned URLs by default: they would bypass scope and namespace checks and expose the storage host.

**Checks:** `check-config` validates the driver settings without printing
credentials. `serve` checks at startup that it can write, read and delete
a probe object, and refuses to enable the files routes if it cannot.

Encryption at rest, replication and backup belong to the storage system
(S3 server-side encryption, Garage replication, the host's backups), and
the operator docs say so.

### Consequences

* Good, because Lattice writes no storage code and GCS or Azure are later only a config variant that `object_store` already supports.
* Good, because the blob layer is namespaced and content-addressed, so isolation and de-duplication do not depend on the graph alone.
* Good, because storage and graph scale and fail independently.
* Bad, because a crash between the blob write and the graph write leaves orphans until the sweeper runs.
* Bad, because streaming reads through Lattice costs bandwidth that presigned URLs would avoid.
* Bad, because there are two things to back up, the graph and the bucket, and a restore must pair them.

### Confirmation

* Contract tests run the same `BlobStore` suite against `local` and `object_store`'s in-memory store; CI runs it against a throwaway S3-compatible server.
* A test uploads a file larger than 8 MiB and asserts memory stays bounded (streaming, not buffering).
* A test proves namespace A cannot read, head or delete namespace B's key, even with a valid digest.
* Tests for both failure orders: an injected graph-write failure leaves a blob that the sweeper removes, and an injected blob-delete failure leaves no `File` node.
* `check-config` output never contains the secret access key.

## Pros and Cons of the Options

### Hand-written drivers

* Good, because there is no extra dependency.
* Bad, because S3 multipart upload, retries and credentials are exactly the code this decision exists to avoid.

### `object_store` behind a trait

* Good, because it is small, maintained, async, streaming, and covers S3, local, GCS, Azure and in-memory.
* Neutral, because its API is built around object storage, which is all we need.
* Bad, because it is another sizeable dependency in the shell.

### Apache OpenDAL behind the same trait

* Good, because it supports many more services (WebDAV, SFTP, Google Drive and others).
* Bad, because it is larger than needed for S3 and a local path. The trait means it can replace `object_store` later without touching callers.

### Bytes in Engram

* Good, because there is one store to back up.
* Bad, because ADR-0001 keeps bulky data out of graph properties, and Engram builds results whole in memory.

## Architecture Diagram

```mermaid
sequenceDiagram
  participant C as Caller (files:write)
  participant L as Lattice /v1/files
  participant B as BlobStore (s3 | local)
  participant G as Graph
  C->>L: POST file (streamed)
  L->>B: put_stream tmp key, hashing as it goes
  L->>B: move to <ns>/<sha256> (skip if it exists)
  L->>G: File {driver, key, sha256, size, media_type}
  Note over L,G: text → chunks → vectors → extract (ADR-0008)
  C->>L: GET /v1/files/{id}/content (files:read)
  L->>G: File in caller's namespace?
  L->>B: get_stream key
  L-->>C: bytes
```

## More Information

* `object_store`: https://github.com/apache/arrow-rs-object-store
* Apache OpenDAL: https://github.com/apache/opendal
* ADR-0008's object-store sentence is amended by this ADR: storage is chosen by `[files.storage]`, not by `store.mode`.
