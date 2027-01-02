---
status: accepted
date: 2027-01-01
decision-makers: [joestump]
extends: [ADR-0005, ADR-0007]
related: [ADR-0008]
---

# ADR-0009: One tenant per namespace, and nothing shared

## Context and Problem Statement

Memories and files (ADR-0008) are personal: a bill names its owner, their
accounts and their suppliers. Skills and trace-derived memories belong to
the agent fleet. These must not mix, and a search by one owner must never
return another's facts.

Engram has tenancy. A realm is a tenant; the server, not the client,
decides which realm a session is in; reading across realms is refused; and
grants apply per realm, namespace and label, checked for each statement and
again at commit, with an audit trail. It also supports shared namespaces
granted to several tenants. Which of this should Lattice use?

## Decision Drivers

* A memory graph is only useful if everything in it belongs to one owner; entity resolution (ADR-0008) must never merge across owners.
* Isolation should be enforced by the database as well as by Lattice.
* Engram says its isolation is incomplete: tenants share one process and memory, and the graph's shape (ids, edges, sizes, times) is not encrypted.
* Sharing between people adds grant design, conflict rules and a second PII policy; nobody needs it yet.

## Considered Options

* One namespace for everything, with an owner property on each node
* One tenant per namespace, and nothing shared
* Per-person realms plus shared namespaces granted across them

## Decision Outcome

Chosen option: **one tenant per namespace, and nothing shared.** A
namespace has exactly one owner, and everything ADR-0008 stores in it
(memories, entities, files, chunks) belongs to that owner. The agent
fleet's skills and trace-derived memories live in their own namespace. No
edge, search or entity merge crosses a namespace.

Every credential resolves to exactly one namespace:

* ADR-0007's named tokens gain a `namespace` field; a token without one may write traces only.
* Remote mode (ADR-0005) gives each namespace its own Engram realm and account, so the database refuses a cross-namespace read even if Lattice has a bug. Embedded mode, which has no accounts, enforces it in Lattice alone, and `check-config` says so.
* OIDC sign-in through Pocket ID, when it comes, maps one identity to one namespace; it does not add sharing.

Because a namespace has one owner, redacting personal data inside it would
remove the facts its owner stored on purpose. Personal data is therefore
redacted only where content leaves the namespace: before a role with
`egress = "hosted"` (ADR-0006) sees it. Secrets are removed everywhere.

### Consequences

* Good, because resolution, supersession and search are all within one owner's facts.
* Good, because the database enforces the boundary in remote mode.
* Good, because the PII rule is simple: kept at home, redacted on the way out.
* Bad, because two people who want the same fact each store it.
* Bad, because adding sharing later means revisiting this ADR, grants and the PII rule together.
* Bad, because Engram tenants still share one process, so this is isolation between cooperating owners, not hostile ones.

### Confirmation

* A test with two namespaces proves search, `memory_get`, `skills/list` and entity resolution never see the other's nodes.
* In remote mode, a test proves namespace A's Engram account is refused on namespace B.
* `check-config` refuses a memory or file scope on a token without a `namespace`.

## Pros and Cons of the Options

### One namespace with an owner property

* Good, because it is the least configuration.
* Bad, because one missed filter leaks another owner's facts, and the database cannot help.

### One tenant per namespace

* Good, because the boundary is structural and the database enforces it.
* Bad, because there is no sharing at all.

### Per-person realms plus shared namespaces

* Good, because a household could keep a shared graph.
* Bad, because Engram's docs show namespaces but not how sharing across realms is configured, and OIDC maps organisations, not groups.
* Bad, because shared content needs its own PII and conflict rules. Deferred, not rejected.

## Architecture Diagram

```mermaid
flowchart TB
  T1[token / identity: joe] --> N1[(namespace joe<br/>memories, entities, files)]
  T2[token / identity: agents] --> N2[(namespace agents<br/>skills, trace memories)]
  N1 -. "no edges, reads or merges" .- N2
  N1 -- before hosted egress --> P[Presidio PII redaction] --> H[hosted role]
```

## More Information

* Engram security and tenancy: https://github.com/dsamford/engram/blob/main/docs/book/src/using/security.md
