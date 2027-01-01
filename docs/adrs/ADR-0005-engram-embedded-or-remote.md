---
status: proposed
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0001]
---

# ADR-0005: Engram embedded or remote, chosen by configuration

## Context and Problem Statement

ADR-0001 embeds Engram in the Lattice process. One process owns the data
directory, so reading a run back means stopping `serve` (#24 works around
this for reads), and no second service can open the same graph. Two new
consumers want a graph that outlives one process: Lattice's memories and
skills (ADR-0007), and Switchman's planned `/v1/responses` state, which is
conversation history and files rather than a projection of traces.

Engram is no longer only a library. Its server speaks Bolt 6.0 and 5.0 to
5.8, so any Neo4j Bolt driver can connect, and it ships accounts, client
certificates, OpenID Connect, roles, TLS, rate limits and an audit trail.
It is still one process: its README says "no clustering, replication or
failover". Where should Lattice's graph live: always in process, always on
a server, or either?

## Decision Drivers

* A single-owner data directory blocks concurrent reads and any second consumer.
* Memories and Responses state are records, not projections: losing them is data loss, not a replay.
* Engram's server has real authentication and TLS; its embedded mode has none and needs none.
* A development checkout and CI must keep running with no external service.
* Engram still has no failover, so a remote server moves the single point of failure; it does not remove it.

## Considered Options

* Embedded only (today)
* Remote only, over Bolt
* Either, behind one store interface, chosen by configuration
* A different store for the new data (Postgres with pgvector)

## Decision Outcome

Chosen option: **either, behind one store interface, chosen by
configuration.** `lattice-shell` gets a `GraphStore` trait with two
implementations. `store.mode = "embedded"` is the default and keeps
ADR-0001's behaviour exactly. `store.mode = "remote"` connects to an Engram
server over Bolt:

```toml
[store]
mode = "remote"                      # or "embedded" (default)
url = "bolt+s://engram.stump.rocks:7687"
database = "lattice"                 # one graph per service
username = "lattice"
# password from LATTICE_STORE__PASSWORD, or client_cert / client_key
```

Each service gets its own Engram account and its own graph. Lattice writes
`lattice`; Switchman writes its own. Neither gets a role on the other's
graph, so sharing a server does not mean sharing data. `check-config`
prints the mode, URL and username, never the secret.

ADR-0001's projection stance still holds for the trace graph. Memories and
skills (ADR-0007) do not share it: they are the record. A deployment that
stores them therefore backs the server's data up like any other database,
and a restore is a restore, not a replay.

### Consequences

* Good, because `lattice show`, `similar` and the MCP server (ADR-0007) can read while `serve` writes.
* Good, because Switchman can keep Responses state in the same kind of store without linking Lattice.
* Good, because remote mode gets Engram's TLS, accounts, roles and audit trail without Lattice building any.
* Bad, because remote ingest adds a network hop inside the 10 s database-write bound.
* Bad, because a shared Engram server is one process serving two services; its outage stops both.
* Bad, because every store test must pass against both implementations, which doubles that suite.

### Confirmation

* The store integration suite runs once per mode; CI starts a throwaway Engram server for the remote run.
* `check-config` refuses `mode = "remote"` without a URL and without a credential, and never prints the credential.
* A test proves the Lattice account cannot read or write a graph it does not own.

## Pros and Cons of the Options

### Embedded only (today)

* Good, because there is nothing to deploy, secure or back up beyond one directory.
* Bad, because reads block writes and no second process can share the graph.
* Bad, because memories would live in a directory ADR-0001 says may be thrown away.

### Remote only, over Bolt

* Good, because there is one code path.
* Bad, because a laptop checkout and CI need an Engram server to run anything.
* Bad, because a Lattice with no network cannot start.

### Either, behind one store interface

* Good, because the default stays zero-dependency and the deployed service can share.
* Neutral, because the trait also gives tests a seam.
* Bad, because two implementations drift unless the suite runs against both.

### Postgres with pgvector for the new data

* Good, because it is mature, replicated and already backed up on the fleet.
* Bad, because lineage queries ("which run taught this memory, and which judge cleared it") cross two stores.
* Bad, because it is a second data model beside the graph ADR-0001 chose for exactly these queries.

## Architecture Diagram

```mermaid
flowchart LR
  subgraph dev["embedded (default)"]
    L1[lattice serve] --- E1[(Engram in process<br/>/data)]
  end
  subgraph fleet["remote"]
    L2[lattice serve] -- "Bolt, TLS<br/>account: lattice" --> ES[(Engram server)]
    L3[lattice MCP readers] -- "Bolt, TLS" --> ES
    SM[switchman /v1/responses] -- "Bolt, TLS<br/>account: switchman" --> ES
  end
```

## More Information

* Engram: https://github.com/dsamford/engram
* ADR-0001 is extended, not superseded: the evaluator still lives in Lattice, never in the database.
* Switchman's Responses state is Switchman's decision; it gets its own ADR in `stump.wtf/switchman`, which can cite this one for the store.
* If Engram gains replication, remote mode is where it lands; nothing in this decision changes.
